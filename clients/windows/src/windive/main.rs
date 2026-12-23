#![windows_subsystem = "windows"]
mod brain;
mod config;
mod desktop;
#[cfg(not(feature = "microsoft-store"))]
mod distribution {
    //! Per-user distribution. Profiles and models are never removed by this module.
    use crate::{R, VERSION, brain, config, config::verify_update as verified, require};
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
        require(path.is_absolute(), "Invalid user data directory")?;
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
        let mut dir = local()?;
        for name in ["WinDive", "Program"] {
            dir.push(name);
            if !directory(&dir, create)? {
                return Ok(None);
            }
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
        require(fs::metadata(path)?.is_file(), "Not a regular input file")?;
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
    type Floor = Option<([u32; 3], String)>;
    fn floor(dir: &Path) -> R<Floor> {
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
    fn allowed(candidate: [u32; 3], hash: &str, previous: Floor) -> bool {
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
    fn installation(dir: &Path) -> R<(Option<Vec<u8>>, Floor)> {
        let (binary, previous) = (owned(dir)?, floor(dir)?);
        require(binary.is_none() || previous.is_some(), "Missing version floor")?;
        Ok((binary, previous))
    }
    fn install_bytes(dir: &Path, version: &str, bytes: &[u8], update: bool) -> R {
        let (candidate, current) = (ver(version)?, ver(VERSION)?);
        let valid = candidate == current && !update || candidate > current && update;
        require(valid, "Unexpected program version")?;
        let hash = config::sha(bytes)?;
        let (existing, previous) = installation(dir)?;
        require(allowed(candidate, &hash, previous), "Update rollback rejected")?;
        let unchanged = existing.as_deref().is_none_or(|b| b == bytes);
        require(update || unchanged, "Existing installation requires a signed update")?;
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
        let id = windows::core::GUID::new()?;
        let backup = dir.join(format!(".windive-old-{id:?}"));
        require(metadata(&backup)?.is_none(), "Backup already exists")?;
        if existing.is_some() {
            fs::rename(&target, &backup)?;
        }
        let result =
            config::atomic(&target, bytes).and_then(|_| config::atomic(&dir.join("installed.sha256"), hash.as_bytes()));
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
                    Some(dir) => allowed(ver(&version)?, &hash, installation(&dir)?.1),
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
                require(fs::metadata(&exe)?.is_file(), "Invalid program")?;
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
            let fixture = crate::speech::installer::temp("distribution-test").unwrap();
            let temp = &fixture.0;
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
}
mod hotkey;
mod memory;
mod overlay;
mod speech;
mod ui;

use speech::{Engine, Voice, audio};
use std::{
    env, fs,
    path::{Path, PathBuf},
    sync::{
        Condvar, Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU32, Ordering::SeqCst},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{Foundation::*, System::Threading::CreateMutexW, UI::WindowsAndMessaging::*},
    core::w,
};
pub type R<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub static CANCEL: AtomicBool = AtomicBool::new(false);
pub static ACTIVE: AtomicBool = AtomicBool::new(false);
static MIC_RMS: AtomicU32 = AtomicU32::new(0);
fn mic_rms() -> u32 {
    if CANCEL.load(SeqCst) { 0 } else { MIC_RMS.load(SeqCst) }
}
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
pub fn root() -> PathBuf {
    PathBuf::from(env::var_os("LOCALAPPDATA").expect("LOCALAPPDATA")).join("WinDive")
}
fn pack() -> R<PathBuf> {
    // Resolve a shared local Models junction once. Pins still opens the resolved
    // tree without following links and verifies every loaded binary by hash.
    let dir = root().join("Models");
    let dir = fs::read_link(&dir).unwrap_or(dir);
    use std::path::{Component, Prefix};
    require(
        dir.is_absolute()
            && matches!(dir.components().next(),Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_))),
        "Local models required",
    )?;
    let usable = |p: &Path| {
        p.join("network/streaming.json").is_file()
            && p.join("dictation/streaming.json").is_file()
            && p.join("runtime/onnxruntime/capi/onnxruntime.dll").is_file()
    };
    fs::read_dir(dir)?
        .flatten()
        .filter(|e| e.file_name().to_string_lossy().starts_with("gigaam-v4-"))
        .map(|e| e.path())
        .filter(|p| usable(p))
        .max()
        .ok_or_else(|| "No installed speech pack".into())
}
#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Trigger {
    Press,
    Release,
    Dictate,
    Stop,
}
#[derive(Clone, Copy, PartialEq, Debug)]
enum Job {
    Listen(bool),
    Task(&'static str),
}
#[derive(Default)]
struct Queue {
    running: Option<Job>,
    pending: Option<Job>,
    target: Option<Focus>,
    stopping: bool,
    finish: bool,
    held: Option<Instant>,
    quit: bool,
}
static QUEUE: std::sync::LazyLock<Mutex<Queue>> = std::sync::LazyLock::new(Mutex::default);
static WAKE: Condvar = Condvar::new();
impl Queue {
    fn enqueue(&mut self, job: Job) {
        self.target = if matches!(job, Job::Listen(_)) {
            Focus::capture()
        } else {
            None
        };
        self.pending = Some(job);
        self.finish = false;
        self.stopping = self.running.is_some()
    }
    fn can_continue_live(&self) -> bool {
        self.running == Some(Job::Listen(false))
            && self.pending.is_none()
            && !self.stopping
            && !self.finish
            && !self.quit
    }
    fn signal(&mut self, event: Trigger, now: Instant) {
        match event {
            Trigger::Stop => {
                self.pending = None;
                self.stopping = self.running.is_some();
                self.held = None;
            }
            Trigger::Release => {
                if let Some(t) = self.held.take() {
                    self.finish |= now.duration_since(t) >= Duration::from_millis(320)
                }
            }
            Trigger::Press | Trigger::Dictate => {
                let job = Job::Listen(event == Trigger::Dictate);
                if self.running == Some(job) && !self.stopping && !self.finish {
                    self.finish = true;
                    self.held = None;
                } else {
                    self.enqueue(job);
                    self.held = (event == Trigger::Press).then_some(now)
                }
            }
        }
    }
}
fn dispatch(f: impl FnOnce(&mut Queue)) {
    let mut q = QUEUE.lock().unwrap();
    f(&mut q);
    if q.stopping {
        CANCEL.store(true, SeqCst)
    }
    WAKE.notify_one();
}
pub fn trigger(t: Trigger) {
    dispatch(|q| q.signal(t, Instant::now()))
}
fn task(name: &'static str) {
    dispatch(|q| q.enqueue(Job::Task(name)))
}
static STATUS: Mutex<Option<(String, bool, Option<Instant>)>> = Mutex::new(None);
fn status(text: &str, quiet: bool) {
    *STATUS.lock().unwrap() = Some((text.to_string(), quiet, None))
}
fn tick() {
    overlay::pulse(ACTIVE.load(SeqCst));
    let mut item = STATUS.lock().unwrap();
    let Some((text, quiet, until)) = item.as_mut() else {
        return;
    };
    match until {
        None => {
            let (msg, q) = (std::mem::take(text), *quiet);
            let seconds = (5 + msg.chars().count() as u64 / 16).min(45);
            *until = Some(Instant::now() + Duration::from_secs(seconds));
            drop(item);
            overlay::show(&msg, q)
        }
        Some(deadline) if !ACTIVE.load(SeqCst) && Instant::now() >= *deadline => {
            *item = None;
            drop(item);
            overlay::show("", false)
        }
        _ => (),
    }
}
fn meaningful(text: &str) -> bool {
    let word: String = text.chars().filter(|c| c.is_alphanumeric()).take(4).collect();
    word.chars().count() == 4 || ["да", "нет", "ок", "yes", "no", "ok", "up"].contains(&word.to_lowercase().as_str())
}
fn end_dictation(s: &str) -> bool {
    let folded = s.to_lowercase();
    let mut words = folded.split(|c: char| !c.is_alphanumeric()).filter(|s| !s.is_empty());
    matches!(
        (words.next(), words.next(), words.next()),
        (Some("стоп"), Some("диктовка" | "диктовку"), None) | (Some("stop"), Some("dictation"), None)
    )
}
fn end_live(s: &str) -> bool {
    let folded = s.to_lowercase();
    let mut words = folded.split(|c: char| !c.is_alphanumeric()).filter(|s| !s.is_empty());
    matches!(
        (words.next(), words.next(), words.next()),
        (Some("стоп" | "stop" | "пауза" | "pause"), None, None)
            | (Some("стоп" | "stop" | "пауза" | "pause"), Some("live" | "лайв"), None)
    )
}
fn require(valid: bool, message: &'static str) -> R {
    valid.then_some(()).ok_or_else(|| message.into())
}
static CLI_CONTROL: AtomicBool = AtomicBool::new(false);
fn check() -> R {
    if CLI_CONTROL.load(SeqCst) && hotkey::escape_down() {
        CANCEL.store(true, SeqCst);
    }
    require(!CANCEL.load(SeqCst), "Stopped")
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Focus {
    window: usize,
    control: usize,
    thread: u32,
    process: u32,
}
impl Focus {
    fn capture() -> Option<Self> {
        unsafe {
            let window = GetForegroundWindow();
            let mut process = 0;
            let thread = GetWindowThreadProcessId(window, Some(&mut process));
            if thread == 0 {
                return None;
            }
            let mut info = GUITHREADINFO {
                cbSize: std::mem::size_of::<GUITHREADINFO>() as u32,
                ..Default::default()
            };
            GetGUIThreadInfo(thread, &mut info).ok()?;
            if info.hwndFocus.0.is_null() || GetForegroundWindow() != window {
                return None;
            }
            Some(Self {
                window: window.0 as usize,
                control: info.hwndFocus.0 as usize,
                thread,
                process,
            })
        }
    }
}

// Only these static messages cross the UI/CLI boundary. Never display upstream errors.
const SETTINGS: &str = "Не удалось загрузить профиль · Open settings and check the active profile";
const MODELS: &str = "Речь недоступна · Install or repair speech models in settings";
const MIC: &str = "Нет записи · Check microphone selection and Windows permissions";
const FOCUS: &str = "Фокус изменился · Refocus the destination and retry dictation";
const INPUT: &str = "Текст не введён · Check the destination and its permissions before retrying";
const BLOCKED: &str = "Команда отклонена · Remove unsafe actions and retry";
const DESKTOP: &str = "Сбой управления · Inspect the desktop before retrying";
const REPLY: &str = "Нет ответа · Check the selected provider and connection";
const AUDIO: &str = "Нет звука · Check playback device and voice models";
const STDIN: &str = "Provide nonempty UTF-8 text (up to 1 MiB) on stdin, then close stdin";
const STDIN_TIMEOUT: &str = "Stdin timed out after 30 seconds; send the instruction and close stdin before retrying";
const USAGE: &str = "Use --task [--go], --dictate, --listen [dictation], or --status";
fn safe_error(error: &(dyn std::error::Error + 'static)) -> &'static str {
    if CANCEL.load(SeqCst) {
        return "Остановлено · Stopped";
    }
    fixed_error(
        error,
        "Операция не завершена · Check the requested operation before retrying",
    )
}
fn fixed_error(error: &dyn std::error::Error, fallback: &'static str) -> &'static str {
    let message = error.to_string();
    [
        SETTINGS,
        MODELS,
        MIC,
        FOCUS,
        INPUT,
        BLOCKED,
        DESKTOP,
        REPLY,
        AUDIO,
        STDIN,
        STDIN_TIMEOUT,
        USAGE,
        "Go rejected the API key (401). Check or replace the OpenCode Go key in the Go profile.",
        "Go rate or quota limit (429). Wait before retrying and check your Go usage limits.",
        "Select a supported chat preset",
        "Missing chat API key",
        "Invalid API key format",
        "Network timed out",
        "Chat input exceeds size limit",
        "Desktop plan budget exhausted",
        "desktop action budget exhausted",
        "Desktop observation exceeds plan budget",
        "Desktop plan did not complete",
        "Desktop goal not verified",
        "No desktop actions were verified",
        "Not all requested openings were verified",
        "Blocked: invalid or unauthorized desktop action",
        "Blocked: no safe verified next step",
        "verification challenge: complete it manually",
        "sensitive window or verification challenge",
        "focus changed",
        "mouse takeover",
        "release modifier keys first",
        "no eligible foreground window",
        "select a browser window first",
        "foreground window is not an eligible browser",
        "document scroll boundary",
        "no verified desktop change",
        "page changed during planning",
        "invalid dictation length or control characters",
        "unverified edit",
        "unverified or already focused edit",
        "unsafe or changed control",
        "unsafe click",
        "control no longer visible",
        "read-only field",
        "No action was taken. Try a more specific navigation command.",
        "Действие не выполнено. Уточните команду навигации.",
    ]
    .into_iter()
    .find(|known| *known == message)
    .unwrap_or(fallback)
}

fn preflight(text: &str) -> R {
    check()?;
    brain::preflight(text).map_err(|_| BLOCKED.into())
}
fn dispatch_control(text: &str, literal: bool, target: Option<Focus>) -> R<bool> {
    check()?;
    if literal {
        require(target.is_some() && target == Focus::capture(), FOCUS)?;
        require(
            desktop::execute(text, true).map_err(|error| fixed_error(error.as_ref(), INPUT))?,
            INPUT,
        )?;
        Ok(true)
    } else {
        preflight(text)?;
        check()?;
        if let Some(value) = desktop::focused_literal(text) {
            desktop::insert_focused_literal(text, value, || {
                require(target.is_some() && target == Focus::capture(), FOCUS)
            })
            .map_err(|error| fixed_error(error.as_ref(), INPUT))?;
            return Ok(true);
        }
        desktop::execute(text, false).map_err(|error| fixed_error(error.as_ref(), DESKTOP).into())
    }
}
fn reply(c: &serde_json::Value, text: &str, mut emit: impl FnMut(&str) -> R) -> R<String> {
    check()?;
    let context = memory::context();
    let answer = brain::reply(c, text, &context, |s| {
        check()?;
        emit(s)
    })
    .map_err(|error| fixed_error(error.as_ref(), REPLY))?;
    check()?;
    Ok(answer)
}
// Native sessions stay on the thread that loaded them. Loading never holds up mic capture.
type Request<T> = Box<dyn FnOnce(&mut T) + Send>;
struct Model<T> {
    tx: mpsc::SyncSender<Option<Request<T>>>,
    owner: Option<thread::JoinHandle<()>>,
}
impl<T: 'static> Model<T> {
    fn start(load: impl FnOnce() -> R<T> + Send + 'static) -> Self {
        // One startup barrier plus the first real request, even during cold load.
        let (tx, rx) = mpsc::sync_channel::<Option<Request<T>>>(2);
        let owner = thread::spawn(move || {
            if let Ok(mut model) = load() {
                while let Ok(Some(run)) = rx.recv() {
                    run(&mut model)
                }
            }
        });
        Self { tx, owner: Some(owner) }
    }
    fn run<U: Send + 'static>(&self, f: impl FnOnce(&mut T) -> R<U> + Send + 'static) -> R<mpsc::Receiver<R<U>>> {
        let (tx, rx) = mpsc::sync_channel(1);
        let job: Request<T> = Box::new(move |model| drop(tx.send(f(model))));
        self.tx.send(Some(job)).map_err(|_| "Model unavailable")?;
        Ok(rx)
    }
}
impl<T> Drop for Model<T> {
    fn drop(&mut self) {
        let _ = self.tx.send(None);
        let _ = self.owner.take().unwrap().join();
    }
}
#[derive(Default)]
struct Studio {
    engine: Option<(bool, Model<Engine>)>,
    voice: Option<Model<Voice>>,
    path: PathBuf,
}
fn consume<T>(rx: mpsc::Receiver<T>, mut write: impl FnMut(T) -> R) -> R {
    loop {
        check()?;
        match rx.recv_timeout(Duration::from_millis(8)) {
            Ok(item) => write(item)?,
            Err(mpsc::RecvTimeoutError::Disconnected) => return check(),
            Err(mpsc::RecvTimeoutError::Timeout) => (),
        }
    }
}
// None is a clean cancellation; only channel and inference failures poison the owner.
fn recognized<M, T>(slot: &mut Option<M>, rx: mpsc::Receiver<R<Option<T>>>) -> R<T> {
    let result = rx.recv().unwrap_or_else(|e| Err(e.into()));
    result.inspect_err(|_| *slot = None)?.ok_or_else(|| "Stopped".into())
}
impl Studio {
    fn select(&mut self, c: &serde_json::Value) -> R {
        let path = c["speech"]
            .as_str()
            .map(PathBuf::from)
            .filter(|p| p.is_absolute() && p.join("network").is_dir())
            .map_or_else(pack, Ok)?;
        if self.path != path {
            *self = Self {
                path,
                ..Self::default()
            }
        }

        Ok(())
    }
    fn voice(&mut self) -> &Model<Voice> {
        self.voice.take_if(|model| model.owner.as_ref().unwrap().is_finished());
        self.voice.get_or_insert_with(|| {
            let path = self.path.clone();
            let ready = self.engine.as_ref().and_then(|(_, m)| m.run(|_| Ok(())).ok());
            Model::start(move || {
                let _ = ready.map(|rx| rx.recv());
                Voice::new(&path)
            })
        })
    }
    fn engine(&mut self, dictate: bool) -> &Model<Engine> {
        self.engine
            .take_if(|(d, m)| *d != dictate || m.owner.as_ref().unwrap().is_finished());
        let path = self.path.clone();
        let load = move || Engine::new(&path, dictate);
        &self.engine.get_or_insert_with(|| (dictate, Model::start(load))).1
    }
    fn pipeline<T: Send>(
        &mut self,
        playback: &OnceLock<Instant>,
        read: impl FnOnce(mpsc::SyncSender<String>) -> R<T> + Send,
    ) -> R<T> {
        thread::scope(|scope| {
            let (send, phrases) = mpsc::sync_channel::<String>(32);
            let (audio, chunks) = mpsc::sync_channel::<Vec<i16>>(64);
            let speaker = memory::voice();
            let synthesis = self.voice().run(move |voice| {
                consume(phrases, |s| {
                    let mut open = true;
                    voice.speak(&s, speaker, &mut |pcm| {
                        open = audio.send(pcm.to_vec()).is_ok();
                        open
                    })?;
                    require(open, "Player stopped")
                })
            })?;
            let response = scope.spawn(move || read(send));
            // Drop/reset the player before joining an interrupted native callback.
            let rendered = audio::Player::new().and_then(move |mut player| {
                consume(chunks, |pcm| {
                    playback.get_or_init(Instant::now);
                    player.play(&pcm)
                })?;
                player.drain()
            });
            let synthesized = synthesis.recv()?;
            rendered?;
            synthesized?;
            response.join().map_err(|_| "Reply thread failed")?
        })
    }
    fn speak(&mut self, text: &str) -> R {
        self.pipeline(&OnceLock::new(), |send| Ok(send.send(text.into())?))
    }
    fn work(&mut self, job: Job, target: Option<Focus>, cli: bool) -> R {
        let c = if cli { config::load_read_only() } else { config::load() }
            .or_else(|error| {
                if job == Job::Listen(true) {
                    config::local_audio()
                } else {
                    Err(error)
                }
            })
            .map_err(|_| SETTINGS)?;
        let en = ui::english(&c);
        let quiet = c["quiet"] == true;
        let say = |ru: &str, eng: &str| status(config::tr(en, ru, eng), quiet);
        match job {
            Job::Task("diagnostics") => {
                diagnostics()?;
                say("Проверка пройдена", "Diagnostics passed");
                return Ok(());
            }
            Job::Task("download") => {
                *self = Self::default();
                say("Загрузка моделей…", "Downloading models…");
                speech::installer::download()?;
                say("Модели готовы", "Models ready");
                return Ok(());
            }
            #[cfg(not(feature = "microsoft-store"))]
            Job::Task("update") => {
                distribution::update()?;
                say("Проверка завершена", "Update check complete");
                return Ok(());
            }
            _ => (),
        }
        self.select(&c).map_err(|_| MODELS)?;
        if job == Job::Task("preview") {
            return self
                .speak(config::tr(en, "Привет! Я готова помочь.", "Hello! How can I help you?"))
                .map_err(|_| AUDIO.into());
        }
        let Job::Listen(forced) = job else {
            return Err("Unavailable task".into());
        };
        let dictate = forced || (c["mode"] == "dictation" && c["hotkey"] != "Ctrl+Alt+D");
        let live = !dictate && c["mode"] == "live";
        let native = !cli && live && c["routes"]["native"] == true;
        if dictate {
            require(target.is_some() && target == Focus::capture(), FOCUS)?;
        }
        let continuous = !cli && live && c["activation"] == "toggle";
        let mut seed = Vec::new();
        loop {
            let takeover = Mutex::new(Vec::new());
            let result = self.turn(&c, target, cli, dictate, live, native, continuous, seed, &takeover);
            seed = takeover.into_inner().unwrap();
            if !continuous {
                return result.map(|_| ());
            }
            let mut q = QUEUE.lock().unwrap();
            if !q.can_continue_live() {
                return result.map(|_| ());
            }
            if !seed.is_empty() {
                // Only this guard's cancellation is consumed here, never a stop or a queued job.
                CANCEL.store(false, SeqCst);
            } else if CANCEL.load(SeqCst) || !result? {
                return Ok(());
            }
            q.held = None;
        }
    }
    #[allow(clippy::too_many_arguments)]
    fn turn(
        &mut self,
        c: &serde_json::Value,
        target: Option<Focus>,
        cli: bool,
        dictate: bool,
        live: bool,
        native: bool,
        continuous: bool,
        seed: Vec<i16>,
        takeover: &Mutex<Vec<i16>>,
    ) -> R<bool> {
        let en = ui::english(c);
        let quiet = c["quiet"] == true;
        let playback = OnceLock::<Instant>::new();
        let mode = match (dictate, live) {
            (true, _) => config::tr(en, "Диктовка", "Dictation"),
            (_, true) if native => "Native Live",
            (_, true) => config::tr(en, "Быстрый Live", "Fast Live"),
            _ => config::tr(en, "Управление", "Control"),
        };
        let report = move |ru: &str, eng: &str, body: &str| {
            if !cli {
                status(&format!("{mode}   ·   {}\n{body}", config::tr(en, ru, eng)), quiet);
            }
        };
        let listen = move |s: &str| report("Слушаю…", "Listening…", s);
        let speak = |s: &str| report("Говорю…", "Speaking…", s);
        let say = |ru: &str, eng: &str| report(ru, eng, "");
        let mic = c["audio"]["mic"].as_str().unwrap_or("");
        check()?;
        listen("");
        let hold = !cli && c["activation"] != "toggle";
        let (tx, rx) = mpsc::sync_channel::<Vec<i16>>(2048);
        let result = self
            .engine(dictate)
            .run(move |engine| {
                let (mut shown, mut last, mut n) = (0, 0, 0);
                let mut pcm = Vec::new();
                for packet in Some(seed).filter(|s| !s.is_empty()).into_iter().chain(rx) {
                    if check().is_err() {
                        break;
                    }
                    let buf = &packet[..];
                    n += buf.len();
                    if native {
                        pcm.extend_from_slice(buf)
                    }
                    if loud(buf, 450) {
                        last = n
                    }
                    let ended = engine.feed(buf)?;
                    if engine.partial().len() != shown {
                        shown = engine.partial().len();
                        listen(engine.partial());
                    }
                    let q = QUEUE.lock().unwrap();
                    let held = q.held.is_some() && hold;
                    if n >= 16_000 * 90
                        || (!held && (ended || (last > 0 && n - last > 19_200) || (last == 0 && n > 160_000)))
                    {
                        break;
                    }
                }

                if CANCEL.load(SeqCst) {
                    engine.reset();
                    return Ok(None);
                }
                let text = engine.finish()?;
                Ok(Some((if continuous && last == 0 { String::new() } else { text }, pcm)))
            })
            .map_err(|_| MODELS)?;
        let capture = audio::capture(mic, |buf| {
            if check().is_err() || (continuous && QUEUE.lock().unwrap().finish) {
                return Ok(true);
            }
            if !cli {
                MIC_RMS.store(chunk_rms(buf) as u32, SeqCst);
            }
            Ok(tx.send(buf.to_vec()).is_err() || QUEUE.lock().unwrap().finish)
        });
        drop(tx);
        MIC_RMS.store(0, SeqCst);
        let recognition = recognized(&mut self.engine, result);
        check()?;
        capture.map_err(|_| MIC)?;
        let (text, pcm) = recognition.map_err(|_| MODELS)?;
        if !cli {
            let mut q = QUEUE.lock().unwrap();
            if q.pending.is_none() && !continuous {
                q.finish = true;
                q.held = None;
            }
        }
        check()?;
        let text = text.trim();
        let spoken = !cli && c["audio"]["spoken"] != false;
        if text.is_empty()
            || (dictate && end_dictation(text))
            || (live && end_live(text))
            || (!dictate && !meaningful(text))
        {
            if cli {
                eprintln!("WinDive: no instruction dispatched");
            } else {
                status("", quiet);
            }
            return Ok(false);
        }
        if !cli
            && !dictate
            && let Some((command, rule)) = text.split_once(char::is_whitespace)
            && matches!(
                command.trim_end_matches([':', ',']).to_lowercase().as_str(),
                "запомни" | "remember"
            )
        {
            preflight(text)?;
            memory::remember(rule)?;
            say("Запомнил", "Saved");
            if spoken {
                let prefix = config::tr(command.is_ascii(), "Запомнил", "Saved");
                self.speak(&format!("{prefix}: {rule}"))?;
            }
            return Ok(true);
        }
        if dispatch_control(text, dictate, target)? {
            if cli {
                eprintln!("WinDive: {}", if dictate { "dictation" } else { "desktop" });
            }
            say("Готово", "Done");
            return Ok(true);
        }
        if !cli && !live && !brain::local_chat(c) && c["key"].as_str().is_none_or(str::is_empty) {
            say("Команда не распознана", "Unknown command");
            return Ok(false);
        }
        report("Думаю…", "Thinking…", text);

        let done = AtomicBool::new(false);
        thread::scope(|scope| {
            if continuous && audio::barge_in_safe(mic) {
                scope.spawn(|| {
                    let mut guard = BargeIn::default();
                    let mut onset = Vec::new();
                    let _ = audio::capture(mic, |b| {
                        if done.load(SeqCst) || CANCEL.load(SeqCst) || !QUEUE.lock().unwrap().can_continue_live() {
                            return Ok(true);
                        }
                        let elapsed = playback.get().map(|t| t.elapsed().as_millis());
                        let decision = guard.update(chunk_rms(b), b.len(), elapsed);
                        if guard.loud_samples == 0 {
                            onset.clear();
                        } else {
                            let room = 16_000_usize.saturating_sub(onset.len());
                            onset.extend_from_slice(&b[..b.len().min(room)]);
                        }
                        if decision == Some(true) {
                            let q = QUEUE.lock().unwrap();
                            if q.can_continue_live() && !done.load(SeqCst) && !CANCEL.load(SeqCst) {
                                *takeover.lock().unwrap() = std::mem::take(&mut onset);
                                CANCEL.store(true, SeqCst);
                            }
                        }
                        Ok(decision.is_some())
                    });
                });
            }
            let result = (|| -> R<bool> {
                if native {
                    let mut p = audio::Player::new()?;
                    brain::native(c, &pcm, |b| {
                        if b.is_empty() {
                            return Ok(());
                        }
                        check()?;
                        playback.get_or_init(|| {
                            speak("");
                            Instant::now()
                        });
                        p.play(b)
                    })
                    .map_err(|error| fixed_error(error.as_ref(), REPLY))?;
                    check()?;
                    p.drain().map_err(|_| AUDIO)?;
                    if playback.get().is_some() {
                        say("Голосовой ответ получен", "Voice reply received");
                        return Ok(true);
                    }
                    return Err(REPLY.into());
                }
                let answer = if spoken {
                    self.pipeline(&playback, |send| {
                        reply(c, text, |s| {
                            speak(s);
                            Ok(send.send(s.to_owned())?)
                        })
                    })?
                } else {
                    reply(c, text, |s| {
                        report("Ответ", "Reply", s);
                        Ok(())
                    })?
                };
                check()?;
                if cli {
                    eprintln!("WinDive: reply");
                }
                let answered = meaningful(&answer);
                if answered && !cli && !brain::screen_request(text) {
                    memory::push(text, &answer);
                }
                report("Ответ", "Reply", &answer);
                Ok(answered)
            })();
            done.store(true, SeqCst);
            result
        })
    }
}
fn loud(buf: &[i16], threshold: i64) -> bool {
    buf.iter().map(|&x| i64::from(x).pow(2)).sum::<i64>() > threshold.pow(2) * buf.len() as i64
}
fn chunk_rms(buf: &[i16]) -> i64 {
    if buf.is_empty() {
        return 0;
    }
    let mean = buf.iter().map(|&x| i64::from(x).pow(2)).sum::<i64>() / buf.len() as i64;
    (mean as f64).sqrt() as i64
}
#[derive(Default)]
struct BargeIn {
    echo_rms: i64,
    loud_samples: usize,
    disabled: bool,
}
impl BargeIn {
    // Returns Some(true) to interrupt, Some(false) to disarm when speaker echo leaks into the mic.
    fn update(&mut self, rms: i64, samples: usize, elapsed_ms: Option<u128>) -> Option<bool> {
        if self.disabled {
            return Some(false);
        }
        if elapsed_ms.is_some_and(|elapsed| elapsed < 350) {
            self.loud_samples = 0;
            self.echo_rms = self.echo_rms.max(rms);
            return None;
        }
        if self.echo_rms >= 1500 {
            self.disabled = true;
            return Some(false);
        }
        let threshold = 4200_i64.max(self.echo_rms.saturating_mul(3));
        self.loud_samples = if rms > threshold {
            self.loud_samples + samples
        } else {
            0
        };
        (self.loud_samples >= 4800).then_some(true)
    }
}
fn worker() {
    let mut studio = Studio::default();
    let idle = Duration::from_secs(90);
    let mut idle_since = Instant::now();
    let mut q = QUEUE.lock().unwrap();
    loop {
        while !q.quit && q.pending.is_none() {
            if studio.engine.is_none() && studio.voice.is_none() {
                q = WAKE.wait(q).unwrap();
            } else if let Some(remaining) = idle.checked_sub(idle_since.elapsed()) {
                q = WAKE.wait_timeout(q, remaining).unwrap().0;
            } else {
                drop(q);
                studio = Studio::default();
                q = QUEUE.lock().unwrap();
            }
        }
        if q.quit {
            return;
        }
        let job = q.pending.take().unwrap();
        let target = q.target.take();
        q.running = Some(job);
        q.stopping = false;
        CANCEL.store(false, SeqCst);
        ACTIVE.store(true, SeqCst);
        drop(q);
        let result = studio.work(job, target, false);
        idle_since = Instant::now();
        q = QUEUE.lock().unwrap();
        q.running = None;
        ACTIVE.store(false, SeqCst);
        if CANCEL.load(SeqCst) {
            status("", true)
        } else if let Err(error) = result {
            status(safe_error(error.as_ref()), true)
        }
    }
}
fn gui() -> R {
    let lock = unsafe { CreateMutexW(None, false, w!("Local\\WinDive5"))? };
    if unsafe { GetLastError() } == ERROR_ALREADY_EXISTS {
        unsafe {
            if let Ok(hwnd) = FindWindowW(w!("WinDive5"), None) {
                let _ = ShowWindowAsync(hwnd, SW_RESTORE);
                let _ = SetForegroundWindow(hwnd);
            }
            CloseHandle(lock)?;
        }
        return Ok(());
    }
    let hook = hotkey::install()?;
    let handle = thread::spawn(worker);
    #[cfg(not(feature = "microsoft-store"))]
    distribution::background();
    let result = ui::run();
    drop(hook);
    dispatch(|q| {
        q.quit = true;
        q.stopping = true
    });
    let _ = handle.join();
    unsafe { CloseHandle(lock)? };
    result
}
fn diagnostics() -> R {
    let _ = config::registries()?;
    let _ = config::load()?;
    let expected = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";
    require(config::sha(b"abc")? == expected, "SHA-256")?;
    require(
        !desktop::ACTIONS.is_empty() && end_dictation("Стоп диктовка!"),
        "Commands",
    )
}
fn read_instruction(input: impl std::io::Read, literal: bool) -> R<String> {
    use std::io::Read;
    const LIMIT: usize = 1024 * 1024;
    let mut bytes = Vec::new();
    input
        .take((LIMIT + 1) as u64)
        .read_to_end(&mut bytes)
        .map_err(|_| STDIN)?;
    require(bytes.len() <= LIMIT, STDIN)?;
    if !literal && bytes.last() == Some(&b'\n') {
        bytes.pop();
        if bytes.last() == Some(&b'\r') {
            bytes.pop();
        }
    }
    let text = String::from_utf8(bytes).map_err(|_| STDIN)?;
    require(!text.trim().is_empty() && !text.contains('\0'), STDIN)?;
    Ok(text)
}

fn wait_for_instruction(
    rx: mpsc::Receiver<R<String>>,
    deadline: Instant,
    mut check_cancel: impl FnMut() -> R,
) -> R<String> {
    let check_wait = |check_cancel: &mut dyn FnMut() -> R| {
        check_cancel()?;
        let now = Instant::now();
        require(now < deadline, STDIN_TIMEOUT)?;
        Ok::<_, Box<dyn std::error::Error + Send + Sync>>(deadline - now)
    };
    loop {
        let remaining = check_wait(&mut check_cancel)?;
        match rx.recv_timeout(remaining.min(Duration::from_millis(15))) {
            Ok(result) => {
                check_wait(&mut check_cancel)?;
                return result;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => (),
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(STDIN.into()),
        }
    }
}

fn read_cli_instruction(literal: bool) -> R<String> {
    let deadline = Instant::now() + Duration::from_secs(30);
    let (tx, rx) = mpsc::channel();
    // CLI only: never join a reader blocked in stdin. On cancellation or timeout,
    // main reports the error and exits the process, releasing the pending read.
    thread::Builder::new()
        .spawn(move || {
            let _ = tx.send(read_instruction(std::io::stdin().lock(), literal));
        })
        .map_err(|_| STDIN)?;
    wait_for_instruction(rx, deadline, check)
}
fn saved_go() -> R<serde_json::Value> {
    let mut go = serde_json::json!({});
    config::select(&mut go, 0).map_err(|_| SETTINGS)?;
    Ok(go)
}

fn go_status(active: &serde_json::Value, saved: &serde_json::Value) -> serde_json::Value {
    let present = |v: &serde_json::Value| v.as_str().is_some_and(|s| !s.trim().is_empty());
    let active_go = active["endpoint"].as_str().map(|s| s.trim_end_matches('/')) == Some(config::PRESETS[0].1);
    serde_json::json!({
        "go_endpoint_present": active_go,
        "go_key_present": active_go && present(&active["key"]),
        "saved_go_key_present": present(&saved["key"]),
        "decision_ready": brain::decision_ready(saved),
    })
}

fn cli_control(args: &[String]) -> R {
    use std::io::Write;
    if args == ["--status"] {
        let active = config::load_read_only().map_err(|_| SETTINGS)?;
        writeln!(std::io::stderr().lock(), "{}", go_status(&active, &saved_go()?))?;
        return Ok(());
    }
    let command = args[0].as_str();
    let listen = command == "--listen";
    let go = args == ["--task", "--go"];
    require(
        args.len() == 1 || go || (listen && args.len() == 2 && args[1] == "dictation"),
        USAGE,
    )?;
    let target = Focus::capture();
    CLI_CONTROL.store(true, SeqCst);
    let _cancel = hotkey::ConsoleCancel::install();
    // The desktop worker observes CANCEL during actions even when the caller is blocked.
    let done = AtomicBool::new(false);
    thread::scope(|scope| {
        let poll = scope.spawn(|| {
            while !done.load(SeqCst) && check().is_ok() {
                thread::park_timeout(Duration::from_millis(15));
            }
        });
        let result = (|| -> R {
            check()?;
            if listen {
                return Studio::default().work(Job::Listen(args.len() == 2), target, true);
            }
            let literal = command == "--dictate";
            let text = read_cli_instruction(literal)?;
            if dispatch_control(&text, literal, target)? {
                eprintln!("WinDive: {}", if literal { "dictation" } else { "desktop" });
            } else {
                let c = if go {
                    saved_go()?
                } else {
                    config::load().map_err(|_| SETTINGS)?
                };
                let answer = reply(&c, &text, |_| Ok(()))?;
                writeln!(std::io::stdout().lock(), "{answer}")?;
                eprintln!("WinDive: reply");
            }
            Ok(())
        })();
        done.store(true, SeqCst);
        poll.thread().unpark();
        result
    })
}

fn run(args: &[String]) -> R {
    let arg = |i: usize| args.get(i).map(String::as_str).ok_or("Missing argument");
    match args.first().map(String::as_str) {
        None => return gui(),
        Some("--task" | "--dictate" | "--listen" | "--status") => return cli_control(args),
        Some("--version") => println!("WinDive {VERSION}"),
        Some("--self-test") => {
            diagnostics()?;
            println!("WinDive {VERSION} OK")
        }
        Some("--gallery") => {
            let dir = Path::new(arg(1)?);
            fs::create_dir_all(dir)?;
            ui::gallery(dir)?;
            overlay::gallery(dir)?
        }
        Some("--download-models") => speech::installer::download()?,
        Some("--cdp") => desktop::attach_local_cdp(arg(1)?.parse()?)?.close(None)?,
        Some("--tts-wav") => {
            let mut samples = vec![];
            let speaker = match arg(2)? {
                "voice_1" => 0,
                "voice_2" => 1,
                _ => return Err("Unknown voice".into()),
            };
            Voice::new(&pack()?)?.speak(arg(3)?, speaker, &mut |b| {
                samples.extend_from_slice(b);
                true
            })?;
            audio::write_wav(Path::new(arg(1)?), &samples)?
        }
        Some("--asr-wav") => {
            let mut e = Engine::new(&pack()?, args.get(2).is_some_and(|x| x == "dictation"))?;
            for buf in audio::read_wav(Path::new(arg(1)?))?.chunks(320) {
                e.feed(buf)?;
            }
            let text = e.finish()?;
            require(!text.is_empty(), "No speech")?;
            if args.last().is_some_and(|v| v == "--show-text") {
                println!("{text}")
            } else {
                println!("Speech detected: {} characters", text.chars().count())
            }
        }
        #[cfg(not(feature = "microsoft-store"))]
        _ => distribution::run(args)?,
        #[cfg(feature = "microsoft-store")]
        _ => return Err("Unavailable command".into()),
    }
    Ok(())
}
fn main() {
    let args: Vec<_> = env::args().skip(1).collect();
    if let Err(error) = run(&args) {
        eprintln!("WinDive: {}", safe_error(error.as_ref()));
        std::process::exit(1)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn status_distinguishes_active_and_saved_go_keys() {
        let active = serde_json::json!({"endpoint": config::PRESETS[1].1, "key": "other"});
        let saved = serde_json::json!({"endpoint": config::PRESETS[0].1, "key": "saved"});
        let status = go_status(&active, &saved);
        assert_eq!(status["go_endpoint_present"], false);
        assert_eq!(status["go_key_present"], false);
        assert_eq!(status["saved_go_key_present"], true);
        assert!(status.as_object().unwrap().values().all(|v| v.is_boolean()));
        assert_eq!(go_status(&saved, &saved)["go_key_present"], true);
    }
    #[test]
    fn stdin_preserves_literal_unicode_and_line_endings() -> R {
        use std::io::Read;
        let literal = "  Привет 🦀\r\nвторая строка\n";
        assert_eq!(read_instruction(literal.as_bytes(), true)?, literal);
        for invalid in [b" \r\n".as_slice(), b"\xff", b"a\0b"] {
            assert!(read_instruction(invalid, true).is_err());
        }
        assert!(read_instruction(std::io::repeat(b'x').take(1024 * 1024 + 1), false).is_err());
        Ok(())
    }
    #[test]
    fn stdin_task_strips_only_one_transport_line_ending() -> R {
        for (input, expected) in [
            ("Открой Википедию\r\n", "Открой Википедию"),
            ("  Найди Байкал  \n", "  Найди Байкал  "),
            ("a\r\nb\n\n", "a\r\nb\n"),
            ("a\r", "a\r"),
        ] {
            assert_eq!(read_instruction(input.as_bytes(), false)?, expected);
        }
        Ok(())
    }
    #[test]
    fn stdin_wait_can_cancel_while_sender_is_open() {
        let (tx, rx) = mpsc::channel();
        let result = wait_for_instruction(rx, Instant::now() + Duration::from_secs(30), || Err("Stopped".into()));
        assert_eq!(result.unwrap_err().to_string(), "Stopped");
        drop(tx);
    }
    #[test]
    fn stdin_wait_rejects_an_expired_deadline_while_sender_is_open() {
        let (tx, rx) = mpsc::channel();
        let result = wait_for_instruction(rx, Instant::now(), || Ok(()));
        assert_eq!(result.unwrap_err().to_string(), STDIN_TIMEOUT);
        drop(tx);
    }
    #[test]
    fn provider_diagnostics_are_not_displayed() {
        let error: Box<dyn std::error::Error + Send + Sync> = "provider returned private payload".into();
        assert_eq!(fixed_error(error.as_ref(), REPLY), REPLY);
        for known in [
            "focus changed",
            "unverified or already focused edit",
            "unsafe or changed control",
            "unsafe click",
            "control no longer visible",
            "Go rejected the API key (401). Check or replace the OpenCode Go key in the Go profile.",
        ] {
            let error: Box<dyn std::error::Error + Send + Sync> = known.into();
            let desktop_error: Box<dyn std::error::Error + Send + Sync> = fixed_error(error.as_ref(), DESKTOP).into();
            assert_eq!(fixed_error(desktop_error.as_ref(), REPLY), known);
        }
        let error: Box<dyn std::error::Error + Send + Sync> = "focus changed: private title".into();
        assert_eq!(fixed_error(error.as_ref(), DESKTOP), DESKTOP);
    }
    #[test]
    fn cancellation_keeps_warm_owner_but_failure_evicts_it() -> R {
        let mut slot = Some(Model::start(|| Ok(42)));
        let stopped = slot.as_ref().unwrap().run(|_| Ok(None::<i32>))?;
        assert_eq!(recognized(&mut slot, stopped).unwrap_err().to_string(), "Stopped");
        let next = slot.as_ref().unwrap().run(|n| Ok(Some(*n)))?;
        assert_eq!(recognized(&mut slot, next)?, 42);
        let failed = slot.as_ref().unwrap().run::<Option<i32>>(|_| Err("runtime".into()))?;
        assert!(recognized(&mut slot, failed).is_err() && slot.is_none());
        Ok(())
    }
    #[test]
    fn backpressure_releases_model_on_consumer_exit() -> R {
        let model = Model::start(|| Ok(std::rc::Rc::new(42)));
        let (tx, rx) = mpsc::sync_channel(0);
        let done = model.run(move |value| {
            tx.send(**value)?;
            Ok(tx.send(**value).is_err())
        })?;
        assert_eq!(rx.recv()?, 42);
        drop(rx);
        assert!(done.recv_timeout(Duration::from_secs(2))??);
        assert_eq!(model.run(|value| Ok(**value))?.recv()??, 42);
        Ok(())
    }
    #[test]
    fn filter_asr_fragments() {
        for s in ["e", "s!", "oy", "eah", "а.", "у", "...", " e a h "] {
            assert!(!meaningful(s));
        }
        for s in ["вверх", "вниз", "назад", "стоп", "Да!", "НЕТ.", "Привет"] {
            assert!(meaningful(s));
        }
    }
    #[test]
    fn unicode_terminated() {
        assert_eq!(wide("Я🦀"), [1071, 55358, 56704, 0]);
    }
    fn listening() -> Queue {
        Queue {
            running: Some(Job::Listen(false)),
            ..Queue::default()
        }
    }
    #[test]
    fn queued_restart() {
        let t = Instant::now();
        let mut q = listening();
        q.signal(Trigger::Stop, t);
        q.signal(Trigger::Dictate, t);
        assert!(q.stopping);
        assert_eq!(q.pending, Some(Job::Listen(true)));
        q.signal(Trigger::Stop, t);
        assert_eq!(q.pending, None);
    }
    #[test]
    fn live_rearm_never_overrides_manual_finish_stop_or_pending_focus() {
        let now = Instant::now();
        let mut q = listening();
        assert!(q.can_continue_live());
        q.signal(Trigger::Press, now);
        assert!(!q.can_continue_live());
        let mut q = listening();
        q.signal(Trigger::Stop, now);
        assert!(!q.can_continue_live());
        let mut q = listening();
        let focus = Focus {
            window: 1,
            control: 2,
            thread: 3,
            process: 4,
        };
        q.pending = Some(Job::Listen(true));
        q.target = Some(focus);
        assert!(!q.can_continue_live());
        assert_eq!(q.pending, Some(Job::Listen(true)));
        assert!(q.target == Some(focus));
    }
    #[test]
    fn live_stop_requires_the_whole_utterance() {
        assert!(end_live("Стоп, лайв!"));
        assert!(end_live("Pause."));
        assert!(!end_live("Стоп! Открой Википедию"));
        assert!(!end_live("Напиши стоп"));
    }
    #[test]
    fn stop_dictation_accepts_asr_punctuation_only_for_the_whole_utterance() {
        for text in "Стоп-диктовка.|Стоп, диктовка.|Стоп — диктовку!|стоп диктовка|Stop dictation.".split('|')
        {
            assert!(end_dictation(text));
        }
        assert!(!end_dictation("Напиши стоп-диктовка."));
        assert!(!end_dictation("стоп диктовка продолжается"));
    }
    #[test]
    fn second_press_during_capture_finishes_without_cancelling() {
        let mut q = listening();
        q.signal(Trigger::Press, Instant::now());
        assert!(q.finish);
        assert!(!q.stopping);
        assert!(q.pending.is_none());
    }
    #[test]
    fn hold_release() {
        let mut q = Queue::default();
        let t = Instant::now();
        q.signal(Trigger::Press, t);
        q.signal(Trigger::Release, t + Duration::from_millis(350));
        assert!(q.finish);
        assert!(end_dictation("Stop dictation."));
        assert!(!end_dictation("don't stop dictation"))
    }
    #[test]
    fn barge_in_disarms_on_speaker_echo_and_triggers_on_headset_speech() {
        let mut speaker = BargeIn::default();
        assert_eq!(speaker.update(6000, 320, Some(120)), None);
        assert_eq!(speaker.update(8000, 320, Some(400)), Some(false));
        assert_eq!(speaker.update(12000, 4800, Some(600)), Some(false));

        let mut waiting = BargeIn::default();
        assert_eq!(waiting.update(5000, 2400, None), None);
        assert_eq!(waiting.update(5000, 2400, None), Some(true));

        let mut headset = BargeIn::default();
        assert_eq!(headset.update(180, 320, Some(120)), None);
        assert_eq!(headset.update(5000, 2400, Some(400)), None);
        assert_eq!(headset.update(5000, 2400, Some(550)), Some(true));
    }
}
