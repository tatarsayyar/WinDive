//! Input. Background mode: window messages posted to the bound target only
//! (the window under the point, or the target's focused window), checked
//! against the target's pid and start time; the pointer never moves.
//! Drive mode: SendInput records tagged with EVENT_TAG in dwExtraInfo,
//! refused while the user holds a modifier (keys the agent holds aside), kept
//! on the target's window in Private mode; what the agent holds is tracked
//! and released (`keys::drive`, `Input::release_all`).

use std::time::Duration;

use freefall_client_core::backend::Input;
use freefall_client_core::plan::{Held, PlannedEvent};
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::protocol::Mode;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS,
    KEYBDINPUT, MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS, MOUSEINPUT, MapVirtualKeyW, SendInput, VIRTUAL_KEY, VkKeyScanExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GUITHREADINFO, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics, GetWindowThreadProcessId,
    PostMessageW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WindowFromPoint,
};

use super::{monitor, probe};
use crate::background::{self, Msg};
use crate::keys::{self, EXTRA_INFO, Record};
use crate::winlist;

/// Holds what the agent holds down in drive mode, so the modifier guard
/// skips it and `release_all` lets go of it.
#[derive(Default)]
pub struct WinInput {
    held: Held,
    /// The layout the keys in `held` went down with (public #1561).
    held_layout: keys::HeldLayout<HKL>,
}

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("input: {what}: {e}")
}

/// The window is the bound instance's (same pid, same start time).
fn owned_by(h: HWND, target: TargetBinding) -> bool {
    !h.0.is_null() && probe::pid_of(h) == target.pid && probe::start_time(target.pid) == Some(target.start_time)
}

/// The target's control that takes keys: the thread's focus window; when
/// that is null (the app is in the background, so Windows reports no
/// focus), the caret's window, then the thread's active window, then the
/// topmost window. Each candidate must belong to the target.
fn focus_window(target: TargetBinding) -> Result<HWND, String> {
    let windows = probe::windows();
    let top = winlist::paint_order(&windows, target)
        .last()
        .map(|(h, _)| probe::hwnd(*h))
        .ok_or("off_target_window")?;
    // A Store app's input thread is its CoreWindow's, not the frame host's.
    let top = probe::hwnd(probe::owner_of(top).1);
    // SAFETY: plain queries on a window of the target.
    unsafe {
        let thread = GetWindowThreadProcessId(top, None);
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let candidates = if GetGUIThreadInfo(thread, &mut gui).is_ok() {
            [gui.hwndFocus, gui.hwndCaret, gui.hwndActive].map(|h| h.0 as isize)
        } else {
            [0; 3]
        };
        let h = probe::hwnd(winlist::first_window(&candidates, top.0 as isize));
        if !owned_by(h, target) {
            return Err("off_target_window".into());
        }
        Ok(h)
    }
}

fn post(h: HWND, msg: u32, wparam: usize, lparam: isize) -> Result<(), String> {
    // SAFETY: PostMessageW copies the values; the window was checked to be the target's.
    unsafe { PostMessageW(Some(h), msg, WPARAM(wparam), LPARAM(lparam)) }.map_err(err("post"))
}

fn background(events: &[PlannedEvent], target: TargetBinding) -> Result<&'static str, String> {
    let msgs = background::messages(events)?;
    let mut focus: Option<HWND> = None;
    for m in msgs {
        match m {
            Msg::Mouse { msg, x, y, wparam } => {
                let screen = POINT {
                    x: x.floor() as i32,
                    y: y.floor() as i32,
                };
                // SAFETY: plain queries; the result is checked before use.
                let h = unsafe { WindowFromPoint(screen) };
                if !owned_by(h, target) {
                    return Err("off_target_window".into());
                }
                let mut client = screen;
                // SAFETY: valid window and out pointer.
                unsafe {
                    let _ = ScreenToClient(h, &mut client);
                }
                post(h, msg, wparam, background::point_lparam(client.x, client.y))?;
            }
            Msg::Wheel { msg, x, y, delta } => {
                let screen = POINT {
                    x: x.floor() as i32,
                    y: y.floor() as i32,
                };
                // SAFETY: as above.
                let h = unsafe { WindowFromPoint(screen) };
                if !owned_by(h, target) {
                    return Err("off_target_window".into());
                }
                post(
                    h,
                    msg,
                    ((delta as u16) as usize) << 16,
                    background::point_lparam(screen.x, screen.y),
                )?;
            }
            Msg::Key { msg, vk } => {
                let h = match focus {
                    Some(h) => h,
                    None => *focus.insert(focus_window(target)?),
                };
                // SAFETY: a pure mapping call.
                let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) };
                let extended = keys::EXTENDED_VKS.contains(&vk);
                post(h, msg, vk as usize, background::key_lparam(msg, scan, extended))?;
            }
            Msg::Char { unit } => {
                let h = match focus {
                    Some(h) => h,
                    None => *focus.insert(focus_window(target)?),
                };
                post(h, background::WM_CHAR, unit as usize, 1)?;
            }
            Msg::Sleep { ms } => std::thread::sleep(Duration::from_millis(ms)),
        }
    }
    Ok("pid-events")
}

fn input(r: &Record) -> Option<INPUT> {
    Some(match *r {
        Record::Mouse { dx, dy, data, flags } => INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data as u32,
                    dwFlags: MOUSE_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: EXTRA_INFO,
                },
            },
        },
        Record::Key { vk, scan, flags } => INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: scan,
                    dwFlags: KEYBD_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: EXTRA_INFO,
                },
            },
        },
        Record::Sleep { .. } => return None,
    })
}

