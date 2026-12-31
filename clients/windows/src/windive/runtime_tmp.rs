//! Private task scratch. No fallback to TEMP, cwd, or a user's output folder.
use std::{
    env, fs::{self, File, OpenOptions}, io::{self, Read, Write},
    os::windows::fs::{MetadataExt, OpenOptionsExt}, path::{Component, Path, PathBuf, Prefix},
    process, sync::atomic::{AtomicU64, Ordering}, time::{SystemTime, UNIX_EPOCH},
};
use windows::{
    Win32::{Foundation::{CloseHandle, ERROR_INVALID_PARAMETER, WAIT_OBJECT_0}, Storage::FileSystem::*, System::Threading::{OpenProcess, PROCESS_SYNCHRONIZE, WaitForSingleObject}},
    core::HSTRING,
};

const OWNER: &str = ".windive-run-v1";
const IO: &str = "Нет безопасной временной папки WinDive.";
const RESERVE: u64 = 256 * 1024 * 1024;

pub(crate) fn check_space(dir: &Path, bytes: u64) -> Result<(), String> {
    let mut free = 0;
    unsafe { GetDiskFreeSpaceExW(&HSTRING::from(dir), Some(&mut free), None, None) }.map_err(|_| "Не удалось проверить свободное место на диске.")?;
    if bytes.checked_add(RESERVE).is_none_or(|need| free < need) {
        return Err("Недостаточно места на диске. После операции должно оставаться 256 МБ.".into());
    }
    Ok(())
}
fn plain(m: &fs::Metadata) -> bool { m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 }
fn pin(dir: &Path) -> io::Result<File> {
    let f = OpenOptions::new().read(true).access_mode(FILE_READ_ATTRIBUTES.0)
        .share_mode(FILE_SHARE_READ.0 | FILE_SHARE_WRITE.0)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0 | FILE_FLAG_BACKUP_SEMANTICS.0).open(dir)?;
    let m = f.metadata()?;
    if !m.is_dir() || !plain(&m) { return Err(io::ErrorKind::InvalidData.into()); }
    Ok(f)
}

struct Root { path: PathBuf, _pins: Vec<File> }
impl Root {
    fn open(create: bool) -> Option<Self> {
        let local = PathBuf::from(env::var_os("LOCALAPPDATA")?);
        let mut parts = local.components();
        let Component::Prefix(prefix) = parts.next()? else { return None };
        if !matches!(prefix.kind(), Prefix::Disk(_)) || parts.next()? != Component::RootDir { return None; }
        let mut path = PathBuf::from(prefix.as_os_str());
        path.push(r"\");
        let mut pins = Vec::new();
        for c in parts {
            let Component::Normal(name) = c else { return None };
            path.push(name);
            pins.push(pin(&path).ok()?);
        }
        if pins.is_empty() { return None; }
        for name in ["WinDive", "tmp"] {
            path.push(name);
            if create && let Err(e) = fs::create_dir(&path) && e.kind() != io::ErrorKind::AlreadyExists { return None; }
            pins.push(pin(&path).ok()?);
        }
        Some(Self { path, _pins: pins })
    }
}

pub(crate) struct Run { path: PathBuf, _root: Root, dir: Option<File> }
impl Run {
    pub(crate) fn new() -> Result<Self, String> {
        static NEXT: AtomicU64 = AtomicU64::new(0);
        let root = Root::open(true).ok_or(IO)?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH).map_err(|_| IO)?.as_nanos() as u64;
        let _ = NEXT.fetch_max(now, Ordering::Relaxed);
        for _ in 0..16 {
            let name = format!("run-{}-{}", process::id(), NEXT.fetch_add(1, Ordering::Relaxed));
            let path = root.path.join(&name);
            if let Err(e) = fs::create_dir(&path) {
                if e.kind() == io::ErrorKind::AlreadyExists { continue; }
                return Err(IO.into());
            }
            if let Ok(dir) = pin(&path) {
                let marker = path.join(OWNER);
                if let Ok(mut f) = File::create_new(&marker) {
                    if f.write_all(name.as_bytes()).is_ok() { return Ok(Self { path, _root: root, dir: Some(dir) }); }
                    drop(f);
                    let _ = fs::remove_file(marker);
                }
            }
            let _ = fs::remove_dir(&path);
            return Err(IO.into());
        }
        Err(IO.into())
    }
    pub(crate) fn path(&self) -> &Path { &self.path }
}
impl Drop for Run {
    fn drop(&mut self) {
        let Some(mut dir) = self.dir.take() else { return };
        for delay in [10, 25, 50, 100, 200, 0] {
            match clean(&self.path, dir) {
                Err(e) if delay != 0 && matches!(e.raw_os_error(), Some(5 | 32 | 33 | 145)) => {
                    std::thread::sleep(std::time::Duration::from_millis(delay));
                    let Ok(next) = pin(&self.path) else { return };
                    dir = next;
                }
                _ => return,
            }
        }
    }
}

fn walk(path: &Path, depth: u8, remove: bool) -> io::Result<()> {
    if depth >= 64 { return Err(io::ErrorKind::InvalidData.into()); }
    for entry in fs::read_dir(path)? {
        let e = entry?;
        if depth == 0 && e.file_name() == OWNER { continue; }
        let p = e.path();
        let m = fs::symlink_metadata(&p)?;
        if !plain(&m) { return Err(io::ErrorKind::InvalidData.into()); }
        if m.is_dir() {
            let guard = pin(&p)?;
            walk(&p, depth + 1, remove)?;
            drop(guard);
            if remove { fs::remove_dir(&p)?; }
        } else if m.is_file() {
            if remove { fs::remove_file(p)?; }
        } else { return Err(io::ErrorKind::InvalidData.into()); }
    }
    Ok(())
}

