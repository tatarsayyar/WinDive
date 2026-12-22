#![windows_subsystem = "windows"]
mod brain;
mod config;
mod desktop;
#[cfg(not(feature = "microsoft-store"))]
mod distribution;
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
        Condvar, Mutex,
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
    let dir = root().join("Models");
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
static QUEUE: Mutex<Queue> = Mutex::new(Queue {
    running: None,
    pending: None,
    stopping: false,
    finish: false,
    held: None,
    quit: false,
});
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
fn end_dictation(s: &str) -> bool {
    matches!(
        s.trim_matches(|c: char| !c.is_alphanumeric()).to_lowercase().as_str(),
        "стоп диктовка" | "стоп диктовку" | "stop dictation"
    )
}
fn check() -> R {
    if CANCEL.load(SeqCst) {
        Err("Stopped".into())
    } else {
        Ok(())
    }
}
#[derive(Default)]
struct Studio {
    engine: Option<(bool, Engine)>,
    voice: Option<Voice>,
    path: PathBuf,
}
impl Studio {
    fn speak(&mut self, s: &str, player: &mut audio::Player) -> R {
        check()?;
        if self.voice.is_none() {
            self.voice = Some(Voice::new(&self.path)?)
        }
        let mut ok = true;
        self.voice.as_mut().unwrap().speak(s, memory::voice(), &mut |pcm| {
            ok = player.play(pcm).is_ok();
            ok
        })?;
        if !ok {
            return Err("Playback failed".into());
        }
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
        if job == Job::Task("preview") {
            let mut p = audio::Player::new()?;
            self.speak(
                config::tr(en, "Привет! Я готова помочь.", "Hello! How can I help you?"),
                &mut p,
            )?;
            return p.drain();
        }
        let Job::Listen(forced) = job else {
            return Err("Unavailable task".into());
        };
        let dictate = forced || (c["mode"] == "dictation" && c["hotkey"] != "Ctrl+Alt+D");
        let live = !dictate && c["mode"] == "live";
        let native = live && c["routes"]["native"] == true;
        let mic = c["audio"]["mic"].as_str().unwrap_or("");
        let mut engine = match self.engine.take() {
            Some((d, e)) if d == dictate => e,
            _ => Engine::new(&self.path, dictate)?,
        };
        check()?;
        say("Слушаю…", "Listening…");
        let mut pcm = Vec::new();
        let mut last = 0;
        let mut n = 0;
        audio::capture(mic, |buf| {
            n += buf.len();
            if native {
                pcm.extend_from_slice(buf)
            }
            if loud(buf, 450) {
                last = n
            }
            let ended = engine.feed(buf)?;
            let q = QUEUE.lock().unwrap();
            let held = q.held.is_some() && c["activation"] != "toggle";
            Ok(q.finish
                || n >= 16_000 * 90
                || (!held && (ended || (last > 0 && n - last > 19_200) || (last == 0 && n > 160_000))))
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
        if text.is_empty() || end_dictation(text) {
            status("", quiet);
            return Ok(());
        }
        if !dictate && let Some(rule) = text.strip_prefix("запомни ").or_else(|| text.strip_prefix("remember "))
        {
            memory::remember(rule)?;
            say("Запомнил", "Saved");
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
        say("Думаю…", "Thinking…");
        let spoken = c["audio"]["spoken"] != false;
        let done = AtomicBool::new(false);
        thread::scope(|scope| {
            if live && spoken {
                scope.spawn(|| {
                    let mut loud_samples = 0;
                    let _ = audio::capture(mic, |b| {
                        if done.load(SeqCst) {
                            return Ok(true);
                        }
                        if loud(b, 4200) {
                            loud_samples += b.len()
                        } else {
                            loud_samples = 0
                        }
                        if loud_samples >= 2400 {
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
                    brain::native(&c, &pcm, |b| p.play(b))?;
                    return p.drain();
                }
                let mut player = None;
                let answer = brain::reply(&c, text, &memory::context(), |s| {
                    check()?;
                    status(s, quiet);
                    if spoken {
                        if player.is_none() {
                            player = Some(audio::Player::new()?)
                        }
                        self.speak(s, player.as_mut().unwrap())?
                    }
                    Ok(())
                })?;
                if let Some(mut p) = player {
                    p.drain()?
                }
                check()?;
                memory::push(text, &answer);
                status(&answer, quiet);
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
    if config::sha(b"abc")? != "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad" {
        return Err("SHA-256".into());
    }
    if desktop::actions().is_empty() || !end_dictation("Стоп диктовка!") {
        return Err("Commands".into());
    }
    Ok(())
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
