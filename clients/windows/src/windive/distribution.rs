//! Per-user distribution. Profiles and models are never removed by this module.
use crate::{R, VERSION, brain, config};
use serde_json::{Value, json};
use std::{
    fs, io,
    os::windows::{ffi::OsStringExt, fs::MetadataExt},
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, WAIT_ABANDONED, WAIT_OBJECT_0},
        System::{
            Com::CoTaskMemFree,
            Threading::{CreateMutexW, ReleaseMutex, WaitForSingleObject},
        },
        UI::Shell::{FOLDERID_LocalAppData, KF_FLAG_DEFAULT, SHGetKnownFolderPath},
    },
    core::PCWSTR,
};

const FEED_URL: &str = "https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive-Rust.json";
const EXE_URL: &str = "https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive.exe";
const FEED_LIMIT: usize = 8192;
const EXE_LIMIT: usize = 48 * 1024 * 1024;
const REPARSE: u32 = 0x400;

fn local() -> R<PathBuf> {
    let p = unsafe { SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DEFAULT, None)? };
    let path = unsafe {
        let mut len = 0;
        while *p.0.add(len) != 0 {
            len += 1;
        }
        let s = std::ffi::OsString::from_wide(std::slice::from_raw_parts(p.0, len));
        CoTaskMemFree(Some(p.0.cast()));
        PathBuf::from(s)
    };
    if !path.is_absolute() {
        return Err("Invalid user data directory".into());
    }
    Ok(path)
}

// Reject links/reparse points rather than traversing or replacing them.
fn metadata(path: &Path) -> R<Option<fs::Metadata>> {
    match fs::symlink_metadata(path) {
        Ok(m) if m.file_attributes() & REPARSE != 0 => Err("Reparse point in distribution path".into()),
        Ok(m) => Ok(Some(m)),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}
fn directory(path: &Path, create: bool) -> R<bool> {
    if metadata(path)?.is_none() && create {
        match fs::create_dir(path) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => (),
            Err(e) => return Err(e.into()),
        }
    }
    match metadata(path)? {
        Some(m) if m.is_dir() => Ok(true),
        Some(_) => Err("Invalid distribution directory".into()),
        None => Ok(false),
    }
}
fn program(create: bool) -> R<Option<PathBuf>> {
    let base = local()?;
    let root = base.join("WinDive");
    if !directory(&root, create)? {
        return Ok(None);
    }
    let dir = root.join("Program");
    if !directory(&dir, create)? {
        return Ok(None);
    }
    Ok(Some(dir))
}
fn read(path: &Path, limit: usize) -> R<Option<Vec<u8>>> {
    match metadata(path)? {
        None => Ok(None),
        Some(m) if m.is_file() => config::read_limited(path, limit),
        Some(_) => Err("Invalid distribution file".into()),
    }
}
fn input(path: &str, limit: usize) -> R<Vec<u8>> {
    let path = Path::new(path);
    if !fs::metadata(path)?.is_file() {
        return Err("Not a regular input file".into());
    }
    config::read_limited(path, limit)?.ok_or_else(|| "Input missing".into())
}

// One lock across sessions for this user; no network operations while held.
struct Lock(HANDLE);
impl Lock {
    fn new() -> R<Self> {
        let name = format!(
            "Global\\WinDive-distribution-{}",
            config::sha(local()?.to_string_lossy().to_lowercase().as_bytes())?
        );
        let wide = crate::wide(&name);
        let h = unsafe { CreateMutexW(None, false, PCWSTR(wide.as_ptr()))? };
        let result = unsafe { WaitForSingleObject(h, 10_000) };
        if result != WAIT_OBJECT_0 && result != WAIT_ABANDONED {
            unsafe {
                let _ = CloseHandle(h);
            }
            return Err("Distribution operation busy".into());
        }
        Ok(Self(h))
    }
}
impl Drop for Lock {
    fn drop(&mut self) {
        unsafe {
            let _ = ReleaseMutex(self.0);
            let _ = CloseHandle(self.0);
        }
    }
}

