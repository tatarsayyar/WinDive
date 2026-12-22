//! Local dictation with an explicit recipient and a bounded insertion lease.
use super::{addressed, commands::Intent, dictation, drive::Drive, voice::Origin};
use crate::platform::win::{ax::LiveControl, probe};
use std::{
    cell::RefCell,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::SeqCst},
    },
    thread::sleep,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HWND, RECT},
    System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
    UI::{Accessibility::*, WindowsAndMessaging::*},
};
use windows::core::Interface;
mod witness;
pub(super) use witness::TextWitness;
const CHANGED: &str = "Диктовка на паузе. Выберите поле и скажите «Компьютер, включи диктовку».";
const PICK: &str = "Выберите обычное поле ввода и повторите «Компьютер, включи диктовку».";
pub(super) const FIELD_UNAVAILABLE: &str = "Не удалось подтвердить доступ к редактору.";
pub(super) const LEASE_CHANGED: &str = "Сменился поток звука во время фразы.";
/// Text is never parsed as a command after this decision, even if it begins
/// with an action like “открой блокнот” or consists solely of “стоп”.
#[derive(Debug, PartialEq)]
pub(super) enum Speech {
    Command(String),
    Literal(String),
}

pub(super) fn recognize(raw: &str, require_name: bool, typing: bool) -> Option<Speech> {
    if addressed::mode_stop(raw) {
        return Some(Speech::Command("стоп".into()));
    }
    if let Some(cmd) = addressed::command(raw, require_name) {
        return Some(Speech::Command(cmd));
    }
    if !require_name || !typing || addressed::name_only(raw) {
        return None;
    }
    literal_text(raw).map(|text| Speech::Literal(text.into()))
}

fn literal_text(raw: &str) -> Option<&str> {
    let text = raw.trim();
    (!text.is_empty() && !raw.chars().any(char::is_control)).then_some(text)
}

// In text-only mode even "Компьютер, открой почту" is prose. Never feed it
// into mode inference, phonetic correction or the command parser.
#[cfg(any(test, feature = "desktop-lab"))]
pub(super) fn dictated(raw: &str) -> Option<Speech> {
    let text = literal_text(raw)?;
    if addressed::mode_stop(text) || addressed::stop_request(text) {
        return Some(Speech::Command("стоп".into()));
    }
    addressed::control(text).is_none().then(|| Speech::Literal(text.into()))
}

#[test]
fn named_voice_stops_never_become_text_or_plans() {
    for raw in ["Стоп диктовка.", "Стоп, управление!", "Стоп. Живой.", "Стоп — живой разговор",
                "Компьютер, стоп диктовку", "STOP LIVE", "stop dictoka"] {
        let stop = Some(Speech::Command("стоп".into()));
        assert_eq!(dictated(raw), stop);
        assert_eq!(recognize(raw, false, false), stop);
        assert_eq!(recognize(raw, true, true), stop);
    }
    for mode in ["управление","включи управление","Компьютер, включи диктовку","живой разговор"] {assert_eq!(dictated(mode),None);}
    for raw in ["стоп", "напиши стоп диктовка", "Стоп управление проектом", "Не говори стоп живой"] {
        assert_eq!(dictated(raw), Some(Speech::Literal(raw.into())));
    }
}

pub(super) fn passive(intent: Option<&Intent>) -> bool {
    use Intent::*;
    matches!(
        intent,
        Some(
            See(_)
                | Numbers
                | Hide
                | Read
                | Voice(_)
                | Dictate(_)
                | Grid
                | Zoom(_)
                | Next(_)
                | Choose(_)
                | Watch(_)
                | Screen(_)
        )
    )
}

fn foreground() -> HWND {
    unsafe { GetForegroundWindow() }
}

