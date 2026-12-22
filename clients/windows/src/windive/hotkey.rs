//! A single shared low-level hook. The callback only updates a bitset and posts
//! notifications; application code runs on a different message-pump thread.
use crate::{R, Trigger};
use std::sync::{
    Mutex,
    atomic::{AtomicU32, Ordering::Relaxed},
};
use std::thread::{self, JoinHandle};
use windows::Win32::{
    Foundation::{HINSTANCE, LPARAM, LRESULT, WPARAM},
    System::{LibraryLoader::GetModuleHandleW, Threading::GetCurrentThreadId},
    UI::WindowsAndMessaging::{
        CallNextHookEx, GetMessageW, KBDLLHOOKSTRUCT, LLKHF_INJECTED, MSG, PM_NOREMOVE, PeekMessageW,
        PostThreadMessageW, SetWindowsHookExW, UnhookWindowsHookEx, WH_KEYBOARD_LL, WM_KEYDOWN, WM_KEYUP, WM_QUIT,
        WM_SYSKEYDOWN, WM_SYSKEYUP,
    },
};

const LC: u32 = 1;
const RC: u32 = 2;
const LA: u32 = 4;
const RA: u32 = 8;
const LW: u32 = 16;
const RW: u32 = 32;
const D: u32 = 64;
const ESC: u32 = 128;
const CTRL: u32 = LC | RC;
const ALT: u32 = LA | RA;
const WIN: u32 = LW | RW;
const NOTICE: u32 = 0x8001;
static KEYS: AtomicU32 = AtomicU32::new(0);
static DISPATCH: AtomicU32 = AtomicU32::new(0);
static MANAGER: Mutex<Option<Shared>> = Mutex::new(None);

// Separate sides prevent releasing one Ctrl/Win while the other is still held.
fn key_bit(vk: u32) -> u32 {
    match vk {
        0xa2 => LC,
        0xa3 => RC,
        0xa4 => LA,
        0xa5 => RA,
        0x5b => LW,
        0x5c => RW,
        0x44 => D,
        0x1b => ESC,
        _ => 0,
    }
}
fn control(s: u32) -> bool {
    s & CTRL != 0 && s & WIN != 0
}
fn dictate(s: u32) -> bool {
    s & CTRL != 0 && s & ALT != 0 && s & D != 0
}
// Returns at most two ordered signals, represented as bit flags.
fn transition(old: u32, bit: u32, down: bool, active: bool) -> (u32, u32) {
    let new = if down { old | bit } else { old & !bit };
    let out = u32::from(!control(old) && control(new))
        | (u32::from(control(old) && !control(new)) << 1)
        | (u32::from(!dictate(old) && dictate(new)) << 2)
        | (u32::from(active && bit == ESC && down && old & ESC == 0) << 3);
    (new, out)
}