fn ver(s: &str) -> R<[u32; 3]> {
    config::version(s).ok_or_else(|| "Invalid version".into())
}
// The floor is advanced before replacement. Equal-version retries must have identical bytes.
fn floor(dir: &Path) -> R<Option<([u32; 3], String)>> {
    let Some(bytes) = read(&dir.join("update-floor.json"), 1024)? else {
        return Ok(None);
    };
    let v: Value = serde_json::from_slice(&bytes)?;
    let n = ver(v["version"].as_str().ok_or("Invalid version floor")?)?;
    let h = v["sha256"]
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b)))
        .ok_or("Invalid version floor")?;
    Ok(Some((n, h.to_owned())))
}
fn allowed(candidate: [u32; 3], hash: &str, previous: Option<([u32; 3], String)>) -> bool {
    previous.is_none_or(|(v, h)| candidate > v || (candidate == v && hash == h))
}
fn owned(dir: &Path) -> R<Option<Vec<u8>>> {
    let binary = read(&dir.join("WinDive.exe"), EXE_LIMIT)?;
    let marker = read(&dir.join("installed.sha256"), 64)?;
    match (binary, marker) {
        (None, None) => Ok(None),
        (Some(b), Some(h)) if config::sha(&b)?.as_bytes() == h => Ok(Some(b)),
        _ => Err("Installed program is not recognized; refusing to modify it".into()),
    }
}
fn install_bytes(dir: &Path, version: &str, bytes: &[u8], update: bool) -> R {
    let candidate = ver(version)?;
    let current = ver(VERSION)?;
    if (update && candidate <= current) || (!update && candidate != current) {
        return Err("Update is not newer than the running version".into());
    }
    let hash = config::sha(bytes)?;
    let previous = floor(dir)?;
    let existing = owned(dir)?;
    if existing.is_some() && previous.is_none() {
        return Err("Installed program has no version floor".into());
    }
    if !allowed(candidate, &hash, previous) {
        return Err("Update rollback rejected".into());
    }
    if !update && existing.as_deref().is_some_and(|b| b != bytes) {
        return Err("Existing installation requires a signed update".into());
    }
    // Preflight the owned paths, including the file that atomic() will replace.
    for name in ["update-floor.json", "installed.sha256", "WinDive.exe"] {
        let _ = metadata(&dir.join(name))?;
    }
    config::atomic(
        &dir.join("update-floor.json"),
        &serde_json::to_vec(&json!({"version":version,"sha256":hash}))?,
    )?;
    if existing.as_deref() == Some(bytes) {
        return Ok(());
    }
    let target = dir.join("WinDive.exe");
    // A running image can usually be renamed, even when it cannot be overwritten.
    // Never overwrite an unrelated backup, and restore the original on failure.
    let backup = dir.join(format!(
        ".windive-old-{}-{:?}",
        std::process::id(),
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)?
            .as_nanos()
    ));
    if metadata(&backup)?.is_some() {
        return Err("Backup already exists".into());
    }
    if existing.is_some() {
        fs::rename(&target, &backup)?;
    }
    let result = (|| -> R {
        config::atomic(&target, bytes)?;
        config::atomic(&dir.join("installed.sha256"), hash.as_bytes())?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(&target);
        if existing.is_some() {
            fs::rename(&backup, &target)?;
        }
        return result;
    }
    if existing.is_some() {
        // Windows may keep a mapped old image locked; leave it rather than force deletion.
        let _ = fs::remove_file(backup);
    }
    Ok(())
}
// A running image cannot be deleted on Windows; invoke from another copy after exit.
fn uninstall(dir: &Path) -> R {
    if owned(dir)?.is_some() {
        fs::remove_file(dir.join("WinDive.exe"))?;
        fs::remove_file(dir.join("installed.sha256"))?;
    }
    Ok(())
}
fn verified(feed: &[u8], exe: &[u8]) -> R<String> {
    config::verify_update(feed, exe)
}
fn download() -> R<(String, Vec<u8>)> {
    let feed = brain::get(FEED_URL, FEED_LIMIT)?;
    let exe = brain::get(EXE_URL, EXE_LIMIT)?;
    let version = verified(&feed, &exe)?;
    Ok((version, exe))
}
fn apply(version: &str, exe: &[u8]) -> R {
    let _lock = Lock::new()?;
    let dir = program(true)?.ok_or("Cannot create program directory")?;
    install_bytes(&dir, version, exe, true)
}

pub fn update() -> R {
    let (version, exe) = download()?;
    // A verified current release is a successful check, not an error.
    if ver(&version)? <= ver(VERSION)? {
        return Ok(());
    }
    apply(&version, &exe)
}
fn updates_disabled() -> R<bool> {
    let root = local()?.join("WinDive");
    if !directory(&root, false)? {
        return Ok(false);
    }
    Ok(metadata(&root.join("updates.off"))?.is_some())
}
static CHECKING: AtomicBool = AtomicBool::new(false);
pub fn background() {
    if CHECKING.swap(true, Ordering::AcqRel) {
        return;
    }
    std::thread::spawn(|| {
        let _ = (|| -> R {
            if updates_disabled()? {
                return Ok(());
            }
            let (version, exe) = download()?;
            let _lock = Lock::new()?;
            // Recheck the opt-out after the download.
            if updates_disabled()? {
                return Ok(());
            }
            let hash = config::sha(&exe)?;
            let eligible = match program(false)? {
                Some(dir) => {
                    let installed = owned(&dir)?;
                    let previous = floor(&dir)?;
                    if installed.is_some() && previous.is_none() {
                        return Err("Installed program has no version floor".into());
                    }
                    allowed(ver(&version)?, &hash, previous)
                }
                None => true,
            };
            if ver(&version)? > ver(VERSION)? && eligible {
                crate::status("Доступно подписанное обновление · Signed update available", false);
            }
            Ok(())
        })();
        CHECKING.store(false, Ordering::Release);
    });
}

