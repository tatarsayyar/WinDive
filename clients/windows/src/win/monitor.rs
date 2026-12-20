//! The user-input monitor: WH_KEYBOARD_LL and WH_MOUSE_LL on a thread of its
//! own with a message loop. Every event is passed on (CallNextHookEx); a copy
//! goes to the session through a channel, via [`crate::hooks`]. Esc twice
//! stops everything; other user input while the agent works takes over.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::mpsc::{Receiver, SyncSender, channel, sync_channel};
use std::sync::{Mutex, OnceLock};
use std::thread::JoinHandle;
use std::time::{Duration, Instant};

use freefall_client_core::safety::{UserEvent, UserEventKind};
use windows::Win32::Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM};
use windows::Win32::System::LibraryLoader::GetModuleHandleW;
use windows::Win32::System::Threading::{
    GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_HIGHEST,
};
use windows::Win32::UI::WindowsAndMessaging::{
    CallNextHookEx, DispatchMessageW, GetMessageW, HC_ACTION, KBDLLHOOKSTRUCT, MSG, MSLLHOOKSTRUCT, PostThreadMessageW,
    SetWindowsHookExW, TranslateMessage, UnhookWindowsHookEx, WH_KEYBOARD_LL, WH_MOUSE_LL, WM_QUIT,
};

use crate::hooks::{self, Pumped};

static SINK: OnceLock<Mutex<Option<SyncSender<UserEvent>>>> = OnceLock::new();
/// Set when GetMessageW fails on the hook thread (the hooks are gone).
static LOST: AtomicBool = AtomicBool::new(false);
static CLOCK: OnceLock<Instant> = OnceLock::new();
/// Timestamp (microseconds since CLOCK) of the last forwarded MouseMove,
/// throttling high-rate pointer motion so WH_MOUSE_LL never saturates the queue.
static LAST_MOVE_US: AtomicU64 = AtomicU64::new(0);

fn now() -> f64 {
    CLOCK.get_or_init(Instant::now).elapsed().as_secs_f64()
}

/// Key or button presses and scrolls by the user (not the agent's own
/// tagged input), counted on the hook thread. Drive mode reads it between
/// typed characters to stop a long line at once (`keys::TypingWatch`); the
/// events still go to the session, which decides Esc twice or a takeover.
static PANEL:std::sync::atomic::AtomicIsize=std::sync::atomic::AtomicIsize::new(0);
pub fn dictation_panel(hwnd:isize){PANEL.store(hwnd,Ordering::Release);}
static ALT_DICTATION: AtomicBool = AtomicBool::new(false);
pub fn dictation_alt_shortcut(enabled: bool) {
    ALT_DICTATION.store(enabled,Ordering::Release);
}

fn dictation_modifier(vk:u32) -> bool {
    if ALT_DICTATION.load(Ordering::Acquire) {
        use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState,VK_CONTROL,VK_MENU};
        matches!(vk,0x11 | 0xa2 | 0xa3 | 0x12 | 0xa4 | 0xa5)
            || vk == 0x44 && unsafe {GetAsyncKeyState(VK_CONTROL.0.into())<0 && GetAsyncKeyState(VK_MENU.0.into())<0}
    } else {
        matches!(vk, 0x11 | 0xa2 | 0xa3 | 0x5b | 0x5c)
    }
}

static DICT_INPUT: AtomicU64 = AtomicU64::new(0);
static USER_INPUT: AtomicU64 = AtomicU64::new(0);
static CANCELLED: AtomicBool = AtomicBool::new(false);

/// A new utterance changes the generation watched by an in-flight type
/// command, even when the main thread is busy inside SendInput. The next
/// command snapshots this new value and can type normally.
pub fn dictation_input_count() -> u64 {
    if LOST.load(Ordering::SeqCst) || CANCELLED.load(Ordering::SeqCst) {
        return u64::MAX;
    }
    DICT_INPUT.load(Ordering::SeqCst)
}

pub fn interrupt_typing() {
    DICT_INPUT.fetch_add(1, Ordering::SeqCst);
    USER_INPUT.fetch_add(1, Ordering::SeqCst);
}

pub fn cancel_typing() {
    CANCELLED.store(true, Ordering::SeqCst);
}

