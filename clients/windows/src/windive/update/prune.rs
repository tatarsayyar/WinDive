//! Best-effort housekeeping. Never recurse or rely on a filename alone for rollback images.
use super::{MAX_FEED, MAX_IMAGE, authenticate, version};
use std::{fs, io::Read, os::windows::fs::MetadataExt, path::Path};
use windows::{
    Win32::Storage::FileSystem::*,
    core::{HSTRING, w},
};

fn regular(meta: &fs::Metadata) -> bool {
    meta.is_file() && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
}

fn stale(meta: &fs::Metadata) -> bool {
    meta.modified()
        .ok()
        .and_then(|m| m.elapsed().ok())
        .is_some_and(|d| d.as_secs() >= 86400)
}

// Check metadata without loading or executing the image.
fn image_version(path: &Path) -> Option<[u32; 3]> {
    let path = HSTRING::from(path);
    unsafe {
        let size = GetFileVersionInfoSizeW(&path, None);
        if !(1..=65536).contains(&size) {
            return None;
        }
        let mut data = vec![0u32; size.div_ceil(4) as usize];
        GetFileVersionInfoW(&path, None, size, data.as_mut_ptr().cast()).ok()?;
        let field = |name| {
            let mut p = std::ptr::null_mut();
            let mut n = 0;
            if !VerQueryValueW(data.as_ptr().cast(), name, &mut p, &mut n).as_bool()
                || !(1..=128).contains(&n)
                || p.is_null()
            {
                return None;
            }
            let offset = (p as usize).checked_sub(data.as_ptr() as usize)?;
            if offset % 2 != 0 || offset + 2 * n as usize > size as usize {
                return None;
            }
            String::from_utf16(std::slice::from_raw_parts(p.cast::<u16>(), n as usize - 1)).ok()
        };
        if field(w!(r"\StringFileInfo\040904B0\OriginalFilename"))? != "WinDive.exe"
            || field(w!(r"\StringFileInfo\040904B0\ProductName"))? != "WinDive"
        {
            return None;
        }
        version(&field(w!(r"\StringFileInfo\040904B0\ProductVersion"))?).ok()
    }
}

fn without_guid(s: &str) -> &str {
    if let Some((base, id)) = s.rsplit_once('.')
        && id.len() == 36
        && id.bytes().enumerate().all(|(i, c)| {
            if matches!(i, 8 | 13 | 18 | 23) {
                c == b'-'
            } else {
                c.is_ascii_hexdigit()
            }
        })
    {
        base
    } else {
        s
    }
}

pub(super) fn images(exe: &Path, current: &str) {
    let (Some(parent), Some(stem), Ok(now)) =
        (exe.parent(), exe.file_stem().and_then(|s| s.to_str()), version(current))
    else {
        return;
    };
    let Ok(files) = fs::read_dir(parent) else { return };
    let prefix = format!("{stem}.");
    let mut newest = None;
    for file in files.flatten() {
        let name = file.file_name();
        let Some(suffix) = name.to_str().and_then(|s| s.strip_prefix(&prefix)) else {
            continue;
        };
        if !suffix.ends_with(".previous") && !suffix.ends_with(".pending") {
            continue;
        }
        let Ok(meta) = file.metadata() else { continue };
        if !regular(&meta) || meta.len() > MAX_IMAGE as u64 {
            continue;
        }
        let path = file.path();
        if let Some(pid) = suffix.strip_suffix(".pending") {
            if stale(&meta) && without_guid(pid).parse::<u32>().is_ok() && image_version(&path).is_some() {
                let _ = fs::remove_file(path);
            }
            continue;
        }
        let Some(label) = suffix.strip_suffix(".previous") else {
            continue;
        };
        let Ok(v) = version(without_guid(label)) else { continue };
        if v >= now || image_version(&path) != Some(v) {
            continue;
        }
        let key = (v, meta.modified().ok());
        if let Some((old, prev)) = newest.take() {
            if old > key {
                newest = Some((old, prev));
                let _ = fs::remove_file(path);
                continue;
            }
            let _ = fs::remove_file(prev);
        }
        newest = Some((key, path));
    }
}

fn obsolete(path: &Path, current: [u32; 3]) -> Option<bool> {
    let mut file = fs::File::open(path).ok()?;
    let mut bytes = [0; 4];
    file.read_exact(&mut bytes).ok()?;
    let len = u32::from_le_bytes(bytes) as usize;
    if !(1..=MAX_FEED).contains(&len) {
        return None;
    }
    let mut feed = vec![0; len];
    file.read_exact(&mut feed).ok()?;
    let (v, _) = authenticate(&feed).ok()?;
    Some(version(&v).ok()? <= current)
}

pub(super) fn cache(root: &Path, current: &str) {
    let dir = root.join("Updates");
    let Ok(now) = version(current) else { return };
    if !fs::symlink_metadata(&dir)
        .is_ok_and(|m| m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0)
    {
        return;
    }
    let Ok(files) = fs::read_dir(dir) else { return };
    for file in files.flatten() {
        let Ok(meta) = file.metadata() else { continue };
        if !regular(&meta) {
            continue;
        }
        let name = file.file_name();
        let Some(name) = name.to_str() else { continue };
        let old_part = name
            .strip_suffix(".part")
            .and_then(|s| s.split_once('.'))
            .is_some_and(|(pid, ts)| pid.parse::<u32>().is_ok() && ts.parse::<u128>().is_ok() && stale(&meta));
        let old_bundle = name.strip_suffix(".bundle").is_some_and(|id| {
            id.len() == 64 && id.bytes().all(|c| c.is_ascii_hexdigit()) && obsolete(&file.path(), now) == Some(true)
        });
        if old_part || old_bundle {
            let _ = fs::remove_file(file.path());
        }
    }
}

#[test]
fn leaves_unrelated_files_alone() {
    let root = std::env::temp_dir().join(format!("WinDive-prune-{}-{:?}", std::process::id(), unsafe {
        windows::Win32::System::Com::CoCreateGuid().unwrap()
    }));
    let dir = root.join("Updates");
    fs::create_dir_all(&dir).unwrap();
    let old = dir.join("123.123456789.part");
    let fresh = dir.join("123.123456790.part");
    let backup = root.join("WinDive.1.0.1.previous");
    let other = dir.join("notes.part");
    let fake = dir.join(format!("{}.bundle", "a".repeat(64)));
    let settings = root.join("active-v2.dpapi");
    let speech = root.join("Models").join("123.123456789.part");
    let profile = root.join("providers-v2").join("profile.dpapi");
    fs::create_dir(speech.parent().unwrap()).unwrap();
    fs::create_dir(profile.parent().unwrap()).unwrap();
    let kept = [&fresh, &backup, &other, &fake, &settings, &speech, &profile];
    for p in kept.into_iter().chain([&old]) {
        fs::write(p, b"fixture").unwrap()
    }
    for p in [&old, &other, &settings, &speech, &profile] {
        fs::File::options()
            .write(true)
            .open(p)
            .unwrap()
            .set_modified(std::time::SystemTime::now() - std::time::Duration::from_secs(90000))
            .unwrap();
    }
    images(&root.join("WinDive.exe"), "1.0.14");
    cache(&root, "1.0.14");
    assert!(!old.exists());
    for p in kept {
        assert_eq!(fs::read(p).unwrap(), b"fixture");
        fs::remove_file(p).unwrap()
    }
    fs::remove_dir(speech.parent().unwrap()).unwrap();
    fs::remove_dir(profile.parent().unwrap()).unwrap();
    fs::remove_dir(dir).unwrap();
    fs::remove_dir(root).unwrap();
}