pub fn run(args: &[String]) -> R {
    match args.first().map(String::as_str) {
        Some("--install" | "--install-user" | "--copy-program") if args.len() == 1 => {
            let exe = std::env::current_exe()?;
            if !fs::metadata(&exe)?.is_file() {
                return Err("Invalid program".into());
            }
            let bytes = config::read_limited(&exe, EXE_LIMIT)?.ok_or("Program missing")?;
            let _lock = Lock::new()?;
            let dir = program(true)?.ok_or("Cannot create program directory")?;
            install_bytes(&dir, VERSION, &bytes, false)
        }
        Some("--verify-update" | "--apply-signed-update") if args.len() == 3 => {
            let feed = input(&args[1], FEED_LIMIT)?;
            let exe = input(&args[2], EXE_LIMIT)?;
            let version = verified(&feed, &exe)?;
            if args[0] == "--apply-signed-update" {
                apply(&version, &exe)?;
            } else {
                println!("Verified WinDive {version}");
            }
            Ok(())
        }
        Some("--uninstall") if args.len() == 1 => {
            let _lock = Lock::new()?;
            if let Some(dir) = program(false)? {
                uninstall(&dir)?;
            }
            Ok(())
        }
        Some("--distribution") if args.len() == 1 => {
            let _lock = Lock::new()?;
            let installed = match program(false)? {
                Some(dir) => owned(&dir)?.is_some(),
                None => false,
            };
            println!(
                "WinDive {VERSION} · per-user · {}",
                if installed { "installed" } else { "portable" }
            );
            Ok(())
        }
        _ => Err("Unknown command or invalid arguments".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rollback_and_equal_version_retry() {
        let old = Some(([5, 1, 0], "abc".to_string()));
        assert!(!allowed([5, 0, 99], "abc", old.clone()));
        assert!(!allowed([5, 1, 0], "other", old.clone()));
        assert!(allowed([5, 1, 0], "abc", old.clone()));
        assert!(allowed([5, 2, 0], "other", old));
        assert!(ver("5.1").is_err());
    }
    #[test]
    fn rejects_commands_without_side_effects() {
        assert!(run(&[]).is_err());
        assert!(run(&["--unknown".into()]).is_err());
        assert!(run(&["--install".into(), "extra".into()]).is_err());
        assert!(run(&["--apply-signed-update".into()]).is_err());
    }
    #[test]
    fn isolated_install_upgrade_and_uninstall() {
        let temp = std::env::temp_dir().join(format!(
            "windive-distribution-test-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        struct Cleanup(PathBuf);
        impl Drop for Cleanup {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        fs::create_dir(&temp).unwrap();
        let _cleanup = Cleanup(temp.clone());
        let dir = temp.join("Program");
        fs::create_dir(&dir).unwrap();
        fs::write(temp.join("active-v2.dpapi"), b"profile sentinel").unwrap();
        install_bytes(&dir, VERSION, b"initial", false).unwrap();
        assert!(install_bytes(&dir, VERSION, b"other", false).is_err());
        let [a, b, c] = ver(VERSION).unwrap();
        let newer = format!("{a}.{b}.{}", c.checked_add(1).unwrap());
        let saved_floor = fs::read(dir.join("update-floor.json")).unwrap();
        fs::remove_file(dir.join("update-floor.json")).unwrap();
        assert!(install_bytes(&dir, &newer, b"new signed bytes", true).is_err());
        fs::write(dir.join("update-floor.json"), saved_floor).unwrap();
        install_bytes(&dir, &newer, b"new signed bytes", true).unwrap();
        assert!(install_bytes(&dir, VERSION, b"initial", false).is_err());
        assert!(install_bytes(&dir, &newer, b"different bytes", true).is_err());
        fs::write(dir.join("WinDive.exe"), b"unrelated").unwrap();
        assert!(uninstall(&dir).is_err());
        assert_eq!(fs::read(dir.join("WinDive.exe")).unwrap(), b"unrelated");
        fs::write(dir.join("WinDive.exe"), b"new signed bytes").unwrap();
        uninstall(&dir).unwrap();
        assert!(dir.join("update-floor.json").is_file());
        assert_eq!(fs::read(temp.join("active-v2.dpapi")).unwrap(), b"profile sentinel");
        assert!(install_bytes(&dir, VERSION, b"initial", false).is_err());
    }
    #[test]
    fn rejects_unsigned_update() {
        assert!(verified(br#"{"product":"WinDive-Rust-Windows-x64","version":"9.0.0"}"#, b"MZ").is_err());
        assert!(verified(&vec![0; FEED_LIMIT + 1], b"").is_err());
    }
}