fn native_edit(pid: u32) -> Result<Option<isize>, ()> {
    let mut gui = GUITHREADINFO {
        cbSize: size_of::<GUITHREADINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: read the active GUI thread and the control class, never its text.
    unsafe {
        GetGUIThreadInfo(0, &mut gui).map_err(|_| ())?;
        let h = gui.hwndFocus;
        if h.is_invalid()
            || gui.hwndActive != foreground()
            || (probe::pid_of(h) != pid && GetAncestor(h, GA_ROOT) != gui.hwndActive)
            || !IsWindowVisible(h).as_bool()
        {
            return Ok(None);
        }
        let mut class = [0u16; 64];
        let len = GetClassNameW(h, &mut class);
        if len <= 0 {
            return Err(());
        }
        let kind = String::from_utf16_lossy(&class[..len as usize]).to_ascii_lowercase();
        if !matches!(
            kind.as_str(),
            "edit" | "richedit" | "richeditd2dpt" | "richedit20w" | "richedit20a" | "richedit50w" | "richedit60w"
        ) {
            return Ok(None);
        }
        // Do not let a provider obscure a protected native edit.
        let blocked = (ES_PASSWORD | ES_READONLY) as isize | WS_DISABLED.0 as isize;
        let style = GetWindowLongPtrW(h, GWL_STYLE);
        if style == 0 || style & blocked != 0 || !witness::unmasked(h.0 as isize) {
            return Err(());
        }
        Ok(Some(h.0 as isize))
    }
}

thread_local! {
    // Apartment-local: reuse only the client, never a focus snapshot or edit contents.
    static FOCUS_API: RefCell<Option<IUIAutomation>> = const { RefCell::new(None) };
}

pub(crate) fn clear_focus_cache() {
    let _ = FOCUS_API.try_with(|cell| drop(cell.take()));
}

fn focus_api() -> Option<IUIAutomation> {
    FOCUS_API.with(|cell| {
        if let Some(api) = cell.borrow().as_ref() {
            return Some(api.clone());
        }
        // SAFETY: caller owns an MTA, and releases the client before COM shutdown.
        let api: IUIAutomation = unsafe {
            let host: IUIAutomation2 = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).ok()?;
            host.SetConnectionTimeout(300).ok()?;
            host.SetTransactionTimeout(400).ok()?;
            host.cast().ok()?
        };
        *cell.borrow_mut() = Some(api.clone());
        Some(api)
    })
}

// A fresh focus query avoids searching a stale tree. Never read a password label or value.
pub(crate) fn focused_label(window: isize) -> Option<String> {
    let h = probe::hwnd(window);
    if foreground() != h {
        return None;
    }
    unsafe {
        let el = focus_api()?.GetFocusedElement().ok()?;
        if el.CurrentProcessId().ok()? as u32 != probe::pid_of(h)
            || !el.CurrentIsEnabled().ok()?.as_bool() || el.CurrentIsPassword().ok()?.as_bool()
        {
            return None;
        }
        let name = el.CurrentName().ok()?.to_string();
        (!name.trim().is_empty() && el.CurrentHasKeyboardFocus().ok()?.as_bool() && foreground() == h).then_some(name)
    }
}

// Probe one element, not a Chromium subtree. Only binding retries transient provider errors.
fn probe_edit(api: &IUIAutomation, pid: u32, preview: bool) -> Option<(IUIAutomationElement, Option<RECT>)> {
    // SAFETY: use the current apartment's client and cache no name or value.
    unsafe {
        let cache = api.CreateCacheRequest().ok()?;
        cache.SetTreeScope(TreeScope_Element).ok()?;
        let properties = [
            UIA_ProcessIdPropertyId, UIA_ControlTypePropertyId, UIA_HasKeyboardFocusPropertyId,
            UIA_IsPasswordPropertyId, UIA_IsEnabledPropertyId, UIA_IsOffscreenPropertyId,
        ];
        for key in properties.into_iter().chain(preview.then_some(UIA_BoundingRectanglePropertyId)) {
            cache.AddProperty(key).ok()?;
        }
        let query = || api.GetFocusedElementBuildCache(&cache);
        let el = match query() {
            Err(err) if !preview && matches!(err.code().0 as u32, 0x80131505 | 0x800705b4 | 0x8001010a) => {
                sleep(Duration::from_millis(16));
                query()
            }
            result => result,
        }.ok()?;
        let provider = el.CachedProcessId().ok()? as u32;
        if provider != pid {
            if preview {
                return None;
            }
            verify_renderer_owner(api, &el, pid, provider)?;
        }
        let editor = [UIA_EditControlTypeId, UIA_DocumentControlTypeId].contains(&el.CachedControlType().ok()?);
        if (preview && !editor) || !el.CachedHasKeyboardFocus().ok()?.as_bool()
            || el.CachedIsPassword().ok()?.as_bool() || !el.CachedIsEnabled().ok()?.as_bool()
            || el.CachedIsOffscreen().ok()?.as_bool()
        {
            return None;
        }
        let bounds = if preview {
            let rect = el.CachedBoundingRectangle().ok()?;
            if !valid_bounds(rect) || el.CurrentIsPassword().ok()?.as_bool() {
                return None;
            }
            Some(rect)
        } else {
            None
        };
        (writable(&el, editor)
            && (preview || (!el.CurrentIsPassword().ok()?.as_bool() && el.CurrentHasKeyboardFocus().ok()?.as_bool())))
            .then_some((el, bounds))
    }
}