/// One SendInput call; returns how many records Windows accepted.
fn send(records: &[Record]) -> usize {
    let inputs: Vec<INPUT> = records.iter().filter_map(input).collect();
    if inputs.is_empty() {
        return records.len();
    }
    // SAFETY: a slice of fully initialized INPUT records.
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) as usize }
}

/// The virtual screen and the foreground thread's keyboard layout.
fn screen_and_layout() -> (keys::VirtualScreen, HKL) {
    // SAFETY: system metrics and the foreground thread's layout are plain reads.
    unsafe {
        let screen = [
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        ];
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
        (screen, GetKeyboardLayout(thread))
    }
}

fn layout_fn(layout: HKL) -> impl Fn(char) -> Option<i16> {
    move |c| {
        let mut units = [0u16; 2];
        // SAFETY: VkKeyScanExW is a pure lookup in the layout.
        (c.encode_utf16(&mut units).len() == 1).then(|| unsafe { VkKeyScanExW(units[0], layout) })
    }
}

// Classic Notepad's multiline Edit accepts bursts. Never use them for RichEdit
// (including Windows 11 Notepad), app dialogs, shortcuts or control characters.
fn classic_focus(top: HWND, pid: u32) -> Option<HWND> {
    use windows::Win32::UI::WindowsAndMessaging::GetParent;
    let mut gui = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: thread 0 queries the foreground queue, gui is an initialized out buffer.
    unsafe {
        GetGUIThreadInfo(0, &mut gui).ok()?;
        let edit = gui.hwndFocus;
        (gui.hwndActive == top
            && !edit.is_invalid()
            && probe::pid_of(top) == pid
            && probe::pid_of(edit) == pid
            && GetParent(edit).ok() == Some(top)
            && probe::class_name(edit).eq_ignore_ascii_case("Edit")
            && GetForegroundWindow() == top)
            .then_some(edit)
    }
}

const CLASSIC_PACKET: usize = 12;

fn classic_packets(
    text: &str,
    mut check: impl FnMut() -> Result<(), String>,
    mut post: impl FnMut(&[Record]) -> usize,
) -> Result<(), String> {
    let mut chars = text.chars().peekable();
    while chars.peek().is_some() {
        // Split by Unicode scalar, never between a surrogate pair or a down/up
        // pair. Plain Unicode events do not depend on the screen or layout.
        let text = chars.by_ref().take(CLASSIC_PACKET).collect();
        let batch = keys::records(&[PlannedEvent::Unicode { text }], [0; 4])?;
        check()?;
        let accepted = post(&batch);
        if accepted != batch.len() {
            if accepted < batch.len() && accepted % 2 == 1 {
                // Windows accepted the key down but dropped its matching up.
                post(&batch[accepted..=accepted]);
            }
            // Never replay a partial line through the ordinary input path.
            return Err("input: Windows interrupted typing".into());
        }
        if chars.peek().is_some() {
            std::thread::sleep(Duration::from_millis(1));
        }
    }
    Ok(())
}

// Only length and selection positions are queried. Do not retrieve document text.
fn classic_state(edit: HWND) -> Option<(usize, u32, u32)> {
    use windows::Win32::{
        Foundation::{LPARAM, WPARAM},
        UI::WindowsAndMessaging::{SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_GETTEXTLENGTH},
    };
    let query = |id, w: usize, l: isize| {
        let mut result = 0usize;
        // SAFETY: EM_GETSEL is a system-marshalled Edit message. Output pointers
        // are valid until the synchronous call returns. A hung editor fails closed.
        let ok =
            unsafe { SendMessageTimeoutW(edit, id, WPARAM(w), LPARAM(l), SMTO_ABORTIFHUNG, 70, Some(&mut result)) };
        (ok.0 != 0).then_some(result)
    };
    let mut a = u32::MAX;
    let mut b = u32::MAX;
    query(0xb0, (&mut a as *mut u32) as usize, (&mut b as *mut u32) as isize)?;
    let n = query(WM_GETTEXTLENGTH, 0, 0)?;
    (a <= b && b as usize <= n).then_some((n, a, b))
}
// Only a freshly opened, previously empty document is eligible for exact readback.
fn new_note_matches(edit: HWND, expected: &str) -> bool {
    use windows::Win32::{
        Foundation::{LPARAM, WPARAM},
        UI::WindowsAndMessaging::{SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_GETTEXT},
    };
    let units = expected.encode_utf16().count();
    if units > 65535 {
        return false;
    }
    let mut buf = vec![0u16; units + 2];
    let mut count = 0usize;
    // SAFETY: WM_GETTEXT is system-marshalled and the buffer is sized in UTF-16 units.
    let ok = unsafe {
        SendMessageTimeoutW(
            edit,
            WM_GETTEXT,
            WPARAM(buf.len()),
            LPARAM(buf.as_mut_ptr() as isize),
            SMTO_ABORTIFHUNG,
            60,
            Some(&mut count),
        )
    };
    ok.0 != 0 && count == units && buf[..units].iter().copied().eq(expected.encode_utf16())
}
fn edit_after((n, a, b): (usize, u32, u32), text: &str) -> (usize, u32, u32) {
    let units = text.encode_utf16().count();
    let caret = a.saturating_add(units as u32);
    (n - (b - a) as usize + units, caret, caret)
}
/// Read-only verification for the modern Notepad editor. The caller verifies
/// the Notepad package. Never request its text, change selection or retry input.
pub struct NoteWitness {
    top: HWND,
    edit: HWND,
    pid: u32,
    birth: u64,
    physical: u64,
    expected: (usize, u32, u32),
}

