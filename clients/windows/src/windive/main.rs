#![windows_subsystem = "windows"]
mod brain;
mod config;
mod desktop;
#[cfg(not(feature = "microsoft-store"))]
mod distribution {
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
        atomic::{AtomicBool, Ordering::SeqCst},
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
    stopping: bool,
    finish: bool,
    held: Option<Instant>,
    quit: bool,
}
static QUEUE: std::sync::LazyLock<Mutex<Queue>> = std::sync::LazyLock::new(Mutex::default);
static WAKE: Condvar = Condvar::new();
impl Queue {
    fn enqueue(&mut self, job: Job) {
        self.pending = Some(job);
        self.finish = false;
        self.stopping = self.running.is_some()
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
    if ACTIVE.load(SeqCst) {
        overlay::pulse();
    }
    let mut item = STATUS.lock().unwrap();
    let Some((text, quiet, until)) = item.as_mut() else {
        return;
    };
    match until {
        None => {
            let msg = std::mem::take(text);
            let q = *quiet;
            *until = Some(Instant::now() + Duration::from_secs(5));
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
fn require(valid: bool, message: &'static str) -> R {
    valid.then_some(()).ok_or_else(|| message.into())
}
fn check() -> R {
    require(!CANCEL.load(SeqCst), "Stopped")
}
#[derive(Default)]
struct Studio {
    engine: Option<(bool, Engine)>,
    voice: Option<Voice>,
    path: PathBuf,
}
impl Studio {
    fn speak(&mut self, s: &str, player: &mut audio::Player, playback: &OnceLock<Instant>) -> R {
        check()?;
        if self.voice.is_none() {
            self.voice = Some(Voice::new(&self.path)?)
        }
        let mut ok = true;
        self.voice.as_mut().unwrap().speak(s, memory::voice(), &mut |pcm| {
            playback.get_or_init(Instant::now);
            ok = player.play(pcm).is_ok();
            ok
        })?;
        require(ok, "Playback failed")?;
        check()
    }
    fn work(&mut self, job: Job) -> R {
        let c = config::load()?;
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
        let playback = OnceLock::new();
        if job == Job::Task("preview") {
            let mut p = audio::Player::new()?;
            let sample = config::tr(en, "Привет! Я готова помочь.", "Hello! How can I help you?");
            self.speak(sample, &mut p, &playback)?;
            return p.drain();
        }
        let Job::Listen(forced) = job else {
            return Err("Unavailable task".into());
        };
        let dictate = forced || (c["mode"] == "dictation" && c["hotkey"] != "Ctrl+Alt+D");
        let live = !dictate && c["mode"] == "live";
        let mode = match (dictate, live) {
            (true, _) => config::tr(en, "Диктовка", "Dictation"),
            (_, true) => config::tr(en, "Быстрый Live", "Fast Live"),
            _ => config::tr(en, "Управление", "Control"),
        };
        let report = |ru: &str, eng: &str, body: &str| {
            status(&format!("{mode}   ·   {}\n{body}", config::tr(en, ru, eng)), quiet)
        };
        let listen = |s: &str| report("Слушаю…", "Listening…", s);
        let speak = |s: &str| report("Говорю…", "Speaking…", s);
        let say = |ru: &str, eng: &str| report(ru, eng, "");
        let native = live && c["routes"]["native"] == true;
        let mic = c["audio"]["mic"].as_str().unwrap_or("");
        check()?;
        listen("");
        let (mut shown, mut last, mut n) = (0, 0, 0);
        let mut pcm = Vec::new();
        let mut engine = thread::scope(|scope| -> R<Engine> {
            // Start WASAPI before opening the models. Keep the engine on its owner thread.
            let (tx, rx) = std::sync::mpsc::sync_channel(2048);
            let stream = scope.spawn(move || {
                audio::capture(mic, |buf| {
                    Ok(tx.send(buf.to_vec()).is_err() || QUEUE.lock().unwrap().finish)
                })
            });
            let mut engine = match self.engine.take() {
                Some((d, e)) if d == dictate => e,
                _ => Engine::new(&self.path, dictate)?,
            };
            for packet in rx {
                check()?;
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
                let held = q.held.is_some() && c["activation"] != "toggle";
                if n >= 16_000 * 90
                    || (!held && (ended || (last > 0 && n - last > 19_200) || (last == 0 && n > 160_000)))
                {
                    break;
                }
            }
            stream.join().map_err(|_| "capture thread failed")??;
            Ok(engine)
        })?;
        check()?;
        let text = engine.finish()?;
        self.engine = Some((dictate, engine));
        {
            let mut q = QUEUE.lock().unwrap();
            if q.pending.is_none() {
                q.finish = true;
                q.held = None
            }
        }
        check()?;
        let text = text.trim();
        let spoken = c["audio"]["spoken"] != false;
        if text.is_empty() || end_dictation(text) || (!dictate && !meaningful(text)) {
            status("", quiet);
            return Ok(());
        }
        if !dictate
            && let Some((command, rule)) = text.split_once(char::is_whitespace)
            && matches!(
                command.trim_end_matches([':', ',']).to_lowercase().as_str(),
                "запомни" | "remember"
            )
        {
            memory::remember(rule)?;
            say("Запомнил", "Saved");
            if spoken {
                let mut p = audio::Player::new()?;
                let prefix = config::tr(command.is_ascii(), "Запомнил", "Saved");
                self.speak(&format!("{prefix}: {rule}"), &mut p, &playback)?;
                p.drain()?;
            }
            return Ok(());
        }
        if desktop::execute(text, dictate)? {
            say("Готово", "Done");
            return Ok(());
        }
        if !live && c["key"].as_str().is_none_or(str::is_empty) {
            say("Команда не распознана", "Unknown command");
            return Ok(());
        }
        report("Думаю…", "Thinking…", text);

        let done = AtomicBool::new(false);
        thread::scope(|scope| {
            if live && spoken {
                scope.spawn(|| {
                    let mut loud_samples = 0;
                    let _ = audio::capture(mic, |b| {
                        if done.load(SeqCst) {
                            return Ok(true);
                        }
                        let ready = playback.get().is_some_and(|t| t.elapsed().as_millis() >= 350);
                        loud_samples = if ready && loud(b, 4200) {
                            loud_samples + b.len()
                        } else {
                            0
                        };
                        if loud_samples >= 4800 {
                            trigger(Trigger::Press);
                            trigger(Trigger::Release);
                            return Ok(true);
                        }
                        Ok(false)
                    });
                });
            }
            let result = (|| -> R {
                if native {
                    let mut p = audio::Player::new()?;
                    brain::native(&c, &pcm, |b| {
                        playback.get_or_init(|| {
                            speak("");
                            Instant::now()
                        });
                        p.play(b)
                    })?;
                    p.drain()?;
                    say("Готово", "Done");
                    return Ok(());
                }
                let mut player = None;
                let answer = brain::reply(&c, text, &memory::context(), |s| {
                    check()?;
                    if !spoken {
                        report("Ответ", "Reply", s);
                        return Ok(());
                    }
                    speak(s);
                    if player.is_none() {
                        player = Some(audio::Player::new()?)
                    }
                    self.speak(s, player.as_mut().unwrap(), &playback)
                })?;
                if let Some(mut p) = player {
                    p.drain()?
                }
                check()?;
                memory::push(text, &answer);
                report("Ответ", "Reply", &answer);
                Ok(())
            })();
            done.store(true, SeqCst);
            result
        })
    }
}
fn loud(buf: &[i16], threshold: i64) -> bool {
    buf.iter().map(|&x| i64::from(x).pow(2)).sum::<i64>() > threshold.pow(2) * buf.len() as i64
}
fn worker() {
    let mut studio = Studio::default();
    let mut q = QUEUE.lock().unwrap();
    loop {
        while !q.quit && q.pending.is_none() {
            q = WAKE.wait(q).unwrap()
        }
        if q.quit {
            return;
        }
        let job = q.pending.take().unwrap();
        q.running = Some(job);
        q.stopping = false;
        CANCEL.store(false, SeqCst);
        ACTIVE.store(true, SeqCst);
        drop(q);
        let result = studio.work(job);
        q = QUEUE.lock().unwrap();
        q.running = None;
        ACTIVE.store(false, SeqCst);
        if CANCEL.load(SeqCst) {
            status("", true)
        } else if result.is_err() {
            status("Проверьте настройки · Check settings", true)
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
        !desktop::actions().is_empty() && end_dictation("Стоп диктовка!"),
        "Commands",
    )
}
fn run(args: &[String]) -> R {
    let arg = |i: usize| args.get(i).map(String::as_str).ok_or("Missing argument");
    match args.first().map(String::as_str) {
        None => return gui(),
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
            if text.is_empty() {
                return Err("No speech".into());
            }
            println!("Speech detected: {} characters", text.chars().count())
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
    if run(&args).is_err() {
        eprintln!("WinDive: operation failed");
        std::process::exit(1)
    }
}
#[cfg(test)]
mod tests {
    use super::*;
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
    #[test]
    fn queued_restart() {
        let t = Instant::now();
        let mut q = Queue {
            running: Some(Job::Listen(false)),
            ..Queue::default()
        };
        q.signal(Trigger::Stop, t);
        q.signal(Trigger::Dictate, t);
        assert!(q.stopping);
        assert_eq!(q.pending, Some(Job::Listen(true)));
        q.signal(Trigger::Stop, t);
        assert_eq!(q.pending, None);
    }
    #[test]
    fn stop_dictation_accepts_asr_punctuation_only_for_the_whole_utterance() {
        for text in [
            "Стоп-диктовка.",
            "Стоп, диктовка.",
            "Стоп — диктовку!",
            "стоп диктовка",
            "Stop dictation.",
        ] {
            assert!(end_dictation(text));
        }
        assert!(!end_dictation("Напиши стоп-диктовка."));
        assert!(!end_dictation("стоп диктовка продолжается"));
    }
    #[test]
    fn second_press_during_capture_finishes_without_cancelling() {
        let mut q = Queue {
            running: Some(Job::Listen(false)),
            ..Queue::default()
        };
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
}