fn clean(path: &Path, dir: File) -> io::Result<()> {
    let marker = path.join(OWNER);
    let mut f = OpenOptions::new().read(true).share_mode(FILE_SHARE_READ.0).custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(&marker)?;
    let meta = f.metadata()?;
    let name = path.file_name().and_then(|s| s.to_str()).ok_or(io::ErrorKind::InvalidData)?;
    if !plain(&meta) || !meta.is_file() || meta.len() != name.len() as u64 { return Err(io::ErrorKind::InvalidData.into()); }
    let mut data = vec![0; name.len()];
    f.read_exact(&mut data)?;
    if data != name.as_bytes() { return Err(io::ErrorKind::InvalidData.into()); }
    walk(path, 0, false)?;
    walk(path, 0, true)?;
    drop(f);
    fs::remove_file(marker)?;
    drop(dir);
    fs::remove_dir(path)
}

fn owner_pid(name: &str) -> Option<u32> {
    let (p, t) = name.strip_prefix("run-")?.split_once('-')?;
    let (pid, stamp) = (p.parse::<u32>().ok()?, t.parse::<u64>().ok()?);
    (pid > 0 && stamp > 0 && name == format!("run-{pid}-{stamp}")).then_some(pid)
}
fn dead(pid: u32) -> bool {
    unsafe {
        match OpenProcess(PROCESS_SYNCHRONIZE, false, pid) {
            Ok(h) => { let ended = WaitForSingleObject(h, 0) == WAIT_OBJECT_0; let _ = CloseHandle(h); ended }
            Err(e) => e.code() == ERROR_INVALID_PARAMETER.to_hresult(),
        }
    }
}
fn collect(root: &Path, stale: impl Fn(u32) -> bool) {
    let Ok(entries) = fs::read_dir(root) else { return };
    for entry in entries.flatten() {
        if let Some(pid) = entry.file_name().to_str().and_then(owner_pid) && stale(pid) && let Ok(dir) = pin(&entry.path()) {
            let _ = clean(&entry.path(), dir);
        }
    }
}
fn cleanup_stale_artifacts() {
    if let Ok(exe) = env::current_exe() && let Some(dir) = exe.parent() && let Ok(entries) = fs::read_dir(dir) {
        let mut old: Vec<(SystemTime, PathBuf)> = entries.flatten().filter_map(|e| {
            let n = e.file_name().to_string_lossy().to_ascii_lowercase();
            let is_old = n.starts_with("windive.") && n.ends_with(".previous") || n.starts_with("windive-") && n.ends_with(".bak.exe");
            let m = e.metadata().ok()?;
            (is_old && m.is_file()).then(|| (m.modified().unwrap_or(SystemTime::UNIX_EPOCH), e.path()))
        }).collect();
        old.sort_by(|a, b| b.0.cmp(&a.0));
        for (_, p) in old.into_iter().skip(1) { let _ = fs::remove_file(p); }
    }
    if let Some(local) = env::var_os("LOCALAPPDATA").map(PathBuf::from).filter(|p| p.is_absolute())
        && let Ok(entries) = fs::read_dir(local.join(r"WinDive\Models"))
    {
        for e in entries.flatten() {
            if e.file_name().to_string_lossy().to_ascii_lowercase().contains(".previous") && e.metadata().is_ok_and(|m| m.is_dir() && plain(&m)) {
                let _ = fs::remove_dir_all(e.path());
            }
        }
    }
}
pub(crate) fn sweep() {
    if let Some(root) = Root::open(false) { collect(&root.path, dead); }
    if !cfg!(test) { cleanup_stale_artifacts(); }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn run_cleans_nested_scratch_on_cancel_without_touching_output() {
        let outside = Run::new().unwrap();
        let result = outside.path().join("finished.wav");
        let mut scratch = PathBuf::new();
        let res: Result<(), String> = (|| {
            let run = Run::new()?;
            scratch = run.path().to_owned();
            fs::create_dir_all(scratch.join("profile/Default")).unwrap();
            fs::write(scratch.join("profile/Default/data.part"), b"incomplete").unwrap();
            fs::write(&result, b"keep").unwrap();
            Err("Esc".into())
        })();
        assert!(res.is_err() && !scratch.exists() && fs::read(result).unwrap() == b"keep" && !dead(process::id()));
        assert!(check_space(outside.path(), u64::MAX).is_err());
    }
    #[test]
    fn orphan_requires_both_pid_and_matching_receipt() {
        let run = Run::new().unwrap();
        let dir = run.path();
        for name in ["run-1-111", "run-1-222", "run-1-333", "run-2-444", "run-1-555-backup"] {
            let p = dir.join(name);
            fs::create_dir(&p).unwrap();
            if name != "run-1-333" { fs::write(p.join(OWNER), if name == "run-1-222" { "run-1-111" } else { name }).unwrap(); }
        }
        collect(dir, |pid| pid == 1);
        assert!(!dir.join("run-1-111").exists());
        for name in ["run-1-222", "run-1-333", "run-2-444", "run-1-555-backup"] { assert!(dir.join(name).exists()); }
        assert_eq!(owner_pid("run-0-1234"), None);
    }
    #[test]
    fn blocked_file_keeps_the_marker_for_next_sweep() {
        let run = Run::new().unwrap();
        let (name, p) = ("run-77-123", run.path().join("run-77-123"));
        fs::create_dir(&p).unwrap();
        fs::write(p.join(OWNER), name).unwrap();
        let locked = OpenOptions::new().write(true).create_new(true).share_mode(0).open(p.join("busy")).unwrap();
        collect(run.path(), |pid| pid == 77);
        assert!(p.join(OWNER).exists());
        drop(locked);
        collect(run.path(), |pid| pid == 77);
        assert!(!p.exists());
    }
}
