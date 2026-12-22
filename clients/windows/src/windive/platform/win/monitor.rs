//! A foreground cancellation latch. No keystrokes, window titles or pointer positions are retained.
use crate::platform::keys::EXTRA_INFO;
use std::{
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::{
        Arc, Mutex, OnceLock, TryLockError,
        atomic::{AtomicBool, AtomicIsize, AtomicU8, AtomicU32, AtomicU64, AtomicUsize, Ordering::SeqCst},
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::*,
    System::{LibraryLoader::GetModuleHandleW, Threading::*},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
// The shortcut, coach and foreground monitor share a single windowless keyboard pump.
static KEYBOARD: Slot = Slot::new();
static MOUSE: Slot = Slot::new();
static HEALTH: Health = Health::new();
const INIT: u8 = 0;
const STARTING: u8 = 1;
const LIVE: u8 = 2;
const STOPPED: u8 = 3;

const MOUSE_MASK: u8 = STOPPED;
const KEYBOARD_LIVE: u8 = 4;
const ACTIVE: u8 = LIVE | KEYBOARD_LIVE;

// One snapshot for readers, with independently owned keyboard and mouse bits.
struct Health(AtomicU8);
impl Health {
    const fn new() -> Self {
        Self(AtomicU8::new(INIT))
    }
    fn invalid(&self) -> bool {
        !matches!(self.0.load(SeqCst), INIT | KEYBOARD_LIVE | ACTIVE)
    }
    fn monitoring(&self) -> bool {
        self.0.load(SeqCst) & MOUSE_MASK == LIVE
    }
    fn keyboard_live(&self) -> bool {
        self.0.load(SeqCst) & KEYBOARD_LIVE != 0
    }
    fn set_keyboard(&self, live: bool) {
        if live {
            self.0.fetch_or(KEYBOARD_LIVE, SeqCst);
        } else {
            self.0.fetch_and(!KEYBOARD_LIVE, SeqCst);
        }
    }
    fn set_mouse(&self, from: Option<u8>, to: u8) -> bool {
        #[allow(deprecated, reason = "fetch_update is available at our MSRV")]
        self.0
            .fetch_update(SeqCst, SeqCst, |n| {
                (from.is_none() || from == Some(n & MOUSE_MASK)).then_some((n & !MOUSE_MASK) | to)
            })
            .is_ok()
    }
    fn stop_mouse(&self) {
        self.0.fetch_or(STOPPED, SeqCst);
    }
}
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
    if HEALTH.invalid() { u64::MAX } else { n.load(SeqCst) }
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
                if HEALTH.monitoring() {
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
    control: Arc<Control>,
    worker: thread::JoinHandle<()>,
}

const RETIRING: usize = usize::MAX;
const STARTUP: Duration = Duration::from_secs(2);
const TICK_MS: u32 = 250;

struct Control {
    ready: OwnedHandle,
    id: AtomicU32,
    users: AtomicUsize,
}
impl Control {
    fn ready_handle(&self) -> HANDLE {
        HANDLE(self.ready.as_raw_handle())
    }
    fn signal_ready(&self) -> bool {
        unsafe { SetEvent(self.ready_handle()) }.is_ok()
    }
    fn has_users(&self) -> bool {
        !matches!(self.users.load(SeqCst), 0 | RETIRING)
    }
    fn retire_if_idle(&self) -> bool {
        // Either a new lease revives zero users, or the worker owns retirement.
        self.users.compare_exchange(0, RETIRING, SeqCst, SeqCst).is_ok()
    }
    fn until_stopped(&self, mut dispatch_one: impl FnMut() -> bool) {
        while !self.retire_if_idle() && dispatch_one() {}
    }
    fn run(&self, mut msg: MSG, mut dispatch: impl FnMut(&MSG)) {
        self.id.store(unsafe { GetCurrentThreadId() }, SeqCst);
        if self.signal_ready() {
            self.until_stopped(|| {
                if unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 <= 0 {
                    return false;
                }
                dispatch(&msg);
                true
            });
        }
    }
}

fn wait_ms(deadline: Instant) -> u32 {
    deadline
        .saturating_duration_since(Instant::now())
        .as_millis()
        .min(STARTUP.as_millis()) as u32
}
impl Pump {
    fn spawn(name: &str, run: impl FnOnce(&Control) + Send + 'static) -> Option<Arc<Self>> {
        let ready = unsafe { CreateEventW(None, true, false, None) }.ok()?;
        let control = Arc::new(Control {
            ready: unsafe { OwnedHandle::from_raw_handle(ready.0) },
            id: AtomicU32::new(0),
            users: AtomicUsize::new(1),
        });
        let state = Arc::clone(&control);
        let worker = thread::Builder::new()
            .name(name.into())
            .spawn(move || run(&state))
            .ok()?;
        Some(Arc::new(Self { control, worker }))
    }
    fn thread_handle(&self) -> HANDLE {
        HANDLE(self.worker.as_raw_handle())
    }
    fn exited(&self, timeout: u32) -> bool {
        // Wait for OS thread exit, not just the Rust closure returning. Even if
        // explicit unhook failed, don't overlap this worker's hook with a new one.
        unsafe { WaitForSingleObject(self.thread_handle(), timeout) == WAIT_OBJECT_0 }
    }
    fn wait_ready(&self, deadline: Instant) -> bool {
        let handles = [self.thread_handle(), self.control.ready_handle()];
        // If both are signaled, the lower index wins: exit is not readiness.
        unsafe { WaitForMultipleObjects(&handles, false, wait_ms(deadline)).0 == WAIT_OBJECT_0.0 + 1 }
    }
    fn reserve(self: &Arc<Self>) -> Option<Lease> {
        #[allow(deprecated, reason = "fetch_update is available at our MSRV")]
        self.control
            .users
            .fetch_update(SeqCst, SeqCst, |n| (n < RETIRING - 1).then(|| n + 1))
            .ok()?;
        Some(Lease(Arc::clone(self)))
    }
}

struct Lease(Arc<Pump>);
impl Drop for Lease {
    fn drop(&mut self) {
        let control = &self.0.control;
        if control.users.fetch_sub(1, SeqCst) == 1 {
            let id = control.id.load(SeqCst);
            if id != 0 {
                // Just wake it, never queue an unconditional quit: a new lease
                // may already have revived this pump. A failed post is harmless;
                // the timer wakes an idle GetMessage, and a busy loop checks too.
                let _ = unsafe { PostThreadMessageW(id, WM_NULL, WPARAM(0), LPARAM(0)) };
            }
        }
    }
}

struct Slot(Mutex<Option<Arc<Pump>>>);
#[derive(Debug)]
enum ClaimError {
    Busy,
    Unavailable,
}
impl Slot {
    const fn new() -> Self {
        Self(Mutex::new(None))
    }
    fn claim(
        &self,
        shared: bool,
        deadline: Instant,
        spawn: impl FnOnce() -> Option<Arc<Pump>>,
    ) -> Result<Lease, ClaimError> {
        loop {
            let mut slot = match self.0.try_lock() {
                Ok(slot) => slot,
                Err(TryLockError::Poisoned(e)) => e.into_inner(),
                Err(TryLockError::WouldBlock) => {
                    if wait_ms(deadline) == 0 {
                        return Err(ClaimError::Unavailable);
                    }
                    thread::sleep(Duration::from_millis(1));
                    continue;
                }
            };
            if let Some(old) = slot.as_ref() {
                if !shared && old.control.has_users() {
                    return Err(ClaimError::Busy);
                }
                if !old.exited(0) {
                    if shared && let Some(lease) = old.reserve() {
                        return Ok(lease);
                    }
                    let retiring = Arc::clone(old);
                    drop(slot);
                    if !retiring.exited(wait_ms(deadline)) {
                        return Err(ClaimError::Unavailable);
                    }
                    continue;
                }
                // A dead keyboard stays associated with its outstanding leases.
                // A replacement must not make a monitor on that generation healthy.
                if old.control.has_users() {
                    return Err(ClaimError::Unavailable);
                }
            }
            let pump = spawn().ok_or(ClaimError::Unavailable)?;
            *slot = Some(Arc::clone(&pump)); // Publish even before readiness (including timeouts).
            return Ok(Lease(pump));
        }
    }
}

struct Hook(HHOOK);
impl Drop for Hook {
    fn drop(&mut self) {
        let _ = unsafe { UnhookWindowsHookEx(self.0) };
    }
}
struct Timer(usize);
impl Timer {
    fn queue() -> Option<(MSG, Self)> {
        let mut msg = MSG::default();
        let _ = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE) };
        let timer = unsafe { SetTimer(None, 0, TICK_MS, None) };
        (timer != 0).then(|| (msg, Self(timer)))
    }
}
impl Drop for Timer {
    fn drop(&mut self) {
        let _ = unsafe { KillTimer(None, self.0) };
    }
}
struct OnExit<F: Fn()>(F);
impl<F: Fn()> Drop for OnExit<F> {
    fn drop(&mut self) {
        (self.0)();
    }
}