impl NoteWitness {
    fn focused(top: HWND, pid: u32) -> Option<HWND> {
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        // SAFETY: query the current foreground queue and a system-provided class name.
        unsafe {
            GetGUIThreadInfo(0, &mut gui).ok()?;
            let edit = gui.hwndFocus;
            (gui.hwndActive == top
                && GetForegroundWindow() == top
                && !edit.is_invalid()
                && probe::pid_of(top) == pid
                && probe::pid_of(edit) == pid
                && probe::class_name(edit).eq_ignore_ascii_case("RichEditD2DPT"))
            .then_some(edit)
        }
    }

    pub fn before(top: HWND, pid: u32, text: &str) -> Option<Self> {
        if text.is_empty() || text.chars().any(char::is_control) {
            return None;
        }
        let physical = monitor::user_input_count();
        let birth = probe::start_time(pid)?;
        let edit = Self::focused(top, pid)?;
        let state = classic_state(edit)?;
        let expected = edit_after(state, text);
        (physical != u64::MAX && state != expected).then_some(Self {
            top,
            edit,
            pid,
            birth,
            physical,
            expected,
        })
    }

    pub fn confirmed(&self) -> bool {
        let until = std::time::Instant::now() + Duration::from_millis(150);
        let current = || {
            monitor::user_input_count() == self.physical
                && Self::focused(self.top, self.pid) == Some(self.edit)
                && probe::start_time(self.pid) == Some(self.birth)
        };
        while current() {
            let Some(state) = classic_state(self.edit) else { break };
            if state == self.expected {
                return current();
            }
            if std::time::Instant::now() >= until {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        false
    }
}

#[test]
fn verify_classic_length_and_caret() {
    assert_eq!(edit_after((8, 2, 7), "я😀"), (6, 5, 5));
    assert_eq!(edit_after((8, 8, 8), "ветер"), (13, 13, 13));
    assert_eq!(edit_after((3, 0, 3), "кот"), (3, 3, 3));
}
// Ctrl+A goes through SendInput once. Poll only selection offsets, never the
// document's contents. A stale caret is not permission to insert a replacement.
fn select_once(
    send_chord: impl FnOnce() -> Result<(), String>,
    mut observe: impl FnMut() -> Result<(usize, u32, u32), String>,
) -> Result<(), String> {
    let (len, _, _) = observe()?;
    if len == 0 {
        return Err("Блокнот пуст. Выделять нечего.".into());
    }
    send_chord()?;
    let deadline = std::time::Instant::now() + Duration::from_millis(200);
    loop {
        let (current, start, end) = observe()?;
        if current != len {
            return Err("Текст Блокнота изменился во время выделения.".into());
        }
        if start == 0 && end as usize == len {
            return Ok(());
        }
        if std::time::Instant::now() >= deadline {
            return Err("Блокнот не подтвердил выделение.".into());
        }
        std::thread::sleep(Duration::from_millis(4));
    }
}
#[test]
fn select_waits_for_full_range_without_retrying_input() {
    let mut sent = 0;
    let mut states = [(8, 8, 8), (8, 8, 8), (8, 2, 8), (8, 0, 8)].into_iter();
    select_once(
        || {
            sent += 1;
            Ok(())
        },
        || Ok(states.next().unwrap()),
    )
    .unwrap();
    assert_eq!(sent, 1);
    assert!(states.next().is_none());
}
#[test]
fn select_rejects_focus_loss_and_length_changes() {
    for next in [Err("focus".to_string()), Ok((6, 0, 6))] {
        let mut states = [Ok((8, 8, 8)), next].into_iter();
        assert!(select_once(|| Ok(()), || states.next().unwrap()).is_err());
    }
    assert!(select_once(|| panic!("no input"), || Ok((0, 0, 0))).is_err());
}
impl WinInput {
    /// False means this is not classic Notepad and no chord was sent.
    pub fn select_classic_notepad(&mut self, stop: impl Fn() -> bool) -> Result<bool, String> {
        use PlannedEvent::{KeyDown, KeyUp};
        let before = monitor::user_input_count();
        // SAFETY: query only. Do not activate a background document.
        let top = unsafe { GetForegroundWindow() };
        if top.is_invalid() || !probe::class_name(top).eq_ignore_ascii_case("Notepad") {
            return Ok(false);
        }
        let pid = probe::pid_of(top);
        let root = std::env::var_os("SystemRoot").ok_or("Нет пути Windows")?;
        let expected = std::path::PathBuf::from(root).join(r"System32\notepad.exe");
        let start = probe::start_time(pid).ok_or("Не удалось проверить процесс Блокнота.")?;
        if !probe::image_path(pid)
            .ok_or("Нет пути Блокнота.")?
            .eq_ignore_ascii_case(&expected.to_string_lossy())
        {
            return Ok(false);
        }
        let edit = classic_focus(top, pid).ok_or("Поле Блокнота не в фокусе.")?;
        let guard = || {
            unchanged(before)?;
            if stop() || probe::start_time(pid) != Some(start) || classic_focus(top, pid) != Some(edit) {
                return Err::<(), String>("Выделение прервано. Проверьте фокус Блокнота.".into());
            }
            Ok(())
        };
        select_once(
            || {
                guard()?;
                let sent = self.drive(
                    &[
                        KeyDown { key: "ctrl".into() },
                        KeyDown { key: "a".into() },
                        KeyUp { key: "a".into() },
                        KeyUp { key: "ctrl".into() },
                    ],
                    None,
                );
                let released = self.release_all();
                sent?;
                released?;
                Ok(())
            },
            || {
                guard()?;
                let state = classic_state(edit).ok_or("Не удалось проверить выделение в Блокноте.")?;
                guard()?;
                Ok(state)
            },
        )?;
        Ok(true)
    }

    /// Opt-in for bounded Live utterances in a verified UIA edit. Freefall Drive
    /// keeps its original per-character pacing. Never resend a partial packet.
    pub fn type_verified_phrase(&self, text: &str, valid: impl Fn() -> bool) -> Result<(), String> {
        if !self.held.is_empty() || text.is_empty() || text.chars().count() > 96 || text.chars().any(char::is_control) {
            return Err("Нет безопасного ввода для этой фразы".into());
        }
        let before = monitor::user_input_count();
        classic_packets(
            text,
            || {
                if !valid() || before == u64::MAX || monitor::user_input_count() != before {
                    return Err("Ввод прерван. Проверьте поле.".into());
                }
                // SAFETY: only query modifier state before each packet.
                keys::modifier_guard(&|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0, &[])
            },
            send,
        )
    }

    /// Opt-in only for WinDive. Ok(false) means no input has been attempted,
    /// and the caller should use the regular character-paced path.
    pub fn type_classic_notepad(&self, text: &str, stop: impl Fn() -> bool) -> Result<bool, String> {
        self.send_note(text, None, stop)
    }
    pub fn type_new_note(&self, text: &str, top: HWND, stop: impl Fn() -> bool) -> Result<bool, String> {
        // A window may be foreground before its child edit has keyboard focus.
        // Retry only when the callee guarantees that zero events were posted.
        let started = std::time::Instant::now();
        let initial = monitor::user_input_count();
        while started.elapsed() < Duration::from_millis(330) {
            if stop() || initial != monitor::user_input_count() || unsafe { GetForegroundWindow() } != top {
                return Err("Сменилось активное окно. Текст не отправлен.".into());
            }
            if self.send_note(text, Some(top), &stop)? {
                return Ok(true);
            }
            std::thread::sleep(Duration::from_millis(8));
        }
        Err("Блокнот открылся, но поле ввода не получило фокус.".into())
    }
    fn send_note(&self, text: &str, required: Option<HWND>, stop: impl Fn() -> bool) -> Result<bool, String> {
        if !self.held.is_empty() || text.is_empty() || text.chars().any(char::is_control) {
            return Ok(false);
        }
        let before = monitor::user_input_count();
        // SAFETY: read the current foreground window without changing focus.
        let top = unsafe { GetForegroundWindow() };
        if top.is_invalid() || !probe::class_name(top).eq_ignore_ascii_case("Notepad") {
            return Ok(false);
        }
        let pid = probe::pid_of(top);
        let Some(edit) = classic_focus(top, pid) else {
            return Ok(false);
        };
        let Some(start) = probe::start_time(pid) else {
            return Ok(false);
        };
        let Some(root) = std::env::var_os("SystemRoot") else {
            return Ok(false);
        };
        let expected = std::path::PathBuf::from(root).join(r"System32\notepad.exe");
        if !probe::image_path(pid).is_some_and(|p| p.eq_ignore_ascii_case(&expected.to_string_lossy())) {
            return Ok(false);
        }
        let original = classic_state(edit).ok_or("Блокнот не готов к вводу. Проверьте курсор.")?;
        if required.is_some_and(|h| h != top || original.0 != 0) {
            return Err("Нужен новый пустой Блокнот.".into());
        }
        let expected = edit_after(original, text);
        classic_packets(
            text,
            || {
                if stop() || before == u64::MAX || monitor::user_input_count() != before {
                    return Err("interrupted: typing cancelled".into());
                }
                // SAFETY: GetAsyncKeyState only reads modifier state.
                keys::modifier_guard(&|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0, &[])?;
                if probe::start_time(pid) != Some(start) || classic_focus(top, pid) != Some(edit) {
                    return Err("off_target_window: Notepad focus changed".into());
                }
                Ok(())
            },
            send,
        )?;
        // Input is asynchronous. Never repeat a possibly partial insertion.
        let deadline = std::time::Instant::now() + Duration::from_millis(380);
        loop {
            if classic_focus(top, pid) != Some(edit) || probe::start_time(pid) != Some(start) {
                return Err("Фокус изменился. Проверьте текст в Блокноте.".into());
            }
            if if required.is_some() {
                new_note_matches(edit, text)
            } else {
                classic_state(edit).is_some_and(|actual| actual == expected)
            } {
                return Ok(true);
            }
            if stop() || std::time::Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        Err("Блокнот не подтвердил ввод. Проверьте текст перед повтором.".into())
    }
}

#[test]
fn classic_packet_keeps_unicode_scalars_together() {
    let text = "я".repeat(CLASSIC_PACKET - 1) + "😀тест";
    let mut packets = Vec::new();
    classic_packets(
        &text,
        || Ok(()),
        |batch| {
            packets.push(batch.to_vec());
            batch.len()
        },
    )
    .unwrap();
    assert_eq!(packets.len(), 2);
    assert_eq!(packets[0].len(), 2 * (CLASSIC_PACKET + 1));
    assert_eq!(
        packets.concat(),
        keys::records(&[PlannedEvent::Unicode { text }], [0; 4]).unwrap()
    );
}

#[test]
fn classic_packet_stops_before_next_send() {
    let mut checks = 0;
    let mut calls = 0;
    let result = classic_packets(
        &"к".repeat(CLASSIC_PACKET + 1),
        || {
            checks += 1;
            if checks == 1 {
                Ok(())
            } else {
                Err("focus changed".into())
            }
        },
        |batch| {
            calls += 1;
            batch.len()
        },
    );
    assert!(result.is_err());
    assert_eq!(calls, 1);
}

#[test]
fn classic_partial_send_only_releases_dangling_key() {
    let mut sends = Vec::new();
    assert!(
        classic_packets(
            "пример",
            || Ok(()),
            |batch| {
                sends.push(batch.to_vec());
                1
            }
        )
        .is_err()
    );
    assert_eq!(sends.len(), 2);
    assert_eq!(sends[1], sends[0][1..2]);
}

impl WinInput {
    fn drive(&mut self, events: &[PlannedEvent], target: Option<TargetBinding>) -> Result<&'static str, String> {
        self.drive_with(events,target,send)
    }

    /// Use the same tagged, guarded input path as regular movement, but ask
    /// Windows to deliver each WM_MOUSEMOVE separately during a pen stroke.
    pub fn pencil_move(&mut self, x: i32, y: i32) -> Result<(), String> {
        let motion = PlannedEvent::MouseMove {x: x as f64, y: y as f64};
        self.drive_with(&[motion], None, |records| {
            let mut precise = records.to_vec();
            for r in &mut precise {
                if let Record::Mouse { flags, .. } = r {
                    *flags |= windows::Win32::UI::Input::KeyboardAndMouse::MOUSEEVENTF_MOVE_NOCOALESCE.0;
                }
            }
            send(&precise)
        }).map(|_| ())
    }

    fn drive_with(&mut self, events: &[PlannedEvent], target: Option<TargetBinding>,
        mut dispatch: impl FnMut(&[Record]) -> usize) -> Result<&'static str, String> {
        // SAFETY: GetAsyncKeyState only reads key state.
        keys::modifier_guard(
            &|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0,
            &keys::held_vks(&self.held),
        )?;
        if let Some(target) = target {
            // Private mode: the pointer and the keys stay on the bound app,
            // as in background mode. Checked before anything is sent.
            let mut cursor = POINT::default();
            // SAFETY: plain reads; results are checked before use.
            let (cursor, front) = unsafe {
                let _ = GetCursorPos(&mut cursor);
                (cursor, GetForegroundWindow())
            };
            let on_target = |x: f64, y: f64| {
                // SAFETY: a plain query; the window is checked against the target.
                owned_by(
                    unsafe {
                        WindowFromPoint(POINT {
                            x: x.floor() as i32,
                            y: y.floor() as i32,
                        })
                    },
                    target,
                )
            };
            keys::require_on_target(
                events,
                (cursor.x as f64, cursor.y as f64),
                &on_target,
                owned_by(front, target),
            )?;
        }
        let (screen, front_layout) = screen_and_layout();
        let layout = self.held_layout.for_batch(front_layout);
        // Checked again before each typed character after the first (#939
        // review): Esc, a takeover, a held modifier or another window in
        // front stops the line within one pause.
        let user_input = monitor::user_input_count;
        // SAFETY: GetAsyncKeyState only reads key state.
        let modifiers =
            |held: &Held| keys::modifier_guard(&|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0, &keys::held_vks(held));
        // SAFETY: a plain read.
        let front = || unsafe { GetForegroundWindow() }.0 as isize;
        let on_target = |w: isize| target.is_none_or(|t| owned_by(HWND(w as *mut _), t));
        let mut watch = keys::TypingWatch::new(&user_input, &modifiers, &front, &on_target);
        let driven = keys::drive(
            events,
            screen,
            &layout_fn(layout),
            &mut self.held,
            &mut dispatch,
            &mut |ms| std::thread::sleep(Duration::from_millis(ms)),
            &mut |ms, held| {
                std::thread::sleep(Duration::from_millis(ms));
                watch.check(held)
            },
        );
        self.held_layout.after_batch(&self.held, layout);
        driven?;
        Ok("hid-events")
    }
}

type Applications = std::collections::BTreeMap<String, String>;
static APPS: std::sync::OnceLock<Applications> = std::sync::OnceLock::new();

pub fn set_apps(apps: Applications) {
    let _ = APPS.set(apps);
}

/// Trusted fallback while a slow Start Menu shortcut is still being indexed.
/// No PATH search and no arguments or file names supplied by the caller.
pub fn system_apps() -> &'static Applications {
    static SYSTEM: std::sync::OnceLock<Applications> = std::sync::OnceLock::new();
    SYSTEM.get_or_init(|| {
        let mut apps = Applications::new();
        if let Some(root) = std::env::var_os("SystemRoot") {
            for (aliases, rel) in [
                (&["notepad", "блокнот"][..], r"System32\notepad.exe"),
                (&["calc", "калькулятор"][..], r"System32\calc.exe"),
                (&["mspaint", "рисование", "paint"][..], r"System32\mspaint.exe"),
                (&["explorer", "проводник"][..], r"explorer.exe"),
            ] {
                let p = std::path::PathBuf::from(&root).join(rel);
                if p.is_absolute() && p.is_file() {
                    for &alias in aliases {
                        apps.insert(alias.to_owned(), p.display().to_string());
                    }
                }
            }
        }
        apps
    })
}

