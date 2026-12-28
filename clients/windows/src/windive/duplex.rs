//! Local dictation with an explicit recipient and a bounded insertion lease.
use super::{addressed, commands::Intent, dictation, drive::Drive, voice::Origin};
use crate::platform::win::probe;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering::SeqCst},
};
use std::time::{Duration, Instant};
use windows::Win32::{
    System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
    UI::{
        Accessibility::{
            CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationElement, IUIAutomationValuePattern,
            UIA_EditControlTypeId, UIA_ValuePatternId,
        },
        WindowsAndMessaging::{
            GUITHREADINFO, GWL_STYLE, GetClassNameW, GetForegroundWindow, GetGUIThreadInfo, GetWindowLongPtrW,
            IsWindowVisible,
        },
    },
};
use windows::core::Interface;
mod witness;
pub(super) use witness::{TextWitness, select_unique, selection_state};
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
    if !require_name
        || !typing
        || raw.trim().is_empty()
        || addressed::name_only(raw)
        || raw.chars().any(char::is_control)
    {
        return None;
    }
    Some(Speech::Literal(raw.trim().to_owned()))
}

// In text-only mode even "Компьютер, открой почту" is prose.
// Explicit mode selections are handled before prose is committed.
#[cfg(any(test,feature="desktop-lab"))]
pub(super) fn dictated(raw: &str) -> Option<Speech> {
    let text = raw.trim();
    if text.is_empty() || raw.chars().any(char::is_control) {
        return None;
    }
    // Do not feed prose into mode inference, phonetic correction or the
    // command parser. Only a complete, named stop can end dictation.
    if addressed::mode_stop(text) || addressed::stop_request(text) {
        return Some(Speech::Command("стоп".into()));
    }
    if addressed::control(text).is_some() {return None;}
    Some(Speech::Literal(text.into()))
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
            || gui.hwndActive != GetForegroundWindow()
            || (probe::pid_of(h) != pid && windows::Win32::UI::WindowsAndMessaging::GetAncestor(h, windows::Win32::UI::WindowsAndMessaging::GA_ROOT) != gui.hwndActive)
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
        // ES_PASSWORD | ES_READONLY | WS_DISABLED. Do not allow a provider to obscure a protected edit.
        let style = GetWindowLongPtrW(h, GWL_STYLE);
        if style == 0 || style & 0x20 != 0 || style & (0x800 | 0x08000000) != 0 || !witness::unmasked(h.0 as isize) {
            return Err(());
        }
        Ok(Some(h.0 as isize))
    }
}

thread_local! {
    // Apartment-local, never cache an element or an edit's contents.
    static FOCUS_API: std::cell::RefCell<Option<IUIAutomation>> = const { std::cell::RefCell::new(None) };
}

pub(crate) fn clear_focus_cache() {
    let _=FOCUS_API.try_with(|cell| drop(cell.take()));
}

pub(crate) fn bridge_safe(owner:isize)->bool {
    let pid=probe::pid_of(probe::hwnd(owner));
    if owner==0 || pid==0 || pid==std::process::id() || native_edit(pid).is_err(){return false;}
    (unsafe{focus_api().and_then(|a|a.GetFocusedElement().ok())
        .is_some_and(|el|el.CurrentIsPassword().is_ok_and(|p|!p.as_bool()))})
        && crate::scene::window()==owner
}
fn focus_api() -> Option<IUIAutomation> {
    FOCUS_API.with(|cell| {
        if let Some(api)=cell.borrow().as_ref() { return Some(api.clone()); }
        // SAFETY: caller owns an MTA, and releases the client before COM shutdown.
        let api: IUIAutomation = unsafe {
            let host:IUIAutomation2=CoCreateInstance(&CUIAutomation8,None,CLSCTX_INPROC_SERVER).ok()?;
            host.SetConnectionTimeout(300).ok()?;
            host.SetTransactionTimeout(400).ok()?;
            host.cast().ok()?
        };
        *cell.borrow_mut()=Some(api.clone());
        Some(api)
    })
}

// A fresh UIA focus query avoids searching a possibly stale browser tree.
// Never query a password label or read an element's value.
pub(crate) fn focused_label(window:isize) -> Option<String> {
    let h=probe::hwnd(window);
    // SAFETY: local COM objects, properties queried only while the owner is foreground.
    unsafe {
        if GetForegroundWindow()!=h {return None}
        let element=focus_api()?.GetFocusedElement().ok()?;
        if element.CurrentProcessId().ok()? as u32!=probe::pid_of(h)
            || !element.CurrentIsEnabled().ok()?.as_bool() || element.CurrentIsPassword().ok()?.as_bool() {return None}
        let name=element.CurrentName().ok()?.to_string();
        if name.trim().is_empty() || !element.CurrentHasKeyboardFocus().ok()?.as_bool()
            || GetForegroundWindow()!=h {return None;}
        Some(name)
    }
}

