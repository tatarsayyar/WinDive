//! A single package is committed by rename only after its signed manifest
//! and executable have been verified. Never execute a file from the cache.
use super::{MAX_FEED, MAX_IMAGE, Prepared, authenticate, newer, sha256};
use std::{
    fs,
    io::{self, Read, Write},
    os::windows::fs::MetadataExt,
    path::{Path, PathBuf},
};

fn path(root: &Path, original: &str) -> PathBuf {
    root.join("Updates").join(format!("{}.bundle", original))
}

pub(super) fn plain(path: &Path) -> Option<fs::Metadata> {
    let meta = path.symlink_metadata().ok()?;
    (meta.file_attributes() & 0x400 == 0).then_some(meta)
}

fn plain_dir(path: &Path) -> bool {
    path.is_absolute() && path.ancestors().all(|p| plain(p).is_some_and(|m| m.is_dir()))
}

fn publish(
    dest: &Path,
    bytes: &[&[u8]],
    cancelled: impl FnOnce() -> bool,
    owned: impl FnOnce() -> bool,
) -> io::Result<()> {
    let run = crate::runtime_tmp::Run::new().map_err(io::Error::other)?;
    let temp = run.path().join("update.part");
    let mut f = fs::File::create_new(&temp)?;
    for part in bytes {
        f.write_all(part)?;
    }
    f.sync_all()?;
    drop(f);
    let denied = || io::Error::from(io::ErrorKind::PermissionDenied);
    if !dest.parent().is_some_and(plain_dir) {
        return Err(denied());
    }
    match dest.symlink_metadata() {
        Ok(m) if m.is_file() && m.file_attributes() & 0x400 == 0 && owned() => (),
        Err(e) if e.kind() == io::ErrorKind::NotFound => (),
        _ => return Err(denied()),
    }
    if cancelled() {
        return Err(io::ErrorKind::Interrupted.into());
    }
    // Both paths are on LOCALAPPDATA. A failed rename leaves the old object
    // intact and the Run guard owns just the partial file.
    fs::rename(temp, dest)
}

pub(super) fn mark_checked(root: &Path, current: &str) -> io::Result<()> {
    let marker = root.join("updates.checked");
    publish(&marker, &[current.as_bytes()], || false, || {
        plain(&marker).is_some_and(|m| m.len() <= 64)
            && fs::read_to_string(&marker).is_ok_and(|s| {
                s == current || super::version(&s).is_ok()
            })
    })
}

pub(super) fn save(
    root: &Path,
    feed: &[u8],
    prepared: &Prepared,
    cancelled: impl FnOnce() -> bool,
) -> io::Result<()> {
    let original = &prepared.original;
    if !plain_dir(root) || original.len() != 64 || !original.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(io::ErrorKind::PermissionDenied.into());
    }
    let dest = path(root, original);
    match fs::create_dir(root.join("Updates")) {
        Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e),
        _ => (),
    }
    let length = (feed.len() as u32).to_le_bytes();
    publish(&dest, &[&length, feed, &prepared.bytes], cancelled, || {
        // A name alone is not proof of ownership. Do not clobber a foreign
        // file, a corrupt bundle, or a newer signed artifact.
        load(root, "0.0.0", original).is_some_and(|old| {
            old.hash == prepared.hash || newer(&prepared.version, &old.version) == Ok(true)
        })
    })
}

pub(super) fn load(root: &Path, current: &str, original: &str) -> Option<Prepared> {
    if original.len() != 64 || !original.bytes().all(|b| b.is_ascii_hexdigit())
        || !plain_dir(&root.join("Updates")) {
        return None;
    }
    let dest = path(root, original);
    let info = plain(&dest)?;
    if !info.is_file() || info.len() > (4 + MAX_FEED + MAX_IMAGE) as u64 {
        return None;
    }
    let mut f = fs::File::open(dest).ok()?;
    let mut header = [0u8; 4];
    f.read_exact(&mut header).ok()?;
    let len = u32::from_le_bytes(header) as usize;
    if !(1..=MAX_FEED).contains(&len) {
        return None;
    }
    let mut feed = vec![0u8; len];
    f.read_exact(&mut feed).ok()?;
    let (version, hash) = authenticate(&feed).ok()?;
    if !newer(&version, current).ok()? {
        return None;
    }
    let mut bytes = Vec::new();
    f.take(MAX_IMAGE as u64 + 1).read_to_end(&mut bytes).ok()?;
    if bytes.len() > MAX_IMAGE || !bytes.starts_with(b"MZ") || sha256(&bytes).ok()? != hash {
        return None;
    }
    Some(Prepared {
        version,
        bytes,
        hash,
        original: original.to_owned(),
        automatic: true,
        cached: true,
    })
}
