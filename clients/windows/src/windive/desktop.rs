//! Foreground-only UIA control. No clipboard, pixels or field values in planning.
use crate::{R, require, speech::audio::Com};
use serde_json::{Value as V, json};
use std::{
    sync::Mutex,
    thread,
    time::{Duration, Instant},
};
use windows::Win32::UI::Accessibility::IUIAutomationElement as Element;
use windows::Win32::{
    Foundation::{CloseHandle, HWND, LPARAM, RECT},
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
// UIA does not reliably expose HTML input types or payment/autofill metadata.
// An unknown or unlabelled edit is therefore not sufficient authorization.
// Even this allowlist cannot protect against a deliberately misleading provider.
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
// Windows may make the capture unavailable for protected/elevated surfaces.
// Fail closed instead of interpreting a failed capture as a change.
fn surface(hwnd: HWND) -> R<RECT> {
    let (mut r, mut affinity, mut cloaked) = (RECT::default(), 0u32, 0u32);
    if unsafe { IsIconic(hwnd) }.as_bool()
        || !unsafe { IsWindowVisible(hwnd) }.as_bool()
        || unsafe { GetWindowRect(hwnd, &mut r) }.is_err()
        || unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity) }.is_err()
        || affinity != 0
        || unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), 4) }.is_err()
        || cloaked != 0
    {
        return Err("foreground capture unavailable".into());
    }
    // Clip to the virtual screen, including negative-coordinate monitors.
    let x = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    let y = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    let vw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) };
    let vh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) };
    r.left = r.left.max(x);
    r.top = r.top.max(y);
    r.right = r.right.min(x.saturating_add(vw));
    r.bottom = r.bottom.min(y.saturating_add(vh));
    require(r.left < r.right && r.top < r.bottom, "window offscreen")?;
    Ok(r)
}
fn fingerprint(hwnd: HWND) -> R<u64> {
    let (w_px, h_px) = (240, 135);
    use windows::Win32::Graphics::Gdi::*;
    require(unsafe { GetForegroundWindow() } == hwnd, "focus changed")?;
    let r = surface(hwnd)?;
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
        let mut hash = 0xcbf29ce484222325u64;
        for p in pixels {
            hash = (hash ^ (p & 0x00ffffff) as u64).wrapping_mul(0x100000001b3);
        }
        Ok(hash)
    }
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
impl Focus {
    fn inspect(typing: bool) -> R<Self> {
        let hwnd = unsafe { GetForegroundWindow() };
        let pid = eligible_pid(hwnd).ok_or("no eligible foreground window")?;
        let _com = Com::new(false)?;
        let automation: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)? };
        let (element, root) = unsafe { (automation.GetFocusedElement()?, automation.ElementFromHandle(hwnd)?) };
        let f = Self {
            automation,
            element,
            root,
            pid,
            hwnd,
            _com,
        };
        f.check(typing)?;
        Ok(f)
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
        crate::check()?;
        require(unsafe { GetForegroundWindow() } == self.hwnd, "focus changed")
    }
    fn check(&self, typing: bool) -> R {
        self.active()?;
        let current = unsafe { self.automation.GetFocusedElement()? };
        let same = unsafe { self.automation.CompareElements(&current, &self.element)? }.as_bool();
        let focused = unsafe { current.CurrentHasKeyboardFocus()? }.as_bool();
        require(same && focused && usable(&current)?, "unsafe or changed focus")?;
        if typing {
            let name = unsafe { current.CurrentName()? }.to_string();
            let label = unsafe { current.CurrentLabeledBy().and_then(|e| e.CurrentName()) }
                .unwrap_or_default()
                .to_string();
            let edit = unsafe { current.CurrentControlType()? } == UIA_EditControlTypeId;
            let known = safe_edit_label(&name) || safe_edit_label(&label);
            let safe = known && !sensitive(&name) && !sensitive(&label);
            require(edit && safe, "unverified edit")?;
            let value: IUIAutomationValuePattern = unsafe { current.GetCurrentPatternAs(UIA_ValuePatternId)? };
            require(!unsafe { value.CurrentIsReadOnly()? }.as_bool(), "read-only field")?;
        }
        // Renderer PIDs may differ. Revalidate ancestry on every input, including
        // sensitive metadata on each ancestor, rather than trusting a stale HWND.
        require(safe_window(&self.title()?), "sensitive window")?;
        self.check_path(current, &self.root, |node| unsafe {
            if typing {
                require(!node.CurrentIsPassword()?.as_bool(), "sensitive context")?;
                let labels = [
                    node.CurrentName()?,
                    node.CurrentAutomationId()?,
                    node.CurrentHelpText()?,
                    node.CurrentAriaProperties()?,
                ];
                require(!labels.iter().any(|s| sensitive(&s.to_string())), "sensitive context")?;
            }
            Ok(())
        })?;
        let held = [0x10, 0x11, 0x12, 0x5b, 0x5c]
            .into_iter()
            .any(|k| unsafe { GetAsyncKeyState(k) } < 0);
        require(!held, "release modifier keys first")?;
        self.active()?;
        let focused = unsafe { self.automation.GetFocusedElement()? };
        let same = unsafe { self.automation.CompareElements(&focused, &self.element)? };
        require(same.as_bool(), "focus changed")
    }
}
fn key(vk: u16, scan: u16, flags: u32) -> INPUT {
    let ki = KEYBDINPUT {
        wVk: VIRTUAL_KEY(vk),
        wScan: scan,
        dwFlags: KEYBD_EVENT_FLAGS(flags),
        ..Default::default()
    };
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 { ki },
    }
}
fn send(inputs: &[INPUT]) -> R {
    let sent = unsafe { SendInput(inputs, std::mem::size_of::<INPUT>() as i32) } as usize;
    if sent != inputs.len() {
        // Release only keys actually pressed by the accepted prefix. Never
        // retry a failed chord or generate additional key-down events.
        let mut held: Vec<(u16, u16, u32)> = Vec::new();
        for input in inputs.iter().take(sent) {
            let k = unsafe { input.Anonymous.ki };
            let flags = k.dwFlags.0;
            let id = (k.wVk.0, k.wScan, flags & !2);
            if flags & 2 == 0 {
                held.push(id);
            } else if let Some(i) = held.iter().rposition(|x| *x == id) {
                held.remove(i);
            }
        }
        let ups: Vec<_> = held.into_iter().rev().map(|(v, s, f)| key(v, s, f | 2)).collect();
        if !ups.is_empty() {
            unsafe {
                SendInput(&ups, std::mem::size_of::<INPUT>() as i32);
            }
        }
        return Err("input was not fully accepted".into());
    }
    Ok(())
}
fn chord(modifier: u16, vk: u16) -> R {
    let flags = u32::from(matches!(vk, 0x21..=0x28));
    let keys = [
        key(modifier, 0, 0),
        key(vk, 0, flags),
        key(vk, 0, flags | 2),
        key(modifier, 0, 2),
    ];
    send(if modifier == 0 { &keys[1..3] } else { &keys })
}