/// Query only the current edit. Large web documents can outlive a complete tree request.
pub(crate) fn focused_edit(window:isize) -> Option<crate::platform::win::ax::LiveControl> {
    let pid=probe::pid_of(probe::hwnd(window));
    if let Some(handle)=native_edit(pid).ok()? {
        let mut rect=windows::Win32::Foundation::RECT::default();
        unsafe {windows::Win32::UI::WindowsAndMessaging::GetWindowRect(probe::hwnd(handle),&mut rect).ok()?;}
        if unsafe{GetForegroundWindow()}!=probe::hwnd(window)||native_edit(pid).ok()?!=Some(handle){return None;}
        return Some(crate::platform::win::ax::LiveControl {
            focus:true, enabled:true, kind:crate::platform::uia::control::EDIT,
            rect:[rect.left,rect.top,rect.right,rect.bottom], ..Default::default()
        })
    }
    let api=focus_api()?;
    if let Some(edit)=focused_snapshot(&api,window,pid) {return Some(edit);}
    let element=Field::focused(&api,pid,true)?;
    // SAFETY: Field::focused has already verified process, password, enabled and read-only flags.
    // Read label and geometry only. Never read the text value of an edit.
    unsafe {

        let rect=element.CurrentBoundingRectangle().ok()?;
        let name=element.CurrentName().ok()?.to_string();
        if rect.left>=rect.right || rect.top>=rect.bottom
            || !element.CurrentHasKeyboardFocus().ok()?.as_bool()
            || element.CurrentIsPassword().ok()?.as_bool()
            || GetForegroundWindow()!=probe::hwnd(window) || probe::pid_of(probe::hwnd(window))!=pid {return None;}
        Some(crate::platform::win::ax::LiveControl {
            name, focus:true, enabled:true, kind:crate::platform::uia::control::EDIT,
            rect:[rect.left,rect.top,rect.right,rect.bottom], ..Default::default()
        })
    }
}