fn lookup<'a>(apps: &'a Applications, name: &str) -> Result<(&'a str, &'a str), String> {
    let key = name.trim().to_lowercase();
    let key = key.strip_suffix(".exe").unwrap_or(&key);
    if key.is_empty() || key.contains(['/', '\\', ':', '"']) || key.chars().any(char::is_control) {
        return Err("bad_command: expected an application name".into());
    }
    let (label, path) = apps
        .get_key_value(key)
        // The same Windows accessory can be registered under both its
        // launcher and the actual executable, making the menu name ambiguous.
        .or_else(|| apps.get_key_value(accessory(key)?))
        .ok_or("open_not_found: no unambiguous Windows application")?;
    Ok((label, path))
}

fn accessory(name: &str) -> Option<&'static str> {
    match name {
        "notepad" | "блокнот" => Some("notepad"),
        "calculator" | "калькулятор" | "calc" | "win32calc" | "calculatorapp" => Some("calc"),
        "paint" | "рисование" | "mspaint" => Some("mspaint"),
        "explorer" | "проводник" | "file explorer" => Some("explorer"),
        "word" | "ворд" | "winword" | "microsoft word" => Some("winword"),
        "excel" | "эксель" | "microsoft excel" => Some("excel"),
        "powerpoint" | "powerpnt" | "microsoft powerpoint" => Some("powerpnt"),
        "chrome" | "хром" | "гугл" | "гугл хром" | "google" | "google chrome" => Some("chrome"),
        "edge" | "эдж" | "msedge" | "microsoft edge" => Some("msedge"),
        "firefox" | "фаерфокс" | "mozilla firefox" => Some("firefox"),
        "yandex" | "яндекс" | "яндекс браузер" => Some("browser"),
        "code" | "vscode" | "vs code" | "visual studio code" => Some("code"),
        "telegram" | "телеграм" | "телеграмм" => Some("telegram"),
        _ => None,
    }
}

