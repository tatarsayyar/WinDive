//! A single shared low-level hook. The callback only updates a bitset and posts
//! notifications; application code runs on a different message-pump thread.
use crate::{R, Trigger};
use std::sync::{
    Mutex,
    atomic::{AtomicU32, Ordering},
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
    let mut out = 0;
    if !control(old) && control(new) {
        out |= 1;
    }
    if control(old) && !control(new) {
        out |= 2;
    }
    if !dictate(old) && dictate(new) {
        out |= 4;
    }
    if active && bit == ESC && down && old & ESC == 0 {
        out |= 8;
    }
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
        if k.flags.0 & LLKHF_INJECTED.0 == 0 {
            let bit = key_bit(k.vkCode);
            if bit != 0 {
                let old = KEYS.load(Ordering::Relaxed);
                let (new, signals) = transition(
                    old,
                    bit,
                    matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN),
                    crate::ACTIVE.load(Ordering::Relaxed),
                );
                KEYS.store(new, Ordering::Relaxed);
                if signals != 0 {
                    let _ = unsafe {
                        PostThreadMessageW(
                            DISPATCH.load(Ordering::Relaxed),
                            NOTICE,
                            WPARAM(signals as usize),
                            LPARAM(0),
                        )
                    };
                }
            }
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

struct Shared {
    users: usize,
    hook_id: u32,
    dispatcher_id: u32,
    hook: JoinHandle<()>,
    dispatcher: JoinHandle<()>,
}
pub struct Hook {
    _private: (),
}

// Create the queue before publishing the thread ID, so posts cannot race startup.
fn message_queue() -> MSG {
    let mut msg = MSG::default();
    let _ = unsafe { PeekMessageW(&mut msg, None, 0, 0, PM_NOREMOVE) };
    msg
}
fn quit(id: u32) {
    let _ = unsafe { PostThreadMessageW(id, WM_QUIT, WPARAM(0), LPARAM(0)) };
}
fn dispatch_loop(start: std::sync::mpsc::SyncSender<u32>) {
    let mut msg = message_queue();
    let _ = start.send(unsafe { GetCurrentThreadId() });
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {
        if msg.message == NOTICE {
            let mask = msg.wParam.0;
            if mask & 1 != 0 {
                crate::trigger(Trigger::Press);
            }
            if mask & 2 != 0 {
                crate::trigger(Trigger::Release);
            }
            if mask & 4 != 0 {
                crate::trigger(Trigger::Dictate);
            }
            if mask & 8 != 0 {
                crate::trigger(Trigger::Stop);
            }
        }
    }
}
fn hook_loop(start: std::sync::mpsc::SyncSender<Result<u32, String>>) {
    let mut msg = message_queue();
    let module = unsafe { GetModuleHandleW(windows::core::PCWSTR::null()) }
        .ok()
        .map(|h| HINSTANCE(h.0));
    let Ok(h) = (unsafe { SetWindowsHookExW(WH_KEYBOARD_LL, Some(callback), module, 0) }) else {
        let _ = start.send(Err("keyboard hook installation failed".into()));
        return;
    };
    let _ = start.send(Ok(unsafe { GetCurrentThreadId() }));
    while unsafe { GetMessageW(&mut msg, None, 0, 0) }.0 > 0 {}
    let _ = unsafe { UnhookWindowsHookEx(h) };
}

pub fn install() -> R<Hook> {
    let mut guard = MANAGER.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(shared) = guard.as_mut() {
        shared.users += 1;
        return Ok(Hook { _private: () });
    }
    KEYS.store(0, Ordering::Relaxed);
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let dispatcher = thread::Builder::new()
        .name("windive-hotkey-dispatch".into())
        .spawn(move || dispatch_loop(tx))?;
    let dispatcher_id = match rx.recv() {
        Ok(id) => id,
        Err(e) => {
            let _ = dispatcher.join();
            return Err(e.into());
        }
    };
    DISPATCH.store(dispatcher_id, Ordering::Relaxed);
    let (tx, rx) = std::sync::mpsc::sync_channel(1);
    let hook = match thread::Builder::new()
        .name("windive-hotkey".into())
        .spawn(move || hook_loop(tx))
    {
        Ok(h) => h,
        Err(e) => {
            quit(dispatcher_id);
            let _ = dispatcher.join();
            DISPATCH.store(0, Ordering::Relaxed);
            return Err(e.into());
        }
    };
    let hook_id = match rx.recv() {
        Ok(Ok(id)) => id,
        result => {
            let _ = hook.join();
            quit(dispatcher_id);
            let _ = dispatcher.join();
            DISPATCH.store(0, Ordering::Relaxed);
            return Err(match result {
                Ok(Err(e)) => e,
                _ => "keyboard hook thread exited".into(),
            }
            .into());
        }
    };
    *guard = Some(Shared {
        users: 1,
        hook_id,
        dispatcher_id,
        hook,
        dispatcher,
    });
    Ok(Hook { _private: () })
}
impl Drop for Hook {
    fn drop(&mut self) {
        // Hold the lifecycle lock until both threads exit: an install during
        // Stopping waits and then starts exactly one new hook.
        let mut guard = MANAGER.lock().unwrap_or_else(|e| e.into_inner());
        let Some(s) = guard.as_mut() else { return };
        s.users -= 1;
        if s.users != 0 {
            return;
        }
        let s = guard.take().unwrap();
        quit(s.hook_id);
        let _ = s.hook.join();
        DISPATCH.store(0, Ordering::Relaxed);
        quit(s.dispatcher_id);
        let _ = s.dispatcher.join();
        KEYS.store(0, Ordering::Relaxed);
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
