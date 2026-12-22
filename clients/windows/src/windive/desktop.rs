//! Conservative foreground-only desktop control. Never use the clipboard or
//! insert cloud-generated text. Capture stays in memory and is reduced to a
//! fingerprint; no captured pixels, field names, or dictated text are logged.
use crate::{CANCEL, R, require, speech::audio::Com};
use serde_json::{Value as V, json};
use std::{
    sync::{Mutex, atomic::Ordering},
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{CloseHandle, HWND, RECT},
    Graphics::Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
    System::{
        Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        Threading::{OpenProcess, PROCESS_NAME_FORMAT, PROCESS_QUERY_LIMITED_INFORMATION, QueryFullProcessImageNameW},
    },
    UI::{
        Accessibility::*,
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, SendInput, VIRTUAL_KEY,
        },
        WindowsAndMessaging::{
            GetForegroundWindow, GetSystemMetrics, GetWindowDisplayAffinity, GetWindowRect, GetWindowThreadProcessId,
            IsIconic, IsWindowVisible, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN,
        },
    },
};

static ACTIONS: &[(&str, &str)] = &[
    ("next_tab", "Move to the next tab"),
    ("previous_tab", "Move to the previous tab"),
    ("back", "Navigate back"),
    ("forward", "Navigate forward"),
    ("scroll_down", "Scroll down"),
    ("scroll_up", "Scroll up"),
    ("page_top", "Move to the top of the page"),
    ("page_bottom", "Move to the bottom of the page"),
];
pub fn actions() -> &'static [(&'static str, &'static str)] {
    ACTIONS
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Action {
    NewTab,
    Next,
    Previous,
    Back,
    Forward,
    Down,
    Up,
    Top,
    Bottom,
}
fn parse(command: &str) -> Option<Action> {
    let command = command.trim().to_lowercase();
    Some(match command.trim_end_matches(['.', '!', '?', ' ', '。']) {
        "открой новую вкладку" | "новая вкладка" | "open new tab" => Action::NewTab,
        "next_tab"
        | "next tab"
        | "следующая вкладка"
        | "следующую вкладку"
        | "перейти на следующую вкладку"
        | "переключись на следующую вкладку" => Action::Next,
        "previous_tab" | "previous tab" | "предыдущая вкладка" | "предыдущую вкладку" => {
            Action::Previous
        }
        "back" | "go back" | "назад" => Action::Back,
        "forward" | "go forward" | "вперёд" | "вперед" => Action::Forward,
        "scroll_down" | "scroll down" | "прокрути вниз" | "вниз" => Action::Down,
        "scroll_up" | "scroll up" | "прокрути вверх" | "вверх" => Action::Up,
        "page_top" | "top of page" | "в начало страницы" => Action::Top,
        "page_bottom" | "bottom of page" | "в конец страницы" => Action::Bottom,
        _ => return None,
    })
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
    "search|search box|search field|find|поиск|найти|message|message input|write a message|comment|reply|\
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
fn fingerprint(hwnd: HWND) -> R<u64> {
    const W: i32 = 240;
    const H: i32 = 135;
    use windows::Win32::Graphics::Gdi::*;
    let mut r = RECT::default();
    let mut affinity = 0u32;
    let mut cloaked = 0u32;
    if unsafe { GetForegroundWindow() } != hwnd
        || unsafe { IsIconic(hwnd) }.as_bool()
        || !unsafe { IsWindowVisible(hwnd) }.as_bool()
        || unsafe { GetWindowRect(hwnd, &mut r) }.is_err()
        || unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity) }.is_err()
        || affinity != 0
        || unsafe { DwmGetWindowAttribute(hwnd, DWMWA_CLOAKED, (&mut cloaked as *mut u32).cast(), 4) }.is_err()
        || cloaked != 0
    {
        return Err("foreground capture unavailable".into());
    }
    // Capture the visible desktop, not an application's uncomposited window DC.
    // Clip to the virtual screen, including negative-coordinate monitors.
    let x = unsafe { GetSystemMetrics(SM_XVIRTUALSCREEN) };
    let y = unsafe { GetSystemMetrics(SM_YVIRTUALSCREEN) };
    let vw = unsafe { GetSystemMetrics(SM_CXVIRTUALSCREEN) };
    let vh = unsafe { GetSystemMetrics(SM_CYVIRTUALSCREEN) };
    r.left = r.left.max(x);
    r.top = r.top.max(y);
    r.right = r.right.min(x.saturating_add(vw));
    r.bottom = r.bottom.min(y.saturating_add(vh));
    let w = r.right.saturating_sub(r.left);
    let h = r.bottom.saturating_sub(r.top);
    if vw <= 0 || vh <= 0 || w <= 0 || h <= 0 || w > 32768 || h > 32768 {
        return Err("invalid window bounds".into());
    }
    unsafe {
        let mut ok = false;
        let pixels = crate::overlay::pixels(W, H, |dc| {
            let src = GetDC(None);
            if !src.is_invalid() {
                ok = StretchBlt(dc, 0, 0, W, H, Some(src), r.left, r.top, w, h, SRCCOPY).as_bool();
                ReleaseDC(None, src);
            }
        })?;
        require(
            ok && GetForegroundWindow() == hwnd,
            "capture unavailable or focus changed",
        )?;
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
    element: IUIAutomationElement,
    hwnd: HWND,
    _com: Com,
}
impl Focus {
    fn inspect(typing: bool) -> R<Self> {
        let hwnd = unsafe { GetForegroundWindow() };
        eligible_pid(hwnd).ok_or("no eligible foreground window")?;
        let _com = Com::new(false)?;
        let automation: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)? };
        let element = unsafe { automation.GetFocusedElement()? };
        let f = Self {
            automation,
            element,
            hwnd,
            _com,
        };
        f.check(typing)?;
        Ok(f)
    }
    fn active(&self) -> R {
        crate::check()?;
        require(unsafe { GetForegroundWindow() } == self.hwnd, "focus changed")
    }
    fn check(&self, typing: bool) -> R {
        self.active()?;
        let current = unsafe { self.automation.GetFocusedElement()? };
        if !unsafe { self.automation.CompareElements(&current, &self.element)? }.as_bool()
            || !unsafe { current.CurrentHasKeyboardFocus()? }.as_bool()
            || !unsafe { current.CurrentIsEnabled()? }.as_bool()
            || unsafe { current.CurrentIsPassword()? }.as_bool()
            || unsafe { current.CurrentIsOffscreen()? }.as_bool()
        {
            return Err("unsafe or changed focus".into());
        }
        if typing {
            let name = unsafe { current.CurrentName()? }.to_string();
            // Only accept explicitly labelled non-sensitive edits. UIA providers can
            // omit or misrepresent security metadata, so unknown edits fail closed.
            let label = unsafe { current.CurrentLabeledBy() }
                .ok()
                .and_then(|e| unsafe { e.CurrentName() }.ok())
                .map(|s| s.to_string())
                .unwrap_or_default();
            if !(safe_edit_label(&name) || safe_edit_label(&label))
                || sensitive(&name)
                || sensitive(&label)
                || unsafe { current.CurrentControlType()? } != UIA_EditControlTypeId
            {
                return Err("unverified or sensitive edit".into());
            }
            let value: IUIAutomationValuePattern = unsafe { current.GetCurrentPatternAs(UIA_ValuePatternId)? };
            require(!unsafe { value.CurrentIsReadOnly()? }.as_bool(), "read-only field")?;
        }
        // Renderer PIDs may differ. Revalidate ancestry on every input, including
        // sensitive metadata on each ancestor, rather than trusting a stale HWND.
        let root = unsafe { self.automation.ElementFromHandle(self.hwnd)? };
        let walker = unsafe { self.automation.RawViewWalker()? };
        let mut node = current;
        let mut found = false;
        for _ in 0..64 {
            if typing {
                for text in [
                    unsafe { node.CurrentName()? },
                    unsafe { node.CurrentAutomationId()? },
                    unsafe { node.CurrentHelpText()? },
                    unsafe { node.CurrentAriaProperties()? },
                ] {
                    require(!sensitive(&text.to_string()), "sensitive context")?;
                }
                require(!unsafe { node.CurrentIsPassword()? }.as_bool(), "sensitive context")?;
            }
            if unsafe { self.automation.CompareElements(&node, &root)? }.as_bool() {
                found = true;
                break;
            }
            node = unsafe { walker.GetParentElement(&node)? };
        }
        require(found, "focused element is outside foreground window")?;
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
    INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: VIRTUAL_KEY(vk),
                wScan: scan,
                dwFlags: KEYBD_EVENT_FLAGS(flags),
                time: 0,
                dwExtraInfo: 0,
            },
        },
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
    let extended = if matches!(vk, 0x21..=0x28) { 1 } else { 0 };
    if modifier == 0 {
        send(&[key(vk, 0, extended), key(vk, 0, extended | 2)])
    } else {
        send(&[
            key(modifier, 0, 0),
            key(vk, 0, extended),
            key(vk, 0, extended | 2),
            key(modifier, 0, 2),
        ])
    }
}

