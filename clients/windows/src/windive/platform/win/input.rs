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
    /// One third of a standard wheel notch. Guard against inactive-window
    /// scrolling and foreign input even between consecutive wheel frames.
    pub fn wheel_frame(&mut self, owner: isize, physical: u64, sign: i64) -> Result<(), String> {
        if !matches!(sign, -1 | 1) { return Err("Прокрутка вне диапазона".into()); }
        let mut p = windows::Win32::Foundation::POINT::default();
        // SAFETY: no window is activated here. The host under the pointer
        // must belong to the foreground root on each individual dispatch.
        unsafe {
            GetCursorPos(&mut p).map_err(|_| "Нет позиции курсора")?;
            let front = GetForegroundWindow();
            if front.is_invalid() || front.0 as isize != owner || GetAncestor(WindowFromPoint(p), GA_ROOT) != front {
                return Err("Курсор вне активного окна".into());
            }
        }
        unchanged(physical)?;
        self.post(&[PlannedEvent::Scroll { dx: 0, dy: sign }])
    }

    pub fn pencil_move(&mut self, x: i32, y: i32) -> Result<(), String> {
        let before = monitor::user_input_count();
        self.post(&[PlannedEvent::MouseMove {
            x: x.into(),
            y: y.into(),
        }])?;
        monitor::settle_move(before)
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
        // Bare single-letter hotkeys (e.g. `r`, `b`, `d`) on non-English layouts
        // (such as Russian `РУС`) translate VK_* into Cyrillic and break canvas/CAD tools.
        let bare_ascii_letter = self.held.is_empty()
            && matches!(
                batch,
                [PlannedEvent::KeyDown { key: a }, PlannedEvent::KeyUp { key: b }]
                    if a == b && a.len() == 1 && a.as_bytes()[0].is_ascii_alphabetic()
            );
        if bare_ascii_letter {
            let fg_tid = unsafe { GetWindowThreadProcessId(owner, None) };
            let primary_lang = unsafe { GetKeyboardLayout(fg_tid).0 as usize & 0x3ff };
            if primary_lang != 0x09 {
                if let PlannedEvent::KeyDown { key } = &batch[0] {
                    let ch = key.as_bytes()[0] as u16;
                    pending.push(Record::Character(ch, true));
                    pending.push(Record::Character(ch, false));
                }
            }
        }
        if pending.is_empty() {
            for op in batch {
                if matches!(op, PlannedEvent::Unicode { .. }) {
                    // All real text goes through the focused-field witness. A raw
                    // planned event must never bypass password and focus checks.
                    return Err("Требуется проверка поля ввода.".into());
                }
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
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        if IsIconic(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
            SwitchToThisWindow(h, true);
            std::thread::sleep(Duration::from_millis(45));
        }
        if GetForegroundWindow() == h || SetForegroundWindow(h).as_bool() {
            return;
        }
        SwitchToThisWindow(h, true);
        if GetForegroundWindow() == h {
            return;
        }
        let us = windows::Win32::System::Threading::GetCurrentThreadId();
        let fg = GetWindowThreadProcessId(GetForegroundWindow(), None);
        let tgt = GetWindowThreadProcessId(h, None);
        let a_fg = fg != 0 && fg != us && windows::Win32::System::Threading::AttachThreadInput(us, fg, true).as_bool();
        let a_tgt = tgt != 0 && tgt != us && tgt != fg && windows::Win32::System::Threading::AttachThreadInput(us, tgt, true).as_bool();
        let _ = BringWindowToTop(h);
        let _ = SetForegroundWindow(h);
        if a_tgt {
            let _ = windows::Win32::System::Threading::AttachThreadInput(us, tgt, false);
        }
        if a_fg {
            let _ = windows::Win32::System::Threading::AttachThreadInput(us, fg, false);
        }
    }
}
type Applications = BTreeMap<String, String>;
static APPS: OnceLock<Applications> = OnceLock::new();
pub fn set_apps(apps: Applications) {
    let _ = APPS.set(apps);
}
fn open(raw: &str) -> Result<String, String> {
    #[cfg(feature="desktop-lab")]
    if crate::lab::bound_pid().is_some() {
        return Err("Запуск приложения за пределами окна проверки запрещён.".into());
    }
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
            p.eq_ignore_ascii_case(path) || crate::apps::target_image(name, &p, || crate::apps::package_family(pid))
        })
    };
    unchanged(before)?;
    // A request for a new document must never bind to an existing note,
    // including the interval before the newly launched window appears.
    let previous = if switch.is_none() && crate::apps::alias(name) == Some("notepad.exe") {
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

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum TypingMode {
    Paced,
    RichEdit,
    VerifiedEdit,
}

#[cfg(test)]
fn classic_packets(
    text: &str,
    check: impl FnMut() -> Result<(), String>,
    post: impl FnMut(&[Record]) -> usize,
) -> Result<(), String> {
    text_packets(text, TypingMode::VerifiedEdit, check, post)
}

#[test]
fn richedit_micro_batches_two_scalars_and_stops_on_invalid() {
    let mut chunks = Vec::new();
    text_packets("Привет, мир!", TypingMode::RichEdit, || Ok(()), |records| {
        chunks.push(records.len());
        records.len()
    }).unwrap();
    // 12 chars -> 6 packets of 2 Unicode scalars (each scalar = down + up = 4 records).
    assert_eq!(chunks, vec![4, 4, 4, 4, 4, 4]);
    let sent = std::cell::Cell::new(0usize);
    let err = text_packets("АБВГДЕЖЗ", TypingMode::RichEdit, || if sent.get() == 0 { Ok(()) } else { Err("changed".into()) }, |r| {
        sent.set(sent.get() + 1);
        r.len()
    });
    assert!(err.is_err() && sent.get() == 1);
}

fn text_packets(
    text: &str,
    mode: TypingMode,
    mut check: impl FnMut() -> Result<(), String>,
    mut post: impl FnMut(&[Record]) -> usize,
) -> Result<(), String> {
    let (size, gap) = match mode {
        TypingMode::Paced => (1, Duration::from_millis(15)),
        TypingMode::RichEdit => (2, Duration::from_millis(4)),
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
    pub fn type_dictation(&self, text: &str, mode: TypingMode, valid: impl Fn() -> bool) -> Result<(), String> {
        if !self.held.is_empty() || text.is_empty() || text.chars().any(char::is_control) {
            return Err("Нет безопасного ввода для этой фразы".into());
        }
        text_packets(
            text,
            mode,
            || {
                let start = std::time::Instant::now();
                loop {
                    if !valid() {
                        return Err("Ввод прерван. Проверьте поле.".into());
                    }
                    let ready = keys::modifier_guard(&|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0, &[]);
                    if ready.is_ok() || start.elapsed() >= Duration::from_millis(650) {
                        return ready;
                    }
                    std::thread::sleep(Duration::from_millis(8));
                }
            },
            send,
        )
    }

    /// Safe Voice Undo via exact `VK_BACK` down/up micro-batches (never `Ctrl+Z`).
    /// Stops immediately on focus/input change with `held == 0`.
    pub fn backspace_dictation(&self, count: usize, mode: TypingMode, valid: impl Fn() -> bool) -> Result<(), String> {
        if !self.held.is_empty() || count == 0 || count > 256 {
            return Err("Отмена недоступна.".into());
        }
        backspace_packets(
            count,
            mode,
            || {
                if !valid() {
                    return Err("Отмена прервана. Проверьте поле.".into());
                }
                keys::modifier_guard(&|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0, &[])
            },
            send,
        )
    }

    /// Explicit insertion: no simulated Return, Tab, clipboard or microphone.
    pub fn type_text(&self, text: &str, batch: bool, valid: impl Fn() -> bool) -> Result<(), String> {
        if !self.held.is_empty()
            || text.is_empty()
            || text.len() > 262144
            || text.chars().any(|c| c.is_control() && !matches!(c, '\n' | '\r' | '\t'))
        {
            return Err("Нет безопасного ввода для этой фразы".into());
        }
        let before = monitor::user_input_count();
        text_packets(
            text,
            if batch {
                TypingMode::VerifiedEdit
            } else {
                TypingMode::Paced
            },
            || {
                if !valid() {
                    return Err("Ввод прерван. Проверьте поле.".into());
                }
                unchanged(before)?;
                // SAFETY: only query modifier state before each packet.
                keys::modifier_guard(&|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0, &[])
            },
            send,
        )
    }
}

#[test]
fn backspace_packets_sends_exact_vk_back_pairs_and_stops_on_invalid() {
    let mut sent = Vec::new();
    backspace_packets(5, TypingMode::RichEdit, || Ok(()), |records| {
        sent.push(records.len());
        assert!(records.chunks_exact(2).all(|p| p == [Record::Key(0x08, true), Record::Key(0x08, false)]));
        records.len()
    }).unwrap();
    assert_eq!(sent, vec![4, 4, 2]);
    let calls = std::cell::Cell::new(0usize);
    let err = backspace_packets(6, TypingMode::RichEdit, || if calls.get() == 0 { Ok(()) } else { Err("changed".into()) }, |r| {
        calls.set(calls.get() + 1);
        r.len()
    });
    assert!(err.is_err() && calls.get() == 1);
}

fn backspace_packets(
    count: usize,
    mode: TypingMode,
    mut check: impl FnMut() -> Result<(), String>,
    mut post: impl FnMut(&[Record]) -> usize,
) -> Result<(), String> {
    let (batch_size, delay_ms) = match mode {
        TypingMode::VerifiedEdit => (8, 0),
        TypingMode::RichEdit => (2, 4),
        TypingMode::Paced => (1, 12),
    };
    let mut remaining = count;
    while remaining > 0 {
        let take = remaining.min(batch_size);
        check()?;
        let mut records = Vec::with_capacity(take * 2);
        for _ in 0..take {
            records.push(Record::Key(0x08, true));
            records.push(Record::Key(0x08, false));
        }
        if post(&records) != records.len() {
            return Err("Отмена прервана Windows.".into());
        }
        remaining -= take;
        if delay_ms > 0 && remaining > 0 {
            std::thread::sleep(Duration::from_millis(delay_ms));
        }
    }
    Ok(())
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
            if checks == 3 {
                Err("focus changed".into())
            } else {
                Ok(())
            }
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
    SYSTEM.get_or_init(crate::apps::system_apps)
}
