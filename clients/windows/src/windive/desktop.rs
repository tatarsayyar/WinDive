//! Foreground-only UIA control. No clipboard, pixels or field values in planning.
use crate::{R, require, speech::audio::Com};
use serde_json::{Value as V, json};
use std::net::{Ipv4Addr, TcpStream};
use std::sync::Mutex;
use std::time::{Duration, Instant};
use std::{io::Write, thread};
use windows::Win32::Graphics::Gdi::IntersectRect;
use windows::Win32::UI::Accessibility::IUIAutomationElement as Element;
use windows::Win32::{
    Foundation::{CloseHandle, HWND, LPARAM, POINT, RECT},
    Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
    System::{
        Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        Threading::{OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW},
    },
    UI::{Accessibility::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
};

pub static ACTIONS: &[(&str, &str)] = &[
    ("next_tab", "Move to the next tab"),
    ("previous_tab", "Move to the previous tab"),
    ("back", "Navigate back"),
    ("forward", "Navigate forward"),
    ("scroll_down", "Scroll down"),
    ("scroll_up", "Scroll up"),
    ("page_top", "Move to the top of the page"),
    ("page_bottom", "Move to the bottom of the page"),
];

// Modifier, virtual key, repeat count. Only exact aliases can produce a chord.
type Action = (u16, u16, u32);
const NEW_TAB: Action = (0x11, 0x54, 1);
fn parse(command: &str) -> Option<Action> {
    let lower = command.trim().to_lowercase();
    let cmd = lower.trim_end_matches(['.', '!', '?', ' ', '。']);
    let next = "next_tab|next tab|следующая вкладка|следующую вкладку|перейти на следующую вкладку|переключись на следующую вкладку";
    let previous = "previous_tab|previous tab|предыдущая вкладка|предыдущую вкладку";
    let aliases = [
        (NEW_TAB, "открой новую вкладку|новая вкладка|open new tab"),
        ((0x11, 0x09, 1), next),
        ((0x11, 0x21, 1), previous),
        ((0x12, 0x25, 1), "back|go back|назад"),
        ((0x12, 0x27, 1), "forward|go forward|вперёд|вперед"),
        ((0, 0x28, 3), "scroll_down|scroll down|прокрути вниз|вниз"),
        ((0, 0x26, 3), "scroll_up|scroll up|прокрути вверх|вверх"),
        ((0x11, 0x24, 1), "page_top|top of page|в начало страницы"),
        ((0x11, 0x23, 1), "page_bottom|bottom of page|в конец страницы"),
    ];
    aliases
        .into_iter()
        .find_map(|(action, names)| names.split('|').any(|s| s == cmd).then_some(action))
}
fn sensitive(s: &str) -> bool {
    let s = s.to_lowercase();
    "password|passwd|passcode|one-time|otp|pin code|pin-code|security answer|verification code|security code|\
     credit card|debit card|card number|cardholder|card holder|cc-number|cc-exp|cc-csc|expiry|expiration|payment|\
     billing|checkout|платёж|платеж|оплат|cvv|cvc|iban|bank account|парол|код подтверждения|защитный код|\
     номер карты|банковск|счёт|счет"
        .split('|')
        .any(|term| s.contains(term))
}
fn valid_text(s: &str) -> bool {
    !s.is_empty() && s.encode_utf16().count() <= 1024 && s.chars().all(|c| !c.is_control())
}
// UIA may hide HTML input types: require a known label (not proof against misleading providers).
fn safe_edit_label(s: &str) -> bool {
    let label = s.trim().to_lowercase();
    "search|search box|search field|find|query|поиск|запрос|поиск по сайту|найти|message|message input|write a message|comment|reply|\
     сообщение|написать сообщение|комментарий|ответ"
        .split('|')
        .any(|term| term == label)
}

fn eligible_pid(hwnd: HWND) -> Option<u32> {
    let mut pid = 0;
    let tid = unsafe { GetWindowThreadProcessId(hwnd, Some(&mut pid)) };
    (tid != 0 && pid != 0 && pid != std::process::id()).then_some(pid)
}
// Fail closed on protected, unavailable or offscreen surfaces.
fn surface(hwnd: HWND) -> R<RECT> {
    let (mut r, mut affinity, mut cloaked) = (RECT::default(), 0u32, 0u32);
    unsafe {
        let visible = !IsIconic(hwnd).as_bool() && IsWindowVisible(hwnd).as_bool();
        GetWindowRect(hwnd, &mut r)?;
        GetWindowDisplayAffinity(hwnd, &mut affinity)?;
        DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), 4)?;
        require(
            visible && affinity == 0 && cloaked == 0,
            "foreground capture unavailable",
        )?;
        let (x, y) = (GetSystemMetrics(SM_XVIRTUALSCREEN), GetSystemMetrics(SM_YVIRTUALSCREEN));
        r.left = r.left.max(x);
        r.top = r.top.max(y);
        r.right = r.right.min(x.saturating_add(GetSystemMetrics(SM_CXVIRTUALSCREEN)));
        r.bottom = r.bottom.min(y.saturating_add(GetSystemMetrics(SM_CYVIRTUALSCREEN)));
    }
    require(r.left < r.right && r.top < r.bottom, "window offscreen")?;
    Ok(r)
}
fn frame(hwnd: HWND, r: RECT) -> R<Vec<u32>> {
    let (w_px, h_px) = (240, 135);
    use windows::Win32::Graphics::Gdi::*;
    require(unsafe { GetForegroundWindow() } == hwnd, "focus changed")?;
    // Capture the visible desktop, not an application's uncomposited window DC.
    let w = r.right.saturating_sub(r.left);
    let h = r.bottom.saturating_sub(r.top);
    require(w <= 32768 && h <= 32768, "invalid window bounds")?;
    unsafe {
        let mut ok = false;
        let pixels = crate::overlay::pixels(w_px, h_px, |dc| {
            let src = GetDC(None);
            if !src.is_invalid() {
                ok = StretchBlt(dc, 0, 0, w_px, h_px, Some(src), r.left, r.top, w, h, SRCCOPY).as_bool();
                ReleaseDC(None, src);
            }
        })?;
        require(ok && GetForegroundWindow() == hwnd, "capture or focus lost")?;
        // Protected or unavailable surfaces can produce a uniform black frame.
        require(pixels.iter().any(|p| p & 0x00ffffff != 0), "blank capture")?;
        Ok(pixels)
    }
}
fn fingerprint_rect(hwnd: HWND, r: RECT) -> R<u64> {
    let mix = |hash: u64, p: u32| (hash ^ (p & 0xffffff) as u64).wrapping_mul(0x100000001b3);
    Ok(frame(hwnd, r)?.into_iter().fold(0xcbf29ce484222325, mix))
}
fn fingerprint(hwnd: HWND) -> R<u64> {
    fingerprint_rect(hwnd, surface(hwnd)?)
}
fn area(a: RECT, b: RECT) -> i64 {
    let w = i64::from(a.right.min(b.right) - a.left.max(b.left)).max(0);
    let h = i64::from(a.bottom.min(b.bottom) - a.top.max(b.top)).max(0);
    w * h
}
fn scroll_points(r: RECT) -> [POINT; 7] {
    let x = |p| r.left + (r.right - r.left) * p / 100;
    let y = |p| r.top + (r.bottom - r.top) * p / 100;
    [
        POINT { x: x(50), y: y(50) },
        POINT { x: x(50), y: y(72) },
        POINT { x: x(25), y: y(50) },
        POINT { x: x(75), y: y(50) },
        POINT { x: x(50), y: y(28) },
        POINT { x: x(25), y: y(72) },
        POINT { x: x(75), y: y(72) },
    ]
}