// One element, one UIA transaction. A full Chromium subtree can take seconds
// to settle. Do not cache the element, the edit's value or any protected name.
fn focused_snapshot(api:&IUIAutomation,window:isize,pid:u32)->Option<crate::platform::win::ax::LiveControl>{
    use windows::Win32::UI::Accessibility::*;
    // SAFETY: caller owns the UIA client on this thread. Only inspect the name
    // after an affirmative focus/writable check, then validate foreground again.
    unsafe {
        let properties=api.CreateCacheRequest().ok()?;
        properties.SetTreeScope(TreeScope_Element).ok()?;
        for id in [UIA_ProcessIdPropertyId,UIA_ControlTypePropertyId,UIA_HasKeyboardFocusPropertyId,
                   UIA_IsPasswordPropertyId,UIA_IsEnabledPropertyId,UIA_IsOffscreenPropertyId,
                   UIA_BoundingRectanglePropertyId] {
            properties.AddProperty(id).ok()?;
        }
        let e=api.GetFocusedElementBuildCache(&properties).ok()?;
        if e.CachedProcessId().ok()? as u32!=pid || ![UIA_EditControlTypeId,UIA_DocumentControlTypeId].contains(&e.CachedControlType().ok()?)
            || !e.CachedHasKeyboardFocus().ok()?.as_bool() || !e.CachedIsEnabled().ok()?.as_bool()
            || e.CachedIsOffscreen().ok()?.as_bool() || e.CachedIsPassword().ok()?.as_bool(){return None;}
        let r=e.CachedBoundingRectangle().ok()?;
        if r.left>=r.right || r.top>=r.bottom || e.CurrentIsPassword().ok()?.as_bool()
            || !writable(&e, true) {return None;}
        let name=e.CurrentName().ok()?.to_string();
        if !e.CurrentHasKeyboardFocus().ok()?.as_bool() || GetForegroundWindow()!=probe::hwnd(window)
            || probe::pid_of(probe::hwnd(window))!=pid {return None;}
        Some(crate::platform::win::ax::LiveControl {
            name,focus:true,enabled:true,kind:crate::platform::uia::control::EDIT,
            rect:[r.left,r.top,r.right,r.bottom],..Default::default()
        })
    }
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
#[cfg(any(test,feature="desktop-lab"))]
pub(crate) fn address_matches(pid: u32, window: isize, value: &str) -> bool {
    let Some(edit) = focused_edit(window) else {return false};
    let name = edit.name.to_lowercase();
    (name.contains("address and search bar") || name.contains("адресная строка")
        || name.contains("адресная и поисковая строка"))
        && Field::bind(pid, true).is_some_and(|f| f.current(pid) && f.equals(value) && f.current(pid))
}

// Never copy when focus sits inside a password or protected input.
// Outside protected edits, clipboard preservation is always allowed so switching
// windows (Alt+Tab), clicking away, or closing a popup never loses dictated prose.
pub(super) fn clipboard_safe()->bool {
    let owner=unsafe{GetForegroundWindow()};
    let pid=probe::pid_of(owner);
    if pid==0 {return true;}
    if native_edit(pid).is_err() {return false;}
    let Some(api)=focus_api() else{return true;};
    unsafe {
        let Ok(el)=api.GetFocusedElement() else{return true;};
        !el.CurrentIsPassword().is_ok_and(|pw| pw.as_bool())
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
fn same_owner(api:&IUIAutomation, el:&IUIAutomationElement, pid:u32, provider:u32)->bool {
    if provider==pid {return true;}
    use windows::Win32::UI::WindowsAndMessaging::{GetAncestor, GA_ROOT};
    unsafe {
        let owner=GetForegroundWindow();
        if provider==0 || probe::owner_of(owner).0!=pid {return false;}
        let Ok(walker)=api.RawViewWalker() else{return false;};
        let mut node=el.clone();
        for _ in 0..12 {
            if let Ok(h)=node.CurrentNativeWindowHandle() && !h.is_invalid() {
                return GetAncestor(h,GA_ROOT)==owner && GetForegroundWindow()==owner;
            }
            let Ok(parent)=walker.GetParentElement(&node) else{return false;};
            node=parent;
        }
        false
    }
}

// A Chromium custom editor can expose a text caret without claiming Edit.
fn active_caret(el:&IUIAutomationElement) -> bool {
    use windows::Win32::UI::Accessibility::{IUIAutomationTextPattern2,UIA_TextPattern2Id};
    unsafe {
        let mut active=windows::core::BOOL::default();
        el.GetCurrentPatternAs::<IUIAutomationTextPattern2>(UIA_TextPattern2Id)
            .and_then(|p|p.GetCaretRange(&mut active)).is_ok() && active.as_bool()
    }
}

fn writable(el:&IUIAutomationElement, editor:bool) -> bool {
    let value=unsafe{el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
         .and_then(|p| p.CurrentIsReadOnly()).ok().map(|v|v.as_bool())};
    match value {
        Some(ro) => !ro,
        None => (editor || active_caret(el)) && !witness::read_only_selection(el),
    }
}

pub(crate) fn is_desktop_or_shell(hwnd: isize) -> bool {
    if hwnd == 0 {
        return true;
    }
    let mut buf = [0u16; 64];
    let len = unsafe { windows::Win32::UI::WindowsAndMessaging::GetClassNameW(probe::hwnd(hwnd), &mut buf) };
    if len <= 0 {
        return false;
    }
    let class = String::from_utf16_lossy(&buf[..len as usize]);
    matches!(
        class.as_str(),
        "Progman" | "WorkerW" | "Shell_TrayWnd" | "Shell_SecondaryTrayWnd" | "NotifyIconOverflowWindow"
    )
}

#[derive(Clone)]
enum Field {
    Native(isize),
    Automation(IUIAutomation, IUIAutomationElement, bool),
    Window((isize, Option<IUIAutomation>)),
}
pub(crate) struct BrowserFind(Field);
impl BrowserFind {
    pub(crate) fn focused(owner:isize) -> Option<Self> {
        use windows::Win32::UI::Accessibility::UIA_EditControlTypeId;
        let pid = probe::owner_of(probe::hwnd(owner)).0;
        let path = probe::image_path(pid)?;
        if !matches!(path.rsplit('\\').next()?.to_ascii_lowercase().as_str(), "chrome.exe"|"msedge.exe"|"brave.exe"|"chromium.exe") {
            return None;
        }
        let Field::Automation(api, edit, continuous) = Field::bind(pid,false)? else {return None;};
        unsafe {
            let id = edit.CurrentAutomationId().ok()?.to_string();
            let name = edit.CurrentName().ok()?.to_string().to_lowercase();
            if edit.CurrentControlType().ok()? != UIA_EditControlTypeId || !id.starts_with("view_")
                || !matches!(name.as_str(), "find"|"find in page"|"найти"|"найти на странице"|"поиск на странице") {
                return None;
            }
        }
        let result = Self(Field::Automation(api, edit, continuous));
        result.count_label().map(|_|()).and_then(|_|(crate::scene::window()==owner).then_some(result))
    }

    pub(crate) fn current(&self, owner:isize) -> bool {
        crate::scene::window()==owner && self.0.current(probe::owner_of(probe::hwnd(owner)).0)
    }

    fn count_label(&self) -> Option<String> {
        use windows::Win32::UI::Accessibility::UIA_StatusBarControlTypeId;
        let Field::Automation(api,edit,_) = &self.0 else {return None;};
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
        use windows::Win32::UI::Accessibility::*;
        // One focused-element snapshot replaces six cross-process calls.
        // No element, name, text or Value is cached across verifications.
        unsafe {
            let cache=api.CreateCacheRequest().ok()?;
            cache.SetTreeScope(TreeScope_Element).ok()?;
            for key in [UIA_ProcessIdPropertyId,UIA_ControlTypePropertyId,UIA_HasKeyboardFocusPropertyId,
                        UIA_IsPasswordPropertyId,UIA_IsEnabledPropertyId,UIA_IsOffscreenPropertyId] {
                cache.AddProperty(key).ok()?;
            }
            let el=api.GetFocusedElementBuildCache(&cache).or_else(|e| {
                // Chromium can briefly time out while rebuilding its accessibility tree.
                // Query again once, never retry input or relax any field checks.
                if matches!(e.code().0 as u32, 0x80131505 | 0x800705b4 | 0x8001010a) {
                    std::thread::sleep(Duration::from_millis(16));
                    api.GetFocusedElementBuildCache(&cache)
                } else { Err(e) }
            }).ok()?;
            let offscreen = el.CachedIsOffscreen().ok()?.as_bool();
            if !same_owner(api,&el,pid,el.CachedProcessId().ok()? as u32) || !el.CachedHasKeyboardFocus().ok()?.as_bool()
                || el.CachedIsPassword().ok()?.as_bool() || !el.CachedIsEnabled().ok()?.as_bool() {return None;}
            let kind=el.CachedControlType().ok()?;
            // Modern web/canvas editors (MathQuill, Monaco, CodeMirror, Google Docs, xterm,
            // Antigravity/Electron) intentionally focus a hidden 1x1/offscreen textarea inside
            // the active window. Allow it after confirming it is neither password nor sensitive.
            if offscreen {
                let name = el.CurrentName().ok().map(|s| s.to_string()).unwrap_or_default();
                if crate::drive::private_text(&name) || crate::drive::sensitive(&name) {
                    return None;
                }
            }

            if !writable(&el,kind==UIA_EditControlTypeId || kind==UIA_DocumentControlTypeId) {
                return None;
            }
            if el.CurrentIsPassword().ok()?.as_bool() || !el.CurrentHasKeyboardFocus().ok()?.as_bool(){return None;}
            Some(el)
        }
    }
    fn browser_address(pid:u32)->Option<Self> {
        // Reuse the UIA client that just verified the omnibox. A new client
        // can rebuild the whole accessibility tree on a large Chromium page.
        let path=probe::image_path(pid)?;
        if !crate::apps::is_browser_exe(&path) {return None;}
        let api=focus_api()?;
        let el=Self::focused(&api,pid,true)?;
        // SAFETY: this element already passed the focused editable-field checks.
        unsafe {
            if el.CurrentControlType().ok()?!=UIA_EditControlTypeId || !is_address_label(&el.CurrentName().ok()?.to_string()){return None;}
        }
        Some(Self::Automation(api,el,true))
    }
    fn bind(pid: u32, continuous: bool) -> Option<Self> {
        if let Some(h) = native_edit(pid).ok()? {
            return Some(Self::Native(h));
        }
        // Reuse only the apartment's client, never the previous focused element.
        let api = focus_api()?;
        let el = Self::focused(&api, pid, continuous)?;
        Some(Self::Automation(api, el, continuous))
    }
    // A custom surface needs a positively identified, non-protected focus.
    // A failed UIA query or a rejected ordinary edit is never a canvas grant.
    fn canvas_focus(api:&IUIAutomation, hwnd:isize, pid:u32) -> Option<IUIAutomationElement> {
        use windows::Win32::UI::Accessibility::*;
        if native_edit(pid)!=Ok(None) || crate::scene::window()!=hwnd
            || probe::owner_of(probe::hwnd(hwnd)).0!=pid {return None;}
        unsafe {
            let el=api.GetFocusedElement().ok()?;
            if !same_owner(api,&el,pid,el.CurrentProcessId().ok()? as u32)
                || el.CurrentIsPassword().ok()?.as_bool() || !el.CurrentIsEnabled().ok()?.as_bool()
                || !el.CurrentHasKeyboardFocus().ok()?.as_bool()
                || ![UIA_PaneControlTypeId,UIA_GroupControlTypeId,UIA_CustomControlTypeId,UIA_TextControlTypeId,
                     UIA_DocumentControlTypeId,UIA_EditControlTypeId,UIA_DataItemControlTypeId,UIA_ListItemControlTypeId]
                    .contains(&el.CurrentControlType().ok()?)
                || witness::read_only_selection(&el)
                || el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .is_ok_and(|p|p.CurrentIsReadOnly().map_or(true,|v|v.as_bool())) {return None;}
            let name=el.CurrentName().ok().map(|s| s.to_string()).unwrap_or_default();
            (!crate::drive::private_text(&name) && !crate::drive::sensitive(&name)
                && crate::scene::window()==hwnd).then_some(el)
        }
    }
    fn bind_canvas(hwnd:isize,pid:u32)->Option<Self> {
        let api=focus_api()?;
        let _el=Self::canvas_focus(&api,hwnd,pid)?;
        Some(Self::Window((hwnd,Some(api))))
    }
    /// Hotkey dictation binder: strictly enforces password protection (Hard Safety Core)
    /// and skips Desktop/Taskbar/WinDive, but NEVER rejects a real foreground application
    /// just because its Electron/Chromium/WebView UIA tree doesn't expose Edit/ValuePattern.
    fn bind_dictation(hwnd: isize, pid: u32) -> Option<Self> {
        if hwnd == 0 || pid == 0 || pid == std::process::id() || is_desktop_or_shell(hwnd) {
            return None;
        }
        // Hard Safety Core: native ES_PASSWORD / EM_GETPASSWORDCHAR -> immediate block.
        match native_edit(pid) {
            Err(()) => return None,
            Ok(Some(h)) => return Some(Self::Native(h)),
            Ok(None) => {}
        }
        // Hard Safety Core: UIA IsPassword -> immediate block.
        let api = focus_api();
        if let Some(ref uia) = api {
            if unsafe {
                uia.GetFocusedElement()
                    .ok()
                    .is_some_and(|el| el.CurrentIsPassword().is_ok_and(|v| v.as_bool()))
            } {
                return None;
            }
            if let Some(el) = Self::focused(uia, pid, true) {
                return Some(Self::Automation(uia.clone(), el, true));
            }
            // Do not blindly type into non-editable windows (e.g. Calculator buttons);
            // only allow Window fallback when UIA confirms a non-button canvas/pane/editor surface.
            if Self::canvas_focus(uia, hwnd, pid).is_some() {
                return Some(Self::Window((hwnd, api)));
            }
            return None;
        }
        None
    }
    // Equality on the bound, focused, non-password Edit only.
    fn equals(&self, text: &str) -> bool {
        use windows::Win32::{
            System::Variant::VARIANT,
            UI::Accessibility::{TreeScope_Element, UIA_ValueValuePropertyId},
        };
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
            // In continuous dictation, moving the caret between paragraphs/lines
            // inside Electron/Chromium/Word changes the child node without leaving
            // the editor; verifying a live non-password focused edit suffices.
            Self::Automation(api, bound, continuous) => Self::focused(api, pid, *continuous)
                .is_some_and(|now| {
                    *continuous
                        || unsafe { api.CompareElements(bound, &now).is_ok_and(|same| same.as_bool()) }
                }),
            Self::Window((hwnd, api)) => {
                crate::scene::window() == *hwnd
                    && probe::owner_of(probe::hwnd(*hwnd)).0 == pid
                    && native_edit(pid).is_ok()
                    && api.as_ref().is_none_or(|uia| unsafe {
                        uia.GetFocusedElement()
                            .ok()
                            .is_none_or(|el| !el.CurrentIsPassword().is_ok_and(|v| v.as_bool()))
                    })
            }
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
        if exact() {
            // Editors can briefly echo input before validation reverts the edit.
            std::thread::sleep(Duration::from_millis(45));
            if !valid() { return false; }
            if exact() { return valid(); }
        }
        if start.elapsed() >= patience { break; }
        std::thread::sleep(Duration::from_millis(25));
    }
    false
}

#[test]
fn delayed_dictation_proof_never_follows_focus_or_resends() {
    use std::cell::Cell;
    let reads=Cell::new(0);
    assert!(!confirm_prefix(|| {let i=reads.get();reads.set(i+1);i!=1}, || true, Duration::from_millis(180)));
    let transient = Cell::new(true);
    assert!(!confirm_prefix(|| true, || transient.replace(false), Duration::ZERO));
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
    // Only our own prefix and the empty editor’s original line terminator.
    prefix: Option<(String, &'static str)>,
    field: Field,
}
impl Recipient {
    fn bind(origin: &Origin) -> Option<Self> {
        Self::bind_field(origin, None)
    }
    fn bind_field(origin: &Origin, anchor_hwnd: Option<isize>) -> Option<Self> {
        let focus = super::voice::speech_focus(origin.hotkey);
        let idle = dictation::idle_since()?;
        let pid = probe::owner_of(probe::hwnd(focus.0)).0;
        if pid == 0 || pid == std::process::id() || !origin.valid() {
            return None;
        }
        let birth = probe::start_time(pid)?;
        // When an anchor is known in ANOTHER window (e.g. focus drifted to Paint/Calculator),
        // require a strict verified edit so Smart Caret-Lock pulls focus back to the real editor.
        // Inside the SAME anchored window, allow bind_dictation fallback so Chromium/Electron UIA
        // hiccups never drop phrase #2 into the clipboard.
        let field = if let Some(anchor) = anchor_hwnd {
            if focus.0 == anchor && origin.hotkey {
                Field::bind(pid, true).or_else(|| Field::bind_dictation(focus.0, pid))?
            } else {
                Field::bind(pid, true)?
            }
        } else if origin.hotkey {
            Field::bind_dictation(focus.0, pid)?
        } else {
            Field::bind(pid, true).or_else(|| Field::bind_canvas(focus.0, pid))?
        };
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
            prefix: ["", "\n", "\r\n"].into_iter().find(|v| field.equals(v)).map(|v| (String::new(), v)),
            field,
        };
        (origin.valid() && recipient.current()).then_some(recipient)
    }
    fn live(&self) -> bool {
        let same_window = if self.hotkey {
            self.focus.0 != 0 && crate::scene::window() == self.focus.0
        } else {
            addressed::valid_focus(self.focus, super::voice::speech_focus(false))
        };
        same_window && dictation::idle_since() == Some(self.stream.idle)
    }
    fn current(&self) -> bool {
        self.live() && probe::start_time(self.pid) == Some(self.birth) && self.field.current(self.pid) && self.live()
    }
}

struct CaretAnchor {
    edit: Field,
    hwnd: isize,
    pid: u32,
    birth: u64,
}

#[derive(Default)]
pub(super) struct Session {
    pub typing: Arc<AtomicBool>,
    active: bool,
    recipient: Option<Recipient>,
    anchor: Option<CaretAnchor>,
    pending: std::collections::VecDeque<String>,
    pub(super) clipboard: crate::clipboard::Pending,
}
impl Session {
    fn remember_anchor(&mut self, recipient: &Recipient) {
        let mut edit = recipient.field.clone();
        if let Field::Automation(_,_,continuous) = &mut edit { *continuous = false; }
        self.anchor = Some(CaretAnchor {
            hwnd: recipient.focus.0, pid: recipient.pid, birth: recipient.birth, edit,
        });
    }

    /// Smart Caret-Lock: if focus drifted to Desktop/Taskbar/Toast/WinDive (not a
    /// password field and not another intentional text editor), automatically
    /// restore focus back to the remembered editable window so the user doesn't
    /// have to manually click back onto the blinking caret.
    pub fn restore_caret(&mut self, origin: &mut Option<Origin>) -> bool {
        use windows::Win32::UI::WindowsAndMessaging::{IsIconic, IsWindow, IsWindowVisible};
        let Some(anchor) = self.anchor.as_ref() else { return false };
        // Never yank focus away from a password field (Hard Safety Core).
        if !clipboard_safe() {
            return false;
        }
        let target = probe::hwnd(anchor.hwnd);
        let alive = unsafe {
            IsWindow(Some(target)).as_bool()
                && IsWindowVisible(target).as_bool()
                && !IsIconic(target).as_bool()
        };
        if !alive
            || probe::owner_of(target).0 != anchor.pid
            || probe::start_time(anchor.pid) != Some(anchor.birth)
        {
            self.anchor = None;
            return false;
        }
        // Only auto-refocus when the current foreground is NOT already a valid
        // non-shell app window with a live text field (respect intentional window switches).
        let cur = crate::scene::window();
        if cur == anchor.hwnd && Field::bind(anchor.pid,true).is_some() {
            return origin.as_mut().is_some_and(|o| o.retarget_dictation(anchor.hwnd));
        }
        let cur_pid = probe::owner_of(probe::hwnd(cur)).0;
        let cur_is_real_app = cur != 0
            && cur_pid != 0
            && cur_pid != std::process::id()
            && !is_desktop_or_shell(cur);
        if cur_is_real_app && Field::bind(cur_pid, true).is_some() {
            return false;
        }
        let before = crate::voice::speech_input(true);
        crate::platform::win::input::activate_window(target);
        let deadline = Instant::now() + Duration::from_millis(90);
        while crate::scene::window() != anchor.hwnd && Instant::now() < deadline {
            std::thread::sleep(Duration::from_millis(8));
        }
        if crate::scene::window() != anchor.hwnd || !clipboard_safe() { return false; }
        // Activation may select a default button or panel. Keep the original
        // element in this apartment only, then verify live focus independently.
        if !anchor.edit.current(anchor.pid) {
            if Field::bind(anchor.pid,true).is_some() || before != crate::voice::speech_input(true) {
                return false;
            }
            let el = match &anchor.edit {
                Field::Native(edit) => {
                    use windows::Win32::UI::WindowsAndMessaging::*;
                    let h = probe::hwnd(*edit);
                    unsafe {
                        if probe::pid_of(h) != anchor.pid || GetAncestor(h, GA_ROOT) != target
                            || !IsWindowVisible(h).as_bool() || !witness::unmasked(*edit)
                            || GetWindowLongPtrW(h,GWL_STYLE) & (0x20|0x800|0x08000000) != 0 { return false; }
                        let Some(api) = focus_api() else { return false; };
                        let Ok(el) = api.ElementFromHandle(h) else { return false; };
                        el
                    }
                }
                Field::Automation(_, el, _) => el.clone(),
                Field::Window(_) => return false,
            };
            unsafe {
                if !el.CurrentIsPassword().is_ok_and(|p| !p.as_bool())
                    || !el.CurrentIsEnabled().is_ok_and(|p| p.as_bool())
                    || crate::scene::window() != anchor.hwnd || before != crate::voice::speech_input(true)
                    || el.SetFocus().is_err() { return false; }
            }
        }
        let until = Instant::now() + Duration::from_millis(150);
        loop {
            if crate::scene::window() != anchor.hwnd || before != crate::voice::speech_input(true) { return false; }
            if anchor.edit.current(anchor.pid) { break; }
            if Instant::now() >= until { return false; }
            std::thread::sleep(Duration::from_millis(6));
        }
        origin.as_mut().is_some_and(|o| o.retarget_dictation(anchor.hwnd))
    }

    pub fn suspend(&mut self) {
        self.typing.store(false, SeqCst);
        self.recipient = None;
    }
    pub fn cancel(&mut self) {
        self.pending.clear();
        self.suspend();
        self.anchor = None;
        self.active = false;
        self.clipboard = Default::default();
    }
    fn enqueue_pending(&mut self, text: &str) -> Result<(), String> {
        if text.trim().is_empty() || crate::drive::private_text(text) || crate::drive::sensitive(text) {
            return Err(CHANGED.into());
        }
        if self.pending.len() >= 8 {
            if let Some(old) = self.pending.pop_front() && clipboard_safe() {
                let _ = self.clipboard.append(&old);
            }
        }
        self.pending.push_back(text.to_owned());
        Ok(())
    }
    fn pause_reason(&self) -> &'static str {
        if let Some(r) = &self.recipient
            && probe::owner_of(probe::hwnd(addressed::focus().0)).0 == r.pid
            && probe::start_time(r.pid) == Some(r.birth)
        {
            return "Поле или ввод изменились. Для подтверждения нового поля скажите «Компьютер, включи диктовку».";
        }
        CHANGED
    }
    pub fn update(&mut self) -> Option<&'static str> {
        if self.recipient.as_ref().is_some_and(|r| !r.live()) {
            let reason = self.pause_reason();
            self.suspend();
            return Some(reason);
        }
        None
    }
    pub fn set(&mut self, on: bool, origin: Option<&Origin>) -> &'static str {
        self.cancel();
        if !on {
            return "Диктовка WinDive выключена. Слушаю команды.";
        }
        self.active = true;
        self.recipient = origin.and_then(Recipient::bind);
        if self.recipient.is_none() {
            return PICK;
        }
        self.typing.store(true, SeqCst);
        "Диктовка WinDive включена. Команды начинайте со слова «Компьютер»."
    }
    pub fn dictate(&mut self, engine: &mut Drive, text: &str, end: Instant, started: Instant) -> Result<(), String> {
        engine.sent_text = false;
        engine.verified_note = false;
        // Drain the release of the hotkey before executing. If focus moved or no
        // edit field is active (Alt+Tab, click away, closed popup), preserve the
        // dictated phrase in the clipboard buffer unless focus is a password field.
        if engine.origin.as_ref().is_some_and(|origin| origin.hotkey) {
            use windows::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_RWIN, VK_MENU};
            let held = || [VK_CONTROL, VK_LWIN, VK_RWIN, VK_MENU].iter()
                .any(|key| unsafe { GetAsyncKeyState(key.0 as i32) } < 0);
            let deadline = Instant::now() + Duration::from_millis(650);
            while held() {
                engine.check(false)?;
                if Instant::now() >= deadline {
                    return Err("Отпустите горячие клавиши и повторите фразу.".into());
                }
                std::thread::sleep(Duration::from_millis(8));
            }
            engine.check(false)?;
            if !engine.origin.as_ref().is_some_and(Origin::valid) {
                let refreshed = engine.origin.as_mut().is_some_and(Origin::refresh_for_dictation)
                    || self.restore_caret(&mut engine.origin);
                if !refreshed {
                    self.suspend();
                    if dictation::idle_since().is_some_and(|idle| idle < end) && clipboard_safe() {
                        // Queue once in RAM instead of flashing "Верните курсор" on a momentary focus hop;
                        // only fall back to clipboard if desktop/no-window persists across phrases.
                        if self.pending.is_empty() {
                            return self.enqueue_pending(text);
                        }
                        let mut batch: Vec<String> = self.pending.drain(..).collect();
                        batch.push(text.to_owned());
                        crate::overlay::answer(crate::scene::window(), crate::i18n::bi(
                            "Return cursor to a field · text in clipboard (Ctrl+V)",
                            "Верните курсор в поле · текст в буфере (Ctrl+V)"), None);
                        return self.clipboard.append(&batch.join(" "));
                    }
                    return Err(CHANGED.into());
                }
            }
        }
        // A click or Alt+Tab invalidates the old lease, not the dictation session.
        // Patiently rebind the focused editor (surviving brief Chromium/Electron UIA flickers)
        // instead of dropping a phrase into clipboard and flashing a false error.
        if self.recipient.as_ref().is_some_and(|r| !r.live()) {
            self.suspend();
        }
        if self.recipient.is_none() {
            let is_hotkey = engine.origin.as_ref().ok_or_else(|| CHANGED.to_owned())?.hotkey;
            let anchor_hwnd = is_hotkey.then(|| self.anchor.as_ref().map(|a| a.hwnd)).flatten();
            let mut bound = engine.origin.as_ref().and_then(|o| Recipient::bind_field(o, anchor_hwnd));
            if bound.is_none() && is_hotkey && self.restore_caret(&mut engine.origin) {
                if let Some(ref o) = engine.origin {
                    bound = Recipient::bind_field(o, anchor_hwnd);
                }
            }
            if bound.is_none() && is_hotkey {
                for _ in 0..4 {
                    std::thread::sleep(Duration::from_millis(40));
                    engine.check(false)?;
                    let _ = engine.origin.as_mut().is_some_and(Origin::refresh_for_dictation);
                    let Some(ref o) = engine.origin else { break };
                    bound = Recipient::bind_field(o, anchor_hwnd);
                    if bound.is_some() { break; }
                }
            }
            let origin = engine.origin.as_ref().ok_or_else(|| CHANGED.to_owned())?;
            let Some(mut recipient) = bound else {
                if dictation::idle_since().is_none_or(|idle| idle >= end) && !origin.hotkey {
                    return Err(LEASE_CHANGED.into());
                }
                if origin.hotkey && clipboard_safe() {
                    // Never lose phrase #1 into a non-editor window (e.g. Calculator): hold in RAM
                    // queue so all phrases flush in order once focus returns to a real editor.
                    if self.pending.len() < 3 {
                        return self.enqueue_pending(text);
                    }
                    let mut batch: Vec<String> = self.pending.drain(..).collect();
                    batch.push(text.to_owned());
                    crate::overlay::answer(crate::scene::window(), crate::i18n::bi(
                        "Return cursor to a field · text in clipboard (Ctrl+V)",
                        "Верните курсор в поле · текст в буфере (Ctrl+V)"), None);
                    return self.clipboard.append(&batch.join(" "));
                }
                if !origin.valid() { return Err(CHANGED.into()); }
                return Err(FIELD_UNAVAILABLE.into());
            };
            if recipient.stream.idle >= end && !origin.hotkey { return Err(LEASE_CHANGED.into()); }
            if origin.hotkey {
                crate::diagnostic::step("dictate", if self.active { "field_rebound" } else { "field_bound" });
                crate::health(format_args!("dictation_field verified=true rebound={}", self.active));
            }
            if !matches!(recipient.field, Field::Window(_)) {
                let already_nonempty = recipient.prefix.is_none();
                recipient.stream.append = already_nonempty
                    || (self.active && self.anchor.as_ref().is_some_and(|a|
                        a.hwnd == recipient.focus.0 && a.pid == recipient.pid && a.birth == recipient.birth));
                self.remember_anchor(&recipient);
            }
            recipient.stream.last = started.max(recipient.stream.idle).min(end.checked_sub(Duration::from_millis(1)).unwrap_or(end));
            self.recipient = Some(recipient);
            self.active = true;
            self.typing.store(true, SeqCst);
        }
        // Flush any queued RAM phrases in exact order before typing the current phrase (each inserted once).
        if !self.pending.is_empty() {
            let mut combined = self.pending.drain(..).collect::<Vec<_>>().join(" ");
            if !combined.is_empty() {
                combined.push(' ');
            }
            combined.push_str(text);
            return self.insert(engine, &combined, end);
        }
        self.insert(engine, text, end)
    }
    pub fn insert(&mut self, engine: &mut Drive, text: &str, end: Instant) -> Result<(), String> {
        let Some(recipient) = self.recipient.as_mut() else {
            return Err(CHANGED.into());
        };
        let bound = recipient.hotkey;
        if !bound && dictation::idle_since() != Some(recipient.stream.idle) {
            self.suspend();
            return Err(LEASE_CHANGED.into());
        }
        if bound && dictation::idle_since() != Some(recipient.stream.idle) {
            // Harmless click/key inside the same live editor: refresh idle lease without dropping text.
            if let Some(now_idle) = dictation::idle_since() && recipient.field.current(recipient.pid) {
                recipient.stream.idle = now_idle;
            } else {
                self.suspend();
                if clipboard_safe() {
                    return self.enqueue_pending(text);
                }
                return Err(LEASE_CHANGED.into());
            }
        }
        if !recipient.current() {
            let reason = self.pause_reason();
            self.suspend();
            if bound && clipboard_safe() {
                return self.enqueue_pending(text);
            }
            return Err(reason.into());
        }
        let Some(literal) = recipient
            .stream
            .accept(text, end, Instant::now(), dictation::idle_since(), recipient.hotkey)
        else {
            self.suspend();
            return Err(CHANGED.into());
        };
        let mut expected = recipient.prefix.take().and_then(|(mut prefix, suffix)| {
            if prefix.len() + literal.len() > 8192 || !recipient.field.equals(&format!("{prefix}{suffix}")) {
                return None;
            }
            prefix.push_str(&literal);
            Some((prefix, suffix))
        });
        let outcome = if bound {
            let proof = TextWitness::bound(recipient, &literal, &mut expected);
            engine.insert_bound(&literal, &proof)
        } else {
            engine.insert_literal(&literal)
        };
        if outcome.is_ok() && let Some((expected, suffix)) = expected {
            // A provider may keep the empty paragraph terminator or remove it on first input.
            // Require two identical whole-field receipts, never trim arbitrary whitespace.
            let marked = format!("{expected}{suffix}");
            let matches = || {
                if recipient.field.equals(&expected) { Some("") }
                else if !suffix.is_empty() && recipient.field.equals(&marked) { Some(suffix) }
                else { None }
            };
            let seen = std::cell::Cell::new(None);
            engine.verified_note = confirm_prefix(
                || !engine.stop.load(SeqCst) && recipient.current(),
                || matches().is_some_and(|end| seen.replace(Some(end)).is_none_or(|old| old == end)),
                if bound { Duration::from_millis(250) } else { Duration::ZERO },
            );
            if engine.verified_note { recipient.prefix = seen.get().map(|end| (expected, end)); }
        }
        if outcome.is_err() {
            self.suspend();
            // If typing was rejected before any character was sent (e.g. momentary
            // focus hop), queue once in RAM instead of losing text or flashing a false error.
            if bound && !engine.sent_text && clipboard_safe() && self.enqueue_pending(text).is_ok() {
                return Ok(());
            }
        }
        outcome
    }
    pub fn boundary(&mut self) {
        if let Some(r) = self.recipient.as_mut() {
            r.prefix = None;
            r.stream.append = false
        }
    }
}

#[test]
fn clipboard_fallback_preserves_phrases_across_suspend_and_clears_on_cancel() {
    let mut session = Session::default();
    session.active = true;
    session.suspend();
    assert!(session.clipboard.append("Первая фраза после переключения окна.").is_ok());
    assert!(session.clipboard.append("Вторая фраза.").is_ok());
    assert!(session.clipboard.append("мой пароль 12345").is_err());
    assert!(session.clipboard.active());
    session.cancel();
    assert!(!session.clipboard.active());
}