fn run_keyboard(control: &Control) {
    // Prime clock and TLS before installing; callbacks must never initialize them.
    clock();
    crate::ui::hotkey::initialize();
    let Some((msg, timer)) = Timer::queue() else { return };
    if control.retire_if_idle() {
        return;
    }
    let module = unsafe { GetModuleHandleW(None) }.ok().map(|m| HINSTANCE(m.0));
    let Ok(_hook) = (unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0) }).map(Hook) else {
        return;
    };
    HEALTH.set_keyboard(true);
    let _health = OnExit(|| HEALTH.set_keyboard(false));
    control.run(msg, |msg| {
        if msg.message == WM_TIMER && msg.wParam.0 == timer.0 {
            crate::ui::hotkey::repair();
        }
    });
}

pub(crate) struct KeyboardLease {
    _lease: Lease,
}
impl KeyboardLease {
    pub(crate) fn acquire() -> Result<Self, &'static str> {
        Self::acquire_until(Instant::now() + STARTUP)
    }
    fn acquire_until(deadline: Instant) -> Result<Self, &'static str> {
        let error = "Нет физического перехвата клавиатуры";
        let lease = KEYBOARD
            .claim(true, deadline, || Pump::spawn("WinDive keyboard", run_keyboard))
            .map_err(|_| error)?;
        if !lease.0.wait_ready(deadline) || !HEALTH.keyboard_live() {
            return Err(error);
        }
        Ok(Self { _lease: lease })
    }
}