unsafe extern "system" fn callback(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == 0
        && lp.0 != 0
        && wp.0 <= u32::MAX as usize
        && matches!(wp.0 as u32, WM_KEYDOWN | WM_KEYUP | WM_SYSKEYDOWN | WM_SYSKEYUP)
    {
        let k = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        // Ignore all injected events, including our own Unicode/navigation input.
        let bit = key_bit(k.vkCode);
        if k.flags.0 & LLKHF_INJECTED.0 == 0 && bit != 0 {
            let down = matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
            let (new, signals) = transition(KEYS.load(Relaxed), bit, down, crate::ACTIVE.load(Relaxed));
            KEYS.store(new, Relaxed);
            if signals != 0 {
                let id = DISPATCH.load(Relaxed);
                let _ = unsafe { PostThreadMessageW(id, NOTICE, WPARAM(signals as usize), LPARAM(0)) };
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

struct Pump(u32, Option<JoinHandle<()>>);
impl Pump {
    fn start(name: &str, hook: bool) -> R<Self> {
        let (tx, rx) = std::sync::mpsc::sync_channel(1);
        let handle = thread::Builder::new().name(name.into()).spawn(move || {
            // Create the queue before publishing its thread ID.
            let mut msg = MSG::default();
            let _ = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE) };
            let installed = if hook {
                let module = unsafe { GetModuleHandleW(None) }.ok().map(|h| HINSTANCE(h.0));
                let Ok(h) = (unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(callback), module, 0) }) else {
                    return;
                };
                Some(h)
            } else {
                None
            };
            let _ = tx.send(unsafe { GetCurrentThreadId() });
            while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
                if !hook && msg.message == NOTICE {
                    let events = [Trigger::Press, Trigger::Release, Trigger::Dictate, Trigger::Stop];
                    for (i, event) in events.into_iter().enumerate() {
                        if msg.wParam.0 & (1 << i) != 0 {
                            crate::trigger(event)
                        }
                    }
                }
            }
            if let Some(h) = installed {
                let _ = unsafe { UnhookWindowsHookEx(h) };
            }
        })?;
        match rx.recv() {
            Ok(id) => Ok(Self(id, Some(handle))),
            Err(_) => {
                let _ = handle.join();
                Err("keyboard hook installation failed".into())
            }
        }
    }
}
impl Drop for Pump {
    fn drop(&mut self) {
        let _ = unsafe { PostThreadMessageW(self.0, WM_QUIT, WPARAM(0), LPARAM(0)) };
        let _ = self.1.take().unwrap().join();
    }
}
struct Shared {
    users: usize,
    // Drop order matters: stop posting before shutting down dispatch.
    _hook: Pump,
    _dispatcher: Pump,
}
pub struct Hook(());
pub fn install() -> R<Hook> {
    let mut guard = MANAGER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(shared) = guard.as_mut() {
        shared.users += 1;
    } else {
        KEYS.store(0, Relaxed);
        let dispatcher = Pump::start("windive-hotkey-dispatch", false)?;
        DISPATCH.store(dispatcher.0, Relaxed);
        let hook = Pump::start("windive-hotkey", true).inspect_err(|_| DISPATCH.store(0, Relaxed))?;
        *guard = Some(Shared {
            users: 1,
            _hook: hook,
            _dispatcher: dispatcher,
        });
    }
    Ok(Hook(()))
}
impl Drop for Hook {
    fn drop(&mut self) {
        // Hold the lifecycle lock until both threads exit.
        let mut guard = MANAGER.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(s) = guard.as_mut() {
            s.users -= 1;
            if s.users == 0 {
                *guard = None;
                DISPATCH.store(0, Relaxed);
                KEYS.store(0, Relaxed);
            }
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn key_mapping_and_mixed_chords() {
        for (vk, bit) in [
            (0xa2, LC),
            (0xa3, RC),
            (0xa4, LA),
            (0xa5, RA),
            (0x5b, LW),
            (0x5c, RW),
            (0x44, D),
            (0x1b, ESC),
        ] {
            assert_eq!(key_bit(vk), bit);
        }
        let (s, _) = transition(0, D, true, false);
        let (s, _) = transition(s, RA, true, false);
        let (s, signals) = transition(s, RC, true, false);
        assert_eq!(signals, 4);
        let (s, signals) = transition(s, RW, true, false);
        assert_eq!(signals, 1);
        let (s, signals) = transition(s, RC, false, false);
        assert_eq!(signals, 2);
        assert_eq!(transition(s, RC, true, false).1, 1 | 4);
    }
    #[test]
    fn control_edges_and_both_sides() {
        let (s, o) = transition(0, LC, true, false);
        assert_eq!(o, 0);
        let (s, o) = transition(s, LW, true, false);
        assert_eq!(o, 1);
        let (s, o) = transition(s, RC, true, false);
        assert_eq!(o, 0);
        let (s, o) = transition(s, LC, false, false);
        assert_eq!(o, 0);
        let (_, o) = transition(s, RC, false, false);
        assert_eq!(o, 2);
    }
    #[test]
    fn win_first_and_both_win_sides() {
        let (s, o) = transition(0, RW, true, false);
        assert_eq!(o, 0);
        let (s, o) = transition(s, RC, true, false);
        assert_eq!(o, 1);
        let (s, o) = transition(s, LW, true, false);
        assert_eq!(o, 0);
        let (s, o) = transition(s, RW, false, false);
        assert_eq!(o, 0);
        let (_, o) = transition(s, LW, false, false);
        assert_eq!(o, 2);
    }
    #[test]
    fn dictate_repeat_and_stop_edges() {
        let (s, _) = transition(0, LC, true, false);
        let (s, _) = transition(s, LA, true, false);
        let (s, o) = transition(s, D, true, false);
        assert_eq!(o, 4);
        assert_eq!(transition(s, D, true, false).1, 0);
        assert_eq!(transition(s, ESC, true, false).1, 0);
        let (s, o) = transition(s, ESC, true, true);
        assert_eq!(o, 8);
        assert_eq!(transition(s, ESC, true, true).1, 0);
        assert_eq!(key_bit(0x41), 0);
    }
}