pub struct Focus {
    automation: IUIAutomation,
    element: Element,
    root: Element,
    pid: u32,
    hwnd: HWND,
    _com: Com,
}
const PAGE_CONTROLS: [UIA_CONTROLTYPE_ID; 3] = [
    UIA_EditControlTypeId,
    UIA_ButtonControlTypeId,
    UIA_HyperlinkControlTypeId,
];
fn kind(id: UIA_CONTROLTYPE_ID) -> &'static str {
    let extra = [UIA_TabItemControlTypeId, UIA_DocumentControlTypeId];
    let names = ["edit", "button", "link", "tab", "document"];
    let mut ids = PAGE_CONTROLS.into_iter().chain(extra);
    ids.position(|k| k == id).map_or("other", |i| names[i])
}
fn types(a: &IUIAutomation, ids: &[UIA_CONTROLTYPE_ID]) -> windows::core::Result<IUIAutomationCondition> {
    let one = |id: UIA_CONTROLTYPE_ID| unsafe { a.CreatePropertyCondition(UIA_ControlTypePropertyId, &id.0.into()) };
    ids[1..]
        .iter()
        .try_fold(one(ids[0])?, |c, &id| unsafe { a.CreateOrCondition(&c, &one(id)?) })
}
fn usable(e: &Element) -> R<bool> {
    unsafe {
        Ok(!e.CurrentIsPassword()?.as_bool() && e.CurrentIsEnabled()?.as_bool() && !e.CurrentIsOffscreen()?.as_bool())
    }
}
fn release_modifiers() -> R {
    let held = [0x10, 0x11, 0x12, 0x5b, 0x5c]
        .into_iter()
        .any(|k| unsafe { GetAsyncKeyState(k) } < 0);
    require(!held, "release modifier keys first")
}
impl Focus {
    fn capture() -> R<Self> {
        let hwnd = unsafe { GetForegroundWindow() };
        let pid = eligible_pid(hwnd).ok_or("no eligible foreground window")?;
        let _com = Com::new(false)?;
        let automation: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)? };
        let root = unsafe { automation.ElementFromHandle(hwnd)? };
        let element = unsafe { automation.GetFocusedElement() }.unwrap_or_else(|_| root.clone());
        Ok(Self {
            automation,
            element,
            root,
            pid,
            hwnd,
            _com,
        })
    }
    fn check_path(&self, mut node: Element, root: &Element, check: impl Fn(&Element) -> R) -> R {
        let a = &self.automation;
        unsafe {
            let walker = a.RawViewWalker()?;
            for _ in 0..64 {
                check(&node)?;
                if a.CompareElements(&node, root)?.as_bool() {
                    return Ok(());
                }
                node = walker.GetParentElement(&node)?;
            }
        }
        Err("element outside foreground window".into())
    }
    fn active(&self) -> R {
        pinned((self.hwnd, self.pid))
    }
    fn current(&self, typing: bool) -> R<Element> {
        self.active()?;
        let current = unsafe { self.automation.GetFocusedElement()? };
        let same = unsafe { self.automation.CompareElements(&current, &self.element)? }.as_bool();
        let focused = unsafe { current.CurrentHasKeyboardFocus()? }.as_bool();
        // Browser documents can briefly clear this flag after navigation.
        let focused = focused || !typing && unsafe { current.CurrentControlType()? } == UIA_DocumentControlTypeId;
        require(same && focused && usable(&current)?, "unsafe or changed focus")?;
        Ok(current)
    }
    fn check(&self, typing: bool) -> R {
        if !typing {
            self.active()?;
            require(safe_window(&self.title()?), "sensitive window")?;
            return release_modifiers();
        }
        let current = self.current(true)?;
        let name = unsafe { current.CurrentName()? }.to_string();
        let label = unsafe { current.CurrentLabeledBy().and_then(|e| e.CurrentName()) };
        let labels = [name, label.unwrap_or_default().to_string()];
        let edit = unsafe { current.CurrentControlType()? } == UIA_EditControlTypeId;
        let known = labels.iter().any(|s| safe_edit_label(s));
        require(edit && known && !labels.iter().any(|s| sensitive(s)), "unverified edit")?;
        let value: IUIAutomationValuePattern = unsafe { current.GetCurrentPatternAs(UIA_ValuePatternId)? };
        require(!unsafe { value.CurrentIsReadOnly()? }.as_bool(), "read-only field")?;
        // Renderer PIDs may differ; always verify ancestry.
        require(safe_window(&self.title()?), "sensitive window")?;
        self.check_path(current, &self.root, |e| unsafe {
            let bad = "sensitive context";
            require(!e.CurrentIsPassword()?.as_bool(), bad)?;
            let id = [e.CurrentName()?, e.CurrentAutomationId()?];
            let hints = [e.CurrentHelpText()?, e.CurrentAriaProperties()?];
            require(!id.iter().chain(&hints).any(|s| sensitive(&s.to_string())), bad)?;
            Ok(())
        })?;
        self.revalidate(true)
    }
    fn revalidate(&self, typing: bool) -> R {
        if typing {
            self.current(true)?;
        }
        release_modifiers()?;
        self.active()
    }
}
fn input(r#type: INPUT_TYPE) -> INPUT {
    INPUT {
        r#type,
        ..Default::default()
    }
}
fn key(vk: u16, scan: u16, flags: u32) -> INPUT {
    let mut event = input(INPUT_KEYBOARD);
    event.Anonymous.ki.wVk = VIRTUAL_KEY(vk);
    event.Anonymous.ki.wScan = scan;
    event.Anonymous.ki.dwFlags = KEYBD_EVENT_FLAGS(flags);
    event
}
fn send(inputs: &[INPUT]) -> R {
    let inject = |keys: &[INPUT]| unsafe { SendInput(keys, size_of::<INPUT>() as i32) as usize };
    let sent = inject(inputs);
    // One nested chord or down/up pairs: finish only outstanding releases on a partial send.
    if sent > 0 && sent < inputs.len() {
        let up = |event: &INPUT| unsafe { event.Anonymous.ki.dwFlags.contains(KEYEVENTF_KEYUP) };
        if up(&inputs[sent]) {
            let releases = inputs[sent..].iter().take_while(|i| up(i)).count();
            inject(&inputs[sent..sent + releases]);
        } else if !up(&inputs[sent - 1]) {
            inject(&inputs[inputs.len() - 1..]); // Only the modifier went down.
        }
    }
    require(sent == inputs.len(), "input was not fully accepted")
}
fn chord(modifier: u16, vk: u16) -> R {
    let flags = u32::from(matches!(vk, 0x21..=0x28));
    let (down, up) = (key(vk, 0, flags), key(vk, 0, flags | 2));
    let keys = [key(modifier, 0, 0), down, up, key(modifier, 0, 2)];
    send(if modifier == 0 { &keys[1..3] } else { &keys })
}