fn run_mouse(control: &Control) {
    let _ = unsafe { SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST) };
    let Some((msg, _timer)) = Timer::queue() else { return };
    if control.retire_if_idle() {
        return;
    }
    let module = unsafe { GetModuleHandleW(None) }.ok().map(|m| HINSTANCE(m.0));
    let Ok(_hook) = (unsafe { SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), module, 0) }).map(Hook) else {
        return;
    };
    let _health = OnExit(|| HEALTH.stop_mouse());
    ESC.store(0, SeqCst);
    PRESSED.store(false, SeqCst);
    STOP.store(false, SeqCst);
    // A timed-out caller may already have canceled STARTING. Also, mouse
    // readiness never writes keyboard health, even if the keyboard has died.
    if HEALTH.set_mouse(Some(STARTING), LIVE) {
        // This thread owns no windows. Never dispatch arbitrary timer callbacks.
        control.run(msg, |_| {});
    }
}

pub struct Monitor {
    _mouse: Lease,
    _keys: KeyboardLease,
    cursor: u64,
}
impl Monitor {
    pub fn start() -> Result<Self, String> {
        let deadline = Instant::now() + STARTUP;
        let keys = KeyboardLease::acquire_until(deadline).inspect_err(|_| {
            let _ = HEALTH.set_mouse(Some(INIT), STOPPED);
        })?;
        let cursor = EVENTS.load(SeqCst);
        let mouse = MOUSE
            .claim(false, deadline, || {
                HEALTH.set_mouse(None, STARTING);
                let pump = Pump::spawn("WinDive physical stop", run_mouse);
                if pump.is_none() {
                    HEALTH.stop_mouse();
                }
                pump
            })
            .map_err(|err| match err {
                ClaimError::Busy => "Управление уже активно",
                ClaimError::Unavailable => "Не удалось запустить перехват ввода",
            })?;
        if !mouse.0.wait_ready(deadline) || HEALTH.invalid() {
            HEALTH.stop_mouse();
            return Err("Нет физического перехвата".into());
        }
        Ok(Self {
            _mouse: mouse,
            _keys: keys,
            cursor,
        })
    }
    pub fn poll(&mut self) -> (bool, bool) {
        let last = std::mem::replace(&mut self.cursor, EVENTS.load(SeqCst));
        (self.cursor != last, STOP.load(SeqCst) || HEALTH.invalid())
    }
}
impl Drop for Monitor {
    fn drop(&mut self) {
        HEALTH.stop_mouse();
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;

    const TEST_WAIT: Duration = Duration::from_secs(5);

    fn unexpected_spawn() -> Option<Arc<Pump>> {
        panic!("previous pump still owns the slot")
    }

    #[test]
    fn startup_timeout_and_rapid_reattach_share_the_pending_install() {
        let slot = Slot::new();
        let (install, before_install) = mpsc::channel();
        let (exit, before_exit) = mpsc::channel();
        let first = slot
            .claim(true, Instant::now(), || {
                Pump::spawn("fake keyboard", move |control| {
                    before_install.recv_timeout(TEST_WAIT).unwrap();
                    assert!(!control.retire_if_idle());
                    assert!(control.signal_ready());
                    before_exit.recv_timeout(TEST_WAIT).unwrap();
                })
            })
            .unwrap();
        let original = Arc::clone(&first.0);
        assert!(!first.0.wait_ready(Instant::now()));
        // Drop cannot require the slot lock, even on the last reference.
        let locked = slot.0.lock().unwrap();
        let (released, release) = mpsc::channel();
        thread::spawn(move || {
            drop(first);
            let _ = released.send(());
        });
        release.recv_timeout(TEST_WAIT).unwrap();
        assert_eq!(original.control.users.load(SeqCst), 0);
        assert!(matches!(
            slot.claim(true, Instant::now(), unexpected_spawn),
            Err(ClaimError::Unavailable)
        ));
        drop(locked);
        let second = slot.claim(true, Instant::now(), unexpected_spawn).unwrap();
        let third = slot.claim(true, Instant::now(), unexpected_spawn).unwrap();
        assert!(Arc::ptr_eq(&original, &second.0) && Arc::ptr_eq(&original, &third.0));
        assert!(!second.0.wait_ready(Instant::now()));
        install.send(()).unwrap();
        assert!(second.0.wait_ready(Instant::now() + STARTUP));
        assert!(third.0.wait_ready(Instant::now()));
        drop(second);
        assert_eq!(original.control.users.load(SeqCst), 1);
        exit.send(()).unwrap();
        assert!(original.exited(TEST_WAIT.as_millis() as u32));
    }

    fn lost_wake_retires_on_timer(shared: bool) {
        let slot = Slot::new();
        let (entered, pending) = mpsc::channel();
        let (tick, timer) = mpsc::channel();
        let (retiring, retirement) = mpsc::channel();
        let (unhook, cleanup) = mpsc::channel();
        let lease = slot
            .claim(shared, Instant::now(), || {
                Pump::spawn("fake pump", move |control| {
                    assert!(control.signal_ready());
                    // No post target: emulate a lost wake, then deliver one timer tick
                    // to the same shutdown loop used by both production workers.
                    control.until_stopped(|| {
                        entered.send(()).unwrap();
                        timer.recv_timeout(TEST_WAIT).unwrap();
                        true
                    });
                    retiring.send(()).unwrap();
                    cleanup.recv_timeout(TEST_WAIT).unwrap();
                })
            })
            .unwrap();
        let original = Arc::clone(&lease.0);
        pending.recv_timeout(TEST_WAIT).unwrap();
        if !shared {
            assert!(matches!(
                slot.claim(false, Instant::now(), unexpected_spawn),
                Err(ClaimError::Busy)
            ));
        }
        drop(lease);
        assert!(!original.exited(0));
        tick.send(()).unwrap();
        retirement.recv_timeout(TEST_WAIT).unwrap();
        assert_eq!(original.control.users.load(SeqCst), RETIRING);
        assert!(matches!(
            slot.claim(shared, Instant::now(), unexpected_spawn),
            Err(ClaimError::Unavailable)
        ));
        unhook.send(()).unwrap();
        assert!(original.exited(TEST_WAIT.as_millis() as u32));
        assert!(!original.wait_ready(Instant::now()));
        let replacement = slot
            .claim(shared, Instant::now(), || Pump::spawn("replacement", |_| {}))
            .unwrap();
        assert!(!Arc::ptr_eq(&original, &replacement.0));
        assert!(replacement.0.exited(TEST_WAIT.as_millis() as u32));
    }

    #[test]
    fn keyboard_lost_wake_retires_without_overlapping_installs() {
        lost_wake_retires_on_timer(true);
    }

    #[test]
    fn mouse_lost_wake_retires_without_blocking_drop() {
        lost_wake_retires_on_timer(false);
    }

    #[test]
    fn keyboard_death_during_mouse_startup_stays_invalid() {
        let slot = Slot::new();
        let health = Arc::new(Health::new());
        assert!(!health.invalid());
        let worker_health = Arc::clone(&health);
        let (die, failure) = mpsc::channel();
        let keys = slot
            .claim(true, Instant::now(), || {
                Pump::spawn("fake keyboard", move |control| {
                    worker_health.set_keyboard(true);
                    let _health = OnExit(|| worker_health.set_keyboard(false));
                    assert!(control.signal_ready());
                    failure.recv_timeout(TEST_WAIT).unwrap();
                })
            })
            .unwrap();
        assert!(keys.0.wait_ready(Instant::now() + STARTUP));
        assert!(health.set_mouse(None, STARTING));
        die.send(()).unwrap();
        assert!(keys.0.exited(TEST_WAIT.as_millis() as u32));
        assert!(!health.keyboard_live());
        assert!(health.set_mouse(Some(STARTING), LIVE));
        assert!(health.invalid());
        assert!(matches!(
            slot.claim(true, Instant::now(), unexpected_spawn),
            Err(ClaimError::Unavailable)
        ));
    }

    #[test]
    fn canceled_mouse_cannot_publish_late_readiness() {
        let health = Health::new();
        health.set_keyboard(true);
        assert!(health.set_mouse(None, STARTING));
        health.stop_mouse();
        assert!(!health.set_mouse(Some(STARTING), LIVE));
        assert!(health.invalid());
        assert!(!health.monitoring());
    }
}