/// The user-input count; `u64::MAX` once the hooks are lost (Esc twice can
/// no longer be seen, so typing stops).
pub fn user_input_count() -> u64 {
    if LOST.load(Ordering::SeqCst) || CANCELLED.load(Ordering::SeqCst) {
        return u64::MAX;
    }
    USER_INPUT.load(Ordering::SeqCst)
}

// During a remote turn even one physical move cancels blocking app activation,
// typing, drag and pending UIA commits via the same input generation.
static WATCH_MOTION: AtomicBool = AtomicBool::new(false);
static TAKEOVER_US: AtomicU64 = AtomicU64::new(0);
pub fn takeover_delay_us() -> Option<u64> {
    let first = TAKEOVER_US.load(Ordering::Acquire);
    (first != 0).then(|| ((now() * 1_000_000.) as u64).saturating_sub(first))
}
pub struct WatchMotion;
pub fn watch_motion() -> WatchMotion {
    TAKEOVER_US.store(0, Ordering::Release);
    WATCH_MOTION.store(true, Ordering::SeqCst);
    WatchMotion
}
impl Drop for WatchMotion {
    fn drop(&mut self) {
        WATCH_MOTION.store(false, Ordering::SeqCst);
    }
}

fn forward(e: Option<UserEvent>) {
    forward_input(e, false);
}

fn forward_input(e: Option<UserEvent>, dictation_modifier: bool) {
    let Some(e) = e else {
        return;
    };
    let watching = WATCH_MOTION.load(Ordering::SeqCst);
    let moved =
        watching && matches!(e.kind, UserEventKind::MouseMove) && e.tag != freefall_client_core::safety::EVENT_TAG;
    if moved || hooks::counts_as_user_input(&e) {
        if watching {
            let _ = TAKEOVER_US.compare_exchange(0, (e.t * 1_000_000.) as u64, Ordering::Release, Ordering::Relaxed);
        }
        if dictation_modifier {
            // Stop active injection even on modifiers. Only the pending utterance
            // may survive Ctrl+Win until both modifiers have been released.
            USER_INPUT.fetch_add(1, Ordering::SeqCst);
        } else {
            interrupt_typing();
        }
    }
    // InputArbiter ignores releases completely; skip locking/sending them inside LL hooks.
    if matches!(e.kind, UserEventKind::KeyUp | UserEventKind::MouseUp) {
        return;
    }
    if matches!(e.kind, UserEventKind::MouseMove) {
        let now_us = (e.t * 1_000_000.0) as u64;
        let prev = LAST_MOVE_US.load(Ordering::Relaxed);
        if now_us.saturating_sub(prev) < 30_000 {
            return;
        }
        LAST_MOVE_US.store(now_us, Ordering::Relaxed);
    }
    // Never block inside WH_KEYBOARD_LL / WH_MOUSE_LL: use try_lock + bounded try_send.
    if let Some(sink) = SINK.get()
        && let Ok(guard) = sink.try_lock()
        && let Some(tx) = guard.as_ref()
    {
        let _ = tx.try_send(e);
    }
}

/// Diagnostic only: inject a synthetic Escape into this process's monitor.
/// Start at the KBDLLHOOKSTRUCT decoder, never SendInput or CallNextHookEx.
/// This can only interrupt our own controller, not type into the desktop.
#[doc(hidden)]
pub fn exercise_escape() {
    for message in [hooks::WM_KEYDOWN, hooks::WM_KEYUP] {
        forward(hooks::keyboard(message, hooks::VK_ESCAPE, 0, now()));
    }
}

unsafe extern "system" fn keyboard(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lparam points to a KBDLLHOOKSTRUCT.
        let k = unsafe { &*(lparam.0 as *const KBDLLHOOKSTRUCT) };
        forward_input(hooks::keyboard(wparam.0 as u32, k.vkCode, k.dwExtraInfo, now()),
            dictation_modifier(k.vkCode));
    }
    // SAFETY: always pass the event on; the monitor never swallows input.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

