//! Foreground cancellation. Only pending RDP move acknowledgements live on the hook thread.
use crate::platform::keys::EXTRA_INFO;
use std::{
    sync::{
        Arc, OnceLock,
        atomic::{AtomicBool, AtomicI32, AtomicU16, AtomicU64, AtomicUsize, Ordering::SeqCst},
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
static RUNNING: AtomicBool = AtomicBool::new(false);
static INVALID: AtomicBool = AtomicBool::new(false);
static INPUT: AtomicU64 = AtomicU64::new(0);
static SPEECH: AtomicU64 = AtomicU64::new(0);
static MOTION: AtomicUsize = AtomicUsize::new(0);
static FIRST: AtomicU64 = AtomicU64::new(0);
static PANEL_RECT: [AtomicI32; 4] = [AtomicI32::new(0), AtomicI32::new(0), AtomicI32::new(0), AtomicI32::new(0)];
static GRIP_RECT: [AtomicI32; 4] = [AtomicI32::new(0), AtomicI32::new(0), AtomicI32::new(0), AtomicI32::new(0)];
static ALT: AtomicBool = AtomicBool::new(false);
static CUSTOM_KEY: AtomicU16 = AtomicU16::new(0);
static EVENTS: AtomicU64 = AtomicU64::new(0);
static ESC: AtomicU64 = AtomicU64::new(0);
static PRESSED: AtomicBool = AtomicBool::new(false);
static STOP: AtomicBool = AtomicBool::new(false);
fn clock() -> u64 {
    static BASE: OnceLock<Instant> = OnceLock::new();
    BASE.get_or_init(Instant::now).elapsed().as_micros() as u64 + 1
}
fn store_rect(slot: &[AtomicI32; 4], l: i32, t: i32, r: i32, b: i32) {
    slot[0].store(l, SeqCst);
    slot[1].store(t, SeqCst);
    slot[2].store(r, SeqCst);
    slot[3].store(b, SeqCst);
}
fn in_rect(slot: &[AtomicI32; 4], pt: POINT) -> bool {
    let (l, r) = (slot[0].load(SeqCst), slot[2].load(SeqCst));
    let (t, b) = (slot[1].load(SeqCst), slot[3].load(SeqCst));
    r > l && b > t && pt.x >= l && pt.x < r && pt.y >= t && pt.y < b
}
pub fn dictation_panel_rect(l: i32, t: i32, r: i32, b: i32) {
    store_rect(&PANEL_RECT, l, t, r, b);
}
pub fn clear_dictation_panel() {
    store_rect(&PANEL_RECT, 0, 0, 0, 0);
}
pub fn clear_dictation_grip() {
    store_rect(&GRIP_RECT, 0, 0, 0, 0);
}
pub fn dictation_alt_shortcut(on: bool) {
    ALT.store(on, SeqCst)
}
pub fn dictation_custom_shortcut(code: u16) {
    CUSTOM_KEY.store(code, SeqCst)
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
// Drawing and dragging are different from ordinary browsing: even motion
// without a click can irreversibly mark a canvas while we hold the button.
static PRECISION: AtomicBool = AtomicBool::new(false);
pub struct Precision;
pub fn precision() -> Precision {
    PRECISION.store(true, SeqCst);
    Precision
}
impl Drop for Precision {
    fn drop(&mut self) { PRECISION.store(false, SeqCst); AWAITING.store(false,SeqCst); }
}
pub struct Motion;
pub fn watch_motion() -> Motion {
    if MOTION.fetch_add(1, SeqCst) == 0 {
        FIRST.store(0, SeqCst);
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
// The low-level hook runs on its installing thread, including during blocking work.
thread_local! {
    static CANCEL: OnceLock<Arc<AtomicBool>> = const { OnceLock::new() };
}
static ESC_COUNT: AtomicUsize = AtomicUsize::new(0);
pub fn escape_count() -> usize { ESC_COUNT.load(SeqCst) }
pub fn reset_escape_count() { ESC_COUNT.store(0, SeqCst); }
fn escape() {
    let now = clock();
    let prev = ESC.swap(now, SeqCst);
    if prev > 0 && now.saturating_sub(prev) <= 600_000 {
        ESC_COUNT.store(2, SeqCst);
        STOP.store(true, SeqCst);
        CANCEL.with(|token| {
            if let Some(stop) = token.get() { stop.store(true, SeqCst); }
        });
    } else if !STOP.load(SeqCst) {
        ESC_COUNT.store(1, SeqCst);
    }
}
fn on_key(vk: u32, down: bool) {
    if vk == 27 && !PRESSED.swap(down, SeqCst) && down {
        escape()
    }
    if down {
        let custom = CUSTOM_KEY.load(SeqCst);
        let chord = if custom != 0 {
            let ck = (custom & 255) as u32;
            let cm = custom >> 8;
            let is_mod = (cm & 1 != 0 && matches!(vk, 18 | 164 | 165))
                || (cm & 2 != 0 && matches!(vk, 17 | 162 | 163))
                || (cm & 4 != 0 && matches!(vk, 16 | 160 | 161))
                || (cm & 8 != 0 && matches!(vk, 91 | 92));
            is_mod || (ck != 0 && vk == ck)
        } else {
            let alt = ALT.load(SeqCst);
            matches!(vk, 17 | 162 | 163)
                || if alt {
                    matches!(vk, 18 | 164 | 165)
                        || vk == 68 && unsafe { GetAsyncKeyState(17) < 0 && GetAsyncKeyState(18) < 0 }
                } else {
                    matches!(vk, 91 | 92)
                }
        };
        notify(chord)
    }
}
unsafe extern "system" fn keyboard(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if code == 0 {
            let k = &*(l.0 as *const KBDLLHOOKSTRUCT);
            if k.dwExtraInfo != EXTRA_INFO {
                on_key(k.vkCode, matches!(w.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN));
            }
        }
        CallNextHookEx(None, code, w, l)
    }
}
// RDP can echo tagged absolute moves as delayed untagged packets. Keep at most
// four outstanding own positions (consumed at most once each), never masking foreign moves.
static AWAITING: AtomicBool = AtomicBool::new(false);
static PEN_ACTIVE: AtomicBool = AtomicBool::new(false);
pub(crate) fn expect_pen(active: bool) { PEN_ACTIVE.store(active, SeqCst); }
fn own_pen(m: &MSLLHOOKSTRUCT) -> bool {
    PEN_ACTIVE.load(SeqCst)
        && ((m.flags & 0x03) != 0 || (m.dwExtraInfo & 0xFFFF_FF00) == 0xFF51_5700)
}
thread_local! {
    static RDP: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
    static TARGETS: std::cell::RefCell<Vec<(i32, i32)>> = const { std::cell::RefCell::new(Vec::new()) };
}
fn physical_move(point: (i32,i32), own: bool) -> bool {
    if !RDP.get() { return !own; }
    TARGETS.with(|slot| {
        let mut q = slot.borrow_mut();
        if own {
            if q.len() >= 4 { q.remove(0); }
            q.push(point);
            AWAITING.store(true, SeqCst);
            return false;
        }
        if let Some(pos) = q.iter().position(|&p| p == point) {
            q.remove(pos);
            if q.is_empty() { AWAITING.store(false, SeqCst); }
            return false;
        }
        q.clear();
        AWAITING.store(false, SeqCst);
        true
    })
}

pub(super) fn settle_move(before: u64) -> Result<(),String> {
    let start = Instant::now();
    while AWAITING.load(SeqCst) && start.elapsed() < Duration::from_millis(45) {
        if user_input_count() != before || STOP.load(SeqCst) { return Err("Действие прервано".into()); }
        thread::sleep(Duration::from_millis(2));
    }
    AWAITING.store(false,SeqCst);
    Ok(())
}

#[test]
fn rdp_echo_cannot_mask_takeover() {
    RDP.set(true);
    assert!(!physical_move((13,20),true));
    assert!(physical_move((14,20),false));
    assert!(!physical_move((31,21),true));
    assert!(!physical_move((31,21),false));
    assert!(physical_move((31,21),false));
    RDP.set(false);
}

unsafe extern "system" fn mouse(code: i32, w: WPARAM, l: LPARAM) -> LRESULT {
    unsafe {
        if code == 0 {
            let m = &*(l.0 as *const MSLLHOOKSTRUCT);
            let msg = w.0 as u32;
            let own = m.dwExtraInfo == EXTRA_INFO || own_pen(m);
            if msg == WM_MOUSEMOVE && PRECISION.load(SeqCst)
                && physical_move((m.pt.x,m.pt.y), own) {
                notify(true);
            }
            if !own
                && matches!(
                    msg,
                    WM_LBUTTONDOWN | WM_RBUTTONDOWN | WM_MBUTTONDOWN | WM_XBUTTONDOWN | WM_MOUSEWHEEL | WM_MOUSEHWHEEL
                )
            {
                // Pure lock-free atomic bounds check (zero Win32 cross-process calls inside WH_MOUSE_LL).
                let keep_dictation = matches!(msg, WM_MOUSEWHEEL | WM_MOUSEHWHEEL)
                    || (msg == WM_LBUTTONDOWN && (in_rect(&PANEL_RECT, m.pt) || in_rect(&GRIP_RECT, m.pt)));
                // Wheel scrolling and own overlay presses never steal the text caret.
                // They still increment INPUT/EVENTS for autonomous desktop actions.
                notify(keep_dictation)
            }
        }
        CallNextHookEx(None, code, w, l)
    }
}
pub struct Monitor {
    id: u32,
    worker: Option<thread::JoinHandle<()>>,
    cursor: u64,
}
struct Owner;
impl Drop for Owner {
    fn drop(&mut self) {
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
    pub fn start(stop: Arc<AtomicBool>) -> Result<Self, String> {
        if RUNNING.swap(true, SeqCst) {
            return Err("Управление уже активно".into());
        }
        let lock = Owner;
        let (tx, rx) = mpsc::sync_channel(0);
        let cursor = EVENTS.load(SeqCst);
        let worker = thread::Builder::new()
            .name("WinDive physical stop".into())
            .spawn(move || unsafe {
                let _guard = lock;
                RDP.set(crate::voice::session_rdp());
                let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
                let module = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
                let Ok(_keyboard) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0).map(Hook) else {
                    return;
                };
                let Ok(_pointer) = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), module, 0).map(Hook) else {
                    return;
                };
                let mut m = MSG::default();
                let _ = PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE);
                CANCEL.with(|slot| { let _ = slot.set(stop); });
                ESC_COUNT.store(0, SeqCst);
                ESC.store(0, SeqCst);
                PRESSED.store(false, SeqCst);
                STOP.store(false, SeqCst);
                INVALID.store(false, SeqCst);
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
