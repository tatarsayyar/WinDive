//! Explicit live dictation acceptance. A new classic Notepad is the only
//! recipient. The normal speech path still has to validate the focused edit.
use super::*;
use crate::{
    livecheck::{field, message, spawn, wait},
    overlay, voice,
};
use crate::platform::win::probe;
use std::{
    sync::{OnceLock, atomic::AtomicU32},
    time::{Duration, Instant},
};

const START: &str = "Диктовка в Блокноте. Нажмите и отпустите Ctrl + Win. Дождитесь фразы.";
const SAY: &str = "Скажите «Завтра встреча в десять утра». Затем снова нажмите Ctrl + Win.";
const RETRY: &str = "Не расслышал. Повторите «Завтра встреча в десять утра». Затем Ctrl + Win.";
const END: &str = "Текст в Блокноте. Нажмите и отпустите Ctrl + Win для завершения.";
const CANCELED: &str = "Проверка остановлена. Диктовка выключена.";
const SUCCESS: &str = "Готово. Два нажатия Ctrl + Win и одна вставка в Блокнот подтверждены.";

struct Target {
    hwnd: isize,
    edit: isize,
    pid: u32,
    born: u64,
}
static TARGET: OnceLock<Target> = OnceLock::new();
static RETRY_REQUESTED: AtomicBool = AtomicBool::new(false);
static INSERTED: AtomicBool = AtomicBool::new(false);
static FRAMES: AtomicU32 = AtomicU32::new(0);
static SIGNAL: AtomicU32 = AtomicU32::new(0);
static REJECTED: AtomicU32 = AtomicU32::new(0);
static TOGGLE: AtomicBool = AtomicBool::new(false);

pub(super) fn toggle() {
    TOGGLE.store(true, Ordering::Release);
}
pub(crate) fn active() -> bool {
    TARGET.get().is_some()
}
pub(crate) fn retry() {
    REJECTED.fetch_add(1, Ordering::Relaxed);
    RETRY_REQUESTED.store(true, Ordering::Release);
}
pub(crate) fn frame(samples: &[i16]) {
    FRAMES.fetch_add(1, Ordering::Relaxed);
    if samples.iter().any(|x| x.unsigned_abs() > 256) {
        SIGNAL.fetch_add(1, Ordering::Relaxed);
    }
}
pub(crate) fn inserted() {
    INSERTED.store(true, Ordering::Release);
}

fn expected(text: &str) -> bool {
    matches!(
        text.trim().trim_end_matches(['.', '!', '?']).to_lowercase().as_str(),
        "завтра встреча в десять утра" | "завтра встреча в 10 утра"
    )
}

pub(crate) fn accept(text: &str) -> bool {
    expected(text) && TARGET.get().is_some_and(|t| t.focused() && t.empty())
}

impl Target {
    fn owned(&self) -> bool {
        probe::pid_of(probe::hwnd(self.hwnd)) == self.pid
            && probe::pid_of(probe::hwnd(self.edit)) == self.pid
            && probe::start_time(self.pid) == Some(self.born)
    }

    fn focused(&self) -> bool {
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        self.owned()
            && unsafe {
                GetForegroundWindow() == probe::hwnd(self.hwnd)
                    && GetGUIThreadInfo(0, &mut gui).is_ok()
                    && gui.hwndFocus == probe::hwnd(self.edit)
            }
    }

    fn empty(&self) -> bool {
        self.owned() && message(probe::hwnd(self.edit), WM_GETTEXTLENGTH, 0, 0) == 0
    }

    fn verified(&self) -> bool {
        self.focused() && expected(&field(probe::hwnd(self.edit))) && self.focused()
    }

    fn prompt(&self, text: &'static str) {
        overlay::coach(self.hwnd, text);
    }
}

fn pump(target: &Target) -> Result<bool, &'static str> {
    let mut msg = MSG::default();
    unsafe {
        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
            if msg.message == WM_QUIT {
                return Err("coach_canceled");
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
        if GetAsyncKeyState(VK_ESCAPE.0 as i32) < 0
            || GetAsyncKeyState(VK_CONTROL.0 as i32) < 0
                && GetAsyncKeyState(VK_SHIFT.0 as i32) < 0
                && GetAsyncKeyState(VK_SPACE.0 as i32) < 0
        {
            return Err("coach_canceled");
        }
    }
    if !target.focused() {
        return Err("coach_focus_changed");
    }
    thread::sleep(Duration::from_millis(12));
    Ok(TOGGLE.swap(false, Ordering::AcqRel))
}