fn valid_bounds(r: RECT) -> bool {
    r.left < r.right && r.top < r.bottom
}

fn edit_control(name: String, rect: RECT) -> LiveControl {
    LiveControl {
        name,
        focus: true,
        enabled: true,
        kind: crate::platform::uia::control::EDIT,
        rect: [rect.left, rect.top, rect.right, rect.bottom],
        ..Default::default()
    }
}

/// Query only the current edit, without reading its value.
pub(crate) fn focused_edit(window: isize) -> Option<LiveControl> {
    let owner = probe::hwnd(window);
    let pid = probe::pid_of(owner);
    if let Some(handle) = native_edit(pid).ok()? {
        let mut rect = RECT::default();
        unsafe { GetWindowRect(probe::hwnd(handle), &mut rect).ok()? };
        return (foreground() == owner && native_edit(pid).ok()? == Some(handle))
            .then(|| edit_control(String::new(), rect));
    }
    let api = focus_api()?;
    // Try the same-process editor snapshot first, then the broader binding checks.
    let describe = |preview| unsafe {
        let (el, cached_rect) = probe_edit(&api, pid, preview)?;
        let rect = match cached_rect {
            Some(rect) => rect,
            None => el.CurrentBoundingRectangle().ok()?,
        };
        let name = el.CurrentName().ok()?.to_string();
        (valid_bounds(rect) && el.CurrentHasKeyboardFocus().ok()?.as_bool()
            && (cached_rect.is_some() || !el.CurrentIsPassword().ok()?.as_bool())
            && foreground() == owner && probe::pid_of(owner) == pid)
            .then(|| edit_control(name, rect))
    };
    describe(true).or_else(|| describe(false))
}

fn is_address_label(label:&str)->bool {
    matches!(label.trim().to_lowercase().as_str(),"address and search bar"|"адресная строка"|
        "адресная строка и строка поиска"|"адресная и поисковая строка"|"search or enter address"|"адресная строка и поиск")
}

#[test]
fn browser_witness_requires_an_exact_label(){
    assert!(is_address_label("Address and search bar"));
    assert!(is_address_label("Адресная и поисковая строка"));
    assert!(!is_address_label("Search Wikipedia"));
    assert!(!is_address_label("Password Address and search bar"));
}

// QA only. Compare the proposed literal inside UIA, never retrieve field contents.
#[cfg(feature = "desktop-lab")]
pub(crate) fn address_matches(pid: u32, window: isize, value: &str) -> bool {
    let Some(edit) = focused_edit(window) else {return false};
    let name = edit.name.to_lowercase();
    (name.contains("address and search bar") || name.contains("адресная строка")
        || name.contains("адресная и поисковая строка"))
        && Field::bind(pid, true).is_some_and(|f| f.current(pid) && f.equals(value) && f.current(pid))
}

// Require a positive non-editor observation. Never copy on a timeout,
// a protected control, a WebView host or an unknown pane.
fn clipboard_safe() -> bool {
    let owner = foreground();
    let pid = probe::pid_of(owner);
    if pid == 0 || native_edit(pid) != Ok(None) {
        return false;
    }
    unsafe {
        let shell = GetShellWindow();
        if owner == GetDesktopWindow() || owner == shell
            || (matches!(probe::class_name(owner).as_str(), "WorkerW" | "Progman")
                && pid == probe::pid_of(shell) && foreground() == owner)
        {
            return true;
        }
        focus_api().is_some_and(|api| {
            let Ok(el) = api.GetFocusedElement() else { return false };
            el.CurrentProcessId().ok() == Some(pid as i32)
                && el.CurrentControlType().is_ok_and(|role| [
                    UIA_ButtonControlTypeId, UIA_MenuItemControlTypeId, UIA_CheckBoxControlTypeId,
                    UIA_RadioButtonControlTypeId, UIA_TabItemControlTypeId,
                ].contains(&role))
                && el.CurrentIsPassword().is_ok_and(|pw| !pw.as_bool())
                && el.CurrentHasKeyboardFocus().is_ok_and(|v| v.as_bool())
                && foreground() == owner
        })
    }
}