struct Guard {
    key: (isize, Action),
    states: Vec<u64>,
    at: Instant,
    blocked: bool,
}
impl Guard {
    fn new(hwnd: isize, action: Action, before: u64, at: Instant) -> Self {
        Self {
            key: (hwnd, action),
            states: vec![before],
            at,
            blocked: false,
        }
    }
    fn matches(&self, hwnd: isize, action: Action, before: u64, now: Instant) -> bool {
        let recent = now.saturating_duration_since(self.at) < Duration::from_secs(10);
        recent && self.key == (hwnd, action) && self.states.last() == Some(&before)
    }
    fn record(&mut self, after: u64, now: Instant) -> bool {
        self.blocked = self.states.contains(&after);
        if self.states.len() == 16 {
            self.states.remove(0);
        }
        self.states.push(after);
        self.at = now;
        self.blocked
    }
}
static HISTORY: Mutex<Option<Guard>> = Mutex::new(None);
static EXECUTION: Mutex<()> = Mutex::new(());

fn verify_change(guard: &mut Guard, before: u64, after: u64, now: Instant) -> R {
    let cycle = guard.record(after, now);
    require(after != before, "no visible change verified")?;
    require(!cycle, "navigation cycle detected")
}
fn act(focus: &Focus, action: Action) -> R {
    if action == NEW_TAB {
        browser_pid(focus.hwnd)?;
    }
    let before = fingerprint(focus.hwnd)?;
    let mut history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let hwnd = focus.hwnd.0 as isize;
    let at = Instant::now();
    let guard = match history.as_mut() {
        Some(g) if g.matches(hwnd, action, before, at) => g,
        _ => history.insert(Guard::new(hwnd, action, before, at)),
    };
    require(!guard.blocked, "repeated navigation cycle stopped")?;
    let (modifier, vk, count) = action;
    for _ in 0..count {
        focus.check(false)?;
        chord(modifier, vk)?;
        thread::sleep(Duration::from_millis(35));
    }
    // A changed fingerprint is a heuristic: animation can also change it.
    let mut after = before;
    poll_change(24, || {
        focus.active()?;
        after = fingerprint(focus.hwnd)?;
        Ok(after != before)
    })?;
    verify_change(guard, before, after, Instant::now())
}
fn minimize_command(command: &str) -> bool {
    let cmd = command.trim().trim_end_matches(['.', '!', '?']).to_lowercase();
    matches!(cmd.as_str(), "сверни окно" | "сверни текущее окно" | "minimize window")
}
fn type_batches(mut text: &str, mut check: impl FnMut() -> R, mut emit: impl FnMut(&[INPUT]) -> R) -> R {
    // Split on scalar boundaries, never between UTF-16 surrogates.
    let pair = |u| [key(0, u, 4), key(0, u, 6)];
    while !text.is_empty() {
        let end = text.char_indices().nth(32).map_or(text.len(), |(i, _)| i);
        let (batch, rest) = text.split_at(end);
        check()?;
        emit(&batch.encode_utf16().flat_map(pair).collect::<Vec<_>>())?;
        text = rest;
    }
    check()
}
fn dictate(focus: &Focus, text: &str, verify_value: bool) -> R {
    require(valid_text(text), "invalid dictation length or control characters")?;
    focus.check(true)?;
    let revalidate = || focus.revalidate(true);
    if !verify_value {
        return type_batches(text, revalidate, send);
    }
    let value: IUIAutomationValuePattern = unsafe { focus.element.GetCurrentPatternAs(UIA_ValuePatternId)? };
    revalidate()?;
    let before = unsafe { value.CurrentValue()? };
    type_batches(text, revalidate, send)?;
    verify(|| {
        revalidate()?;
        let now = unsafe { value.CurrentValue()? };
        Ok(now != before && now.to_string().contains(text))
    })
}
pub fn observe() -> R<Focus> {
    let f = Focus::capture()?;
    f.check(false)?;
    Ok(f)
}
fn pinned((hwnd, pid): (HWND, u32)) -> R {
    crate::check()?;
    let active = unsafe { GetForegroundWindow() } == hwnd && eligible_pid(hwnd) == Some(pid);
    require(active, "focus changed")
}
fn navigate_route<T>(id: &str, scroll: impl FnOnce(bool) -> R<T>, keys: impl FnOnce(Action) -> R<T>) -> R<T> {
    match id {
        "page_down" | "scroll_down" => scroll(true),
        "page_up" | "scroll_up" => scroll(false),
        _ => keys(parse(id).ok_or("unsupported navigation")?),
    }
}
impl Focus {
    pub fn kind(&self) -> R<&'static str> {
        Ok(kind(unsafe { self.element.CurrentControlType()? }))
    }
    pub fn navigate(&self, id: &str) -> R {
        let _lock = EXECUTION.lock().unwrap_or_else(|e| e.into_inner());
        navigate_route(id, |down| self.scroll(&self.page()?, down), |a| act(self, a))
    }
    // Defer text names until the input-field ancestry check.
    fn elements(&self, root: &Element, ids: &[UIA_CONTROLTYPE_ID]) -> R<Vec<Element>> {
        let bounds = surface(self.hwnd)?;
        let page = unsafe { root.CurrentBoundingRectangle()? };
        let visible = |r| intersects(bounds, r) && intersects(page, r);
        unsafe {
            let a = &self.automation;
            let mut condition = types(a, ids)?;
            for (property, flag) in [
                (UIA_IsOffscreenPropertyId, false),
                (UIA_IsPasswordPropertyId, false),
                (UIA_IsEnabledPropertyId, true),
            ] {
                condition = a.CreateAndCondition(&condition, &a.CreatePropertyCondition(property, &flag.into())?)?;
            }
            let cache = a.CreateCacheRequest()?;
            cache.AddProperty(UIA_BoundingRectanglePropertyId)?;
            if ids != [UIA_DocumentControlTypeId] && ids != [UIA_TextControlTypeId] {
                cache.AddProperty(UIA_ControlTypePropertyId)?;
                cache.AddProperty(UIA_NamePropertyId)?;
                cache.AddProperty(UIA_HasKeyboardFocusPropertyId)?;
            }
            let list = root.FindAllBuildCache(TreeScope_Descendants, &condition, &cache)?;
            Ok((0..list.Length()?)
                .filter_map(|i| list.GetElement(i).ok())
                .filter(|e| e.CachedBoundingRectangle().is_ok_and(visible))
                .take(128)
                .collect())
        }
    }
    fn page(&self) -> R<Element> {
        let bounds = surface(self.hwnd)?;
        let docs = self.elements(&self.root, &[UIA_DocumentControlTypeId])?;
        Ok(docs
            .into_iter()
            .max_by_key(|d| unsafe { d.CachedBoundingRectangle() }.map_or(0, |r| area(bounds, r)))
            .unwrap_or_else(|| self.root.clone()))
    }
    pub fn read_screen(&self) -> R<String> {
        self.check(false)?;
        let title = self.title()?;
        require(safe_window(&title), "sensitive window")?;
        let page = self.page()?;
        let safe = |e: &Element| unsafe {
            let edit = e.CurrentControlType()? == UIA_EditControlTypeId;
            require(!edit && !e.CurrentIsPassword()?.as_bool(), "input field")
        };
        self.check_path(page.clone(), &self.root, safe)?;
        let nodes = self.elements(&page, &[UIA_TextControlTypeId])?;
        let text = if nodes.is_empty() && unsafe { page.CurrentControlType()? } == UIA_DocumentControlTypeId {
            // Text-only document providers may not expose individual Text nodes. Never read a form range.
            unsafe {
                let a = &self.automation;
                let edit = types(a, &[UIA_EditControlTypeId])?;
                let password = a.CreatePropertyCondition(UIA_IsPasswordPropertyId, &true.into())?;
                let fields = page.FindAll(TreeScope_Descendants, &a.CreateOrCondition(&edit, &password)?)?;
                require(fields.Length()? == 0, "cannot read form ranges")?;
                let pattern: IUIAutomationTextPattern = page.GetCurrentPatternAs(UIA_TextPatternId)?;
                let ranges = pattern.GetVisibleRanges()?;
                let text = |i| Some(ranges.GetElement(i).ok()?.GetText(1500).ok()?.to_string());
                excerpt((0..ranges.Length()?.min(32)).filter_map(text))
            }
        } else {
            let readable = |e: &Element| self.check_path(e.clone(), &page, safe).is_ok();
            let name = |e: Element| Some(unsafe { e.CurrentName() }.ok()?.to_string());
            excerpt(nodes.into_iter().filter(readable).take(48).filter_map(name))
        };
        self.check(false)?;
        let stable = current_page(&title, &self.title()?)?;
        require(stable && !text.is_empty(), "unstable text")?;
        Ok(text)
    }
    fn title(&self) -> R<String> {
        Ok(unsafe { self.root.CurrentName()? }.to_string())
    }
    fn unobstructed_point(&self, r: RECT) -> Option<POINT> {
        scroll_points(r)
            .into_iter()
            .find(|&p| unsafe { GetAncestor(WindowFromPoint(p), GA_ROOT) == self.hwnd })
    }
    fn scroll(&self, doc: &Element, down: bool) -> R {
        if unsafe { doc.CurrentControlType()? } == UIA_DocumentControlTypeId
            && let Ok(pattern) = unsafe { doc.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId) }
        {
            let percent = || unsafe { pattern.CurrentVerticalScrollPercent() }.unwrap_or(-1.);
            let before = percent();
            let direction = [ScrollAmount_LargeDecrement, ScrollAmount_LargeIncrement][down as usize];
            self.check(false)?;
            if (0. ..=100.).contains(&before)
                && unsafe { pattern.Scroll(ScrollAmount_NoAmount, direction) }.is_ok()
                && poll_change(35, || {
                    self.active()?;
                    let after = percent();
                    Ok((0. ..=100.).contains(&after) && if down { after > before } else { after < before })
                })?
            {
                return Ok(());
            }
        }
        // Restrict verification to the document, ignoring a blinking caret in browser chrome.
        let mut r = RECT::default();
        unsafe { IntersectRect(&mut r, &surface(self.hwnd)?, &doc.CurrentBoundingRectangle()?).ok()? };
        let before = frame(self.hwnd, r)?;
        let changed = || {
            self.active()?;
            let after = frame(self.hwnd, r)?;
            let differences = before.iter().zip(after).filter(|(a, b)| (**a ^ b) & 0xffffff != 0);
            Ok(differences.count() > 12)
        };
        self.check(false)?;
        if self.wheel(r, down)? && poll_change(16, changed)? {
            return Ok(());
        }
        // Pull focus out of browser chrome (e.g. Omnibox) before PageDown/PageUp fallback.
        self.check(false)?;
        if unsafe { doc.CurrentControlType()? } == UIA_DocumentControlTypeId {
            let _ = unsafe { doc.SetFocus() };
            thread::sleep(Duration::from_millis(50));
        }
        self.check(false)?;
        chord(0, if down { 0x22 } else { 0x21 })?;
        verify(changed)
    }
    fn wheel(&self, r: RECT, down: bool) -> R<bool> {
        let Some(target) = self.unobstructed_point(r) else {
            return Ok(false);
        };
        let (mut old, mut pos) = (POINT::default(), POINT::default());
        let mut wheel = input(INPUT_MOUSE);
        wheel.Anonymous.mi.dwFlags = MOUSEEVENTF_WHEEL;
        wheel.Anonymous.mi.mouseData = (if down { -480i32 } else { 480 }) as u32;
        unsafe {
            GetCursorPos(&mut old)?;
            SetCursorPos(target.x, target.y)?;
            let result = (|| {
                thread::sleep(Duration::from_millis(15));
                GetCursorPos(&mut pos)?;
                let hit = pos == target && GetAncestor(WindowFromPoint(pos), GA_ROOT) == self.hwnd;
                if !hit {
                    return Ok(false);
                }
                release_modifiers()?;
                self.active()?;
                let ok = SendInput(&[wheel], size_of::<INPUT>() as i32) == 1;
                if ok {
                    // Let Chromium process WM_MOUSEWHEEL at `target` before restoring the cursor.
                    thread::sleep(Duration::from_millis(40));
                }
                Ok(ok)
            })();
            // Do not undo a concurrent move by the user.
            if GetCursorPos(&mut pos).is_ok() && pos == target {
                let _ = SetCursorPos(old.x, old.y);
            }
            result
        }
    }
    fn click_element(&self, e: &Element, bounds: RECT) -> R<bool> {
        let mut r = RECT::default();
        if !unsafe { IntersectRect(&mut r, &bounds, &e.CurrentBoundingRectangle()?) }.as_bool() {
            return Ok(false);
        }
        let Some(target) = self.unobstructed_point(r) else {
            return Ok(false);
        };
        let (mut old, mut pos) = (POINT::default(), POINT::default());
        let mut down = input(INPUT_MOUSE);
        down.Anonymous.mi.dwFlags = MOUSEEVENTF_LEFTDOWN;
        let mut up = input(INPUT_MOUSE);
        up.Anonymous.mi.dwFlags = MOUSEEVENTF_LEFTUP;
        unsafe {
            GetCursorPos(&mut old)?;
            SetCursorPos(target.x, target.y)?;
            let result = (|| {
                thread::sleep(Duration::from_millis(15));
                GetCursorPos(&mut pos)?;
                let hit = pos == target && GetAncestor(WindowFromPoint(pos), GA_ROOT) == self.hwnd;
                if !hit {
                    return Ok(false);
                }
                release_modifiers()?;
                self.active()?;
                let ok = SendInput(&[down, up], size_of::<INPUT>() as i32) == 2;
                if ok {
                    thread::sleep(Duration::from_millis(40));
                }
                Ok(ok)
            })();
            if GetCursorPos(&mut pos).is_ok() && pos == target {
                let _ = SetCursorPos(old.x, old.y);
            }
            result
        }
    }
    fn open(&self, url: &str, title: &str) -> R {
        browser_pid(self.hwnd)?;
        self.check(false)?;
        chord(0x11, 0x4c)?;
        thread::sleep(Duration::from_millis(120));
        let bar = observe()?;
        let name = unsafe { bar.element.CurrentName()? }.to_string().to_lowercase();
        let address = matches!(
            name.as_str(),
            "address and search bar" | "адресная строка и строка поиска" | "адресная строка" | "address bar"
        );
        let valid = bar.hwnd == self.hwnd && bar.kind()? == "edit" && address;
        require(valid, "address bar unavailable")?;
        let value: IUIAutomationValuePattern = unsafe { bar.element.GetCurrentPatternAs(UIA_ValuePatternId)? };
        bar.check(false)?;
        unsafe { value.SetValue(&windows::core::BSTR::from(url))? };
        require(unsafe { value.CurrentValue()? } == url, "address mismatch")?;
        bar.check(false)?;
        chord(0, 13)?;
        verify(|| Ok(self.title()? != title))
    }
}
fn verify(changed: impl FnMut() -> R<bool>) -> R {
    require(poll_change(35, changed)?, "no verified desktop change")
}
fn poll_change(attempts: usize, mut changed: impl FnMut() -> R<bool>) -> R<bool> {
    for _ in 0..attempts {
        thread::sleep(Duration::from_millis(30));
        crate::check()?;
        if changed()? {
            return Ok(true);
        }
    }
    Ok(false)
}
fn intersects(a: RECT, b: RECT) -> bool {
    a.left.max(b.left) < a.right.min(b.right) && a.top.max(b.top) < a.bottom.min(b.bottom)
}
fn excerpt(lines: impl Iterator<Item = String>) -> String {
    let mut out = String::new();
    for line in lines.filter(|s| !s.trim().is_empty() && !sensitive(s.trim())) {
        let left = 1500 - out.chars().count();
        out.extend(line.trim().chars().chain(['\n']).take(left));
        if out.chars().count() == 1500 {
            break;
        }
    }
    out.trim_end().to_owned()
}
fn current_page(old: &str, now: &str) -> R<bool> {
    require(safe_window(now), "sensitive window")?;
    Ok(old == now)
}
fn safe_window(title: &str) -> bool {
    !sensitive(title) && !title.trim().eq_ignore_ascii_case("windive")
}
type Window = (HWND, u32, String);
fn window(hwnd: HWND) -> Option<Window> {
    let pid = eligible_pid(hwnd)?;
    surface(hwnd).ok()?;
    let mut buf = [0; 256];
    let len = unsafe { GetWindowTextW(hwnd, &mut buf) } as usize;
    let title = String::from_utf16(buf.get(..len)?).ok()?;
    (len < buf.len() - 1 && !title.trim().is_empty() && safe_window(&title)).then_some((hwnd, pid, title))
}
fn words(s: &str) -> impl Iterator<Item = &str> {
    s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty())
}
fn named(request: &str, name: &str) -> bool {
    let name = name.to_lowercase();
    request.contains(&name) || words(&name).any(|w| w.chars().count() >= 3 && words(request).any(|v| v == w))
}
fn windows(request: &str) -> R<Vec<Window>> {
    unsafe extern "system" fn collect(hwnd: HWND, data: LPARAM) -> windows::core::BOOL {
        if let Some(w) = window(hwnd) {
            unsafe { &mut *(data.0 as *mut Vec<Window>) }.push(w);
        }
        true.into()
    }
    let mut list = Vec::<Window>::new();
    unsafe { EnumWindows(Some(collect), LPARAM(&mut list as *mut _ as isize))? };
    list.retain(|w| named(request, &w.2));
    Ok(list)
}
fn requested_window<'a>(choices: &'a [Window], title: &str) -> R<&'a Window> {
    let mut matches = choices.iter().filter(|w| w.2 == title && safe_window(title));
    let w = matches.next().ok_or("unknown window")?;
    require(matches.next().is_none(), "ambiguous window")?;
    Ok(w)
}
fn can_click(request: &str, kind: &str, name: &str) -> bool {
    let asks = |terms: &str| words(request).any(|w| terms.split_whitespace().any(|v| v == w));
    let label = name.trim().to_lowercase();
    let search = matches!(label.as_str(), "search" | "find" | "поиск" | "найти");
    let open = asks("открой перейди выбери open select go") || kind == "tab" && asks("переключись переключи switch");
    !sensitive(name)
        && (asks("нажми кликни щёлкни щелкни click")
            || open && (kind == "link" || named(request, name))
            || kind == "button" && search && asks("найди find"))
}
fn settle_focus(target: Option<(HWND, u32)>, transitioning: bool) -> R<Focus> {
    if !transitioning {
        return observe();
    }
    let pinned_target = target.ok_or("lost window")?;
    for _ in 0..15 {
        pinned(pinned_target)?;
        if let Ok(f) = observe()
            && f.page().is_ok()
        {
            return Ok(f);
        }
        thread::sleep(Duration::from_millis(80));
    }
    observe()
}