fn exercise(target: &Target, cfg: Settings) -> Result<(), &'static str> {
    let shown = overlay::presented();
    let started = Instant::now();
    target.prompt(START);
    loop {
        if pump(target)? && overlay::presented() > shown {
            break;
        }
        if started.elapsed().as_secs() >= 3 && overlay::presented() == shown {
            return Err("coach_bubble_unavailable");
        }
        if started.elapsed().as_secs() >= 90 {
            return Err("coach_start_timeout");
        }
    }
    if !target.empty() {
        return Err("coach_not_empty");
    }
    println!("ctrl_win=start");
    target.prompt("Загружаю диктовку. Подождите, пока появится фраза.");
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    let cancel = stop.clone();
    let worker = thread::spawn(move || {
        crate::work(cfg, "::dictate".into(), cancel, true, |message| {
            if message == crate::READY_DICTATE || message.starts_with("Пауза ·") {
                let _ = tx.send(message == crate::READY_DICTATE);
            }
        })
    });
    let began = Instant::now();
    let mut ready = false;
    let mut stopping = false;
    let mut inserted = false;
    let mut silence_hint = false;
    let run = (|| {
        while !worker.is_finished() {
            let toggled = pump(target)?;
            for audio in rx.try_iter() {
                ready = audio;
                println!("mic_ready={ready} elapsed_ms={}", began.elapsed().as_millis());
                target.prompt(if ready {
                    SAY
                } else {
                    "Микрофон недоступен. Жду звук."
                });
            }
            if toggled && !stopping {
                if !ready || !voice::finish_dictation() {
                    return Err("coach_not_ready");
                }
                stopping = true;
                println!("ctrl_win=finish");
                target.prompt("Завершаю диктовку. Проверяю вставку в Блокнот.");
            }
            if !stopping && ready && !inserted {
                if !silence_hint && FRAMES.load(Ordering::Relaxed) >= 500 && SIGNAL.load(Ordering::Relaxed) == 0 {
                    target.prompt("Звук не поступает. Скажите «Завтра встреча в десять утра». Стоп — Ctrl + Win.");
                    silence_hint = true;
                }
                if RETRY_REQUESTED.swap(false, Ordering::Acquire) {
                    target.prompt(RETRY);
                }
                if INSERTED.load(Ordering::Acquire) && target.verified() {
                    inserted = true;
                    target.prompt(END);
                }
            }
            if began.elapsed().as_secs() >= 90 {
                return Err("coach_finish_timeout");
            }
        }
        Ok(())
    })();
    stop.store(true, Ordering::Release);
    let result = worker.join();
    run?;
    if !matches!(result, Ok(Ok(()))) {
        return Err("coach_voice_failed");
    }
    if !stopping || !INSERTED.load(Ordering::Acquire) || !target.verified() {
        return Err("coach_insertion_unverified");
    }
    Ok(())
}

pub(crate) fn run() -> Result<(), String> {
    let _instance = tray::try_claim()
        .map_err(|_| "coach_mutex")?
        .ok_or("coach_instance_running")?;
    let cfg = load();
    voice::warm(&crate::lab::speech_pack(&cfg)?);
    let (note, hwnd) = spawn("notepad.exe")?;
    let edit = unsafe { FindWindowExW(Some(hwnd), None, w!("Edit"), PCWSTR::null()) }.map_err(|_| "coach_no_edit")?;
    let target = TARGET.get_or_init(|| Target {
        hwnd: hwnd.0 as isize,
        edit: edit.0 as isize,
        pid: note.id(),
        born: probe::start_time(note.id()).unwrap_or_default(),
    });
    // Cold Notepad may expose its Edit before it responds to WM_GETTEXTLENGTH.
    // Retry a timeout only. Never wait for someone to clear a non-empty edit.
    let mut length = usize::MAX;
    if !wait(|| {
        if !target.owned() { return true; }
        length = message(edit, WM_GETTEXTLENGTH, 0, 0);
        length != usize::MAX
    }) || length == usize::MAX || !target.owned() {
        return Err("coach_edit_unavailable".into());
    }
    if length != 0 {
        return Err("coach_not_empty".into());
    }
    crate::platform::win::input::activate_window(hwnd);
    let result = if wait(|| target.focused()) {
        hotkey::coach_hook().and_then(|()| exercise(target, cfg))
    } else {
        Err("coach_no_focus")
    };
    hotkey::remove(HWND::default());
    println!(
        "dictation_verified={} real_pcm_frames={} signal_frames={} rejected_phrases={}",
        result.is_ok(),
        FRAMES.load(Ordering::Relaxed),
        SIGNAL.load(Ordering::Relaxed),
        REJECTED.load(Ordering::Relaxed)
    );
    if target.focused() {
        target.prompt(if result.is_ok() { SUCCESS } else { CANCELED });
        thread::sleep(Duration::from_secs(5));
    }
    overlay::hide();
    // Never close or discard any unexpected content.
    if target.empty() || result.is_ok() && target.verified() {
        if result.is_ok() {
            message(edit, 0xb9, 0, 0);
        }
        unsafe {
            let _ = PostMessageW(Some(hwnd), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    result.map_err(str::to_owned)
}

#[test]
fn one_literal_only() {
    assert!(expected("Завтра встреча в десять утра."));
    assert!(expected("Завтра встреча в 10 утра"));
    assert!(!expected("Завтра встреча в 10 утра. Завтра встреча в 10 утра."));
    assert!(!expected("Открой браузер"));
}