#[cfg(feature = "desktop-lab")]
#[test]
#[ignore = "requires a focused, empty Codex draft; no input is injected"]
fn keep_codex_focus_without_typing() {
    let _apt = crate::Apartment::new().unwrap();
    let owner: isize = std::env::var("WINDIVE_EMPTY_DRAFT_HWND").unwrap().parse().unwrap();
    let pid = probe::pid_of(probe::hwnd(owner));
    assert!(pid != 0 && probe::image_path(pid).unwrap().to_lowercase().ends_with(r"\codex.exe"));
    let birth = probe::start_time(pid).unwrap();
    assert_eq!(crate::scene::window(), owner);
    let field = Field::bind(pid, true).expect("could not bind the focused edit");
    assert!(field.equals("") || field.equals("\n"));
    let mut timings = Vec::new();
    for _ in 0..20 {
        assert_eq!(crate::scene::window(), owner);
        assert_eq!(probe::start_time(pid), Some(birth));
        let start = Instant::now();
        assert!(field.current(pid));
        timings.push(start.elapsed().as_micros());
        std::thread::sleep(Duration::from_millis(50));
    }
    assert!(field.equals("") || field.equals("\n"));
    timings.sort_unstable();
    println!("checks=20 p50_us={} max_us={}", timings[9], timings[19]);
}

#[cfg(feature = "desktop-lab")]
#[test]
#[ignore = "requires an explicitly selected empty Codex test draft and a synthetic GigaEdge WAV"]
fn verify_codex_dictation_without_submit() {
    let _apt = crate::Apartment::new().unwrap();
    let owner: isize = std::env::var("WINDIVE_EMPTY_DRAFT_HWND").unwrap().parse().unwrap();
    let pid = probe::pid_of(probe::hwnd(owner));
    assert!(pid != 0 && probe::image_path(pid).unwrap().to_lowercase().ends_with(r"\codex.exe"));
    let birth = probe::start_time(pid).unwrap();
    let path = std::env::var_os("WINDIVE_TEST_WAV").unwrap();
    let pack = crate::lab::speech_pack(&crate::settings::load()).unwrap();
    let focused = || crate::scene::window() == owner && probe::pid_of(probe::hwnd(owner)) == pid
        && probe::start_time(pid) == Some(birth);
    assert!(focused());
    let stop = Arc::new(AtomicBool::new(false));
    let mut engine = Drive::new(stop.clone()).unwrap();
    engine.local_only = true;
    let field = Field::bind(pid, true).unwrap();
    let blank = || focused() && field.current(pid) && (field.equals("") || field.equals("\n"));
    assert!(blank());
    let start = Instant::now();
    let mut session = Session::default();
    let mut sent = false;
    crate::voice::replay_dictation(&pack, &[path], &stop, |_, text, end, origin| {
        assert!(!sent && blank());
        let o = origin.as_ref().expect("no origin");
        assert!(o.hotkey);
        assert!(o.input_valid(), "input interrupted");
        assert!(o.valid(), "focus changed");
        assert!(text.trim_end_matches('.').to_lowercase() == crate::giga::edge::ENABLE.to_lowercase());
        engine.origin = origin;
        session.dictate(&mut engine, text, end, start)?;
        sent = engine.sent_text;
        println!("verified={} held={} elapsed_ms={}", engine.verified_note, engine.held_count(), end.elapsed().as_millis());
        assert!(focused() && field.current(pid) && field.equals(text) && engine.verified_note);
        Ok(())
    }).unwrap();
    assert!(sent && engine.held_count() == 0);
}

