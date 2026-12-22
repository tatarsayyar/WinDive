//! A foreground cancellation latch. No keystrokes, window titles or pointer positions are retained.
use crate::platform::keys::EXTRA_INFO;
use std::{
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicIsize, AtomicU64, AtomicUsize, Ordering::SeqCst},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::*,
    System::{LibraryLoader::GetModuleHandleW, Threading::*},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
// The shortcut, coach and foreground monitor share a single windowless pump.
// Only lease management takes this lock; neither hook ever enters it.
static KEYBOARD: Mutex<Option<Pump>> = Mutex::new(None);
static MONITORING: AtomicBool = AtomicBool::new(false);
static RUNNING: AtomicBool = AtomicBool::new(false);
static INVALID: AtomicBool = AtomicBool::new(false);
static INPUT: AtomicU64 = AtomicU64::new(0);
static SPEECH: AtomicU64 = AtomicU64::new(0);
static MOTION: AtomicUsize = AtomicUsize::new(0);
static FIRST: AtomicU64 = AtomicU64::new(0);
static PANEL: AtomicIsize = AtomicIsize::new(0);
static BUBBLE_GRIP: AtomicIsize = AtomicIsize::new(0);
static ALT: AtomicBool = AtomicBool::new(false);
static EVENTS: AtomicU64 = AtomicU64::new(0);
static ESC: AtomicU64 = AtomicU64::new(0);
static PRESSED: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
fn clock() -> u64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    BASE.get_or_init(Instant::now).elapsed().as_micros() as u64 + 1
}
pub fn dictation_panel(h: isize) {
    PANEL.store(h, SeqCst)
}
pub fn dictation_grip(h: isize) {
    BUBBLE_GRIP.store(h, SeqCst)
}
pub fn clear_dictation_grip(h: isize) {
    let _ = BUBBLE_GRIP.compare_exchange(h, 0, SeqCst, SeqCst);
}
pub fn dictation_alt_shortcut(on: bool) {
    ALT.store(on, SeqCst)
}
fn count(n: &AtomicU64) -> u64 {
    if INVALID.load(SeqCst) { u64::MAX } else { n.load(SeqCst) }
}
pub fn dictation_input_count() -> u64 {
    count(&SPEECH)
}
pub fn user_input_count() -> u64 {
    count(&INPUT)
}
pub fn interrupt_typing() {
    INPUT.fetch_add(1, SeqCst);
    SPEECH.fetch_add(1, SeqCst);
}
pub struct Motion;
pub fn watch_motion() -> Motion {
    if MOTION.fetch_add(1, SeqCst) == 0 {
        FIRST.store(0, SeqCst)
    }
    Motion
}
impl Drop for Motion {
    fn drop(&mut self) {
        MOTION.fetch_sub(1, SeqCst);
    }
}
pub fn takeover_delay_us() -> Option<u64> {
    let t = FIRST.load(SeqCst);
    (t > 0).then(|| clock().saturating_sub(t))
}
fn notify(keep_dictation: bool) {
    if MOTION.load(SeqCst) > 0 {
        let _ = FIRST.compare_exchange(0, clock(), SeqCst, SeqCst);
    }
    if keep_dictation {
        INPUT.fetch_add(1, SeqCst);
    } else {
        interrupt_typing()
    }
    EVENTS.fetch_add(1, SeqCst);
}
fn escape() {
    let now = clock();
    let prev = ESC.swap(now, SeqCst);
    if prev > 0 && now.saturating_sub(prev) <= 600_000 {
        STOP.store(true, SeqCst);
    }
}
#[cfg(any(test, feature = "desktop-lab"))]
pub fn exercise_escape() {
    on_key(27, true);
    on_key(27, false);
}
fn on_key(vk: u32, down: bool) {
    if vk == 27 && !PRESSED.swap(down, SeqCst) && down {
        escape()
    }
    if down {
        let alt = ALT.load(SeqCst);
        let chord = matches!(vk, 17 | 162 | 163)
            || if alt {
                matches!(vk, 18 | 164 | 165)
                    || vk == 68 && unsafe { GetAsyncKeyState(17) < 0 && GetAsyncKeyState(18) < 0 }
            } else {
                matches!(vk, 91 | 92)
            };
        notify(chord)
    }
}
unsafe extern "system" fn keyboard(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if code == 0 {
            let k = &*(l.0 as *const KBDLLHOOKSTRUCT);
            if k.dwExtraInfo != EXTRA_INFO {
                let down = matches!(w.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
                if MONITORING.load(SeqCst) {
                    on_key(k.vkCode, down);
                }
                crate::ui::hotkey::on_key(k, down);
            }
        }
        CallNextHookEx(None, code, w, l)
    }
}
unsafe extern "system" fn mouse(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if code == 0 {
            let m = &*(l.0 as *const MSLLHOOKSTRUCT);
            let msg = w.0 as u32;
            if m.dwExtraInfo != EXTRA_INFO
                && (matches!(
                    msg,
                    WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_MOUSEWHEEL | WM_MOUSEHWHEEL
                ) || msg == WM_MOUSEMOVE && MOTION.load(SeqCst) > 0)
            {
                let keep_dictation = msg == WM_LBUTTONDOWN && {
                    let panel = PANEL.load(SeqCst);
                    let grip = BUBBLE_GRIP.load(SeqCst);
                    // No HWND on this pump: WindowFromPoint only sends hit-test
                    // messages within its own thread. Never message a foreign HWND.
                    let target = if panel | grip == 0 {
                        0
                    } else {
                        WindowFromPoint(m.pt).0 as isize
                    };
                    target != 0 && [panel, grip].contains(&target)
                };
                // Own overlay presses keep the dictation destination. They
                // still interrupt general desktop work through INPUT/EVENTS.
                notify(keep_dictation)
            }
        }
        CallNextHookEx(None, code, w, l)
    }
}
struct Pump {
    id: u32,
    users: usize,
    worker: thread::JoinHandle<()>,
}