struct Guard {
    hwnd: isize,
    action: Action,
    states: Vec<u64>,
    at: Instant,
    blocked: bool,
}
impl Guard {
    fn new(hwnd: isize, action: Action, before: u64, at: Instant) -> Self {
        Self {
            hwnd,
            action,
            states: vec![before],
            at,
            blocked: false,
        }
    }
    fn matches(&self, hwnd: isize, action: Action, before: u64, now: Instant) -> bool {
        self.hwnd == hwnd
            && self.action == action
            && self.states.last() == Some(&before)
            && now.saturating_duration_since(self.at) < Duration::from_secs(10)
    }
    fn record(&mut self, after: u64, now: Instant) -> bool {
        let cycle = self.states.contains(&after);
        if self.states.len() == 16 {
            self.states.remove(0);
        }
        self.states.push(after);
        self.at = now;
        self.blocked = cycle;
        cycle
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
fn minimize() -> R {
    let focus = Focus::inspect(false)?;
    unsafe { ShowWindowAsync(focus.hwnd, SW_MINIMIZE).ok()? };
    verify(|| Ok(unsafe { IsIconic(focus.hwnd) }.as_bool()))
}
fn dictate(focus: &Focus, text: &str) -> R {
    require(valid_text(text), "invalid dictation length or control characters")?;
    for ch in text.chars() {
        focus.check(true)?;
        let inputs: Vec<_> = ch
            .encode_utf16(&mut [0; 2])
            .iter()
            .flat_map(|&u| [key(0, u, 4), key(0, u, 6)])
            .collect();
        send(&inputs)?;
    }
    Ok(())
}
pub fn observe() -> R<Focus> {
    Focus::inspect(false)
}
impl Focus {
    pub fn kind(&self) -> R<&'static str> {
        Ok(kind(unsafe { self.element.CurrentControlType()? }))
    }
    pub fn navigate(&self, id: &str) -> R {
        let _lock = EXECUTION.lock().unwrap_or_else(|e| e.into_inner());
        act(self, parse(id).ok_or("unsupported navigation")?)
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
            if ids == [UIA_DocumentControlTypeId] {
                if let Ok(doc) = root.FindFirstBuildCache(TreeScope_Descendants, &condition, &cache)
                    && visible(doc.CachedBoundingRectangle()?)
                {
                    return Ok(vec![doc]);
                }
            } else if ids != [UIA_TextControlTypeId] {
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
        let docs = self.elements(&self.root, &[UIA_DocumentControlTypeId])?;
        Ok(docs.into_iter().next().unwrap_or_else(|| self.root.clone()))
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
                excerpt(
                    (0..ranges.Length()?.min(32))
                        .filter_map(|i| Some(ranges.GetElement(i).ok()?.GetText(1500).ok()?.to_string())),
                )
            }
        } else {
            excerpt(
                nodes
                    .into_iter()
                    .filter(|e| self.check_path(e.clone(), &page, safe).is_ok())
                    .take(48)
                    .filter_map(|e| unsafe { e.CurrentName() }.ok().map(|n| n.to_string())),
            )
        };
        self.check(false)?;
        let stable = current_page(&title, &self.title()?)?;
        require(stable && !text.is_empty(), "unstable text")?;
        Ok(text)
    }
    fn title(&self) -> R<String> {
        Ok(unsafe { self.root.CurrentName()? }.to_string())
    }
    fn scroll(&self, doc: &Element, down: bool) -> R {
        if unsafe { doc.CurrentControlType()? } == UIA_DocumentControlTypeId
            && let Ok(pattern) = unsafe { doc.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId) }
        {
            let percent = || unsafe { pattern.CurrentVerticalScrollPercent() }.unwrap_or(-1.);
            let before = percent();
            let direction = if down {
                ScrollAmount_LargeIncrement
            } else {
                ScrollAmount_LargeDecrement
            };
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
        let before = fingerprint(self.hwnd)?;
        self.check(false)?;
        chord(0, if down { 0x22 } else { 0x21 })?;
        verify(|| Ok(fingerprint(self.hwnd)? != before))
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
        require(
            bar.hwnd == self.hwnd && bar.kind()? == "edit" && address,
            "address bar unavailable",
        )?;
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
    for line in lines {
        let s = line.trim();
        let left = 1500 - out.chars().count();
        if left == 0 {
            break;
        }
        if !s.is_empty() && !sensitive(s) {
            out.extend(s.chars().chain(['\n']).take(left));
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
// Pin HWND and PID, not page title. A new title invalidates a pending plan, not the whole task.
pub fn agent(text: &str, mut plan: impl FnMut(V) -> R<V>) -> R<(usize, Focus)> {
    let _lock = EXECUTION.lock().unwrap_or_else(|e| e.into_inner());
    let mut target = None;
    let mut history: Vec<V> = vec![];
    let request = text.to_lowercase();
    let asks = |terms: &str| terms.split_whitespace().any(|s| request.contains(s));
    for _ in 0..8 {
        let f = observe()?;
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
        f.active()?;
        if !current_page(&title, &f.title()?)? {
            continue;
        }
        require(
            usable(&f.element)? && unsafe { f.element.CurrentHasKeyboardFocus()? }.as_bool(),
            "focus changed",
        )?;
        let mut step = plan(
            json!({"task":text,"page":title,"focus":f.kind()?,"controls":controls,"windows":titles,"verified":history}),
        )?;
        require(eligible_pid(hwnd) == Some(pid), "foreground owner changed")?;
        f.active()?;
        if !current_page(&title, &f.title()?)? {
            continue;
        }
        f.check(false)?;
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
                    let before = fingerprint(hwnd)?;
                    unsafe {
                        if *kind == "tab" {
                            e.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)?
                                .Select()?
                        } else {
                            e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)?
                                .Invoke()?
                        }
                    };
                    verify(|| Ok(f.title()? != title || fingerprint(hwnd)? != before))?;
                    if *kind == "link" {
                        thread::sleep(Duration::from_millis(100));
                    }
                }
            }
            "type" if asks("введи напечатай впиши найди type enter find") && valid_text(arg) => {
                f.check(true)?;
                let value: IUIAutomationValuePattern = unsafe { f.element.GetCurrentPatternAs(UIA_ValuePatternId)? };
                let before = unsafe { value.CurrentValue()? };
                dictate(&f, arg)?;
                verify(|| {
                    let now = unsafe { value.CurrentValue()? };
                    Ok(now != before && now.to_string().contains(arg))
                })?;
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

/// Execute only a known local action or explicit local dictation. Unknown
/// commands are not interpreted as keyboard input or URLs.
pub fn execute(command: &str, dictation: bool) -> R<bool> {
    let _guard = EXECUTION.lock().unwrap_or_else(|e| e.into_inner());
    if dictation {
        dictate(&Focus::inspect(true)?, command)?;
        return Ok(true);
    }
    crate::check()?;
    if crate::ui::settings_cmd(command) {
        return Ok(true);
    }
    if minimize_command(command) {
        minimize()?;
        return Ok(true);
    }
    let Some(action) = parse(command) else {
        return Ok(false);
    };
    act(&observe()?, action)?;
    Ok(true)
}

// CDP is deliberately not discoverable through `execute`: callers must opt in
// with a port while the selected Chromium browser is in the foreground.
// No browser is launched, no ports are scanned, and no hostname is resolved.
#[link(name = "iphlpapi")]
unsafe extern "system" {
    fn GetExtendedTcpTable(
        table: *mut std::ffi::c_void,
        size: *mut u32,
        order: i32,
        family: u32,
        class: u32,
        reserved: u32,
    ) -> u32;
}
fn browser_pid(hwnd: HWND) -> R<u32> {
    if unsafe { GetForegroundWindow() } != hwnd {
        return Err("select a browser window first".into());
    }
    let pid = eligible_pid(hwnd).ok_or("select a browser window first")?;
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
    if !["chrome.exe", "msedge.exe", "brave.exe", "chromium.exe", "vivaldi.exe"].contains(&name) {
        return Err("foreground window is not an eligible browser".into());
    }
    Ok(pid)
}
fn tcp_rows(class: u32) -> R<Vec<[u32; 6]>> {
    let mut size = 0;
    let status = unsafe { GetExtendedTcpTable(std::ptr::null_mut(), &mut size, 0, 2, class, 0) };
    if status != 122 || !(4..=4 * 1024 * 1024).contains(&size) {
        return Err("TCP listener table unavailable".into());
    }
    // DWORD aligned, and bounded even if the table grows between calls.
    for _ in 0..3 {
        let mut words = vec![0u32; (size as usize).div_ceil(4)];
        let mut actual = size;
        let status = unsafe { GetExtendedTcpTable(words.as_mut_ptr().cast(), &mut actual, 0, 2, class, 0) };
        if status == 122 && actual <= 4 * 1024 * 1024 {
            size = actual;
            continue;
        }
        if status != 0 || actual < 4 {
            return Err("TCP listener table unavailable".into());
        }
        let count = words[0] as usize;
        if count > (actual as usize - 4) / 24 || 1 + count * 6 > words.len() {
            return Err("invalid TCP listener table".into());
        }
        return Ok(words[1..1 + count * 6].as_chunks::<6>().0.to_vec());
    }
    Err("TCP listener table changed".into())
}
fn owned_listener(port: u16, pid: u32) -> R<bool> {
    let loopback = u32::from_ne_bytes([127, 0, 0, 1]);
    Ok(tcp_rows(3)?
        .iter()
        .any(|r| r[0] == 2 && r[1] == loopback && u16::from_be(r[2] as u16) == port && r[5] == pid))
}
fn owned_connection(stream: &std::net::TcpStream, port: u16, pid: u32) -> R<bool> {
    let local = stream.local_addr()?;
    let peer = stream.peer_addr()?;
    if local.ip() != std::net::Ipv4Addr::LOCALHOST || peer.ip() != std::net::Ipv4Addr::LOCALHOST || peer.port() != port
    {
        return Ok(false);
    }
    let loopback = u32::from_ne_bytes([127, 0, 0, 1]);
    Ok(tcp_rows(5)?.iter().any(|r| {
        r[0] == 5
            && r[1] == loopback
            && r[3] == loopback
            && u16::from_be(r[2] as u16) == port
            && u16::from_be(r[4] as u16) == local.port()
            && r[5] == pid
    }))
}
fn cdp_path(url: &str, port: u16) -> Option<&str> {
    let prefix = format!("ws://127.0.0.1:{port}/devtools/browser/");
    let id = url.strip_prefix(&prefix)?;
    if id.is_empty() || id.len() > 100 || !id.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-') {
        return None;
    }
    Some(id)
}
fn connect(port: u16, hwnd: HWND, pid: u32) -> R<std::net::TcpStream> {
    let timeout = Duration::from_secs(2);
    let stream = std::net::TcpStream::connect_timeout(&([127, 0, 0, 1], port).into(), timeout)?;
    crate::check()?;
    require(
        browser_pid(hwnd)? == pid && owned_connection(&stream, port, pid)?,
        "browser connection changed",
    )?;
    stream.set_write_timeout(Some(timeout))?;
    stream.set_read_timeout(Some(timeout))?;
    Ok(stream)
}
fn browser_version(port: u16, hwnd: HWND, pid: u32) -> R<String> {
    use std::io::Write;
    let mut stream = connect(port, hwnd, pid)?;
    stream.write_all(
        format!("GET /json/version HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").as_bytes(),
    )?;
    read_browser_version(&mut stream, port)
}
fn read_browser_version(stream: &mut std::net::TcpStream, port: u16) -> R<String> {
    use std::io::Read;
    const MAX_RESPONSE: usize = 32768;
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut data = Vec::new();
    let mut buf = [0u8; 2048];
    let mut read_more = |data: &mut Vec<u8>| -> R<bool> {
        let remain = deadline
            .checked_duration_since(Instant::now())
            .ok_or("CDP request timed out")?;
        stream.set_read_timeout(Some(remain))?;
        let n = stream.read(&mut buf)?;
        require(data.len() + n <= MAX_RESPONSE, "CDP response too large")?;
        data.extend_from_slice(&buf[..n]);
        Ok(n != 0)
    };
    let split = loop {
        // Include the last three bytes in case the delimiter straddles reads.
        let start = data.len().saturating_sub(3);
        require(read_more(&mut data)?, "invalid CDP response")?;
        if let Some(offset) = data[start..].windows(4).position(|x| x == b"\r\n\r\n") {
            break start + offset;
        }
    };
    let header = std::str::from_utf8(&data[..split])?;
    let ok = matches!(header.lines().next(), Some("HTTP/1.1 200 OK" | "HTTP/1.0 200 OK"));
    require(
        ok && !header.to_ascii_lowercase().contains("transfer-encoding:"),
        "invalid CDP response",
    )?;
    let body_start = split + 4;
    let mut lengths = header.lines().skip(1).filter_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.eq_ignore_ascii_case("content-length").then_some(v.trim())
    });
    let len: usize = lengths.next().ok_or("missing CDP content length")?.parse()?;
    let bad = "invalid CDP response length";
    require(lengths.next().is_none() && len <= MAX_RESPONSE - body_start, bad)?;
    let end = body_start + len;
    // Content-Length frames the response even when the socket stays open.
    while data.len() < end {
        require(read_more(&mut data)?, bad)?;
    }
    require(data.len() == end, bad)?;
    let json: V = serde_json::from_slice(&data[body_start..])?;
    let url = json["webSocketDebuggerUrl"].as_str().ok_or("missing CDP endpoint")?;
    require(cdp_path(url, port).is_some(), "invalid CDP endpoint")?;
    Ok(url.to_owned())
}
/// Attach only on explicit user request to a debugger owned by the selected
/// foreground browser. The caller is responsible for separately authorizing
/// every CDP operation; this helper sends no CDP commands.
pub fn attach_local_cdp(port: u16) -> R<tungstenite::WebSocket<std::net::TcpStream>> {
    crate::check()?;
    require(port != 0, "invalid CDP port")?;
    let hwnd = unsafe { GetForegroundWindow() };
    let pid = browser_pid(hwnd)?;
    let selected = || -> R {
        crate::check()?;
        let same = browser_pid(hwnd)? == pid && owned_listener(port, pid)?;
        require(same, "selected browser changed")
    };
    selected()?;
    let url = browser_version(port, hwnd, pid)?;
    selected()?;
    let stream = connect(port, hwnd, pid)?;
    let config = tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(1024 * 1024))
        .max_frame_size(Some(1024 * 1024));
    let (socket, _) = tungstenite::client::client_with_config(url.as_str(), stream, Some(config))
        .map_err(|_| "CDP handshake failed")?;
    selected()?;
    require(
        owned_connection(socket.get_ref(), port, pid)?,
        "browser connection changed",
    )?;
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
        use std::{
            io::Write,
            net::{TcpListener, TcpStream},
        };

        let listener = TcpListener::bind((std::net::Ipv4Addr::LOCALHOST, 0)).unwrap();
        let addr = listener.local_addr().unwrap();
        let mut client = TcpStream::connect(addr).unwrap();
        let (mut server, _) = listener.accept().unwrap();
        let port = addr.port();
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
        assert_eq!(
            cdp_path("ws://127.0.0.1:9222/devtools/browser/a-b7", 9222),
            Some("a-b7")
        );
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
}