fn app_matches(key: &str, path: Option<&str>, image: &str) -> bool {
    let Some(stem) = std::path::Path::new(image).file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let stem = stem.to_lowercase();
    if let Some(path) = path {
        if image.to_lowercase() == path.to_lowercase() {
            return true;
        }
        // AppX processes live in a package directory with a version and
        // architecture between the package name and its publisher id.
        if let Some((family, _)) = path.strip_prefix("appx:").and_then(|id| id.split_once('!'))
            && let Some((package, publisher)) = family.to_lowercase().rsplit_once('_')
            && image
                .to_lowercase()
                .split('\\')
                .any(|part| part.starts_with(&format!("{package}_")) && part.ends_with(&format!("_{publisher}")))
        {
            return true;
        }
    }
    // Windows Server calc.exe forwards to win32calc.exe, while client
    // editions may host CalculatorApp inside an ApplicationFrameWindow.
    stem == key || accessory(key).is_some_and(|alias| accessory(&stem) == Some(alias))
}

fn unchanged(before: u64) -> Result<(), String> {
    if before == u64::MAX || monitor::user_input_count() != before {
        return Err("interrupted: user input during app change".into());
    }
    Ok(())
}

fn wait_window(before: u64, ms: u64, ready: impl Fn() -> bool) -> Result<(), String> {
    let deadline = std::time::Instant::now() + Duration::from_millis(ms);
    while !ready() && std::time::Instant::now() < deadline {
        unchanged(before)?;
        std::thread::sleep(Duration::from_millis(10));
    }
    unchanged(before)
}

