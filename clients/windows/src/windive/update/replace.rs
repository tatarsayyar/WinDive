//! Same-directory update, including the case where the running Windows
//! executable is still mapped. Never overwrite an existing rollback copy.
use std::{
    fs::{self, File},
    io::{self, Read, Write},
    os::windows::fs::OpenOptionsExt,
    path::{Path, PathBuf},
};
use windows::{
    Win32::{Storage::FileSystem::MoveFileW, System::Com::CoCreateGuid},
    core::HSTRING,
};

use super::super::VERSION;
use super::{INVALID, sha256};

const WRITE_ERROR: &str = "Не удалось сохранить обновление. Проверьте место и права на папку WinDive.";
const SWAP_ERROR: &str = "Не удалось заменить WinDive.exe. Предыдущая версия сохранена.";

// Keep the conventional name whenever possible. A concurrent writer cannot
// claim a pre-checked name: each operation itself must fail on collision.
fn unique<T>(
    exe: &Path,
    stem: &str,
    suffix: &str,
    mut create: impl FnMut(&Path) -> io::Result<T>,
) -> io::Result<(PathBuf, T)> {
    let mut path = exe.with_extension(format!("{stem}.{suffix}"));
    match create(&path) {
        Ok(value) => return Ok((path, value)),
        Err(e) if e.kind() == io::ErrorKind::AlreadyExists || fs::symlink_metadata(&path).is_ok() => {}
        Err(e) => return Err(e),
    }
    // CoCreateGuid needs no COM apartment and creates no files.
    let id = unsafe { CoCreateGuid() }.map_err(io::Error::other)?;
    path = exe.with_extension(format!("{stem}.{id:?}.{suffix}"));
    let value = create(&path)?;
    Ok((path, value))
}

fn move_new(from: &Path, to: &Path) -> io::Result<()> {
    // SAFETY: both HSTRINGs are NUL-terminated and valid for this synchronous
    // call. Unlike fs::rename, MoveFileW never overwrites a competing file.
    unsafe { MoveFileW(&HSTRING::from(from), &HSTRING::from(to)) }.map_err(io::Error::other)
}

fn fallback(exe: &Path, staged: &Path) -> Result<(), String> {
    // On volumes without hard links or atomic replacement of a running image
    // Windows can still allow moving the mapped image to a fresh name.
    let (old, ()) = unique(exe, VERSION, "previous", |name| move_new(exe, name)).map_err(|_| SWAP_ERROR)?;
    if move_new(staged, exe).is_err() {
        if move_new(&old, exe).is_err() {
            return Err(format!(
                "Не удалось вернуть WinDive.exe. Предыдущая версия сохранена в {}.",
                old.display()
            ));
        }
        return Err(SWAP_ERROR.into());
    }
    Ok(())
}

fn commit(exe: &Path, staged: &Path) -> Result<(), String> {
    // On NTFS a second link preserves the original image. Rename then
    // publishes the complete replacement without a gap in the launch path.
    if let Ok((old, ())) = unique(exe, VERSION, "previous", |name| fs::hard_link(exe, name)) {
        if fs::rename(staged, exe).is_ok() {
            return Ok(());
        }
        // Only remove the link created by this call. If a mapped image keeps
        // that link locked, fallback reserves a different name instead.
        let _ = fs::remove_file(old);
    }
    fallback(exe, staged)
}

pub(super) fn replace(exe: &Path, data: &[u8], hash: &str) -> Result<(), String> {
    if !data.starts_with(b"MZ") || sha256(data)? != hash {
        return Err(INVALID.into());
    }
    if !fs::symlink_metadata(exe).is_ok_and(|m| m.is_file()) {
        return Err(SWAP_ERROR.into());
    }
    if fs::read(exe).map_err(|_| SWAP_ERROR)? == data {
        return Err("Эта версия WinDive уже установлена.".into());
    }
    let pid = std::process::id().to_string();
    let (path, mut file) = unique(exe, &pid, "pending", |name| File::create_new(name)).map_err(|_| WRITE_ERROR)?;
    let result = (|| {
        file.write_all(data).map_err(|_| WRITE_ERROR)?;
        file.sync_all().map_err(|_| WRITE_ERROR)?;
        drop(file);
        // Permit readers and the rename, but deny writes through verification
        // and publication. Read at most one byte beyond the signed image.
        let mut guard = File::options()
            .read(true)
            .share_mode(1 | 4)
            .open(&path)
            .map_err(|_| WRITE_ERROR)?;
        let mut bytes = Vec::with_capacity(data.len());
        (&mut guard)
            .take(data.len() as u64 + 1)
            .read_to_end(&mut bytes)
            .map_err(|_| WRITE_ERROR)?;
        if bytes != data {
            return Err(INVALID.into());
        }
        commit(exe, &path)
    })();
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

#[cfg(test)]
mod tests {
    use super::*;

    struct Folder(PathBuf);
    impl Folder {
        fn new() -> Self {
            let id = unsafe { CoCreateGuid().unwrap() };
            let dir = std::env::temp_dir().join(format!("WinDive замена {id:?}"));
            fs::create_dir(&dir).unwrap();
            Self(dir)
        }
    }
    impl Drop for Folder {
        fn drop(&mut self) {
            for entry in fs::read_dir(&self.0).unwrap().flatten() {
                let _ = fs::remove_file(entry.path());
            }
            let _ = fs::remove_dir(&self.0);
        }
    }

    #[test]
    fn collision_preserves_both_stale_files_and_new_backup() {
        let tmp = Folder::new();
        let exe = tmp.0.join("WinDive.exe");
        let previous = exe.with_extension(format!("{VERSION}.previous"));
        let pending = exe.with_extension(format!("{}.pending", std::process::id()));
        fs::write(&exe, b"MZoriginal").unwrap();
        fs::write(&previous, b"older").unwrap();
        fs::write(&pending, b"busy").unwrap();
        let data = b"MZupdated";
        replace(&exe, data, &sha256(data).unwrap()).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), data);
        assert_eq!(fs::read(&previous).unwrap(), b"older");
        assert_eq!(fs::read(&pending).unwrap(), b"busy");
        let files: Vec<_> = fs::read_dir(&tmp.0).unwrap().map(|v| v.unwrap().path()).collect();
        assert_eq!(files.len(), 4);
        assert!(
            files
                .iter()
                .any(|p| p.extension().is_some_and(|s| s == "previous") && fs::read(p).unwrap() == b"MZoriginal")
        );
    }

    #[test]
    fn fallback_rolls_back_after_failed_move_and_handles_mapped_name() {
        let tmp = Folder::new();
        let exe = tmp.0.join("WinDive.exe");
        let pending = tmp.0.join("fresh.pending");
        let previous = exe.with_extension(format!("{VERSION}.previous"));
        fs::write(&exe, b"original").unwrap();
        assert!(fallback(&exe, &pending).is_err());
        assert_eq!(fs::read(&exe).unwrap(), b"original");
        assert!(!previous.exists());
        let _reader = File::open(&exe).unwrap();
        fs::write(&pending, b"new").unwrap();
        fallback(&exe, &pending).unwrap();
        assert_eq!(fs::read(&exe).unwrap(), b"new");
        assert_eq!(fs::read(&previous).unwrap(), b"original");
        assert!(!pending.exists());
    }
}
