//! A single shared low-level hook. The callback only updates a bitset and posts
//! notifications; application code runs on a different message-pump thread.
use crate::{R, Trigger};
use std::sync::{
    Mutex,
    atomic::{AtomicU32, Ordering},
};
use std::thread::{self, JoinHandle};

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

#[repr(C)]
struct Kbd {
    vk: u32,
    scan: u32,
    flags: u32,
    time: u32,
    extra: usize,
}
#[repr(C)]
#[derive(Default)]
struct Point {
    x: i32,
    y: i32,
}
#[repr(C)]
#[derive(Default)]
struct Msg {
    hwnd: isize,
    message: u32,
    wparam: usize,
    lparam: isize,
    time: u32,
    pt: Point,
    private: u32,
}
#[link(name = "user32")]
unsafe extern "system" {
    fn SetWindowsHookExW(
        id: i32,
        proc: Option<unsafe extern "system" fn(i32, usize, isize) -> isize>,
        module: isize,
        thread: u32,
    ) -> isize;
    fn UnhookWindowsHookEx(h: isize) -> i32;
    fn CallNextHookEx(h: isize, code: i32, wp: usize, lp: isize) -> isize;
    fn GetMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32) -> i32;
    fn PeekMessageW(msg: *mut Msg, hwnd: isize, min: u32, max: u32, remove: u32) -> i32;
    fn PostThreadMessageW(id: u32, message: u32, wp: usize, lp: isize) -> i32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetCurrentThreadId() -> u32;
    fn GetModuleHandleW(name: *const u16) -> *mut std::ffi::c_void;
}

unsafe extern "system" fn callback(code: i32, wp: usize, lp: isize) -> isize {
    if code == 0 && lp != 0 && matches!(wp, 0x100 | 0x101 | 0x104 | 0x105) {
        let k = unsafe { &*(lp as *const Kbd) };
        // Ignore all injected events, including our own Unicode/navigation input.
        if k.flags & 0x10 == 0 {
            let bit = key_bit(k.vk);
            if bit != 0 {
                let old = KEYS.load(Ordering::Relaxed);
                let (new, signals) = transition(
                    old,
                    bit,
                    matches!(wp, 0x100 | 0x104),
                    crate::ACTIVE.load(Ordering::Relaxed),
                );
                KEYS.store(new, Ordering::Relaxed);
                if signals != 0 {
                    unsafe {
                        PostThreadMessageW(DISPATCH.load(Ordering::Relaxed), NOTICE, signals as usize, 0);
                    }
                }
            }
        }
    }
    unsafe { CallNextHookEx(0, code, wp, lp) }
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

fn dispatch_loop(start: std::sync::mpsc::SyncSender<u32>) {
    let mut msg = Msg::default();
    unsafe {
        PeekMessageW(&mut msg, 0, 0, 0, 0);
    }
    let _ = start.send(unsafe { GetCurrentThreadId() });
    while unsafe { GetMessageW(&mut msg, 0, 0, 0) } > 0 {
        if msg.message == NOTICE {
            let mask = msg.wparam;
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
    let mut msg = Msg::default();
    unsafe {
        PeekMessageW(&mut msg, 0, 0, 0, 0);
    }
    let h = unsafe { SetWindowsHookExW(13, Some(callback), GetModuleHandleW(std::ptr::null()) as isize, 0) };
    if h == 0 {
        let _ = start.send(Err("keyboard hook installation failed".into()));
        return;
    }
    let _ = start.send(Ok(unsafe { GetCurrentThreadId() }));
    while unsafe { GetMessageW(&mut msg, 0, 0, 0) } > 0 {}
    unsafe {
        UnhookWindowsHookEx(h);
    }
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
            unsafe {
                PostThreadMessageW(dispatcher_id, 0x12, 0, 0);
            }
            let _ = dispatcher.join();
            DISPATCH.store(0, Ordering::Relaxed);
            return Err(e.into());
        }
    };
    let hook_id = match rx.recv() {
        Ok(Ok(id)) => id,
        result => {
            let _ = hook.join();
            unsafe {
                PostThreadMessageW(dispatcher_id, 0x12, 0, 0);
            }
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
        unsafe {
            PostThreadMessageW(s.hook_id, 0x12, 0, 0);
        }
        let _ = s.hook.join();
        DISPATCH.store(0, Ordering::Relaxed);
        unsafe {
            PostThreadMessageW(s.dispatcher_id, 0x12, 0, 0);
        }
        let _ = s.dispatcher.join();
        KEYS.store(0, Ordering::Relaxed);
    }
}

#[cfg(test)]
mod tests {
    use super::*;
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