struct Guard {
    hwnd: isize,
    action: Action,
    states: Vec<u64>,
    at: Instant,
    blocked: bool,
}
impl Guard {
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

fn action_keys(action: Action) -> (u16, u16, u32) {
    match action {
        Action::NewTab => (0x11, 0x54, 1),
        Action::Next => (0x11, 0x09, 1),
        Action::Previous => (0x11, 0x21, 1),
        Action::Back => (0x12, 0x25, 1),
        Action::Forward => (0x12, 0x27, 1),
        Action::Down => (0, 0x28, 3),
        Action::Up => (0, 0x26, 3),
        Action::Top => (0x11, 0x24, 1),
        Action::Bottom => (0x11, 0x23, 1),
    }
}
fn verify_change(guard: &mut Guard, before: u64, after: u64, now: Instant) -> R {
    let cycle = guard.record(after, now);
    require(after != before, "no visible change verified")?;
    require(!cycle, "navigation cycle detected")
}
fn act(focus: &Focus, action: Action) -> R {
    if action == Action::NewTab {
        browser_pid(focus.hwnd)?;
    }
    let before = fingerprint(focus.hwnd)?;
    let mut history = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
    let hwnd = focus.hwnd.0 as isize;
    let at = Instant::now();
    let guard = match history.as_mut() {
        Some(g) if g.matches(hwnd, action, before, at) => g,
        _ => history.insert(Guard {
            hwnd,
            action,
            states: vec![before],
            at,
            blocked: false,
        }),
    };
    require(!guard.blocked, "repeated navigation cycle stopped")?;
    let (modifier, vk, count) = action_keys(action);
    for _ in 0..count {
        focus.check(false)?;
        chord(modifier, vk)?;
        thread::sleep(Duration::from_millis(35));
    }
    // One act, bounded observation. Never blindly repeat a navigation chord.
    // A changed fingerprint is only a visible-change heuristic: animation or
    // another update can change it without proving a scroll or its direction.
    let mut after = before;
    for _ in 0..10 {
        focus.active()?;
        thread::sleep(Duration::from_millis(70));
        after = fingerprint(focus.hwnd)?;
        if after != before {
            break;
        }
    }
    verify_change(guard, before, after, Instant::now())
}
fn minimize_command(command: &str) -> bool {
    matches!(
        command.trim().trim_end_matches(['.', '!', '?']).to_lowercase().as_str(),
        "сверни окно" | "сверни текущее окно" | "minimize window"
    )
}
fn minimize() -> R {
    use windows::Win32::UI::WindowsAndMessaging::{SW_MINIMIZE, ShowWindowAsync};
    let focus = Focus::inspect(false)?;
    unsafe { ShowWindowAsync(focus.hwnd, SW_MINIMIZE).ok()? };
    verify(|| Ok(unsafe { IsIconic(focus.hwnd) }.as_bool()))
}
fn dictate(focus: &Focus, text: &str) -> R {
    require(valid_text(text), "invalid dictation length or control characters")?;
    for ch in text.chars() {
        focus.check(true)?;
        let mut utf16 = [0u16; 2];
        let mut inputs = Vec::with_capacity(4);
        for &unit in ch.encode_utf16(&mut utf16).iter() {
            inputs.push(key(0, unit, 4));
            inputs.push(key(0, unit, 4 | 2));
        }
        send(&inputs)?;
    }
    Ok(())
}
pub fn observe() -> R<Focus> {
    Focus::inspect(false)
}
impl Focus {
    pub fn kind(&self) -> R<&'static str> {
        let id = unsafe { self.element.CurrentControlType()? };
        let kinds = [
            UIA_EditControlTypeId,
            UIA_DocumentControlTypeId,
            UIA_ButtonControlTypeId,
        ];
        let i = kinds.iter().position(|&k| k == id).unwrap_or(3);
        Ok(["edit", "document", "button", "other"][i])
    }
    pub fn navigate(&self, id: &str) -> R {
        let _lock = EXECUTION.lock().unwrap_or_else(|e| e.into_inner());
        self.check(false)?;
        act(self, parse(id).ok_or("unsupported navigation")?)
    }
    fn elements(&self, id: UIA_CONTROLTYPE_ID) -> R<Vec<IUIAutomationElement>> {
        unsafe {
            let a = &self.automation;
            let condition = a.CreatePropertyCondition(UIA_ControlTypePropertyId, &id.0.into())?;
            let root = a.ElementFromHandle(self.hwnd)?;
            let list = root.FindAll(TreeScope_Descendants, &condition)?;
            Ok((0..list.Length()?.min(48))
                .filter_map(|i| list.GetElement(i).ok())
                .filter(|e| {
                    e.CurrentIsOffscreen().is_ok_and(|v| !v.as_bool())
                        && e.CurrentIsEnabled().is_ok_and(|v| v.as_bool())
                        && e.CurrentIsPassword().is_ok_and(|v| !v.as_bool())
                })
                .collect())
        }
    }
    fn title(&self) -> R<String> {
        Ok(unsafe { self.automation.ElementFromHandle(self.hwnd)?.CurrentName()? }.to_string())
    }
    fn scroll(&self, down: bool) -> R {
        for doc in self.elements(UIA_DocumentControlTypeId)? {
            let Ok(pattern) = (unsafe { doc.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId) })
            else {
                continue;
            };
            let before = unsafe { pattern.CurrentVerticalScrollPercent()? };
            if before < 0. {
                continue;
            }
            self.check(false)?;
            let direction = [ScrollAmount_LargeDecrement, ScrollAmount_LargeIncrement];
            unsafe { pattern.Scroll(ScrollAmount_NoAmount, direction[usize::from(down)])? };
            return verify(|| {
                let after = unsafe { pattern.CurrentVerticalScrollPercent()? };
                Ok(after >= 0. && if down { after > before } else { after < before })
            });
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
fn verify(mut changed: impl FnMut() -> R<bool>) -> R {
    for _ in 0..15 {
        thread::sleep(Duration::from_millis(70));
        crate::check()?;
        if changed()? {
            return Ok(());
        }
    }
    Err("no verified desktop change".into())
}
// UIA handles, window title and field contents never leave this process. Only
// fixed labels and focus metadata may be used for planning.
pub fn agent(text: &str, mut plan: impl FnMut(V) -> R<V>) -> R<usize> {
    let _lock = EXECUTION.lock().unwrap_or_else(|e| e.into_inner());
    let hwnd = unsafe { GetForegroundWindow() };
    let pid = eligible_pid(hwnd).ok_or("no foreground app")?;
    let mut history: Vec<V> = vec![];
    let request = text.to_lowercase();
    let asks = |terms: &str| terms.split_whitespace().any(|s| request.contains(s));
    for _ in 0..5 {
        let f = observe()?;
        require(f.hwnd == hwnd && eligible_pid(hwnd) == Some(pid), "target changed")?;
        let title = f.title()?;
        require(!sensitive(&title), "sensitive window")?;
        let (mut targets, mut controls) = (vec![], vec![]);
        for (kind, id) in [("edit", UIA_EditControlTypeId), ("button", UIA_ButtonControlTypeId)] {
            for e in f.elements(id)? {
                let name = unsafe { e.CurrentName()? }.to_string().trim().to_lowercase();
                if (kind == "edit" && safe_edit_label(&name))
                    || matches!(name.as_str(), "search" | "find" | "поиск" | "найти")
                {
                    let focused = unsafe { f.automation.CompareElements(&e, &f.element)? }.as_bool();
                    controls.push(json!({"id":targets.len(),"kind":kind,"label":name,"focused":focused}));
                    targets.push((e, kind));
                }
            }
        }
        let step = plan(json!({"task":text,"focus":f.kind()?,"controls":controls,"verified":history}))?;
        let action = step["action"].as_str().ok_or("missing action")?;
        let arg = step["arg"].as_str().unwrap_or("");
        let repeated = action != "scroll" && history.last() == Some(&step);
        require(!repeated, "repeated desktop step")?;
        f.check(false)?;
        require(title == f.title()? && eligible_pid(hwnd) == Some(pid), "target changed")?;
        match action {
            "done" => break,
            "click" | "focus" => {
                let idx = step["id"].as_u64().ok_or("missing target")? as usize;
                let (e, kind) = targets.get(idx).ok_or("unknown target")?;
                if *kind == "edit" {
                    require(controls[idx]["focused"] == false, "already focused")?;
                    unsafe { e.SetFocus()? };
                    verify(|| Ok(unsafe { e.CurrentHasKeyboardFocus()? }.as_bool()))?;
                } else {
                    require(action == "click" && asks("нажми кликни click"), "button not requested")?;
                    let name = unsafe { e.CurrentName()? }.to_string().trim().to_lowercase();
                    require(controls[idx]["label"] == name, "button changed")?;
                    let before = fingerprint(hwnd)?;
                    unsafe {
                        e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)?
                            .Invoke()?
                    };
                    verify(|| Ok(fingerprint(hwnd)? != before))?;
                }
            }
            "type" if asks("введи напечатай впиши type enter") && text.contains(arg) && valid_text(arg) =>
            {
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
                f.scroll(arg == "down")?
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
        f.active()?;
        history.push(step);
    }
    Ok(history.len())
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
    let result = unsafe {
        QueryFullProcessImageNameW(
            process,
            PROCESS_NAME_FORMAT(0),
            windows::core::PWSTR(path.as_mut_ptr()),
            &mut len,
        )
    };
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
fn browser_version(port: u16, hwnd: HWND, pid: u32) -> R<String> {
    use std::io::Write;
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = std::net::TcpStream::connect_timeout(&address, Duration::from_secs(2))?;
    if CANCEL.load(Ordering::Relaxed) || browser_pid(hwnd)? != pid || !owned_connection(&stream, port, pid)? {
        return Err("selected browser connection changed".into());
    }
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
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
        if data.len() + n > MAX_RESPONSE {
            return Err("CDP response too large".into());
        }
        data.extend_from_slice(&buf[..n]);
        Ok(n != 0)
    };
    let split = loop {
        // Include the last three bytes in case the delimiter straddles reads.
        let start = data.len().saturating_sub(3);
        if !read_more(&mut data)? {
            return Err("invalid CDP response".into());
        }
        if let Some(offset) = data[start..].windows(4).position(|x| x == b"\r\n\r\n") {
            break start + offset;
        }
    };
    let header = std::str::from_utf8(&data[..split])?;
    if !header
        .lines()
        .next()
        .is_some_and(|x| x == "HTTP/1.1 200 OK" || x == "HTTP/1.0 200 OK")
        || header.to_ascii_lowercase().contains("transfer-encoding:")
    {
        return Err("invalid CDP response".into());
    }
    let body_start = split + 4;
    let mut lengths = header.lines().skip(1).filter_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.eq_ignore_ascii_case("content-length").then_some(v.trim())
    });
    let len: usize = lengths.next().ok_or("missing CDP content length")?.parse()?;
    if lengths.next().is_some() {
        return Err("invalid CDP response length".into());
    }
    if len > MAX_RESPONSE - body_start {
        return Err("CDP response too large".into());
    }
    let end = body_start + len;
    // Content-Length frames the response even if the peer keeps the socket open.
    while data.len() < end {
        if !read_more(&mut data)? {
            return Err("invalid CDP response length".into());
        }
    }
    if data.len() != end {
        return Err("invalid CDP response length".into());
    }
    let json: serde_json::Value = serde_json::from_slice(&data[body_start..])?;
    let url = json
        .get("webSocketDebuggerUrl")
        .and_then(|x| x.as_str())
        .ok_or("missing CDP endpoint")?;
    if cdp_path(url, port).is_none() {
        return Err("invalid CDP endpoint".into());
    }
    Ok(url.to_owned())
}
/// Attach only on explicit user request to a debugger owned by the selected
/// foreground browser. The caller is responsible for separately authorizing
/// every CDP operation; this helper sends no CDP commands.
pub fn attach_local_cdp(port: u16) -> R<tungstenite::WebSocket<std::net::TcpStream>> {
    if port == 0 || CANCEL.load(Ordering::Relaxed) {
        return Err("invalid or cancelled CDP request".into());
    }
    let hwnd = unsafe { GetForegroundWindow() };
    let pid = browser_pid(hwnd)?;
    if !owned_listener(port, pid)? {
        return Err("debug port is not owned by selected browser".into());
    }
    let url = browser_version(port, hwnd, pid)?;
    if browser_pid(hwnd)? != pid || !owned_listener(port, pid)? || CANCEL.load(Ordering::Relaxed) {
        return Err("selected browser changed".into());
    }
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let stream = std::net::TcpStream::connect_timeout(&address, Duration::from_secs(2))?;
    if CANCEL.load(Ordering::Relaxed) || browser_pid(hwnd)? != pid || !owned_connection(&stream, port, pid)? {
        return Err("selected browser connection changed".into());
    }
    stream.set_read_timeout(Some(Duration::from_secs(2)))?;
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    let config = tungstenite::protocol::WebSocketConfig::default()
        .max_message_size(Some(1024 * 1024))
        .max_frame_size(Some(1024 * 1024));
    let (socket, _) = tungstenite::client::client_with_config(url.as_str(), stream, Some(config))
        .map_err(|_| "CDP handshake failed")?;
    if browser_pid(hwnd)? != pid
        || !owned_listener(port, pid)?
        || !owned_connection(socket.get_ref(), port, pid)?
        || CANCEL.load(Ordering::Relaxed)
    {
        return Err("selected browser changed".into());
    }
    Ok(socket)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn minimize_only_the_foreground_window() {
        assert!(minimize_command("Сверни окно!"));
        assert!(!minimize_command("сверни окно браузера"));
        assert!(!minimize_command("сверни все окна"));
    }
    #[test]
    fn spoken_tabs_require_a_complete_command() {
        assert_eq!(parse("Открой новую вкладку."), Some(Action::NewTab));
        assert_eq!(action_keys(Action::NewTab), (0x11, 0x54, 1));
        assert_eq!(parse("Перейти на следующую вкладку"), Some(Action::Next));
        assert_eq!(parse("открой новую вкладку и введи пароль"), None);
    }
    #[test]
    fn exact_commands_not_injection() {
        assert_eq!(parse(" Next tab! "), Some(Action::Next));
        assert_eq!(parse("следующую вкладку"), Some(Action::Next));
        assert_eq!(parse("next tab; type secret"), None);
        assert_eq!(parse("https://example.org"), None);
        for (id, _) in actions() {
            assert!(parse(id).is_some());
        }
    }
    #[test]
    fn offline_scroll_matching_and_bounded_verification() {
        for (text, action, keys) in [
            ("scroll_down", Action::Down, (0, 0x28, 3)),
            ("scroll down", Action::Down, (0, 0x28, 3)),
            ("прокрути вниз", Action::Down, (0, 0x28, 3)),
            ("вниз", Action::Down, (0, 0x28, 3)),
            ("scroll_up", Action::Up, (0, 0x26, 3)),
            ("scroll up", Action::Up, (0, 0x26, 3)),
            ("прокрути вверх", Action::Up, (0, 0x26, 3)),
            ("вверх", Action::Up, (0, 0x26, 3)),
        ] {
            assert_eq!(parse(text), Some(action), "{text}");
            assert_eq!(action_keys(action), keys);
        }
        for text in [
            "scroll down and type text",
            "scroll down; back",
            "please scroll up",
            "вниз два раза",
        ] {
            assert_eq!(parse(text), None, "{text}");
        }
        for action in [Action::Down, Action::Up] {
            let now = Instant::now();
            let mut guard = Guard {
                hwnd: 7,
                action,
                states: vec![1],
                at: now,
                blocked: false,
            };
            assert!(verify_change(&mut guard, 1, 2, now).is_ok());
            assert_eq!(
                verify_change(&mut guard, 2, 2, now).unwrap_err().to_string(),
                "no visible change verified"
            );
            assert!(guard.blocked && guard.matches(7, action, 2, now));
            guard.blocked = false;
            assert_eq!(
                verify_change(&mut guard, 2, 1, now).unwrap_err().to_string(),
                "navigation cycle detected"
            );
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
        write!(
            server,
            "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n{body}",
            body.len()
        )
        .unwrap();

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
        let mut h = Guard {
            hwnd: 7,
            action: Action::Next,
            states: vec![1],
            at: now,
            blocked: false,
        };
        assert!(!h.record(2, now));
        assert!(!h.record(3, now));
        assert!(h.record(1, now)); // Also catches a cycle longer than two states.
        assert!(h.blocked && h.matches(7, Action::Next, 1, now));
        assert!(!h.matches(7, Action::Previous, 1, now));
        assert!(!h.matches(7, Action::Next, 1, now + Duration::from_secs(11)));
        let mut h = Guard {
            hwnd: 7,
            action: Action::Down,
            states: vec![1],
            at: now,
            blocked: false,
        };
        assert!(h.record(1, now)); // No visible change also blocks a blind retry.
        for i in 2..30 {
            h.record(i, now);
        }
        assert!(h.states.len() <= 16);
    }
}
