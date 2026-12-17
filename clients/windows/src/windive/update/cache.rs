//! A single package is committed by rename only after its signed manifest
//! and executable have been verified. Never execute a file from the cache.
use super::{MAX_FEED, MAX_IMAGE, Prepared, authenticate, newer, sha256};
use std::{
    fs,
    io::{Read, Write},
    path::{Path, PathBuf},
};

fn path(root: &Path, original: &str) -> PathBuf {
    root.join("Updates").join(format!("{}.bundle", original))
}

pub(super) fn save(root: &Path, feed: &[u8], prepared: &Prepared) -> std::io::Result<()> {
    let dest = path(root, &prepared.original);
    let parent = dest.parent().unwrap();
    fs::create_dir_all(parent)?;
    let stamp = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .unwrap_or_default()
        .as_nanos();
    let temp = parent.join(format!("{}.{}.part", std::process::id(), stamp));
    let mut f = fs::File::create_new(&temp)?;
    let result = (|| {
        f.write_all(&(feed.len() as u32).to_le_bytes())?;
        f.write_all(feed)?;
        f.write_all(&prepared.bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&temp, &dest)
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
    }
    result
}

pub(super) fn load(root: &Path, current: &str, original: &str) -> Option<Prepared> {
    let dest = path(root, original);
    let info = fs::symlink_metadata(&dest).ok()?;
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

pub(super) fn clear(root: &Path, original: &str) {
    let _ = fs::remove_file(path(root, original));
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn cache_rejects_bad_headers_and_unsigned_executables() {
        let root = std::env::temp_dir().join(format!("wd-cache-{}", std::process::id()));
        fs::create_dir(&root).unwrap();
        let original = sha256(b"previous").unwrap();
        let image = b"MZtest".to_vec();
        let p = Prepared {
            version: "9.0.0".into(),
            hash: sha256(&image).unwrap(),
            bytes: image,
            original: original.clone(),
            automatic: true,
            cached: true,
        };
        save(&root, b"{}", &p).unwrap();
        assert!(load(&root, "1.0.0", &original).is_none());
        let target = path(&root, &original);
        fs::write(&target, u32::MAX.to_le_bytes()).unwrap();
        assert!(load(&root, "1.0.0", &original).is_none());
        fs::write(&target, 1u32.to_le_bytes()).unwrap();
        assert!(load(&root, "1.0.0", &original).is_none());
        clear(&root, &original);
        fs::remove_dir(root.join("Updates")).unwrap();
        fs::remove_dir(root).unwrap();
    }
}