// A focused Edit or Document need not implement ValuePattern, nor expose a
// Boolean IsReadOnly TextPattern attribute (common in contenteditable). Only
// an explicit read-only indication is decisive. Password state must be known.
// Some WebView2 providers live in a renderer process. Require a native ancestor
// rooted in this exact foreground window, never an exe/class/title heuristic.
fn verify_renderer_owner(api: &IUIAutomation, el: &IUIAutomationElement, pid: u32, provider: u32) -> Option<()> {
    let owner = foreground();
    if provider == 0 || probe::owner_of(owner).0 != pid {
        return None;
    }
    unsafe {
        let walker = api.RawViewWalker().ok()?;
        let mut node = el.clone();
        for _ in 0..12 {
            if let Ok(h) = node.CurrentNativeWindowHandle() && !h.is_invalid() {
                return (GetAncestor(h, GA_ROOT) == owner && foreground() == owner).then_some(());
            }
            node = walker.GetParentElement(&node).ok()?;
        }
    }
    None
}

fn writable(el: &IUIAutomationElement, editor: bool) -> bool {
    unsafe {
        if let Ok(read_only) = el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
            .and_then(|p| p.CurrentIsReadOnly())
        {
            return !read_only.as_bool();
        }
        // A Chromium custom editor can expose a text caret without claiming Edit.
        let active_caret = || {
            let mut active = windows::core::BOOL::default();
            el.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id)
                .and_then(|p| p.GetCaretRange(&mut active)).is_ok() && active.as_bool()
        };
        (editor || active_caret()) && !witness::read_only_selection(el)
    }
}

#[derive(Clone)]
enum Field {
    Native(isize),
    Automation(IUIAutomation, IUIAutomationElement, bool),
}
pub(crate) struct BrowserFind(Field);
impl BrowserFind {
    pub(crate) fn focused(owner: isize) -> Option<Self> {
        let pid = probe::owner_of(probe::hwnd(owner)).0;
        let path = probe::image_path(pid)?;
        let exe = path.rsplit('\\').next()?.to_ascii_lowercase();
        if !matches!(exe.as_str(), "chrome.exe" | "msedge.exe" | "brave.exe" | "chromium.exe") {
            return None;
        }
        let field = Field::bind(pid, false)?;
        let Field::Automation(_, edit, _) = &field else {
            return None;
        };
        unsafe {
            let id = edit.CurrentAutomationId().ok()?.to_string();
            let name = edit.CurrentName().ok()?.to_string().to_lowercase();
            if edit.CurrentControlType().ok()? != UIA_EditControlTypeId || !id.starts_with("view_")
                || !matches!(name.as_str(), "find" | "find in page" | "найти" | "найти на странице" | "поиск на странице")
            {
                return None;
            }
        }
        let find = Self(field);
        find.count_label()?;
        (crate::scene::window() == owner).then_some(find)
    }

    pub(crate) fn current(&self, owner: isize) -> bool {
        crate::scene::window() == owner && self.0.current(probe::owner_of(probe::hwnd(owner)).0)
    }

    fn count_label(&self) -> Option<String> {
        let Field::Automation(api, edit, _) = &self.0 else {
            return None;
        };
        unsafe {
            let walker = api.RawViewWalker().ok()?;
            let parent = walker.GetParentElement(edit).ok()?;
            let mut child = walker.GetFirstChildElement(&parent).ok()?;
            for _ in 0..12 {
                if child.CurrentControlType().ok()? == UIA_StatusBarControlTypeId {
                    return Some(child.CurrentName().ok()?.to_string());
                }
                child = walker.GetNextSiblingElement(&child).ok()?;
            }
        }
        None
    }

    pub(crate) fn matched(&self, needle:&str) -> bool {
        self.0.equals(needle) && self.count_label().is_some_and(|label| {
            let mut numbers = label.split(|c:char| !c.is_ascii_digit())
                .filter_map(|s|s.parse::<u32>().ok());
            matches!((numbers.next(),numbers.next()),(Some(at),Some(count)) if at > 0 && at<=count)
        })
    }
}

impl Field {
    fn focused(api: &IUIAutomation, pid: u32, _continuous: bool) -> Option<IUIAutomationElement> {
        probe_edit(api, pid, false).map(|(el, _)| el)
    }

