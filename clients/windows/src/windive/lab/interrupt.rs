//! Explicit integration check. Never inject global keyboard input. Measure
//! decoding → monitor queue → Drive's live arbiter → WinInput release, not
//! physical OS delivery, desktop latency or a person's reaction time.
use super::{bound_pid, drive::Drive};
use freefall_windows::win::{monitor, probe};
use std::{sync::atomic::Ordering::SeqCst, time::Instant};
use windows::{
    Win32::{
        Foundation::{LPARAM, WPARAM},
        UI::WindowsAndMessaging::{
            FindWindowExW, GetForegroundWindow, SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_GETTEXTLENGTH,
        },
    },
    core::{PCWSTR, w},
};

const ABORT: &str = "Interrupt check requires the bound, empty foreground Notepad.";
pub(super) fn check(engine: &mut Drive) -> Result<(), String> {
    let pid = bound_pid().filter(|p| *p != 0).ok_or(ABORT)?;
    let started = probe::start_time(pid).ok_or(ABORT)?;
    if !probe::image_path(pid).is_some_and(|p| p.to_ascii_lowercase().ends_with(r"\notepad.exe")) {
        return Err(ABORT.into());
    }
    let top = unsafe { GetForegroundWindow() };
    if top.is_invalid() || probe::pid_of(top) != pid { return Err(ABORT.into()); }
    let edit = unsafe { FindWindowExW(Some(top), None, w!("Edit"), PCWSTR::null()) }.map_err(|_| ABORT)?;
    let empty = || unsafe {
        let mut len = usize::MAX;
        GetForegroundWindow() == top && probe::pid_of(top) == pid
            && probe::pid_of(edit) == pid && probe::start_time(pid) == Some(started)
            && SendMessageTimeoutW(edit, WM_GETTEXTLENGTH, WPARAM(0), LPARAM(0),
                SMTO_ABORTIFHUNG, 60, Some(&mut len)).0 != 0 && len == 0
    };
    if !empty() || engine.stop.load(SeqCst) { return Err(ABORT.into()); }
    let _motion = monitor::watch_motion();
    engine.check(true)?;
    let mut times = [0u128; 2];
    let mut held = usize::MAX;
    for (i, elapsed) in times.iter_mut().enumerate() {
        let before = monitor::user_input_count();
        if before == u64::MAX || !empty() { return Err(ABORT.into()); }
        let tick = Instant::now();
        monitor::exercise_escape();
        let delivered = monitor::user_input_count() == before + 1;
        let interrupted = engine.check(true).is_err();
        held = engine.release_for_lab()?;
        *elapsed = tick.elapsed().as_micros();
        if !delivered || !interrupted || engine.stop.load(SeqCst) != (i == 1) || held != 0 || !empty() {
            return Err("Esc monitor integration failed".into());
        }
    }
    println!("interrupt source=synthetic_hook_decoder hardware=false first_interrupt_us={} second_stop_us={} held={held} stopped={} empty=true",
        times[0], times[1], engine.stop.load(SeqCst));
    Ok(())
}