unsafe extern "system" fn mouse(code: i32, wparam: WPARAM, lparam: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 {
        // SAFETY: for HC_ACTION, lparam points to an MSLLHOOKSTRUCT.
        let m = unsafe { &*(lparam.0 as *const MSLLHOOKSTRUCT) };
        let panel=PANEL.load(Ordering::Acquire);
        let finishing=panel!=0 && wparam.0==0x201 &&
            unsafe {windows::Win32::UI::WindowsAndMessaging::WindowFromPoint(m.pt)}.0 as isize==panel;
        forward_input(hooks::mouse(wparam.0 as u32, m.dwExtraInfo, now()),finishing);
    }
    // SAFETY: as above.
    unsafe { CallNextHookEx(None, code, wparam, lparam) }
}

pub struct Monitor {
    rx: Receiver<UserEvent>,
    thread: u32,
    join: Option<JoinHandle<()>>,
}

impl Monitor {
    /// Install both hooks. One monitor per process.
    pub fn start() -> Result<Monitor, String> {
        LOST.store(false, Ordering::SeqCst);
        CANCELLED.store(false, Ordering::SeqCst);
        LAST_MOVE_US.store(0, Ordering::Relaxed);
        let (tx, rx) = sync_channel(512);
        let sink = SINK.get_or_init(|| Mutex::new(None));
        *sink.lock().map_err(|_| "monitor: poisoned")? = Some(tx);
        now();
        let (ready_tx, ready_rx) = channel::<Result<u32, String>>();
        let join = std::thread::Builder::new()
            .name("freefall-input-monitor".into())
            .spawn(move || {
                // SAFETY: hooks are installed and removed on this thread, which
                // runs the message loop they need at elevated priority so CPU
                // load from ASR/capture never triggers LowLevelHooksTimeout.
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_HIGHEST);
                    let module = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
                    let kb = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0);
                    let ms = SetWindowsHookExW(WH_MOUSE_LL, Some(mouse), module, 0);
                    let (kb, ms) = match (kb, ms) {
                        (Ok(kb), Ok(ms)) => (kb, ms),
                        (kb, ms) => {
                            if let Ok(h) = kb {
                                let _ = UnhookWindowsHookEx(h);
                            }
                            if let Ok(h) = ms {
                                let _ = UnhookWindowsHookEx(h);
                            }
                            let _ = ready_tx.send(Err("monitor: cannot install the low-level hooks".into()));
                            return;
                        }
                    };
                    let _ = ready_tx.send(Ok(GetCurrentThreadId()));
                    let mut msg = MSG::default();
                    loop {
                        match hooks::pumped(GetMessageW(&mut msg, None, 0, 0).0) {
                            Pumped::Message => {
                                let _ = TranslateMessage(&msg);
                                DispatchMessageW(&msg);
                            }
                            Pumped::Quit => break,
                            Pumped::Failed => {
                                // Never spin on -1: end the loop and stop the session.
                                LOST.store(true, Ordering::SeqCst);
                                break;
                            }
                        }
                    }
                    let _ = UnhookWindowsHookEx(kb);
                    let _ = UnhookWindowsHookEx(ms);
                }
            })
            .map_err(|e| format!("monitor: {e}"))?;
        let thread = match ready_rx.recv_timeout(Duration::from_secs(5)) {
            Ok(Ok(id)) => id,
            Ok(Err(e)) => {
                let _ = join.join();
                return Err(e);
            }
            Err(_) => {
                return Err("monitor: hook thread did not start".into());
            }
        };
        Ok(Monitor {
            rx,
            thread,
            join: Some(join),
        })
    }

    /// Everything the user did since the last call. If the hook thread died,
    /// Esc twice can no longer be seen: report it as pressed (fail-safe).
    pub fn drain(&self) -> Vec<UserEvent> {
        let mut events: Vec<UserEvent> = self.rx.try_iter().collect();
        if LOST.swap(false, Ordering::SeqCst) {
            events.extend(hooks::hooks_lost(now()));
        }
        events
    }
}

impl Drop for Monitor {
    fn drop(&mut self) {
        if let Some(sink) = SINK.get()
            && let Ok(mut g) = sink.lock()
        {
            *g = None;
        }
        // SAFETY: ends the hook thread's message loop; it unhooks itself cleanly.
        unsafe {
            let _ = PostThreadMessageW(self.thread, WM_QUIT, WPARAM(0), LPARAM(0));
        }
        if let Some(handle) = self.join.take() {
            let _ = handle.join();
        }
    }
}