    fn automation(pid: u32, continuous: bool) -> Option<(IUIAutomation, IUIAutomationElement)> {
        let api = focus_api()?;
        let el = Self::focused(&api, pid, continuous)?;
        Some((api, el))
    }

    fn browser_address(pid: u32) -> Option<Self> {
        if !crate::apps::is_browser_exe(&probe::image_path(pid)?) {
            return None;
        }
        let (api, el) = Self::automation(pid, true)?;
        // This element already passed the focused editable-field checks.
        unsafe {
            (el.CurrentControlType().ok()? == UIA_EditControlTypeId
                && is_address_label(&el.CurrentName().ok()?.to_string()))
                .then_some(Self::Automation(api, el, true))
        }
    }

    fn bind(pid: u32, continuous: bool) -> Option<Self> {
        if let Some(h) = native_edit(pid).ok()? {
            return Some(Self::Native(h));
        }
        let (api, el) = Self::automation(pid, continuous)?;
        Some(Self::Automation(api, el, continuous))
    }
    fn matches_prefix(&self, prefix: &str) -> bool {
        self.equals(prefix) || prefix.is_empty() && self.equals("\n")
    }

    // Ask the provider to compare on this element; never request its value.
    fn equals(&self, text: &str) -> bool {
        use windows::Win32::System::Variant::VARIANT;
        let Self::Automation(api, el, _) = self else {
            return false;
        };
        // SAFETY: read-only UIA calls on the owning apartment and this element only.
        unsafe {
            if el.CurrentIsPassword().is_ok_and(|v| !v.as_bool())
                && el.CurrentHasKeyboardFocus().is_ok_and(|v| v.as_bool())
                && el.CurrentControlType().ok() == Some(UIA_EditControlTypeId)
                && let Ok(test) = api.CreatePropertyCondition(UIA_ValueValuePropertyId, &VARIANT::from(text))
                && let Ok(hit) = el.FindFirst(TreeScope_Element, &test)
            {
                return api.CompareElements(el, &hit).is_ok_and(|v| v.as_bool());
            }
        }
        false
    }
    fn current(&self, pid: u32) -> bool {
        match self {
            Self::Native(h) => native_edit(pid) == Ok(Some(*h)),
            // SAFETY: compare two handles from the same thread's UIA client.
            Self::Automation(api, bound, continuous) => Self::focused(api, pid, *continuous)
                .is_some_and(|now| unsafe { api.CompareElements(bound, &now).is_ok_and(|same| same.as_bool()) }),
        }
    }
}

// A delayed decoder event must never cross an arming boundary or be
// committed twice. Distinct utterances may legitimately contain identical words.
struct Stream {
    idle: Instant,
    last: Instant,
    append: bool,
}

impl Stream {
    fn accept(&mut self, text: &str, end: Instant, now: Instant, idle: Option<Instant>, dictated: bool) -> Option<String> {
        // Long RNN-T phrases can be decoded after the cutoff owner exits.
        // The editor, physical-input counter and audio lease still have to match.
        let max_age = if dictated || super::voice::finishing(end) { 12000 } else { 1700 };
        if idle != Some(self.idle)
            || end <= self.last
            || end > now
            || now.duration_since(end) > Duration::from_millis(max_age)
        {
            return None;
        }
        self.last = end;
        let separate = self.append && !text.starts_with([',', '.', ':', ';', '?', '!', ')', '»']);
        self.append = true;
        Some(if separate { format!(" {text}") } else { text.to_owned() })
    }
}

#[test]
fn delayed_utterance_requires_a_continuous_dictation_lease() {
    let idle = Instant::now();
    let end = idle + Duration::from_secs(1);
    let now = end + Duration::from_secs(3);
    let mut stream = Stream { idle, last: idle, append: false };
    assert_eq!(stream.accept("текст", end, now, Some(idle), false), None);
    assert_eq!(stream.accept("текст", end, now, Some(end), true), None);
    assert_eq!(stream.accept("текст", end, now, Some(idle), true).as_deref(), Some("текст"));
    assert_eq!(stream.accept("текст", end, now, Some(idle), true), None);
}

fn confirm_prefix(valid: impl Fn() -> bool, exact: impl Fn() -> bool, patience: Duration) -> bool {
    let start = Instant::now();
    while valid() {
        if exact() { return valid(); }
        if start.elapsed() >= patience { break; }
        sleep(Duration::from_millis(25));
    }
    false
}