// Pin HWND and PID, not page title. A new title invalidates a pending plan, not the whole task.
pub fn agent(text: &str, mut plan: impl FnMut(V) -> R<V>) -> R<(usize, Focus)> {
    let _lock = EXECUTION.lock().unwrap_or_else(|e| e.into_inner());
    let mut target = None;
    let mut history: Vec<V> = vec![];
    let request = text.to_lowercase();
    let asks = |terms: &str| terms.split_whitespace().any(|s| request.contains(s));
    for _ in 0..8 {
        let transitioning = history
            .last()
            .is_some_and(|step| matches!(step["action"].as_str(), Some("click" | "open_url")));
        let f = settle_focus(target, transitioning)?;
        let (hwnd, pid) = (f.hwnd, f.pid);
        require(*target.get_or_insert((hwnd, pid)) == (hwnd, pid), "focus changed")?;
        if history.len() == 5 {
            return Ok((5, f));
        }
        let title = f.title()?;
        require(safe_window(&title), "sensitive window")?;
        let page = f.page()?;
        let mut nodes = f.elements(&page, &PAGE_CONTROLS)?;
        let tabs = types(&f.automation, &[UIA_TabControlTypeId])?;
        if let Ok(strip) = unsafe { f.root.FindFirst(TreeScope_Descendants, &tabs) } {
            nodes.extend(f.elements(&strip, &[UIA_TabItemControlTypeId])?);
        }
        let (mut targets, mut controls) = (vec![], vec![]);
        for e in nodes {
            let (id, label, focused) =
                unsafe { (e.CachedControlType()?, e.CachedName()?, e.CachedHasKeyboardFocus()?) };
            let label = label.to_string();
            let name = label.trim();
            if name.chars().any(char::is_alphanumeric) && name.chars().count() <= 160 && !sensitive(name) {
                controls.push(json!({"id":targets.len(),"kind":kind(id),"label":name,"focused":focused.as_bool()}));
                targets.push((e, kind(id), id));
                if targets.len() == 32 {
                    break;
                }
            }
        }
        let switching = asks("переключ switch");
        let choices = if switching { windows(&request)? } else { vec![] };
        let titles: Vec<_> = choices.iter().map(|w| &w.2).collect();
        let ready = |check: R| -> R<bool> {
            f.active()?;
            let stable = current_page(&title, &f.title()?)?;
            match check {
                Err(_) if transitioning || !stable => Ok(false),
                result => result.map(|_| stable),
            }
        };
        if !ready(f.revalidate(false))? {
            continue;
        }
        let mut step = plan(
            json!({"task":text,"page":title,"focus":f.kind()?,"controls":controls,"windows":titles,"verified":history}),
        )?;
        if !ready(f.check(false))? {
            continue;
        }
        require(step.is_object(), "invalid step")?;
        step["page"] = json!(title);
        let action = step["action"].as_str().ok_or("missing action")?;
        let arg = step["arg"].as_str().unwrap_or("");
        require(action == "scroll" || history.last() != Some(&step), "repeated step")?;
        match action {
            "done" => return Ok((history.len(), f)),
            "switch_window" => {
                let w = requested_window(&choices, arg)?;
                require(w.0 != hwnd && window(w.0).as_ref() == Some(w), "window changed")?;
                f.active()?;
                unsafe { SetForegroundWindow(w.0).ok()? };
                verify(|| Ok(unsafe { GetForegroundWindow() } == w.0))?;
                target = Some((w.0, w.1));
            }
            "click" | "focus" => {
                let idx = step["id"].as_u64().ok_or("missing target")? as usize;
                let (e, kind, id) = targets.get(idx).ok_or("unknown target")?;
                let name = unsafe { e.CurrentName()? }.to_string();
                let same = unsafe { e.CurrentControlType()? } == *id && controls[idx]["label"] == name.trim();
                require(same && usable(e)?, "control changed")?;
                f.active()?;
                if *kind == "edit" {
                    require(controls[idx]["focused"] == false, "already focused")?;
                    unsafe { e.SetFocus()? };
                    verify(|| Ok(unsafe { e.CurrentHasKeyboardFocus()? }.as_bool()))?;
                } else {
                    require(action == "click" && can_click(&request, kind, &name), "unsafe click")?;
                    let mut doc_rect = surface(hwnd)?;
                    if *kind != "tab"
                        && let Ok(page_rect) = unsafe { page.CurrentBoundingRectangle() }
                    {
                        let mut clipped = RECT::default();
                        if unsafe { IntersectRect(&mut clipped, &doc_rect, &page_rect) }.as_bool() {
                            doc_rect = clipped;
                        }
                    }
                    let before = fingerprint_rect(hwnd, doc_rect)?;
                    let changed = || Ok(f.title()? != title || fingerprint_rect(hwnd, doc_rect)? != before);
                    let invoked = unsafe {
                        if *kind == "tab" {
                            e.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
                                .and_then(|p| p.Select())
                                .is_ok()
                        } else {
                            e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                                .and_then(|p| p.Invoke())
                                .or_else(|_| {
                                    e.GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(
                                        UIA_LegacyIAccessiblePatternId,
                                    )
                                    .and_then(|p| p.DoDefaultAction())
                                })
                                .is_ok()
                        }
                    };
                    let mut moved = invoked && poll_change(14, changed)?;
                    if !moved && *kind != "tab" && f.click_element(e, doc_rect)? {
                        moved = poll_change(35, changed)?;
                    }
                    require(moved, "no verified desktop change")?;
                    if *kind == "link" {
                        thread::sleep(Duration::from_millis(200));
                    }
                }
            }
            "type" if asks("введи напечатай впиши найди type enter find") => {
                dictate(&f, arg, true)?
            }
            "scroll" if asks("прокрут пролист вверх вниз scroll") && matches!(arg, "down" | "up") => {
                f.scroll(&page, arg == "down")?
            }
            "hotkey"
                if asks("вкладк перей переключ назад вперед вперёд начало конец tab back forward top bottom")
                    && ACTIONS.iter().any(|(id, _)| *id == arg) =>
            {
                act(&f, parse(arg).ok_or("invalid key")?)?
            }
            "open_url" if asks("открой перейди open") && crate::brain::requested_url(text, arg) => {
                f.open(arg, &title)?
            }
            _ => return Err("unsupported desktop step".into()),
        }
        history.push(step);
    }
    Err("unstable desktop".into())
}