/// Reliably bring a top-level window to the foreground without risking a
/// cross-process hung-window deadlock or corrupting modifier key states.
pub fn activate_window(h: HWND) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{
        ASFW_ANY, AllowSetForegroundWindow, BringWindowToTop, IsHungAppWindow, IsIconic, SW_RESTORE,
        SetForegroundWindow, ShowWindowAsync,
    };
    // SAFETY: standard Win32 foreground activation; never attaches to a hung
    // thread or double-attaches both foreground and target input queues.
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
        }
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let _ = BringWindowToTop(h);
        if SetForegroundWindow(h).as_bool() && GetForegroundWindow() == h {
            return;
        }
        let fg = GetForegroundWindow();
        if fg.is_invalid() || fg == h || IsHungAppWindow(fg).as_bool() || IsHungAppWindow(h).as_bool() {
            return;
        }
        let fg_tid = GetWindowThreadProcessId(fg, None);
        let cur_tid = GetCurrentThreadId();
        let attach_fg = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let _ = BringWindowToTop(h);
        let _ = SetForegroundWindow(h);
        if attach_fg {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
    }
}

fn focus(name: &str, path: Option<&str>) -> Result<String, String> {
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, SW_RESTORE, ShowWindowAsync};
    let key = name.trim().to_lowercase();
    let key = key.strip_suffix(".exe").unwrap_or(&key);
    let mut exact = vec![];
    let mut titled = vec![];
    let input_before = monitor::user_input_count();
    let mut order = Vec::new();
    let current_fg = unsafe { GetForegroundWindow() }.0 as isize;
    for w in probe::raw_windows()
        .into_iter()
        .filter(|w| w.visible && !w.cloaked && !w.tool)
    {
        let (pid, _) = winlist::owner(&w);
        if w.on_screen() && !matches!(w.class.as_str(), "Shell_TrayWnd" | "Progman" | "WorkerW") {
            order.push(w.hwnd);
        }
        let Some(image) = probe::image_path(pid) else { continue };
        let Some(stem) = std::path::Path::new(&image).file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if app_matches(key, path, &image) {
            exact.push((w, pid, stem.to_owned()));
        } else if key.chars().count() >= 3 {
            let title = probe::window_title(probe::hwnd(w.hwnd)).to_lowercase();
            if title.contains(key) {
                titled.push((w, pid, stem.to_owned()));
            }
        }
    }
    let mut matches = if !exact.is_empty() { exact } else { titled };
    if matches.is_empty() {
        return Err("open_not_found: select the intended window visually".into());
    }
    // Prefer the topmost matching window (switching away from an already-focused
    // duplicate if another matching window exists, otherwise activating the topmost).
    let chosen_idx = if matches.len() > 1 {
        matches.iter().position(|(w, _, _)| w.hwnd != current_fg).unwrap_or(0)
    } else {
        0
    };
    let (w, pid, stem) = matches.remove(chosen_idx);
    let h = probe::hwnd(w.hwnd);
    let same_window = || probe::pid_of(h) == w.pid && probe::owner_of(h).0 == pid;
    unchanged(input_before)?;
    if !same_window() {
        return Err("window changed".into());
    }
    // SAFETY: the window was enumerated on this desktop and its process checked.
    unsafe {
        if w.iconic {
            let _ = ShowWindowAsync(h, SW_RESTORE);
            wait_window(input_before, 150, || !IsIconic(h).as_bool())?;
            if !same_window() {
                return Err("window changed".into());
            }
        }
        unchanged(input_before)?;
        let before = GetForegroundWindow();
        if before == h {
            return Ok(stem);
        }
        activate_window(h);
        wait_window(input_before, 200, || GetForegroundWindow() == h)?;
        if GetForegroundWindow() != h
            && GetForegroundWindow() == before
            // Non-activating topmost overlays (e.g. Live) can precede the
            // foreground window. They are not the start of the Alt+Tab pair.
            && order.windows(2).any(|pair| pair == [before.0 as isize, w.hwnd])
            && same_window()
        {
            unchanged(input_before)?;
            // Fallback for locked foreground when target is the adjacent Z-order window.
            use PlannedEvent::{KeyDown, KeyUp};
            let mut input = WinInput::default();
            let switch = input.drive(
                &[
                    KeyDown { key: "alt".into() },
                    KeyDown { key: "tab".into() },
                    KeyUp { key: "tab".into() },
                    KeyUp { key: "alt".into() },
                ],
                None,
            );
            let _ = input.release_all();
            switch?;
            wait_window(input_before, 350, || GetForegroundWindow() == h)?;
        }
        unchanged(input_before)?;
        if GetForegroundWindow() != h || !same_window() {
            return Err("focus change refused".into());
        }
    }
    Ok(stem)
}

