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
    thread::sleep,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, POINT, WPARAM},
    System::Threading::{AttachThreadInput, GetCurrentThreadId},
    UI::{Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

type Outcome = Result<(), String>;

// Store only owed releases, in press order. A rejected down owes nothing.
#[derive(Default)]
struct Held(Vec<Record>);

impl Held {
    fn accepted(&mut self, op: Record) {
        if let Some(up) = op.release() {
            if !self.0.contains(&up) {
                self.0.push(up);
            }
        } else if let Some(index) = self.0.iter().position(|&up| up == op) {
            self.0.remove(index);
        }
    }

    fn deliver(&mut self, batch: &[Record], send: impl FnOnce(&[Record]) -> usize) -> bool {
        let count = send(batch);
        for &op in batch.iter().take(count) {
            self.accepted(op);
        }
        count == batch.len()
    }

    fn release(&mut self, mut send: impl FnMut(&[Record]) -> usize) -> Outcome {
        self.0.reverse();
        self.0.retain(|up| send(std::slice::from_ref(up)) != 1);
        self.0.reverse();
        require(self.0.is_empty(), "Windows не отпустила ввод")
    }
}

#[derive(Default)]
pub struct WinInput {
    held: Held,
}

fn require(ok: bool, message: &str) -> Outcome {
    ok.then_some(()).ok_or_else(|| message.into())
}

fn unchanged(before: u64) -> Outcome {
    require(before != u64::MAX && before == monitor::user_input_count(), "Ввод прерван")
}

fn modifiers(ours: &[u16]) -> Outcome {
    keys::modifier_guard(&|v| unsafe { GetAsyncKeyState(v.into()) } < 0, ours)
}

fn send(events: &[Record]) -> usize {
    let batch = events.iter().copied().map(Record::native).collect::<Vec<_>>();
    unsafe { SendInput(&batch, size_of::<INPUT>() as _) as usize }
}

fn planned_records(batch: &[PlannedEvent], area: [i32; 4]) -> Result<Vec<Record>, String> {
    // Keep first-error order without allowing raw text past the field witness.
    if let Some(at) = batch.iter().position(|op| matches!(op, PlannedEvent::Unicode { .. })) {
        keys::records(&batch[..at], area)?;
        return Err("Требуется проверка поля ввода.".into());
    }
    keys::records(batch, area)
}

impl WinInput {
    pub fn held(&self) -> &[Record] {
        &self.held.0
    }

    #[cfg(test)]
    fn accepted(&mut self, op: Record) {
        self.held.accepted(op);
    }

    /// One third of a standard wheel notch, only over the supplied foreground root.
    pub fn wheel_frame(&mut self, owner: isize, physical: u64, sign: i64) -> Outcome {
        require(matches!(sign, -1 | 1), "Прокрутка вне диапазона")?;
        let guard = || {
            let mut p = POINT::default();
            // SAFETY: cursor and window queries only; never activate a hovered window.
            unsafe {
                GetCursorPos(&mut p).map_err(|_| "Нет позиции курсора")?;
                let front = GetForegroundWindow();
                require(
                    !front.is_invalid() && front.0 as isize == owner && GetAncestor(WindowFromPoint(p), GA_ROOT) == front,
                    "Курсор вне активного окна",
                )?;
            }
            unchanged(physical)
        };
        guard()?;
        self.post_guarded(&[PlannedEvent::Scroll { dx: 0, dy: sign }], guard)
    }

    pub fn pencil_move(&mut self, x: i32, y: i32) -> Outcome {
        self.post(&[PlannedEvent::MouseMove {
            x: x.into(),
            y: y.into(),
        }])
    }

    fn drive(&mut self, batch: &[PlannedEvent], guard: impl FnOnce() -> Outcome) -> Outcome {
        let before = monitor::user_input_count();
        let owner = unsafe { GetForegroundWindow() };
        require(!owner.is_invalid(), "Нет активного окна")?;
        let metrics = [SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN];
        let area = metrics.map(|metric| unsafe { GetSystemMetrics(metric) });
        let pending = planned_records(batch, area)?;
        if pending.is_empty() {
            return Ok(());
        }
        let ours = self
            .held()
            .iter()
            .filter_map(|op| match op {
                Record::Key(v, _) => Some(*v),
                _ => None,
            })
            .collect::<Vec<_>>();
        guard()?;
        modifiers(&ours)?;
        unchanged(before)?;
        require(owner == unsafe { GetForegroundWindow() }, "Сменилось окно")?;
        require(self.held.deliver(&pending, send), "Windows прервала ввод")
    }

    fn post_guarded(&mut self, batch: &[PlannedEvent], guard: impl FnOnce() -> Outcome) -> Outcome {
        let result = self.drive(batch, guard);
        if result.is_err() {
            self.release_all()?;
        }
        result
    }
}

impl Input for WinInput {
    fn post(&mut self, batch: &[PlannedEvent]) -> Outcome {
        self.post_guarded(batch, || Ok(()))
    }

    fn release_all(&mut self) -> Outcome {
        self.held.release(send)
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
        let us = GetCurrentThreadId();
        let other = GetWindowThreadProcessId(GetForegroundWindow(), None);
        if other != 0 && other != us && AttachThreadInput(us, other, true).as_bool() {
            let _ = BringWindowToTop(h);
            let _ = SetForegroundWindow(h);
            let _ = AttachThreadInput(us, other, false);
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
    let (launch, name) = lower
        .strip_prefix("switch to ")
        .map_or((true, lower.as_str()), |name| (false, name));
    let name = name.trim();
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
    let previous = if launch && crate::apps::alias(name) == Some("notepad.exe") {
        probe::raw_windows()
            .into_iter()
            .filter(|w| matches(probe::hwnd(w.hwnd)))
            .map(|w| w.hwnd)
            .collect::<Vec<_>>()
    } else {
        Vec::new()
    };
    let matches = |h: HWND| !previous.contains(&(h.0 as isize)) && matches(h);
    let child = launch
        .then(|| {
            Command::new(exe)
                .stdin(Stdio::null())
                .stderr(Stdio::null())
                .stdout(Stdio::null())
                .spawn()
        })
        .transpose()
        .map_err(|_| "Не удалось открыть приложение")?;
    let deadline = Instant::now() + Duration::from_millis(if launch { 3001 } else { 501 });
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
        if Instant::now() >= deadline {
            return Err("Не удалось подтвердить окно приложения.".into());
        }
        sleep(Duration::from_millis(24));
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

// Dictation checks the caller's counter and waits for the finishing chord.
// Explicit insertion also latches physical input and never waits out a chord.
enum TextSource {
    Dictation,
    Explicit,
}

#[cfg(test)]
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
) -> Outcome {
    let (size, gap_ms) = match mode {
        TypingMode::Paced => (1, 15),
        TypingMode::VerifiedEdit => (CLASSIC_PACKET, 1),
    };
    let mut held = Held::default();
    let mut chars = text.chars().peekable();
    while chars.peek().is_some() {
        // Split by scalar, never inside a surrogate pair or a down/up pair.
        let text = chars.by_ref().take(size).collect();
        let batch = keys::records(&[PlannedEvent::Unicode { text }], [0; 4])?;
        check()?;
        if !held.deliver(&batch, &mut post) {
            // Repair only an accepted down, once. Never replay text.
            let _ = held.release(post);
            return Err("input: Windows interrupted typing".into());
        }
        if chars.peek().is_some() {
            sleep(Duration::from_millis(gap_ms));
        }
    }
    Ok(())
}

// Only length and selection positions are queried. Do not retrieve document text.
fn classic_state(edit: HWND) -> Option<(usize, u32, u32)> {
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
    require(len != 0, "Блокнот пуст. Выделять нечего.")?;
    send_chord()?;
    let deadline = Instant::now() + Duration::from_millis(200);
    loop {
        let (current, start, end) = observe()?;
        require(current == len, "Текст Блокнота изменился во время выделения.")?;
        if start == 0 && end as usize == len {
            return Ok(());
        }
        require(Instant::now() < deadline, "Блокнот не подтвердил выделение.")?;
        sleep(Duration::from_millis(4));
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
            require(
                !stop() && probe::start_time(pid) == Some(start) && classic_focus(top, pid) == Some(edit),
                "Выделение прервано. Проверьте фокус Блокнота.",
            )
        };
        select_once(
            || {
                guard()?;
                let chord = [
                    KeyDown { key: "ctrl".into() },
                    KeyDown { key: "a".into() },
                    KeyUp { key: "a".into() },
                    KeyUp { key: "ctrl".into() },
                ];
                self.drive(&chord, guard).and(self.release_all())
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

    /// Bound writable editor; `valid` checks focus, Esc and other dictation takeover.
    pub fn type_dictation(&self, text: &str, batch: bool, valid: impl Fn() -> bool) -> Outcome {
        self.type_witnessed(text, batch, TextSource::Dictation, valid)
    }

    /// Explicit insertion: no simulated Return, Tab, clipboard or microphone.
    pub fn type_text(&self, text: &str, batch: bool, valid: impl Fn() -> bool) -> Outcome {
        self.type_witnessed(text, batch, TextSource::Explicit, valid)
    }

    fn type_witnessed(&self, text: &str, batch: bool, source: TextSource, valid: impl Fn() -> bool) -> Outcome {
        let explicit = matches!(source, TextSource::Explicit);
        if !self.held().is_empty()
            || text.is_empty()
            || explicit && text.len() > 262_144
            || text.chars().any(char::is_control)
        {
            return Err("Нет безопасного ввода для этой фразы".into());
        }
        let before = explicit.then(monitor::user_input_count);
        let mode = if batch {
            TypingMode::VerifiedEdit
        } else {
            TypingMode::Paced
        };
        text_packets(
            text,
            mode,
            || {
                let deadline = Instant::now() + Duration::from_millis(650);
                loop {
                    require(valid(), "Ввод прерван. Проверьте поле.")?;
                    if let Some(before) = before {
                        unchanged(before)?;
                    }
                    let ready = modifiers(&[]);
                    if before.is_some() || ready.is_ok() || Instant::now() >= deadline {
                        return ready;
                    }
                    sleep(Duration::from_millis(8));
                }
            },
            send,
        )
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
#[test]
fn planned_conversion_matches_per_event_validation() {
    use PlannedEvent::*;
    let area = [-10, 0, 30, 20];
    let batch = [
        MouseMove { x: -2., y: 4. },
        KeyDown { key: "control".into() },
        Scroll { dx: 2, dy: -3 },
        KeyUp { key: "ctrl".into() },
        KeyDown { key: "not a key".into() },
        Unicode { text: "😀".into() },
    ];
    for plan in [&batch[..4], &batch, &batch[5..], &[]] {
        let expected = plan.iter().try_fold(Vec::new(), |mut out, op| {
            if matches!(op, Unicode { .. }) {
                return Err("Требуется проверка поля ввода.".into());
            }
            out.extend(keys::records(std::slice::from_ref(op), area)?);
            Ok(out)
        });
        assert_eq!(planned_records(plan, area), expected);
    }
}

#[test]
fn accepted_prefix_cleanup_is_lifo_and_keeps_failed_releases() {
    use Record::{Key, Pointer};
    let (ctrl, alt) = (Key(17, false), Key(18, false));
    let mouse = Pointer(0, 0, 0, MOUSEEVENTF_LEFTUP.0);
    let batch = [Key(17, true), Key(17, true), Pointer(0, 0, 0, MOUSEEVENTF_LEFTDOWN.0), ctrl, Key(18, true)];
    let expected: &[&[Record]] = &[&[], &[ctrl], &[ctrl], &[ctrl, mouse], &[mouse], &[mouse, alt]];
    for (count, owed) in expected.iter().enumerate() {
        let mut held = Held::default();
        assert_eq!(held.deliver(&batch, |_| count), count == batch.len());
        assert_eq!(held.0, *owed);
        let mut attempts = Vec::new();
        let released = held.release(|up| {
            attempts.push(up[0]);
            usize::from(up[0] != mouse)
        });
        assert_eq!(attempts, owed.iter().rev().copied().collect::<Vec<_>>());
        assert_eq!(released.is_err(), owed.contains(&mouse));
        assert_eq!(held.0, owed.iter().copied().filter(|&up| up == mouse).collect::<Vec<_>>());
        held.release(|up| { assert_eq!(up, [mouse]); 1 }).unwrap();
        assert!(held.0.is_empty());
    }
}

#[test]
fn unicode_partial_delivery_matches_legacy_repair_for_every_prefix() {
    let text = "я😀𐐷x";
    let batch = keys::records(&[PlannedEvent::Unicode { text: text.into() }], [0; 4]).unwrap();
    for count in 0..=batch.len() {
        let mut sends = Vec::new();
        // Fail the recovery send too: it must not replay or retry.
        let result = classic_packets(text, || Ok(()), |records| {
            sends.push(records.to_vec());
            if sends.len() == 1 { count } else { 0 }
        });
        assert_eq!(result.is_ok(), count == batch.len());
        assert_eq!(sends[0], batch);
        assert_eq!(sends.get(1).map(Vec::as_slice), (count % 2 == 1).then(|| &batch[count..=count]));
        assert!(sends.len() <= 2);
    }
}

/// Trusted fallback while a slow Start Menu shortcut is still being indexed.
/// No PATH search and no arguments or file names supplied by the caller.
pub fn system_apps() -> &'static Applications {
    static SYSTEM: std::sync::OnceLock<Applications> = std::sync::OnceLock::new();
    SYSTEM.get_or_init(crate::apps::system_apps)
}