pub(crate) struct KeyboardLease(());
impl KeyboardLease {
    pub(crate) fn acquire() -> Result<Self, &'static str> {
        let mut slot = KEYBOARD.lock().unwrap_or_else(|e| e.into_inner());
        let error = "Нет физического перехвата клавиатуры";
        if let Some(pump) = slot.as_mut() {
            if pump.worker.is_finished() {
                return Err(error);
            }
            pump.users += 1;
            return Ok(Self(()));
        }
        let (tx, rx) = mpsc::sync_channel(0);
        let worker = thread::Builder::new()
            .name("WinDive keyboard".into())
            .spawn(move || unsafe {
                // Prime lazy clock/TLS state before installing. A timer repairs lost
                // non-modifier ups outside HC_ACTION, even during continuous typing.
                clock();
                crate::ui::hotkey::initialize();
                let mut msg = MSG::default();
                let _ = PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE);
                let timer = SetTimer(None, 0, 250, None);
                if timer == 0 {
                    return;
                }
                let module = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
                let Ok(_hook) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0).map(Hook) else {
                    return;
                };
                if tx.send(GetCurrentThreadId()).is_err() {
                    return;
                }
                while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
                    if msg.message == WM_TIMER && msg.wParam.0 == timer {
                        crate::ui::hotkey::repair();
                    }
                }
                if MONITORING.load(SeqCst) {
                    INVALID.store(true, SeqCst);
                }
            })
            .map_err(|_| error)?;
        let Ok(id) = rx.recv_timeout(Duration::from_secs(2)) else {
            // Disconnect before joining so late startup cannot block sending its id.
            drop(rx);
            let _ = worker.join();
            return Err(error);
        };
        *slot = Some(Pump { id, users: 1, worker });
        Ok(Self(()))
    }
}
impl Drop for KeyboardLease {
    fn drop(&mut self) {
        let mut slot = KEYBOARD.lock().unwrap_or_else(|e| e.into_inner());
        let Some(pump) = slot.as_mut() else {
            return;
        };
        pump.users -= 1;
        // Keep even a zero-user pump on post failure. A retry reuses it rather
        // than installing a second hook. Hold the slot until unhook + exit.
        if pump.users == 0
            && (pump.worker.is_finished()
                || unsafe { PostThreadMessageW(pump.id, WM_QUIT, WPARAM(0), LPARAM(0)).is_ok() })
            && let Some(pump) = slot.take()
        {
            let _ = pump.worker.join();
        }
    }
}

pub struct Monitor {
    _keys: KeyboardLease,
    id: u32,
    worker: Option<thread::JoinHandle<()>>,
    cursor: u64,
}
struct Owner;
impl Drop for Owner {
    fn drop(&mut self) {
        MONITORING.store(false, SeqCst);
        INVALID.store(true, SeqCst);
        RUNNING.store(false, SeqCst);
    }
}
struct Hook(HHOOK);
impl Drop for Hook {
    fn drop(&mut self) {
        unsafe {
            let _ = UnhookWindowsHookEx(self.0);
        }
    }
}
impl Monitor {
    pub fn start() -> Result<Self, String> {
        if RUNNING.swap(true, SeqCst) {
            return Err("Управление уже активно".into());
        }
        let lock = Owner;
        let keys = KeyboardLease::acquire()?;
        let (tx, rx) = mpsc::sync_channel(0);
        let cursor = EVENTS.load(SeqCst);
        let worker = thread::Builder::new()
            .name("WinDive physical stop".into())
            .spawn(move || unsafe {
                let _guard = lock;
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
                let module = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
                let Ok(_pointer) = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), module, 0).map(Hook) else {
                    return;
                };
                let mut m = MSG::default();
                let _ = PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE);
                ESC.store(0, SeqCst);
                PRESSED.store(false, SeqCst);
                STOP.store(false, SeqCst);
                INVALID.store(false, SeqCst);
                MONITORING.store(true, SeqCst);
                if tx.send(GetCurrentThreadId()).is_err() {
                    return;
                }
                while GetMessageW(&mut m, None, 0, 0).0 > 0 {
                    let _ = TranslateMessage(&m);
                    DispatchMessageW(&m);
                }
            })
            .map_err(|_| "Не удалось запустить перехват ввода")?;
        let id = rx
            .recv_timeout(Duration::from_secs(2))
            .map_err(|_| "Нет физического перехвата")?;
        Ok(Self {
            _keys: keys,
            id,
            worker: Some(worker),
            cursor,
        })
    }
    pub fn poll(&mut self) -> (bool, bool) {
        let last = std::mem::replace(&mut self.cursor, EVENTS.load(SeqCst));
        (self.cursor != last, STOP.load(SeqCst) || INVALID.load(SeqCst))
    }
}
impl Drop for Monitor {
    fn drop(&mut self) {
        if unsafe { PostThreadMessageW(self.id, WM_QUIT, WPARAM(0), LPARAM(0)) }.is_ok()
            && let Some(worker) = self.worker.take()
        {
            let _ = worker.join();
        }
    }
}