#[test]
fn delayed_dictation_proof_never_follows_focus_or_resends() {
    use std::cell::Cell;
    let visible = Cell::new(false);
    assert!(confirm_prefix(|| true, || visible.replace(true), Duration::from_millis(500)));
    assert!(!confirm_prefix(|| visible.get(), || { visible.set(false); true }, Duration::ZERO));
}

struct Recipient {
    // A physical interaction, another recording, or an unknown audio session
    // permanently ends this binding, even if focus later returns to the app.
    focus: addressed::Focus,
    hotkey: bool,
    stream: Stream,
    pid: u32,
    birth: u64,
    // Only a short prefix dictated here into an initially empty field. Dropped
    // immediately on a mismatch, command boundary, suspension or session end.
    prefix: Option<String>,
    field: Field,
}
impl Recipient {
    fn bind(origin: &Origin) -> Option<Self> {
        let focus = super::voice::speech_focus(origin.hotkey);
        let idle = dictation::idle_since()?;
        let pid = probe::owner_of(probe::hwnd(focus.0)).0;
        if pid == 0 || pid == std::process::id() || !origin.valid() {
            return None;
        }
        let birth = probe::start_time(pid)?;
        let field = Field::bind(pid, true)?;
        let recipient = Self {
            focus,
            hotkey: origin.hotkey,
            stream: Stream {
                idle,
                last: Instant::now(),
                append: false,
            },
            pid,
            birth,
            prefix: field.matches_prefix("").then(String::new),
            field,
        };
        (origin.valid() && recipient.current()).then_some(recipient)
    }
    fn live(&self) -> bool {
        addressed::valid_focus(self.focus, super::voice::speech_focus(self.hotkey))
            && dictation::idle_since() == Some(self.stream.idle)
    }
    fn current(&self) -> bool {
        self.live() && probe::start_time(self.pid) == Some(self.birth) && self.field.current(self.pid) && self.live()
    }
}

fn checked_origin(engine: &mut Drive) -> Result<&Origin, String> {
    engine.check(false)?;
    engine.origin.as_ref().filter(|origin| origin.valid()).ok_or_else(|| CHANGED.into())
}