/// Only known local actions or explicit dictation; never interpret unknown commands as input or URLs.
pub fn execute(command: &str, dictation: bool) -> R<bool> {
    let _guard = EXECUTION.lock().unwrap_or_else(|e| e.into_inner());
    crate::check()?;
    if dictation {
        dictate(&Focus::capture()?, command, false)?;
    } else if minimize_command(command) {
        let hwnd = observe()?.hwnd;
        unsafe { ShowWindowAsync(hwnd, SW_MINIMIZE).ok()? };
        verify(|| Ok(unsafe { IsIconic(hwnd) }.as_bool()))?;
    } else if let Some(action) = parse(command) {
        let focus = observe()?;
        match action {
            // Route offline scroll through document scroll/wheel instead of sending arrow keys to Omnibox.
            (0, 0x28, 3) => focus.scroll(&focus.page()?, true)?,
            (0, 0x26, 3) => focus.scroll(&focus.page()?, false)?,
            _ => act(&focus, action)?,
        }
    } else {
        return Ok(crate::ui::settings_cmd(command));
    }
    Ok(true)
}

// CDP is opt-in by port, never discovered or launched through `execute`.
#[link(name = "iphlpapi")]
unsafe extern "system" {
    fn GetExtendedTcpTable(rows: *mut u32, size: *mut u32, order: i32, af: u32, class: u32, reserved: u32) -> u32;
}
fn browser_pid(hwnd: HWND) -> R<u32> {
    let prompt = "select a browser window first";
    require(unsafe { GetForegroundWindow() } == hwnd, prompt)?;
    let pid = eligible_pid(hwnd).ok_or(prompt)?;
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
        .map_err(|_| "cannot inspect selected browser")?;
    let mut path = vec![0u16; 32768];
    let mut len = path.len() as u32;
    let buf = windows::core::PWSTR(path.as_mut_ptr());
    let result = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_FORMAT(0), buf, &mut len) };
    let _ = unsafe { CloseHandle(process) };
    result.map_err(|_| "cannot inspect selected browser")?;
    let name = String::from_utf16_lossy(&path[..len as usize]).to_ascii_lowercase();
    let name = name.rsplit(['\\', '/']).next().unwrap_or("");
    let browsers = ["chrome.exe", "msedge.exe", "brave.exe", "chromium.exe", "vivaldi.exe"];
    require(browsers.contains(&name), "foreground window is not an eligible browser")?;
    Ok(pid)
}
// Check the selected listener or the exact server side of an established loopback connection.
fn owned(port: u16, pid: u32, stream: Option<&TcpStream>) -> R<bool> {
    let host = Ipv4Addr::LOCALHOST;
    let mut client = None;
    if let Some(s) = stream {
        let local = s.local_addr()?;
        let peer = s.peer_addr()?;
        require(local.ip() == host && peer == (host, port).into(), "not loopback")?;
        client = Some(local.port());
    }
    let class = if client.is_some() { 5 } else { 3 };
    let query = |ptr, size| unsafe { GetExtendedTcpTable(ptr, size, 0, 2, class, 0) };
    let mut size = 0;
    let unavailable = "TCP listener table unavailable";
    require(query(std::ptr::null_mut(), &mut size) == 122, unavailable)?;
    for _ in 0..3 {
        require((4..=4 * 1024 * 1024).contains(&size), unavailable)?;
        let mut words = vec![0; (size as usize).div_ceil(4)];
        let status = query(words.as_mut_ptr(), &mut size);
        if status == 122 {
            continue;
        }
        require(status == 0 && size >= 4, unavailable)?;
        let count = words[0] as usize;
        let rows = words[1..].as_chunks::<6>().0;
        require(count <= (size as usize - 4) / 24, unavailable)?;
        let host = u32::from_ne_bytes(host.octets());
        let port_of = |p: u32| u16::from_be(p as u16);
        return Ok(rows.get(..count).ok_or(unavailable)?.iter().any(|r| {
            let server = r[5] == pid && r[1] == host && port_of(r[2]) == port;
            server
                && match client {
                    None => r[0] == 2,
                    Some(p) => r[0] == 5 && r[3] == host && port_of(r[4]) == p,
                }
        }));
    }
    Err("TCP listener table changed".into())
}
fn cdp_path(url: &str, port: u16) -> Option<&str> {
    let prefix = format!("ws://127.0.0.1:{port}/devtools/browser/");
    let id = url.strip_prefix(&prefix)?;
    ((1..=100).contains(&id.len()) && id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')).then_some(id)
}
fn read_browser_version(stream: &mut TcpStream, port: u16) -> R<String> {
    use std::io::Read;
    const MAX_RESPONSE: usize = 32768;
    let deadline = Instant::now() + Duration::from_secs(2);
    let bad = "invalid CDP response";
    let mut data = vec![0; MAX_RESPONSE + 1];
    let mut read = |buf: &mut [u8]| -> R<usize> {
        stream.set_read_timeout(Some(deadline.saturating_duration_since(Instant::now())))?;
        let n = stream.read(buf)?;
        require(n > 0, bad)?;
        Ok(n)
    };
    let mut used = 0usize;
    let split = loop {
        let start = used.saturating_sub(3);
        used += read(&mut data[used..])?;
        require(used <= MAX_RESPONSE, bad)?;
        if let Some(offset) = data[start..used].windows(4).position(|x| x == b"\r\n\r\n") {
            break start + offset;
        }
    };
    let header = std::str::from_utf8(&data[..split])?;
    let ok = matches!(header.lines().next(), Some("HTTP/1.1 200 OK" | "HTTP/1.0 200 OK"));
    require(ok && !header.to_ascii_lowercase().contains("transfer-encoding:"), bad)?;
    let body_start = split + 4;
    let mut lengths = header.lines().skip(1).filter_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.eq_ignore_ascii_case("content-length").then_some(v.trim())
    });
    let len: usize = lengths.next().ok_or("missing CDP content length")?.parse()?;
    require(lengths.next().is_none() && len <= MAX_RESPONSE - body_start, bad)?;
    let end = body_start + len;
    while used < end {
        used += read(&mut data[used..])?;
    }
    require(used == end, bad)?;
    let json: V = serde_json::from_slice(&data[body_start..end])?;
    let url = json["webSocketDebuggerUrl"].as_str().ok_or("missing CDP endpoint")?;
    require(cdp_path(url, port).is_some(), "invalid CDP endpoint")?;
    Ok(url.to_owned())
}
/// Explicit attach to the selected browser only. Each CDP command requires separate authorization.
pub fn attach_local_cdp(port: u16) -> R<tungstenite::WebSocket<TcpStream>> {
    crate::check()?;
    require(port != 0, "invalid CDP port")?;
    let hwnd = unsafe { GetForegroundWindow() };
    let pid = browser_pid(hwnd)?;
    let selected = |stream: Option<&TcpStream>| {
        crate::check()?;
        let same = browser_pid(hwnd)? == pid && owned(port, pid, stream)?;
        require(same, "selected browser changed")
    };
    let connect = || -> R<TcpStream> {
        selected(None)?;
        let timeout = Duration::from_secs(2);
        let stream = TcpStream::connect_timeout(&(Ipv4Addr::LOCALHOST, port).into(), timeout)?;
        selected(Some(&stream))?;
        stream.set_write_timeout(Some(timeout))?;
        stream.set_read_timeout(Some(timeout))?;
        Ok(stream)
    };
    let mut version = connect()?;
    let request = format!("GET /json/version HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    version.write_all(request.as_bytes())?;
    let url = read_browser_version(&mut version, port)?;
    drop(version);
    let stream = connect()?;
    let config = tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(1024 * 1024))
        .max_frame_size(Some(1024 * 1024));
    let (socket, _) = tungstenite::client::client_with_config(url.as_str(), stream, Some(config))
        .map_err(|_| "CDP handshake failed")?;
    selected(None)?;
    selected(Some(socket.get_ref()))?;
    crate::check()?;
    Ok(socket)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn page_controls_share_one_uia_or_filter() -> R {
        use windows::core::Interface;
        let _com = Com::new(false)?;
        let a = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)? };
        let filter: IUIAutomationOrCondition = types(&a, &PAGE_CONTROLS)?.cast()?;
        assert!(unsafe { filter.ChildCount()? } >= 2);
        assert_eq!(PAGE_CONTROLS.map(kind), ["edit", "button", "link"]);
        Ok(())
    }
    #[test]
    fn navigation_replans_only_on_safe_titles() -> R {
        assert!(!current_page("Home", "Article")?);
        assert!(current_page("Article", "Article")?);
        for s in ["Password", "Оплата", "WinDive"] {
            assert!(current_page("Article", s).is_err());
        }
        Ok(())
    }
    #[test]
    fn requested_links_and_buttons() {
        assert!(can_click("открой статью", "link", "Марс"));
        assert!(can_click("нажми далее", "button", "Далее"));
        assert!(!can_click("открой статью", "button", "Удалить"));
        assert!(!can_click("нажми", "link", "Оплата"));
        assert!(!can_click("введи google", "link", "Далее"));
    }
    #[test]
    fn navigate_scroll_uses_page_not_keys() -> R {
        for id in ["scroll_down", "scroll_up", "page_down", "page_up"] {
            let down = navigate_route(id, Ok, |_| panic!("key for {id}"))?;
            assert_eq!(down, id.ends_with("down"));
        }
        assert_eq!(navigate_route("next_tab", |_| panic!(), Ok)?, (0x11, 9, 1));
        Ok(())
    }
    #[test]
    fn unchanged_scroll_allows_fallback() {
        assert!(!poll_change(1, || Ok(false)).unwrap());
    }
    #[test]
    fn visible_excerpt_is_bounded() {
        let rect = |top| RECT {
            top,
            bottom: top + 1,
            left: 0,
            right: 1,
        };
        assert!(intersects(rect(0), rect(0)));
        assert!(!intersects(rect(0), rect(1)));
        let text = excerpt([" Первый ".into(), "Password: secret".into(), "🦀".repeat(2000)].into_iter());
        assert!(text.starts_with("Первый\n🦀"));
        assert_eq!(text.chars().count(), 1500);
    }
    #[test]
    fn switch_requires_unique_safe_title() {
        let w = (HWND::default(), 42, "Notes — Блокнот".to_string());
        assert!(named("переключись на блокнот", &w.2));
        assert!(!named("переключись на chrome", &w.2));
        assert!(requested_window(std::slice::from_ref(&w), &w.2).is_ok());
        assert!(requested_window(&[w.clone(), w.clone()], &w.2).is_err());
        assert!(requested_window(&[(w.0, w.1, "Billing".into())], "Billing").is_err());
    }
    #[test]
    fn minimize_only_the_foreground_window() {
        assert!(minimize_command("Сверни окно!"));
        assert!(!minimize_command("сверни окно браузера"));
        assert!(!minimize_command("сверни все окна"));
    }
    #[test]
    fn spoken_tabs_require_a_complete_command() {
        assert_eq!(parse("Открой новую вкладку."), Some(NEW_TAB));
        assert_eq!(NEW_TAB, (0x11, 0x54, 1));
        assert_eq!(parse("Перейти на следующую вкладку"), Some((0x11, 0x09, 1)));
        assert_eq!(parse("открой новую вкладку и введи пароль"), None);
    }
    #[test]
    fn exact_commands_not_injection() {
        assert_eq!(parse(" Next tab! "), Some((0x11, 0x09, 1)));
        assert_eq!(parse("следующую вкладку"), Some((0x11, 0x09, 1)));
        assert_eq!(parse("next tab; type secret"), None);
        assert_eq!(parse("https://example.org"), None);
        for (id, _) in ACTIONS {
            assert!(parse(id).is_some());
        }
    }
    #[test]
    fn offline_scroll_matching_and_bounded_verification() {
        for (names, key) in [
            ("scroll_down|scroll down|прокрути вниз|вниз", 0x28),
            ("scroll_up|scroll up|прокрути вверх|вверх", 0x26),
        ] {
            for text in names.split('|') {
                assert_eq!(parse(text), Some((0, key, 3)), "{text}");
            }
        }
        for text in "scroll down and type text|scroll down; back|please scroll up|вниз два раза".split('|') {
            assert_eq!(parse(text), None, "{text}");
        }
        for action in [(0, 0x28, 3), (0, 0x26, 3)] {
            let now = Instant::now();
            let mut guard = Guard::new(7, action, 1, now);
            assert!(verify_change(&mut guard, 1, 2, now).is_ok());
            let error = verify_change(&mut guard, 2, 2, now).unwrap_err();
            assert_eq!(error.to_string(), "no visible change verified");
            assert!(guard.blocked && guard.matches(7, action, 2, now));
            guard.blocked = false;
            let error = verify_change(&mut guard, 2, 1, now).unwrap_err();
            assert_eq!(error.to_string(), "navigation cycle detected");
            assert!(guard.blocked);
        }
    }
    #[test]
    fn cdp_version_completes_without_eof() {
        let listener = std::net::TcpListener::bind((Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(addr).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        let port = addr.port();
        for socket in [None, Some(&client)] {
            assert!(owned(port, std::process::id(), socket).unwrap());
            assert!(!owned(port, 0, socket).unwrap());
        }
        let url = format!("ws://127.0.0.1:{port}/devtools/browser/a-b7");
        let body = serde_json::json!({"webSocketDebuggerUrl": url}).to_string();
        let size = body.len();
        let header = format!("HTTP/1.1 200 OK\r\nContent-Length: {size}\r\nConnection: close\r\n\r\n");
        write!(server, "{header}{body}").unwrap();
        assert_eq!(read_browser_version(&mut client, port).unwrap(), url);
        drop(server);
    }
    #[test]
    fn cdp_url_is_strictly_loopback_and_selected_port() {
        let url = "ws://127.0.0.1:9222/devtools/browser/a-b7";
        assert_eq!(cdp_path(url, 9222), Some("a-b7"));
        for url in [
            "ws://localhost:9222/devtools/browser/a",
            "ws://127.0.0.1:9223/devtools/browser/a",
            "ws://127.0.0.1:9222/devtools/page/a",
            "ws://127.0.0.1:9222/devtools/browser/a?x=1",
            "ws://127.0.0.1:9222@evil/devtools/browser/a",
        ] {
            assert!(cdp_path(url, 9222).is_none());
        }
    }
    #[test]
    fn dictation_batches_keep_surrogates_together() -> R {
        let text = format!("{}🦀{}Z", "я".repeat(31), "b".repeat(31));
        let (mut sizes, mut events, mut checks) = (vec![], vec![], 0);
        let check = || {
            checks += 1;
            Ok(())
        };
        type_batches(&text, check, |batch| {
            sizes.push(batch.len());
            for event in batch {
                assert!(event.r#type == INPUT_KEYBOARD);
                let k = unsafe { event.Anonymous.ki };
                events.push((k.wVk.0, k.wScan, k.dwFlags.0));
            }
            Ok(())
        })?;
        assert_eq!((sizes, checks), (vec![66, 64], 3));
        let expected = text.encode_utf16().flat_map(|u| [(0, u, 4), (0, u, 6)]);
        assert!(events.into_iter().eq(expected));
        Ok(())
    }
    #[test]
    fn sensitive_and_unicode() {
        assert!(sensitive("Card Number"));
        assert!(sensitive("Пароль"));
        assert!(!sensitive("Search documents"));
        for s in ["cc-number", "cc-exp-month", "checkout", "оплата", "Billing"] {
            assert!(sensitive(s));
        }
        assert!(safe_edit_label("Search"));
        assert!(safe_edit_label("Написать сообщение"));
        for s in ["", "Card Number", "Password", "input", "Search card number"] {
            assert!(!safe_edit_label(s));
        }
        assert!(valid_text("Привет 🦀"));
        assert!(!valid_text("x\ny"));
        assert!(!valid_text(&"🦀".repeat(513)));
        let i = key(0, 0xd83e, 4);
        assert_eq!(unsafe { i.Anonymous.ki.wScan }, 0xd83e);
    }
    #[test]
    fn cycle_guard_and_reset() {
        let now = Instant::now();
        let next = (0x11, 0x09, 1);
        let mut h = Guard::new(7, next, 1, now);
        assert!(!h.record(2, now));
        assert!(!h.record(3, now));
        assert!(h.record(1, now)); // Also catches a cycle longer than two states.
        assert!(h.blocked && h.matches(7, next, 1, now));
        assert!(!h.matches(7, (0x11, 0x21, 1), 1, now));
        assert!(!h.matches(7, next, 1, now + Duration::from_secs(11)));
        let mut h = Guard::new(7, (0, 0x28, 3), 1, now);
        assert!(h.record(1, now)); // No visible change also blocks a blind retry.
        for i in 2..30 {
            h.record(i, now);
        }
        assert!(h.states.len() <= 16);
    }
    #[test]
    fn scroll_points_and_document_area_avoid_small_subframes() {
        let doc = RECT {
            left: 100,
            top: 80,
            right: 1100,
            bottom: 880,
        };
        let pts = scroll_points(doc);
        assert_eq!(pts[0], POINT { x: 600, y: 480 });
        assert!(
            pts.iter()
                .all(|p| p.x > doc.left && p.x < doc.right && p.y > doc.top && p.y < doc.bottom)
        );
        let tiny_iframe = RECT {
            left: 100,
            top: 80,
            right: 200,
            bottom: 130,
        };
        let main_doc = RECT {
            left: 100,
            top: 120,
            right: 1100,
            bottom: 880,
        };
        assert!(area(doc, main_doc) > area(doc, tiny_iframe));
        assert_eq!(
            area(
                doc,
                RECT {
                    left: 0,
                    top: 0,
                    right: 50,
                    bottom: 50
                }
            ),
            0
        );
    }
}