#[test]
fn server_and_store_launchers_have_distinct_process_names() {
    let apps = Applications::from([("calc".into(), "calc.exe".into())]);
    assert_eq!(lookup(&apps, "Calculator").unwrap().1, "calc.exe");
    assert!(app_matches(
        "calculator",
        Some("calc.exe"),
        r"C:\Windows\System32\win32calc.exe"
    ));
    assert!(app_matches("калькулятор", None, "CalculatorApp.exe"));
    assert!(app_matches("paint", None, "mspaint.exe"));
    assert!(!app_matches("calculator", None, "MyCalculator.exe"));
    assert!(!app_matches("paint", None, "PaintDotNet.exe"));
    assert!(app_matches(
        "example",
        Some("appx:Example.Family_abc!App"),
        r"C:\Apps\Example.Family_1.0_x64__abc\Host.exe"
    ));
}

#[test]
fn native_names_are_exact_and_cannot_supply_arguments() {
    let apps = Applications::from([
        ("блокнот".into(), "notepad.exe".into()),
        ("paint".into(), "mspaint.exe".into()),
    ]);
    assert_eq!(lookup(&apps, "Блокнот").unwrap().1, "notepad.exe");
    assert_eq!(lookup(&apps, "Paint.exe").unwrap().1, "mspaint.exe");
    for arg in ["paint /m", "cmd", "C:\\paint", "https://example.com", "paint\"wait 2"] {
        assert!(lookup(&apps, arg).is_err());
    }
}

// RDP reconnects can shrink the desktop while Notepad remembers its previous
// placement. Never touch a pre-existing editor or accept a hidden one as ready.
fn note_on_screen(h: HWND, pid: u32, restore: bool) -> bool {
    use windows::Win32::Graphics::Gdi::{
        GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromWindow,
    };
    use windows::Win32::UI::WindowsAndMessaging::{
        IsIconic, IsWindowVisible, SW_RESTORE, SWP_ASYNCWINDOWPOS, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER,
        SetWindowPos, ShowWindowAsync,
    };
    if probe::pid_of(h) != pid || !probe::class_name(h).eq_ignore_ascii_case("Notepad") {
        return false;
    }
    // SAFETY: only the new child can be repositioned, and only if completely
    // outside the current monitors. Wait for the next poll to verify the move.
    unsafe {
        if !IsWindowVisible(h).as_bool() {
            return false;
        }
        if IsIconic(h).as_bool() {
            if restore {
                let _ = ShowWindowAsync(h, SW_RESTORE);
            }
            return false;
        }
        if !MonitorFromWindow(h, MONITOR_DEFAULTTONULL).0.is_null() {
            return true;
        }
        if restore {
            let mut info = MONITORINFO {
                cbSize: size_of::<MONITORINFO>() as u32,
                ..Default::default()
            };
            if GetMonitorInfoW(MonitorFromWindow(h, MONITOR_DEFAULTTONEAREST), &mut info).as_bool()
                && probe::pid_of(h) == pid
            {
                let _ = SetWindowPos(
                    h,
                    None,
                    info.rcWork.left + 16,
                    info.rcWork.top + 16,
                    0,
                    0,
                    SWP_ASYNCWINDOWPOS | SWP_NOACTIVATE | SWP_NOSIZE | SWP_NOZORDER,
                );
            }
        }
        false
    }
}