#[derive(Default)]
pub(super) struct Session {
    pub typing: Arc<AtomicBool>,
    active: bool,
    recipient: Option<Recipient>,
    pub(super) clipboard: crate::clipboard::Pending,
}
impl Session {
    pub fn suspend(&mut self) {
        self.typing.store(false, SeqCst);
        self.recipient = None;
    }
    pub fn cancel(&mut self) {
        self.suspend();
        self.active = false;
        self.clipboard = Default::default();
    }
    fn pause(&mut self) -> &'static str {
        let same_process = self.recipient.as_ref().is_some_and(|r| {
            probe::owner_of(probe::hwnd(addressed::focus().0)).0 == r.pid && probe::start_time(r.pid) == Some(r.birth)
        });
        self.suspend();
        if same_process {
            "Поле или ввод изменились. Для подтверждения нового поля скажите «Компьютер, включи диктовку»."
        } else {
            CHANGED
        }
    }
    pub fn update(&mut self) -> Option<&'static str> {
        self.recipient.as_ref().is_some_and(|r| !r.live()).then(|| self.pause())
    }
    fn arm(&mut self, recipient: Recipient) {
        self.recipient = Some(recipient);
        self.active = true;
        self.typing.store(true, SeqCst);
    }
    pub fn set(&mut self, on: bool, origin: Option<&Origin>) -> &'static str {
        self.cancel();
        if !on {
            return "Диктовка WinDive выключена. Слушаю команды.";
        }
        self.active = true;
        let Some(recipient) = origin.and_then(Recipient::bind) else { return PICK };
        self.arm(recipient);
        "Диктовка WinDive включена. Команды начинайте со слова «Компьютер»."
    }
    pub fn dictate(&mut self, engine: &mut Drive, text: &str, end: Instant, started: Instant) -> Result<(), String> {
        if engine.origin.as_ref().is_some_and(|origin| origin.hotkey) {
            use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_MENU, VK_RWIN};
            let held = || [VK_CONTROL, VK_LWIN, VK_RWIN, VK_MENU].iter()
                .any(|key| unsafe { GetAsyncKeyState(key.0 as i32) } < 0);
            let deadline = Instant::now() + Duration::from_millis(650);
            while held() {
                engine.check(false)?;
                if Instant::now() >= deadline {
                    return Err("Отпустите горячие клавиши и повторите фразу.".into());
                }
                sleep(Duration::from_millis(8));
            }
            // Drain the release before dispatch; the original speech onset is still authoritative.
            checked_origin(engine)?;
        }
        // Never copy after partial injection, a change of focus, or a password prompt.
        if self.clipboard.active() {
            return if clipboard_safe() { self.clipboard.append(text) } else { Err(CHANGED.into()) };
        }
        // A click ends the binding, not the session. Only a phrase with a valid onset can rebind.
        if self.recipient.as_ref().is_some_and(|r| !r.live()) {
            self.suspend();
        }
        if self.recipient.is_some() {
            return self.insert(engine, text, end);
        }
        let mut origin = engine.origin.as_ref().ok_or(CHANGED)?;
        let mut bound = Recipient::bind(origin);
        if bound.is_none() && origin.hotkey && origin.valid() {
            sleep(Duration::from_millis(45));
            origin = checked_origin(engine)?;
            bound = Recipient::bind(origin);
        }
        let idle = match &bound {
            Some(recipient) => Some(recipient.stream.idle),
            None if !origin.valid() => return Err(CHANGED.into()),
            None => dictation::idle_since(),
        };
        if idle.is_none_or(|idle| idle >= end) {
            return Err(LEASE_CHANGED.into());
        }
        let Some(mut recipient) = bound else {
            if !self.active && origin.hotkey && origin.valid()
                && dictation::idle_since().is_some() && clipboard_safe() && origin.valid()
            {
                let window = crate::scene::window();
                let notice = crate::i18n::bi("No field · will copy on stop", "Нет поля · при остановке скопирую");
                crate::overlay::answer(window, notice, None);
                return self.clipboard.append(text);
            }
            return Err(FIELD_UNAVAILABLE.into());
        };
        if origin.hotkey {
            crate::diagnostic::step("dictate", if self.active { "field_rebound" } else { "field_bound" });
            crate::health(format_args!("dictation_field verified=true rebound={}", self.active));
        }
        recipient.stream.last = started.max(recipient.stream.idle);
        self.arm(recipient);
        self.insert(engine, text, end)
    }
    pub fn insert(&mut self, engine: &mut Drive, text: &str, end: Instant) -> Result<(), String> {
        let Some(recipient) = self.recipient.as_mut() else {
            return Err(CHANGED.into());
        };
        if dictation::idle_since() != Some(recipient.stream.idle) {
            self.suspend();
            return Err(LEASE_CHANGED.into());
        }
        if !recipient.current() {
            return Err(self.pause().into());
        }
        let Some(literal) = recipient.stream.accept(text, end, Instant::now(), dictation::idle_since(), recipient.hotkey)
        else {
            self.suspend();
            return Err(CHANGED.into());
        };
        let expected = recipient.prefix.take()
            .filter(|prefix| prefix.len() + literal.len() <= 2048 && recipient.field.matches_prefix(prefix))
            .map(|prefix| prefix + &literal);
        let bound = recipient.hotkey;
        let outcome = if bound {
            // Reuse the verified edit rather than retargeting during hotkey release.
            engine.insert_bound(&literal, &TextWitness::bound(recipient, &literal))
        } else {
            engine.insert_literal(&literal)
        };
        if let Err(error) = outcome {
            self.suspend();
            return Err(error);
        }
        let patience = if bound && !engine.verified_note { Duration::from_millis(1600) } else { Duration::ZERO };
        if let Some(expected) = expected && confirm_prefix(
            || !engine.stop.load(SeqCst) && recipient.current(),
            || recipient.field.equals(&expected),
            patience,
        ) {
            engine.verified_note = true;
            recipient.prefix = Some(expected);
        }
        Ok(())
    }
    pub fn boundary(&mut self) {
        if let Some(r) = self.recipient.as_mut() {
            r.prefix = None;
            r.stream.append = false
        }
    }
}
