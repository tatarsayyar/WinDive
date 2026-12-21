use super::{monitor, probe};
use crate::platform::{
    backend::Input,
    keys::{self, Record},
    plan::PlannedEvent,
};
use std::{
    collections::BTreeMap,
    path::Path,
    sync::OnceLock,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::HWND,
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};
#[derive(Default)]
pub struct WinInput {
    held: Vec<Record>,
}
fn unchanged(before: u64) -> Result<(), String> {
    if before == u64::MAX || before != monitor::user_input_count() {
        Err("Ввод прерван".into())
    } else {
        Ok(())
    }
}
fn send(events: &[Record]) -> usize {
    let batch = events.iter().copied().map(Record::native).collect::<Vec<_>>();
    unsafe { SendInput(&batch, size_of::<INPUT>() as _) as usize }
}
impl WinInput {
    pub fn held(&self) -> &[Record] {
        &self.held
    }
    fn accepted(&mut self, op: Record) {
        if let Some(release) = op.release() {
            if !self.held.contains(&release) {
                self.held.push(release)
            }
        } else if let Some(index) = self.held.iter().rposition(|&x| x == op) {
            self.held.remove(index);
        }
    }
    pub fn pencil_move(&mut self, x: i32, y: i32) -> Result<(), String> {
        self.post(&[PlannedEvent::MouseMove {
            x: x.into(),
            y: y.into(),
        }])
    }
    fn drive(&mut self, batch: &[PlannedEvent]) -> Result<(), String> {
        let before = monitor::user_input_count();
        let owner = unsafe { GetForegroundWindow() };
        if owner.is_invalid() {
            return Err("Нет активного окна".into());
        }
        let area = unsafe {
            [
                SM_XVIRTUALSCREEN,
                SM_YVIRTUALSCREEN,
                SM_CXVIRTUALSCREEN,
                SM_CYVIRTUALSCREEN,
            ]
            .map(|c| GetSystemMetrics(c))
        };
        let mut pending = Vec::new();
        for op in batch {
            if let PlannedEvent::Unicode { text } = op {
                if !self.held.is_empty() || !pending.is_empty() || text.is_empty() || text.contains('\0') {
                    return Err("Не удалось безопасно ввести текст".into());
                }
                let mut thread = GUITHREADINFO {
                    cbSize: size_of::<GUITHREADINFO>() as _,
                    ..Default::default()
                };
                unsafe { GetGUIThreadInfo(0, &mut thread) }.map_err(|_| "Не удалось проверить курсор")?;
                let original = thread.hwndFocus;
                // Other controls (especially RichEdit) can drop or repeat
                // characters even when SendInput accepts a whole burst.
                text_packets(
                    text,
                    TypingMode::Paced,
                    || {
                        unchanged(before)?;
                        unsafe { GetGUIThreadInfo(0, &mut thread) }.map_err(|_| "Нет фокуса")?;
                        if owner != thread.hwndActive || thread.hwndFocus != original || original.is_invalid() {
                            return Err("Сменилось поле ввода".into());
                        }
                        keys::modifier_guard(&|vk| unsafe { GetAsyncKeyState(i32::from(vk)) } < 0, &[])
                    },
                    send,
                )?;
            } else {
                pending.extend(keys::records(std::slice::from_ref(op), area)?);
            }
        }
        if pending.is_empty() {
            return Ok(());
        }
        let modifiers = self
            .held
            .iter()
            .filter_map(|r| if let Record::Key(v, _) = r { Some(*v) } else { None })
            .collect::<Vec<_>>();
        keys::modifier_guard(&|v| unsafe { GetAsyncKeyState(v.into()) } < 0, &modifiers)?;
        unchanged(before)?;
        if owner != unsafe { GetForegroundWindow() } {
            return Err("Сменилось окно".into());
        }
        let count = send(&pending);
        for op in pending.iter().take(count) {
            self.accepted(*op)
        }
        if count != pending.len() {
            return Err("Windows прервала ввод".into());
        }
        Ok(())
    }
}
impl Input for WinInput {
    fn post(&mut self, batch: &[PlannedEvent]) -> Result<(), String> {
        let result = self.drive(batch);
        if result.is_err() {
            self.release_all()?
        }
        result
    }
    fn release_all(&mut self) -> Result<(), String> {
        self.held.reverse();
        self.held.retain(|record| send(std::slice::from_ref(record)) != 1);
        self.held.reverse();
        if self.held.is_empty() {
            Ok(())
        } else {
            Err("Windows не отпустила ввод".into())
        }
    }
    fn open_app(&self, name: &str) -> Result<String, String> {
        open(name)
    }
}
impl Drop for WinInput {
    fn drop(&mut self) {
        let _ = self.release_all();
    }
}
pub fn activate_window(h: HWND) {
    unsafe {
        if IsIconic(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
        }
        if GetForegroundWindow() == h || SetForegroundWindow(h).as_bool() {
            return;
        }
        let us = windows::Win32::System::Threading::GetCurrentThreadId();
        let other = GetWindowThreadProcessId(GetForegroundWindow(), None);
        if other != 0 && other != us && windows::Win32::System::Threading::AttachThreadInput(us, other, true).as_bool()
        {
            let _ = BringWindowToTop(h);
            let _ = SetForegroundWindow(h);
            let _ = windows::Win32::System::Threading::AttachThreadInput(us, other, false);
        }
    }
}
type Applications = BTreeMap<String, String>;
static APPS: OnceLock<Applications> = OnceLock::new();
pub fn set_apps(apps: Applications) {
    let _ = APPS.set(apps);
}
fn open(raw: &str) -> Result<String, String> {
    use std::process::{Command, Stdio};
    let lower = raw.trim().to_lowercase();
    let switch = lower.strip_prefix("switch to ");
    let name = switch.unwrap_or(&lower).trim();
    if name.is_empty() || name.contains(['/', ':', '\\', '"', '\0']) {
        return Err("Нужно имя программы".into());
    }
    let path = APPS
        .get()
        .and_then(|m| m.get(name))
        .or_else(|| system_apps().get(name))
        .ok_or("Приложение не найдено")?;
    let exe = Path::new(path);
    if !exe.is_absolute() || !exe.is_file() || !exe.extension().is_some_and(|s| s.eq_ignore_ascii_case("exe")) {
        return Err("Не найден исполняемый файл".into());
    }
    let before = monitor::user_input_count();
    let matches = |h: HWND| {
        let pid = probe::owner_of(h).0;
        probe::image_path(pid).is_some_and(|p| {
            p.eq_ignore_ascii_case(path)
                || crate::drive::target_image(crate::drive::accessory_name(name).unwrap_or(name), &p, || {
                    crate::drive::package_family(pid)
                })
        })
    };
    unchanged(before)?;
    // A request for a new document must never bind to an existing note,
    // including the interval before the newly launched window appears.
    let previous = if switch.is_none() && crate::drive::accessory_name(name) == Some("блокнот") {
        probe::raw_windows()
            .into_iter()
            .filter(|w| matches(probe::hwnd(w.hwnd)))
            .map(|w| w.hwnd)
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let matches = |h: HWND| !previous.contains(&(h.0 as isize)) && matches(h);
    let mut child = None;
    if switch.is_none() {
        child = Some(
            Command::new(exe)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .stdout(Stdio::null())
                .spawn()
                .map_err(|_| "Не удалось открыть приложение")?,
        );
    }
    let start = Instant::now();
    let mut activated = None;
    loop {
        unchanged(before)?;
        let current = unsafe { GetForegroundWindow() };
        if matches(current) && unsafe { !IsIconic(current).as_bool() } {
            return Ok(name.to_string());
        }
        let mut visible = probe::raw_windows()
            .into_iter()
            .filter(|w| w.visible && !w.cloaked && !w.tool && w.class != "#32770" && matches(probe::hwnd(w.hwnd)))
            .collect::<Vec<_>>();
        if let Some(ref child) = child
            && visible.iter().any(|w| w.pid == child.id())
        {
            visible.retain(|w| w.pid == child.id());
        }
        if let [win] = visible.as_slice()
            && activated != Some(win.hwnd)
        {
            unchanged(before)?;
            activate_window(probe::hwnd(win.hwnd));
            activated = Some(win.hwnd);
        }
        if start.elapsed().as_millis() > if switch.is_some() { 500 } else { 3000 } {
            return Err("Не удалось подтвердить окно приложения.".into());
        }
        std::thread::sleep(Duration::from_millis(24));
    }
}
#[test]
fn held_only_for_accepted_down_events() {
    let mut desktop = WinInput::default();
    desktop.accepted(Record::Key(17, true));
    desktop.accepted(Record::Key(17, true));
    assert_eq!(desktop.held(), &[Record::Key(17, false)]);
    desktop.accepted(Record::Key(17, false));
    assert!(desktop.held().is_empty());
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

enum TypingMode {
    Paced,
    VerifiedEdit,
}

fn classic_packets(
    text: &str,
    check: impl FnMut() -> Result<(), String>,
    post: impl FnMut(&[Record]) -> usize,
) -> Result<(), String> {
    text_packets(text, TypingMode::VerifiedEdit, check, post)
}

fn text_packets(
    text: &str,
    mode: TypingMode,
    mut check: impl FnMut() -> Result<(), String>,
    mut post: impl FnMut(&[Record]) -> usize,
) -> Result<(), String> {
    let (size, gap) = match mode {
        TypingMode::Paced => (1, Duration::from_millis(15)),
        TypingMode::VerifiedEdit => (CLASSIC_PACKET, Duration::from_millis(1)),
    };
    let mut chars = text.chars().peekable();
    while chars.peek().is_some() {
        // Split by Unicode scalar, never between a surrogate pair or a down/up
        // pair. Plain Unicode events do not depend on the screen or layout.
        let text = chars.by_ref().take(size).collect();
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
            std::thread::sleep(gap);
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
                let sent = self.drive(&[
                    KeyDown { key: "ctrl".into() },
                    KeyDown { key: "a".into() },
                    KeyUp { key: "a".into() },
                    KeyUp { key: "ctrl".into() },
                ]);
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

    /// Bounded utterances in a verified UIA edit. Never resend a partial packet.
    /// Only for a bound, writable hotkey editor. The caller checks the
    /// dictation counter (including Esc, focus takeover and ordinary keys).
    /// Wait out the finishing chord even between packets; never replay text.
    pub fn type_dictation(&self, text: &str, batch: bool, valid: impl Fn() -> bool) -> Result<(), String> {
        if !self.held.is_empty() || text.is_empty() || text.chars().any(char::is_control) {
            return Err("Нет безопасного ввода для этой фразы".into());
        }
        text_packets(text, if batch { TypingMode::VerifiedEdit } else { TypingMode::Paced }, || {
            let start = std::time::Instant::now();
            loop {
                if !valid() { return Err("Ввод прерван. Проверьте поле.".into()); }
                let ready = keys::modifier_guard(&|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0, &[]);
                if ready.is_ok() || start.elapsed() >= Duration::from_millis(650) { return ready; }
                std::thread::sleep(Duration::from_millis(8));
            }
        }, send)
    }

    pub fn type_verified_phrase(&self, text: &str, valid: impl Fn() -> bool) -> Result<(), String> {
        self.type_draft(text, true, valid)
    }
    pub fn type_draft(&self, text: &str, batch: bool, valid: impl Fn() -> bool) -> Result<(), String> {
        if !self.held.is_empty() || text.is_empty() || text.chars().count() > 96 || text.chars().any(char::is_control) {
            return Err("Нет безопасного ввода для этой фразы".into());
        }
        let before = monitor::user_input_count();
        text_packets(
            text,
            if batch { TypingMode::VerifiedEdit } else { TypingMode::Paced },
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
fn paced_typing_checks_before_each_scalar_and_stops_without_replay() {
    let mut packets = Vec::new();
    let mut checks = 0;
    let result = text_packets(
        "я😀x",
        TypingMode::Paced,
        || {
            checks += 1;
            if checks == 3 { Err("focus changed".into()) } else { Ok(()) }
        },
        |batch| {
            packets.push(batch.to_vec());
            batch.len()
        },
    );
    assert_eq!(result, Err("focus changed".into()));
    assert_eq!(checks, 3);
    assert_eq!(packets.iter().map(Vec::len).collect::<Vec<_>>(), [2, 4]);
    assert_eq!(
        packets.concat(),
        keys::records(&[PlannedEvent::Unicode { text: "я😀".into() }], [0; 4]).unwrap()
    );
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