impl Input for WinInput {
    fn open_app(&self, name: &str) -> Result<String, String> {
        use std::process::{Command, Stdio};
        let apps = APPS.get().unwrap_or_else(|| system_apps());
        let name = name.trim();
        if let Some(prefix) = name.get(.."Switch to ".len())
            && prefix.eq_ignore_ascii_case("Switch to ")
        {
            let target = name[prefix.len()..].trim();
            return focus(target, lookup(apps, target).ok().map(|(_, p)| p));
        }
        let (app, target) = lookup(apps, name)?;
        let mut cmd;
        let display;
        if let Some(id) = target.strip_prefix("appx:") {
            if !id.contains('!') || !id.chars().all(|c| c.is_ascii_alphanumeric() || "._-!".contains(c)) {
                return Err("invalid Windows app id".into());
            }
            let root = std::env::var_os("SystemRoot").ok_or("missing Windows directory")?;
            cmd = Command::new(std::path::PathBuf::from(root).join("explorer.exe"));
            cmd.arg(format!(r"shell:AppsFolder\{id}"));
            display = app.to_owned();
        } else {
            let path = std::path::Path::new(target);
            if !path.is_absolute()
                || target.starts_with(r"\\")
                || !target.to_lowercase().ends_with(".exe")
                || !path.is_file()
            {
                return Err("open_not_found: local executable not found".into());
            }
            display = path.file_stem().unwrap().to_string_lossy().into_owned();
            cmd = Command::new(path);
            cmd.current_dir(path.parent().unwrap());
            match display.to_ascii_lowercase().as_str() {
                "excel" => {
                    cmd.arg("/x");
                }
                "winword" => {
                    cmd.arg("/w");
                }
                _ => {}
            }
        }
        use windows::Win32::Foundation::{HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};
        use windows::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
        // Applications outlive the session. Keep the owner and output pipes private.
        for stream in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: change inheritance only on this client's own standard handles.
            unsafe {
                if let Ok(h) = GetStdHandle(stream)
                    && !h.is_invalid()
                {
                    SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)).map_err(err("protect pipes"))?;
                }
            }
        }
        for (key, _) in std::env::vars_os() {
            let k = key.to_string_lossy().to_ascii_uppercase();
            if k.ends_with("_API_KEY") || k.starts_with("FREEFALL_") {
                cmd.env_remove(key);
            }
        }
        // Classic Notepad always creates a new document window. An already
        // foreground editor is not evidence that the requested one is ready.
        let new_note = display.eq_ignore_ascii_case("notepad");
        let input_before = monitor::user_input_count();
        unchanged(input_before)?;
        let mut child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("open {app}: {e}"))?;
        // A successful spawn may just have started a launcher or forwarded to an
        // already-running browser/app instance. Poll briskly (20 ms), and if the
        // target window exists behind the foreground, activate it cleanly.
        let mut last = HWND::default();
        for tick in 0..300 {
            std::thread::sleep(Duration::from_millis(if new_note { 10 } else { 20 }));
            unchanged(input_before)?;
            // SAFETY: only querying foreground identity.
            let h = unsafe { GetForegroundWindow() };
            if new_note && child.try_wait().ok().flatten().is_none() {
                // A null foreground is normal during RDP focus transitions.
                // Handle it here too, never fall through to an unrelated editor.
                let pid = child.id();
                let retry = tick % 4 == 2;
                if !h.is_invalid() && probe::pid_of(h) == pid {
                    // Windows 11 Notepad can use RichEdit rather than a classic
                    // Edit. Opening only requires a stable visible child window.
                    // type_new_note still independently requires an empty Edit.
                    if note_on_screen(h, pid, retry) && (classic_focus(h, pid).is_some() || tick >= 24 && last == h) {
                        unchanged(input_before)?;
                        return Ok(display);
                    }
                    last = h;
                } else if retry
                    && let Some(w) = probe::raw_windows().into_iter().find(|w| {
                        w.pid == pid && w.visible && !w.cloaked && !w.tool && w.class.eq_ignore_ascii_case("Notepad")
                    })
                {
                    unchanged(input_before)?;
                    let target = probe::hwnd(w.hwnd);
                    if note_on_screen(target, pid, true) {
                        activate_window(target);
                    }
                }
                continue;
            }
            if !h.0.is_null() {
                let pid = probe::owner_of(h).0;
                if !new_note && pid == child.id() {
                    return Ok(display);
                }
                if h == last && probe::image_path(pid).is_some_and(|image| app_matches(app, Some(target), &image)) {
                    return Ok(display);
                }
                last = h;
            }
            // Browsers (Chrome/Edge) and single-instance apps often open behind
            // or reuse an existing window without stealing Windows foreground lock.
            if tick >= 12 && tick % 12 == 0 {
                if let Some(existing) = probe::raw_windows()
                    .into_iter()
                    .filter(|w| w.visible && !w.cloaked && !w.tool)
                    .find(|w| {
                        let (pid, _) = winlist::owner(w);
                        probe::image_path(pid).is_some_and(|image| app_matches(app, Some(target), &image))
                    })
                {
                    activate_window(probe::hwnd(existing.hwnd));
                }
            }
        }
        Err("app started but focus unverified: inspect the screen before typing; do not launch again".into())
    }

    fn name(&self) -> &'static str {
        "win32"
    }

    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        match mode {
            Mode::Background => background(events, target.ok_or("no_target_app")?),
            Mode::Drive => self.drive(events, target),
            Mode::DryRun | Mode::Guide => Err("bad_command: nothing is posted in this mode".into()),
        }
    }

    fn held(&self) -> Vec<String> {
        self.held.names()
    }

    fn release_all(&mut self) -> Result<Vec<String>, String> {
        self.release_with(keys::release_records)
    }

    fn let_go(&mut self) -> Result<Vec<String>, String> {
        self.release_with(keys::let_go_records)
    }
}

type Records = fn(&Held, keys::VirtualScreen, &dyn Fn(char) -> Option<i16>) -> Vec<keys::Record>;

impl WinInput {
    fn release_with(&mut self, records_for: Records) -> Result<Vec<String>, String> {
        if self.held.is_empty() {
            return Ok(Vec::new());
        }
        let names = self.held.names();
        let (screen, front_layout) = screen_and_layout();
        let layout = self.held_layout.for_release(front_layout);
        let records = records_for(&self.held, screen, &layout_fn(layout));
        // Forget them either way: retrying a blocked release would only repeat.
        self.held.clear();
        if send(&records) < records.len() {
            return Err(format!("input: Windows blocked releasing {}", names.join(", ")));
        }
        Ok(names)
    }
}
