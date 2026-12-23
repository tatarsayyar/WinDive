//! Foreground-only UIA control. Planning receives visible UIA labels and text, never field values or pixels.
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
    ("new_tab", "Open a new browser tab"),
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
        (NEW_TAB, "new_tab|открой новую вкладку|новая вкладка|open new tab"),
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
fn explicit_search(request: &str) -> bool {
    words(request).any(|w| matches!(w, "найди" | "поищи" | "поиск" | "поиска" | "поиске" | "search" | "find"))
}
fn authorized_text(request: &str, text: &str) -> bool {
    valid_text(text) && !sensitive(text) && request.contains(text)
}
fn valid_text(s: &str) -> bool {
    !s.is_empty() && s.encode_utf16().count() <= 1024 && s.chars().all(|c| !c.is_control())
}
// Planner focus targets stay narrower than explicit literal dictation targets.
fn safe_edit_label(s: &str) -> bool {
    let label = s.trim().to_lowercase();
    search_edit(&label)
        || matches!(
            label.as_str(),
            "message"
                | "message input"
                | "write a message"
                | "comment"
                | "reply"
                | "сообщение"
                | "написать сообщение"
                | "комментарий"
                | "ответ"
        )
}
fn search_edit(label: &str) -> bool {
    let label = label.trim().to_lowercase();
    !sensitive(&label)
        && (matches!(
            label.as_str(),
            "search" | "find" | "query" | "поиск" | "запрос" | "найти"
        ) || ["search ", "поиск ", "искать в "].iter().any(|p| label.starts_with(p)))
}
fn unsafe_action(label: &str) -> bool {
    let s = label.trim().to_lowercase();
    sensitive(&s)
        || [
            "delete",
            "remove",
            "send",
            "publish",
            "purchase",
            "buy",
            "subscribe",
            "unsubscribe",
            "sign in",
            "log in",
            "sign out",
            "log out",
            "sign up",
            "register",
            "download",
            "submit",
            "authorize",
            "confirm payment",
            "place order",
            "удал",
            "отправ",
            "публиков",
            "купить",
            "покуп",
            "подписат",
            "отписат",
            "войти",
            "вход в",
            "авторизац",
            "выход из",
            "регистрац",
            "зарегистр",
            "скачать",
            "корзин",
            "оформить заказ",
            "выйти",
            "стереть",
        ]
        .iter()
        .any(|p| s.contains(*p))
}
fn challenge(label: &str) -> bool {
    let s = label.to_lowercase();
    [
        "captcha",
        "капча",
        "verify you are human",
        "checking your browser",
        "just a moment",
        "проверка браузера",
        "подтвердите, что вы человек",
        "проверка безопасности",
    ]
    .iter()
    .any(|p| s.contains(p))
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
    cursor: Option<POINT>,
}
fn cursor_position() -> R<POINT> {
    let mut point = POINT::default();
    unsafe { GetCursorPos(&mut point)? };
    Ok(point)
}
fn cursor_moved(old: POINT, now: POINT) -> bool {
    old.x.abs_diff(now.x) > 16 || old.y.abs_diff(now.y) > 16
}
fn check_cursor(old: POINT) -> R {
    require(!cursor_moved(old, cursor_position()?), "mouse takeover")
}
fn tab_selected(e: &Element) -> bool {
    unsafe {
        e.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
            .and_then(|p| p.CurrentIsSelected())
            .is_ok_and(|v| v.as_bool())
    }
}
// Document value is used locally for verification, never included in a plan.
fn document_address(e: &Element) -> Option<String> {
    unsafe {
        if e.CurrentControlType().ok()? != UIA_DocumentControlTypeId {
            return None;
        }
        let p: IUIAutomationValuePattern = e.GetCurrentPatternAs(UIA_ValuePatternId).ok()?;
        let address = p.CurrentValue().ok()?.to_string();
        (!address.is_empty()).then_some(address)
    }
}
const PAGE_CONTROLS: [UIA_CONTROLTYPE_ID; 3] = [
    UIA_EditControlTypeId,
    UIA_ButtonControlTypeId,
    UIA_HyperlinkControlTypeId,
];
const READING_CONTROLS: [UIA_CONTROLTYPE_ID; 3] = [
    UIA_TextControlTypeId,
    UIA_HyperlinkControlTypeId,
    UIA_DataItemControlTypeId,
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
fn shell_input(s: &str) -> bool {
    let s = s.trim().to_ascii_lowercase();
    matches!(
        s.as_str(),
        "cmd.exe"
            | "powershell.exe"
            | "pwsh.exe"
            | "windowsterminal.exe"
            | "windowsterminalpreview.exe"
            | "openconsole.exe"
            | "conhost.exe"
            | "bash.exe"
            | "wsl.exe"
            | "mintty.exe"
            | "wezterm-gui.exe"
            | "alacritty.exe"
            | "putty.exe"
    ) || s.contains("terminal")
        || s.contains("терминал")
        || s.contains("powershell")
        || s.contains("command prompt")
        || s.contains("командная строка")
        || s.contains("consolewindowclass")
}
fn dictation_context(e: &Element) -> R {
    safe_context(e)?;
    unsafe {
        require(
            ![e.CurrentName()?, e.CurrentClassName()?, e.CurrentAutomationId()?]
                .iter()
                .any(|s| shell_input(&s.to_string())),
            "shell input blocked",
        )
    }
}
fn safe_context(e: &Element) -> R {
    unsafe {
        require(!e.CurrentIsPassword()?.as_bool(), "protected input")?;
        let labels = [
            e.CurrentName()?,
            e.CurrentAutomationId()?,
            e.CurrentHelpText()?,
            e.CurrentAriaProperties()?,
        ];
        require(
            !labels
                .iter()
                .any(|s| sensitive(&s.to_string()) || challenge(&s.to_string())),
            "sensitive context",
        )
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
            cursor: None,
        })
    }
    fn check_path(&self, mut node: Element, root: &Element, mut check: impl FnMut(&Element) -> R) -> R {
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
        if let Some(old) = self.cursor {
            check_cursor(old)?;
        }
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
            let title = self.title()?;
            require(
                safe_window(&title) && !challenge(&title),
                "sensitive window or verification challenge",
            )?;
            if let Ok(current) = unsafe { self.automation.GetFocusedElement() } {
                safe_context(&current)?;
            }
            return release_modifiers();
        }
        let current = self.current(true)?;
        let name = unsafe { current.CurrentName()? }.to_string();
        let label = unsafe { current.CurrentLabeledBy().and_then(|e| e.CurrentName()) };
        let labels = [name, label.unwrap_or_default().to_string()];
        let edit = unsafe { current.CurrentControlType()? } == UIA_EditControlTypeId;
        require(
            edit && !labels.iter().any(|s| sensitive(s) || challenge(s) || shell_input(s)),
            "unverified edit",
        )?;
        let value: IUIAutomationValuePattern = unsafe { current.GetCurrentPatternAs(UIA_ValuePatternId) }
            .map_err(|_| "edit has no verifiable UIA Value pattern")?;
        require(!unsafe { value.CurrentIsReadOnly()? }.as_bool(), "read-only field")?;
        let title = self.title()?;
        require(safe_window(&title) && !challenge(&title), "sensitive window")?;
        require(!shell_input(&process_name(self.pid)?), "shell input blocked")?;
        // Renderer PIDs may differ; always verify ancestry.
        self.check_path(current, &self.root, dictation_context)?;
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
    if matches!(action, NEW_TAB | (0x11, 0x09 | 0x21, 1)) {
        browser_pid(focus.hwnd)?;
        let strip = focus.tab_strip().ok_or("visible browser tab strip unavailable")?;
        let tabs = focus.elements(&strip, &[UIA_TabItemControlTypeId])?;
        require(action == NEW_TAB || tabs.len() >= 2, "no other visible browser tab")?;
        let selection: IUIAutomationSelectionPattern = unsafe { strip.GetCurrentPatternAs(UIA_SelectionPatternId)? };
        let selected = || -> R<Option<Element>> {
            let items = unsafe { selection.GetCurrentSelection()? };
            Ok(if unsafe { items.Length()? } == 1 {
                Some(unsafe { items.GetElement(0)? })
            } else {
                None
            })
        };
        let before = selected()?.ok_or("selected tab unavailable")?;
        require(
            tabs.iter().any(|e| focus.same_element(e, &before).unwrap_or(false)),
            "selected tab not visible",
        )?;
        focus.check(false)?;
        require(
            selected()?.is_some_and(|e| focus.same_element(&before, &e).unwrap_or(false)),
            "selected tab changed",
        )?;
        focus.revalidate(false)?;
        chord(action.0, action.1)?;
        return verify_fast(|| {
            focus.active()?;
            // Selection can be transiently empty during a browser UIA update. Never redispatch.
            let Some(after) = selected().ok().flatten() else {
                return Ok(false);
            };
            let verified = unsafe {
                after.CurrentControlType().is_ok_and(|t| t == UIA_TabItemControlTypeId)
                    && after.CurrentBoundingRectangle().is_ok_and(|r| {
                        strip.CurrentBoundingRectangle().is_ok_and(|s| intersects(s, r))
                            && surface(focus.hwnd).is_ok_and(|bounds| intersects(bounds, r))
                    })
            };
            Ok(verified && usable(&after).unwrap_or(false) && !focus.same_element(&before, &after)?)
        });
    }
    if action.0 == 0x12 {
        let page = focus.page()?;
        let title = focus.title()?;
        let address = document_address(&page);
        focus.check(false)?;
        chord(action.0, action.1)?;
        return verify(|| focus.page_changed(&page, &title, &address));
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
fn verified_input(before: &str, now: &str, text: &str, search: bool) -> bool {
    if search {
        now == text
    } else {
        // A literal insertion can replace a selection; an unchanged preexisting match is not evidence.
        now != before
            && now.match_indices(text).any(|(i, _)| {
                let (prefix, suffix) = (&now[..i], &now[i + text.len()..]);
                before.strip_prefix(prefix).is_some_and(|rest| rest.ends_with(suffix))
            })
    }
}
fn dictate(focus: &Focus, text: &str, search: bool) -> R {
    require(valid_text(text), "invalid dictation length or control characters")?;
    focus.check(true)?;
    if search {
        require(focus.search_focused()?, "agent typing requires a search edit")?;
    }
    let revalidate = || focus.revalidate(true);
    let value: IUIAutomationValuePattern = unsafe { focus.element.GetCurrentPatternAs(UIA_ValuePatternId)? };
    let before = unsafe { value.CurrentValue()? }.to_string();
    revalidate()?;
    if search {
        require(before != text, "search field already contains the requested text")?;
        chord(0x11, 0x41)?;
    }
    type_batches(text, revalidate, send)?;
    verify(|| {
        revalidate()?;
        let now = unsafe { value.CurrentValue()? }.to_string();
        revalidate()?;
        Ok(verified_input(&before, &now, text, search))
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
    fn same_element(&self, first: &Element, second: &Element) -> R<bool> {
        Ok(unsafe { self.automation.CompareElements(first, second)? }.as_bool())
    }
    fn tab_strip(&self) -> Option<Element> {
        let condition = types(&self.automation, &[UIA_TabControlTypeId]).ok()?;
        let bounds = surface(self.hwnd).ok()?;
        let doc = self.page().ok()?;
        let doc_top = unsafe {
            if doc.CurrentControlType().ok()? != UIA_DocumentControlTypeId {
                return None;
            }
            doc.CurrentBoundingRectangle().ok()?.top
        };
        let strips = unsafe { self.root.FindAll(TreeScope_Descendants, &condition) }.ok()?;
        (0..unsafe { strips.Length() }.ok()?)
            .filter_map(|i| unsafe { strips.GetElement(i) }.ok())
            .find(|e| {
                usable(e).unwrap_or(false)
                    && unsafe { e.CurrentBoundingRectangle() }
                        .is_ok_and(|r| r.bottom <= doc_top && intersects(bounds, r))
            })
    }
    fn visible_tabs(&self) -> R<Vec<Element>> {
        let strip = self.tab_strip().ok_or("visible browser tab strip unavailable")?;
        self.elements(&strip, &[UIA_TabItemControlTypeId])
    }
    fn focused_search_in(&self, page: &Element) -> R<Option<Element>> {
        let e = unsafe { self.automation.GetFocusedElement()? };
        if unsafe { e.CurrentControlType()? } != UIA_EditControlTypeId
            || !unsafe { e.CurrentHasKeyboardFocus()? }.as_bool()
            || !usable(&e)?
        {
            return Ok(None);
        }
        let (name, label) = edit_names(&e)?;
        if !(search_edit(&name) || search_edit(&label))
            || [&name, &label]
                .into_iter()
                .any(|s| unsafe_action(s) || challenge(s) || shell_input(s))
            || !intersects(surface(self.hwnd)?, unsafe { e.CurrentBoundingRectangle()? })
        {
            return Ok(None);
        }
        self.check_path(e.clone(), page, dictation_context)?;
        self.check_path(page.clone(), &self.root, dictation_context)?;
        Ok(Some(e))
    }
    fn search_focused(&self) -> R<bool> {
        let current = self.current(true)?;
        let (name, label) = edit_names(&current)?;
        Ok(search_edit(&name) || search_edit(&label))
    }
    fn page_changed(&self, page: &Element, title: &str, address: &Option<String>) -> R<bool> {
        self.active()?;
        if !current_page(title, &self.title()?)? {
            return Ok(true);
        }
        let now = self.page()?;
        self.document_changed(page, &now, address)
    }
    fn document_changed(&self, page: &Element, now: &Element, address: &Option<String>) -> R<bool> {
        if address
            .as_ref()
            .zip(document_address(now).as_ref())
            .is_some_and(|(old, new)| old != new)
        {
            return Ok(true);
        }
        if unsafe { now.CurrentControlType()? } != UIA_DocumentControlTypeId {
            return Ok(false);
        }
        // A fresh visible document plus a different identity is evidence only when
        // the old document is gone/offscreen, not when a subframe merely resized.
        let gone = match unsafe { page.CurrentIsOffscreen() } {
            Ok(v) => v.as_bool(),
            Err(e) if e.code().0 as u32 == 0x8004_0201 => true, // UIA_E_ELEMENTNOTAVAILABLE
            Err(e) => return Err(e.into()),
        };
        if !gone {
            return Ok(false);
        }
        match unsafe { self.automation.CompareElements(page, now) } {
            Ok(same) => Ok(!same.as_bool()),
            Err(e) if e.code().0 as u32 == 0x8004_0201 => Ok(true),
            Err(e) => Err(e.into()),
        }
    }
    fn after_navigation(
        &self,
        page: &Element,
        title: &str,
        address: &Option<String>,
        search_from: Option<&Element>,
    ) -> R<Focus> {
        let mut previous: Option<(String, Element, Option<String>, Option<Element>)> = None;
        let mut ready = None;
        let confirmed = poll_change(35, || {
            self.active()?;
            let caption = self.title()?;
            let title_changed = !current_page(title, &caption)?;
            let sample = (|| -> R<_> {
                let mut fresh = Focus::capture()?;
                require((fresh.hwnd, fresh.pid) == (self.hwnd, self.pid), "focus changed")?;
                fresh.cursor = self.cursor;
                fresh.check(false)?;
                let now = fresh.page()?;
                // During a browser transition page() can temporarily fall back to the root.
                if unsafe { page.CurrentControlType() }.is_ok_and(|t| t == UIA_DocumentControlTypeId)
                    && unsafe { now.CurrentControlType()? } != UIA_DocumentControlTypeId
                {
                    return Ok(None);
                }
                let edit = if !title_changed && !fresh.document_changed(page, &now, address)? {
                    let Some(before) = search_from else { return Ok(None) };
                    let Some(edit) = fresh.focused_search_in(&now)? else {
                        return Ok(None);
                    };
                    if fresh.same_element(before, &edit).unwrap_or(false) {
                        return Ok(None);
                    }
                    Some(edit)
                } else {
                    None
                };
                Ok(Some((document_address(&now), now, edit, fresh)))
            })();
            self.active()?;
            let latest = self.title()?;
            current_page(&caption, &latest)?;
            let Some((url, now, edit, fresh)) = sample.ok().flatten().filter(|_| caption == latest) else {
                previous = None;
                return Ok(false);
            };
            let stable = previous.as_ref().is_some_and(|(old_title, doc, old_url, old_edit)| {
                old_title == &caption
                    && old_url == &url
                    && fresh.same_element(doc, &now).unwrap_or(false)
                    && match (old_edit, &edit) {
                        (None, None) => true,
                        (Some(a), Some(b)) => fresh.same_element(a, b).unwrap_or(false),
                        _ => false,
                    }
            });
            if stable {
                ready = Some(fresh);
            }
            previous = Some((caption, now, url, edit));
            Ok(stable)
        })?;
        require(
            confirmed,
            "action dispatched once; no stable destination or search editor verified",
        )?;
        ready.ok_or_else(|| "post-action observation unavailable".into())
    }
    // Read names only after checking the element's ancestry.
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
            let reading = ids == READING_CONTROLS;
            if ids != [UIA_DocumentControlTypeId] {
                cache.AddProperty(UIA_ControlTypePropertyId)?;
                if !reading {
                    cache.AddProperty(UIA_NamePropertyId)?;
                    cache.AddProperty(UIA_HasKeyboardFocusPropertyId)?;
                }
            }
            let list = root.FindAllBuildCache(TreeScope_Descendants, &condition, &cache)?;
            Ok((0..list.Length()?)
                .filter_map(|i| list.GetElement(i).ok())
                .filter(|e| e.CachedBoundingRectangle().is_ok_and(visible))
                .take(if reading {
                    512
                } else if ids == PAGE_CONTROLS {
                    usize::MAX
                } else {
                    128
                })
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
        let address = document_address(&page);
        let text = self.visible_text(&page)?;
        self.check(false)?;
        require(
            !self.page_changed(&page, &title, &address)? && !text.is_empty(),
            "unstable text",
        )?;
        Ok(text)
    }
    fn visible_text(&self, page: &Element) -> R<String> {
        let safe = |e: &Element| unsafe {
            let edit = e.CurrentControlType()? == UIA_EditControlTypeId;
            let role = e.CurrentAriaRole()?.to_string();
            require(
                !edit
                    && !e.CurrentIsPassword()?.as_bool()
                    && !role.split_whitespace().any(|r| r.eq_ignore_ascii_case("form")),
                "input field or form",
            )?;
            for label in [e.CurrentName()?, e.CurrentAutomationId()?, e.CurrentAriaProperties()?] {
                let label = label.to_string();
                require(!sensitive(&label) && !challenge(&label), "sensitive text context")?;
            }
            Ok(())
        };
        self.check_path(page.clone(), &self.root, safe)?;
        let nodes = self.elements(page, &READING_CONTROLS)?;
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
                let text = |i| {
                    Some(
                        ranges
                            .GetElement(i)
                            .ok()?
                            .GetText(EXCERPT_LIMIT as i32)
                            .ok()?
                            .to_string(),
                    )
                };
                excerpt((0..ranges.Length()?.min(32)).filter_map(text))
            }
        } else {
            let mut seen: Vec<(RECT, String)> = Vec::new();
            let mut rows: Vec<String> = Vec::new();
            let (mut anchor, mut used, mut checked) = (None, 0, 0);
            for e in nodes {
                if used >= EXCERPT_LIMIT || checked == 256 {
                    break;
                }
                self.active()?;
                checked += 1;
                let read = || -> R<(RECT, String)> {
                    unsafe {
                        let r = e.CachedBoundingRectangle()?;
                        let id = e.CachedControlType()?;
                        let cell = id == UIA_DataItemControlTypeId;
                        require(e.CurrentControlType()? == id, "reading control changed")?;
                        let read_only = |node: &Element| -> R {
                            require(!node.CurrentIsPassword()?.as_bool(), "protected input")?;
                            if let Ok(p) = node.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) {
                                require(p.CurrentIsReadOnly()?.as_bool(), "editable cell context")?;
                            }
                            if let Ok(p) =
                                node.GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(UIA_RangeValuePatternId)
                            {
                                require(p.CurrentIsReadOnly()?.as_bool(), "editable cell context")?;
                            }
                            Ok(())
                        };
                        if cell {
                            require(
                                !e.CurrentAriaRole()?
                                    .to_string()
                                    .split_whitespace()
                                    .any(|r| r.eq_ignore_ascii_case("row")),
                                "not a plain table cell",
                            )?;
                            let all = self.automation.CreateTrueCondition()?;
                            let children = e.FindAll(TreeScope_Children, &all)?;
                            for i in 0..children.Length()? {
                                self.active()?;
                                let child = children.GetElement(i)?;
                                let id = child.CurrentControlType()?;
                                require(id == UIA_TextControlTypeId && usable(&child)?, "not static cell text")?;
                                let interactive = child.CurrentIsKeyboardFocusable()?.as_bool()
                                    || child
                                        .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                                        .is_ok();
                                let count = child.FindAll(TreeScope_Children, &all)?.Length()?;
                                require(static_cell_text(id, interactive, count), "not static cell text")?;
                                read_only(&child)?;
                                safe(&child)?;
                            }
                        }
                        let mut table = false;
                        self.check_path(e.clone(), page, |node| {
                            if cell {
                                read_only(node)?;
                                table |= node.CurrentControlType()? == UIA_TableControlTypeId;
                            }
                            safe(node)
                        })?;
                        require(!cell || table, "data item outside a table")?;
                        Ok((r, e.CurrentName()?.to_string()))
                    }
                };
                let Ok((r, name)) = read() else { continue };
                let name = name.trim();
                if name.is_empty()
                    || sensitive(name)
                    || challenge(name)
                    || seen.iter().any(|(old, s)| s == name && intersects(*old, r))
                {
                    continue;
                }
                if starts_text_row(&mut anchor, r) {
                    rows.push(String::new());
                }
                let out = rows.last_mut().unwrap();
                if !out.is_empty() && !name.starts_with([',', '.', ':', ';', '!', '?', ')']) {
                    out.push(' ');
                }
                out.push_str(name);
                used += name.chars().count() + 1;
                seen.push((r, name.to_owned()));
            }
            excerpt(rows.into_iter())
        };
        Ok(text)
    }
    fn title(&self) -> R<String> {
        // Keep the same caption source before and after dispatch. Reading the
        // HWND does not depend on the lifetime of the previous UIA root.
        let mut buf = [0u16; 1024];
        let n = unsafe { GetWindowTextW(self.hwnd, &mut buf) } as usize;
        if n != 0 && n < buf.len() - 1 {
            return Ok(String::from_utf16_lossy(&buf[..n]));
        }
        match unsafe { self.root.CurrentName() } {
            Ok(name) if !name.is_empty() => Ok(name.to_string()),
            _ => Err("foreground window title unavailable".into()),
        }
    }
    fn unobstructed_point(&self, r: RECT) -> Option<POINT> {
        scroll_points(r)
            .into_iter()
            .find(|&p| unsafe { GetAncestor(WindowFromPoint(p), GA_ROOT) == self.hwnd })
    }
    fn scroll(&self, doc: &Element, down: bool) -> R {
        self.check(false)?;
        if unsafe { doc.CurrentControlType()? } == UIA_DocumentControlTypeId
            && let Ok(pattern) = unsafe { doc.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId) }
        {
            let percent = || unsafe { pattern.CurrentVerticalScrollPercent() }.unwrap_or(-1.);
            let before = percent();
            let direction = [ScrollAmount_LargeDecrement, ScrollAmount_LargeIncrement][down as usize];
            if (0. ..=100.).contains(&before) {
                require(
                    if down { before < 100. } else { before > 0. },
                    "document scroll boundary",
                )?;
                self.revalidate(false)?;
                unsafe { pattern.Scroll(ScrollAmount_NoAmount, direction)? };
                return verify_fast(|| {
                    self.active()?;
                    let after = percent();
                    Ok((0. ..=100.).contains(&after) && if down { after > before } else { after < before })
                });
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
        self.active()?;
        require(self.wheel(r, down)?, "wheel input unavailable")?;
        verify_fast(changed)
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
                pinned((self.hwnd, self.pid))?;
                let ok = SendInput(&[wheel], size_of::<INPUT>() as i32) == 1;
                if ok {
                    // Let Chromium process WM_MOUSEWHEEL at `target` before restoring the cursor.
                    thread::sleep(Duration::from_millis(40));
                }
                Ok(ok)
            })();
            // Do not undo a concurrent move by the user.
            GetCursorPos(&mut pos)?;
            require(pos == target, "mouse takeover")?;
            SetCursorPos(old.x, old.y)?;
            result
        }
    }
    fn open(&self, url: &str, title: &str) -> R {
        browser_pid(self.hwnd)?;
        require(https_target(url), "only explicit HTTPS addresses are supported")?;
        let page = self.page()?;
        let before = document_address(&page);
        self.check(false)?;
        chord(0x11, 0x4c)?;
        let mut selected = None;
        verify(|| {
            self.active()?;
            let bar = observe()?;
            if bar.hwnd != self.hwnd || bar.pid != self.pid || bar.kind()? != "edit" {
                return Ok(false);
            }
            let name = unsafe { bar.element.CurrentName()? }.to_string().to_lowercase();
            if !matches!(
                name.as_str(),
                "address and search bar" | "адресная строка и строка поиска" | "адресная строка" | "address bar"
            ) {
                return Ok(false);
            }
            if bar
                .check_path(bar.element.clone(), &bar.root, |e| {
                    require(
                        unsafe { e.CurrentControlType()? } != UIA_DocumentControlTypeId,
                        "not browser chrome",
                    )
                })
                .is_err()
                || bar.current(true).is_err()
            {
                return Ok(false);
            }
            selected = Some(bar);
            Ok(true)
        })?;
        let mut bar = selected.ok_or("address bar unavailable")?;
        bar.cursor = self.cursor;
        let value: IUIAutomationValuePattern = unsafe { bar.element.GetCurrentPatternAs(UIA_ValuePatternId)? };
        bar.revalidate(true)?;
        unsafe { value.SetValue(&windows::core::BSTR::from(url))? };
        require(unsafe { value.CurrentValue()? } == url, "address mismatch")?;
        bar.revalidate(true)?;
        chord(0, 13)?;
        verify(|| {
            if !self.page_changed(&page, title, &before)? {
                return Ok(false);
            }
            let actual = document_address(&self.page()?);
            Ok(actual
                .as_deref()
                .is_some_and(|s| s.trim_end_matches('/') == url.trim_end_matches('/')))
        })
    }
}
fn https_target(url: &str) -> bool {
    let Some(rest) = url.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    valid_text(url)
        && !url.chars().any(|c| c.is_whitespace() || c == '\\')
        && host.contains('.')
        && host.bytes().any(|b| b.is_ascii_alphabetic())
        && host
            .split('.')
            .all(|part| !part.is_empty() && part.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-'))
}
fn direct_url(command: &str) -> Option<String> {
    let cmd = command.trim();
    let candidate = cmd
        .split_once(' ')
        .filter(|(verb, _)| matches!(verb.to_lowercase().as_str(), "открой" | "open"))
        .map_or(cmd, |(_, rest)| rest.trim());
    let url = if candidate.starts_with("https://") {
        candidate.to_owned()
    } else {
        format!("https://{candidate}")
    };
    (https_target(&url) && crate::brain::requested_url(command, &url)).then_some(url)
}
fn verify_fast(mut changed: impl FnMut() -> R<bool>) -> R {
    crate::check()?;
    if changed()? {
        return Ok(());
    }
    verify(changed)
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
fn static_cell_text(id: UIA_CONTROLTYPE_ID, interactive: bool, children: i32) -> bool {
    id == UIA_TextControlTypeId && !interactive && children == 0
}
fn same_text_row(a: RECT, b: RECT) -> bool {
    let overlap = a.bottom.min(b.bottom).saturating_sub(a.top.max(b.top));
    overlap > 0 && overlap >= a.bottom.saturating_sub(a.top).min(b.bottom.saturating_sub(b.top)) / 2
}
fn starts_text_row(anchor: &mut Option<RECT>, next: RECT) -> bool {
    if anchor.is_some_and(|r| same_text_row(r, next)) {
        return false;
    }
    *anchor = Some(next);
    true
}
const EXCERPT_LIMIT: usize = 2300;
fn excerpt(lines: impl Iterator<Item = String>) -> String {
    let mut out = String::new();
    let mut left = EXCERPT_LIMIT;
    for line in lines.filter(|s| !s.trim().is_empty() && !sensitive(s.trim())) {
        for c in line.trim().chars().chain(['\n']).take(left) {
            out.push(c);
            left -= 1;
        }
        if left == 0 {
            break;
        }
    }
    out.trim_end().to_owned()
}
fn current_page(old: &str, now: &str) -> R<bool> {
    require(
        safe_window(now) && !challenge(now),
        "sensitive window or verification challenge",
    )?;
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
fn edit_names(e: &Element) -> R<(String, String)> {
    unsafe {
        Ok((
            e.CurrentName()?.to_string(),
            e.CurrentLabeledBy()
                .and_then(|label| label.CurrentName())
                .unwrap_or_default()
                .to_string(),
        ))
    }
}
fn target_rank(request: &str, label: &str, focused: bool, selected: bool) -> (bool, usize, usize) {
    let label = label.to_lowercase();
    let mut matched = 0;
    let mut total = 0;
    for word in words(&label) {
        total += 1;
        if word.chars().count() >= 3 && words(request).any(|w| w == word) {
            matched += 1;
        }
    }
    (
        focused || selected,
        usize::from(matched != 0 && matched == total) + usize::from(matched != 0),
        matched,
    )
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
fn open_verb(word: &str) -> bool {
    matches!(
        word,
        "открой"
            | "откройте"
            | "перейди"
            | "перейдите"
            | "зайди"
            | "зайдите"
            | "open"
            | "go"
            | "navigate"
    )
}
fn open_intents(request: &str) -> usize {
    let mut close = None;
    request
        .split_inclusive(['«', '»', '„', '“', '”', '"'])
        .map(|part| {
            let last = part.chars().next_back();
            if let Some(end) = close {
                if last == Some(end) {
                    close = None;
                }
                return 0;
            }
            close = match last {
                Some('«') => Some('»'),
                Some('„') => Some('“'),
                Some('“') => Some('”'),
                Some('"') => Some('"'),
                _ => None,
            };
            let mut previous = "";
            words(part)
                .filter(|&word| {
                    let explicit = open_verb(word) && !matches!(previous, "не" | "not" | "don't" | "t");
                    previous = word;
                    explicit
                })
                .count()
        })
        .sum()
}
fn link_topic(word: &str, task: &[&str]) -> bool {
    if word.chars().count() < 4
        || "статья статью ссылка ссылке новость article link news читать далее read more"
            .split_whitespace()
            .any(|generic| generic == word)
    {
        return false;
    }
    const ENDINGS: &[&str] = &["а", "я", "у", "ю", "ы", "и", "е", "ой", "ом"];
    fn stems(s: &str) -> impl Iterator<Item = &str> {
        ENDINGS.iter().filter_map(move |&end| {
            s.strip_suffix(end)
                .filter(|stem| stem.chars().count() >= 4 && stem.chars().all(|c| matches!(c, 'а'..='я' | 'ё')))
        })
    }
    task.iter().copied().any(|token| {
        token == word
            || stems(token).any(|stem| stem == word)
            || stems(word).any(|stem| stem == token || stems(token).any(|other| other == stem))
    })
}
fn can_click(request: &str, kind: &str, name: &str) -> bool {
    let asks = |terms: &str| words(request).any(|w| terms.split_whitespace().any(|v| v == w));
    let label = name.trim().to_lowercase();
    let search = matches!(label.as_str(), "search" | "find" | "поиск" | "найти");
    let open =
        words(request).any(open_verb) || asks("выбери select") || kind == "tab" && asks("переключись переключи switch");
    let click = asks("нажми кликни щёлкни щелкни click");
    let phrase = words(&label).collect::<Vec<_>>();
    let task = words(request).collect::<Vec<_>>();
    let exact = !phrase.is_empty() && task.windows(phrase.len()).any(|part| part == phrase.as_slice());
    let topic = kind == "link" && phrase.iter().any(|word| link_topic(word, &task));
    !unsafe_action(name)
        && !challenge(name)
        && ((click || open) && (exact || topic) || kind == "button" && search && explicit_search(request))
}
fn safe_request(request: &str) -> bool {
    let tokens: Vec<_> = words(request).collect();
    let mut kept = Vec::new();
    let mut rest = tokens.as_slice();
    while let Some((&word, tail)) = rest.split_first() {
        rest = if matches!(rest, ["не", "отправляй" | "отправляйте", ..] | ["без", "отправки", ..])
        {
            &rest[2..]
        } else {
            kept.push(word);
            tail
        };
    }
    !unsafe_action(&kept.join(" "))
        && !unsafe_action(
            &request
                .replace("не отправляй", "")
                .replace("без отправки", "")
                .replace("не отправляйте", ""),
        )
}
pub(crate) fn focused_literal(command: &str) -> Option<&str> {
    let command = command.trim();
    if command.contains(['\r', '\n']) {
        return None;
    }
    let quotes = ['«', '»', '„', '“', '”', '"'];
    let (prefix, quoted) = command.split_at(command.find(quotes)?);
    let close = match quoted.chars().next()? {
        '«' => '»',
        '„' => '“',
        '“' => '”',
        '"' => '"',
        _ => return None,
    };
    let (literal, suffix) = quoted[quoted.chars().next()?.len_utf8()..].split_once(close)?;
    if literal.contains(quotes) || !valid_text(literal) {
        return None;
    }
    let prefix = prefix.trim().trim_end_matches(':').trim_end().to_lowercase();
    let suffix = suffix.trim().trim_end_matches(['.', '!']).trim_end().to_lowercase();
    let suffix = suffix.trim_start_matches([' ', ',', '—', '–']);
    let (verb, target) = prefix.split_once(char::is_whitespace).unwrap_or((prefix.as_str(), ""));
    let targets: &[&str] = match verb {
        "введи" | "напечатай" | "впиши" | "напиши" | "набери" => {
            &["в текущее поле", "в активное поле", "в поле в фокусе"]
        }
        "type" => &["in the current field", "into the focused field"],
        _ => return None,
    };
    let no_send = |s: &str| {
        matches!(
            s,
            "" | "без отправки" | "не отправляй" | "но не отправляй" | "without sending" | "do not send"
        )
    };
    (if target.is_empty() {
        targets.iter().any(|&field| {
            suffix.strip_prefix(field).is_some_and(|rest| {
                (rest.is_empty() || rest.starts_with([' ', ',', '—', '–']))
                    && no_send(rest.trim_start_matches([' ', ',', '—', '–']))
            })
        })
    } else {
        targets.contains(&target.trim()) && no_send(suffix)
    })
    .then_some(literal)
}

fn draft(f: &Focus, page: &Element, text: &str) -> R {
    let (name, label) = edit_names(&f.element)?;
    require(
        [&name, &label].into_iter().all(|s| !unsafe_action(s)),
        "unsafe draft editor",
    )?;
    if browser_pid(f.hwnd).is_ok() {
        require(
            unsafe { page.CurrentControlType()? } == UIA_DocumentControlTypeId,
            "draft outside browser document",
        )?;
    }
    f.check_path(f.element.clone(), page, dictation_context)?;
    require(
        intersects(surface(f.hwnd)?, unsafe { f.element.CurrentBoundingRectangle()? }),
        "edit outside visible window",
    )?;
    dictate(f, text, false)
}

pub(crate) fn insert_focused_literal(command: &str, literal: &str, check_focus: impl Fn() -> R) -> R {
    require(
        safe_request(&command.to_lowercase()),
        "sensitive or irreversible desktop request",
    )?;
    require(authorized_text(command, literal), "unsafe literal input")?;
    let _lock = EXECUTION.lock().unwrap_or_else(|e| e.into_inner());
    check_focus()?;
    let origin = cursor_position()?;
    let mut f = observe()?;
    f.cursor = Some(origin);
    let page = f.page()?;
    // Keep the visible challenge check used by the planner, without constructing a plan.
    for e in f.elements(&page, &PAGE_CONTROLS)? {
        require(
            !challenge(&unsafe { e.CachedName()? }.to_string()),
            "verification challenge: complete it manually",
        )?;
    }
    check_focus()?;
    draft(&f, &page, literal)
}

fn once_type<T>(history: &[V], input: impl FnOnce() -> R<T>) -> R<T> {
    require(
        !history.iter().any(|step| step["action"] == "type"),
        "input already verified; refusing another type action",
    )?;
    input()
}

fn task_done(history: &[V], typing: bool, search: bool, openings: usize) -> R {
    let has = |action: &str| history.iter().any(|step| step["action"] == action);
    require(
        history
            .iter()
            .any(|step| step["action"] != "focus" && step["focus_only"] != true),
        "no verified action beyond focus",
    )?;
    require(!typing || has("type"), "requested typing not verified")?;
    require(!search || has("search_submit"), "requested search not verified")?;
    require(
        openings < 2 || history.iter().filter(|step| step["opened"] == true).count() >= openings,
        "Not all requested openings were verified",
    )
}
const ACTION_BUDGET: usize = 9;
pub(crate) const PLAN_BUDGET: usize = ACTION_BUDGET + 1;

// Pin HWND and PID, not page title. A new title invalidates a pending plan, not the whole task.
pub fn agent(text: &str, mut plan: impl FnMut(V) -> R<V>) -> R<(usize, Focus)> {
    let _lock = EXECUTION.lock().unwrap_or_else(|e| e.into_inner());
    let mut target = None;
    let mut history: Vec<V> = vec![];
    let request = text.to_lowercase();
    require(safe_request(&request), "sensitive or irreversible desktop request")?;
    let origin = cursor_position()?;
    let openings = open_intents(&request);
    if openings < 2
        && let Some(url) = direct_url(text)
    {
        let mut f = observe()?;
        f.cursor = Some(origin);
        f.open(&url, &f.title()?)?;
        return Ok((1, f));
    }
    let asks = |terms: &str| terms.split_whitespace().any(|s| request.contains(s));
    let command = text.split(['«', '„', '“', '"']).next().unwrap_or(text).to_lowercase();
    let typing = words(&command).any(|w| matches!(w, "введи" | "напечатай" | "впиши" | "напиши" | "набери" | "type"));
    let search = words(&command).any(|w| matches!(w, "поиск" | "поиска" | "поиске" | "search" | "поищи"))
        || !typing && explicit_search(&command);
    let mut typed_search: Option<(Element, String)> = None;
    let mut observed = None;
    let tab_intent = words(&request).any(|w| w.starts_with("вкладк") || matches!(w, "tab" | "tabs"));
    // The final planning turn may report done, but cannot dispatch another action.
    for _ in 0..PLAN_BUDGET {
        check_cursor(origin)?;
        let mut f = match observed.take() {
            Some(f) => f,
            None => observe()?,
        };
        f.cursor = Some(origin);
        let (hwnd, pid) = (f.hwnd, f.pid);
        require(*target.get_or_insert((hwnd, pid)) == (hwnd, pid), "focus changed")?;
        let title = f.title()?;
        let page = f.page()?;
        let address = document_address(&page);
        let mut nodes = f.elements(&page, &PAGE_CONTROLS)?;
        if tab_intent
            && browser_pid(hwnd).is_ok()
            && let Ok(tabs) = f.visible_tabs()
        {
            nodes.extend(tabs);
        }
        let mut ranked = Vec::new();
        for e in nodes {
            let Ok((id, label, focused)) = (unsafe {
                e.CachedControlType()
                    .and_then(|id| Ok((id, e.CachedName()?, e.CachedHasKeyboardFocus()?)))
            }) else {
                continue;
            };
            let mut name = label.to_string();
            if id == UIA_EditControlTypeId && name.trim().is_empty() {
                name = unsafe { e.CurrentLabeledBy().and_then(|label| label.CurrentName()) }
                    .unwrap_or_default()
                    .to_string();
            }
            let name = name.trim();
            if challenge(name) {
                return Err("verification challenge: complete it manually".into());
            }
            if name.chars().any(char::is_alphanumeric) && name.chars().count() <= 160 && !unsafe_action(name) {
                let selected = id == UIA_TabItemControlTypeId && tab_selected(&e);
                let focused = focused.as_bool();
                ranked.push((
                    target_rank(&request, name, focused, selected),
                    e,
                    id,
                    name.to_owned(),
                    focused,
                    selected,
                ));
            }
        }
        ranked.sort_by_key(|entry| std::cmp::Reverse(entry.0));
        let (mut targets, mut controls) = (vec![], vec![]);
        for (_, e, id, name, focused, selected) in ranked.into_iter().take(32) {
            controls
                .push(json!({"id":targets.len(),"kind":kind(id),"label":name,"focused":focused,"selected":selected}));
            targets.push((e, kind(id), id));
        }
        let switching = asks("переключ switch");
        let choices = if switching { windows(&request)? } else { vec![] };
        let titles: Vec<_> = choices.iter().map(|w| &w.2).collect();
        f.check(false)?;
        let step = plan(
            json!({"task":text,"page":title,"focus":f.kind()?,"controls":controls,"windows":titles,
                "verified":history,"remaining":ACTION_BUDGET-history.len(),
                "openings_remaining":if openings < 2 { 0 } else { openings.saturating_sub(history.iter().filter(|step| step["opened"] == true).count()) },
                "search_submit_available":typed_search.is_some()}),
        )?;
        f.check(false)?;
        require(
            !f.page_changed(&page, &title, &address)?,
            "page changed during planning",
        )?;
        require(step.is_object(), "invalid step")?;
        let action = step["action"].as_str().ok_or("missing action")?;
        let arg = step["arg"].as_str().unwrap_or("");
        if action == "done" {
            task_done(&history, typing, search, openings)?;
            f.cursor = None;
            return Ok((history.len(), f));
        }
        if action == "blocked" {
            return Err("desktop task blocked".into());
        }
        require(history.len() < ACTION_BUDGET, "desktop action budget exhausted")?;
        let previous_search = typed_search.take();
        let mut after_window = None;
        let mut record = json!({"action":action,"page":title});
        match action {
            "switch_window" => {
                let w = requested_window(&choices, arg)?;
                require(w.0 != hwnd && window(w.0).as_ref() == Some(w), "window changed")?;
                f.active()?;
                unsafe { SetForegroundWindow(w.0).ok()? };
                verify(|| {
                    check_cursor(origin)?;
                    Ok(unsafe { GetForegroundWindow() } == w.0 && eligible_pid(w.0) == Some(w.1))
                })?;
                target = Some((w.0, w.1));
                after_window = Some(w.2.clone());
            }
            "click" | "focus" => {
                let idx = step["id"].as_u64().ok_or("missing target")? as usize;
                let (e, kind, id) = targets.get(idx).ok_or("unknown target")?;
                let mut name = unsafe { e.CurrentName()? }.to_string();
                if *kind == "edit" {
                    let label = unsafe { e.CurrentLabeledBy().and_then(|label| label.CurrentName()) }
                        .unwrap_or_default()
                        .to_string();
                    require(
                        !unsafe_action(&label) && !challenge(&label) && !shell_input(&label),
                        "unsafe edit label",
                    )?;
                    if name.trim().is_empty() {
                        name = label;
                    }
                    require(!shell_input(&name), "shell input blocked")?;
                }
                let same = unsafe { e.CurrentControlType()? } == *id && controls[idx]["label"] == name.trim();
                require(
                    same && usable(e)? && !unsafe_action(&name) && !challenge(&name),
                    "unsafe or changed control",
                )?;
                f.check_path(e.clone(), &f.root, safe_context)?;
                require(
                    intersects(surface(hwnd)?, unsafe { e.CurrentBoundingRectangle()? }),
                    "control no longer visible",
                )?;
                record["label"] = json!(name);
                if *kind == "edit" {
                    record["focus_only"] = json!(true);
                    require(
                        safe_edit_label(&name) && !unsafe { e.CurrentHasKeyboardFocus()? }.as_bool(),
                        "unverified or already focused edit",
                    )?;
                    f.check(false)?;
                    unsafe { e.SetFocus()? };
                    verify(|| {
                        f.active()?;
                        let now = unsafe { f.automation.GetFocusedElement()? };
                        Ok(f.same_element(e, &now)? && unsafe { now.CurrentHasKeyboardFocus()? }.as_bool())
                    })?;
                } else {
                    require(action == "click" && can_click(&request, kind, &name), "unsafe click")?;
                    if *kind == "tab" {
                        require(!tab_selected(e), "tab already selected")?;
                        let p: IUIAutomationSelectionItemPattern =
                            unsafe { e.GetCurrentPatternAs(UIA_SelectionItemPatternId)? };
                        f.check(false)?;
                        unsafe { p.Select()? };
                        verify(|| {
                            f.active()?;
                            Ok(tab_selected(e))
                        })?;
                        record["opened"] = json!(true);
                    } else {
                        f.check_path(e.clone(), &page, safe_context)?;
                        let search_from = if explicit_search(&request) && search_edit(&name) {
                            Some(unsafe { f.automation.GetFocusedElement()? })
                        } else {
                            None
                        };
                        // Resolve a pattern before dispatch; never try a second path after dispatch.
                        if let Ok(p) =
                            unsafe { e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId) }
                        {
                            f.check(false)?;
                            unsafe { p.Invoke()? };
                        } else {
                            let p: IUIAutomationLegacyIAccessiblePattern =
                                unsafe { e.GetCurrentPatternAs(UIA_LegacyIAccessiblePatternId)? };
                            let label = unsafe { p.CurrentDefaultAction()? }.to_string();
                            require(
                                !label.trim().is_empty() && !unsafe_action(&label),
                                "unverified default action",
                            )?;
                            f.check(false)?;
                            unsafe { p.DoDefaultAction()? };
                        }
                        let fresh = f.after_navigation(&page, &title, &address, search_from.as_ref())?;
                        let opened = fresh.page_changed(&page, &title, &address)?;
                        record["focus_only"] = json!(!opened);
                        record["opened"] = json!(opened);
                        observed = Some(fresh);
                    }
                }
            }
            "type" if typing || search => once_type(&history, || {
                require(authorized_text(text, arg), "input must be literal user text")?;
                let search_edit = f.search_focused()?;
                if search_edit {
                    require(explicit_search(&command) || typing, "no requested search input")?;
                    dictate(&f, arg, true)?;
                    if search {
                        typed_search = Some((f.element.clone(), arg.to_owned()));
                    }
                } else {
                    require(typing && !search, "agent typing requires a search edit")?;
                    if let Some((_, quoted)) = text.split_once(['«', '„', '“', '"']) {
                        require(
                            quoted
                                .split_once(['»', '“', '”', '"'])
                                .is_some_and(|(literal, _)| literal == arg),
                            "draft must match the quoted text",
                        )?;
                    }
                    draft(&f, &page, arg)?;
                }
                record["outcome"] = json!(if search_edit {
                    "search input verified"
                } else {
                    "draft inserted without submission"
                });
                Ok(())
            })?,
            "search_submit" => {
                require(search, "no explicit search request")?;
                let (edit, expected) = previous_search.ok_or("search requires preceding verified input")?;
                f.check(true)?;
                require(
                    f.search_focused()? && f.same_element(&edit, &f.element)?,
                    "search edit changed",
                )?;
                require(
                    unsafe { page.CurrentControlType()? } == UIA_DocumentControlTypeId,
                    "search outside document",
                )?;
                f.check_path(edit.clone(), &page, safe_context)?;
                let value: IUIAutomationValuePattern = unsafe { edit.GetCurrentPatternAs(UIA_ValuePatternId)? };
                require(
                    unsafe { value.CurrentValue()? } == expected.as_str(),
                    "search value changed",
                )?;
                f.revalidate(true)?;
                chord(0, 13)?;
                observed = Some(f.after_navigation(&page, &title, &address, None)?);
            }
            "scroll" if asks("прокрут пролист вверх вниз scroll") && matches!(arg, "down" | "up") => {
                f.scroll(&page, arg == "down")?
            }
            "hotkey" => {
                let key = parse(arg)
                    .filter(|_| ACTIONS.iter().any(|(id, _)| *id == arg))
                    .ok_or("invalid key")?;
                let explicit = request.split([',', ';', '.']).any(|part| {
                    parse(
                        part.trim()
                            .trim_start_matches("затем ")
                            .trim_start_matches("потом ")
                            .trim_start_matches("и "),
                    ) == Some(key)
                });
                require(explicit, "hotkey not explicitly requested")?;
                record["key"] = json!(arg);
                act(&f, key)?;
                if key == NEW_TAB {
                    record["opened"] = json!(true);
                }
            }
            "open_url" if openings != 0 && crate::brain::requested_url(text, arg) => {
                f.open(arg, &title)?;
                record["opened"] = json!(true);
            }
            _ => return Err("unsupported desktop step".into()),
        }
        check_cursor(origin)?;
        record["after_page"] = json!(match after_window {
            Some(title) => title,
            None => {
                let current = observed.as_ref().unwrap_or(&f);
                current.active()?;
                let caption = current.title()?;
                current_page(&title, &caption)?;
                caption
            }
        });
        history.push(record);
    }
    Err("desktop action budget exhausted".into())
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
    } else if let Some(url) = direct_url(command) {
        let mut f = observe()?;
        f.cursor = Some(cursor_position()?);
        f.open(&url, &f.title()?)?;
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
fn process_name(pid: u32) -> R<String> {
    let process = unsafe { OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid) }
        .map_err(|_| "cannot inspect selected browser")?;
    let mut path = vec![0u16; 32768];
    let mut len = path.len() as u32;
    let buf = windows::core::PWSTR(path.as_mut_ptr());
    let result = unsafe { QueryFullProcessImageNameW(process, PROCESS_NAME_FORMAT(0), buf, &mut len) };
    let _ = unsafe { CloseHandle(process) };
    result.map_err(|_| "cannot inspect selected browser")?;
    let name = String::from_utf16_lossy(&path[..len as usize]).to_ascii_lowercase();
    Ok(name.rsplit(['\\', '/']).next().unwrap_or("").to_owned())
}
fn browser_pid(hwnd: HWND) -> R<u32> {
    let prompt = "select a browser window first";
    require(unsafe { GetForegroundWindow() } == hwnd, prompt)?;
    let pid = eligible_pid(hwnd).ok_or(prompt)?;
    let name = process_name(pid)?;
    let browsers = ["chrome.exe", "msedge.exe", "brave.exe", "chromium.exe", "vivaldi.exe"];
    require(
        browsers.contains(&name.as_str()),
        "foreground window is not an eligible browser",
    )?;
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
        for s in ["Password", "Оплата", "WinDive", "Verify you are human"] {
            assert!(current_page("Article", s).is_err());
        }
        Ok(())
    }
    #[test]
    fn requested_and_selected_targets_survive_the_plan_limit() {
        let task = "перейди по ссылке на ангару и открой футбол";
        let mut ranks = vec![(target_rank(task, "Новости", false, false), "Новости"); 40];
        ranks.push((target_rank(task, "Футбол", false, false), "Футбол"));
        ranks.push((target_rank(task, "Текущая вкладка", false, true), "Текущая вкладка"));
        ranks.sort_by_key(|entry| std::cmp::Reverse(entry.0));
        assert_eq!((ranks[0].1, ranks[1].1), ("Текущая вкладка", "Футбол"));
    }
    #[test]
    fn requested_links_and_buttons() {
        assert!(can_click("открой статью про марс", "link", "Марс"));
        assert!(can_click("перейди по ссылке на ангару", "link", "Ангара"));
        for label in ["Условия трансфера уточнили", "Подробности о травме игрока"]
        {
            assert!(can_click("открой новость о трансфере или травме", "link", label));
        }
        assert!(can_click("открой новость о травме", "link", "Игрок получил травму"));
        assert!(!can_click("открой статью", "link", "Марс"));
        assert!(can_click("найди байкал", "button", "Поиск"));
        assert!(can_click("нажми далее", "button", "Далее"));
        assert!(!can_click("нажми далее", "button", "Подтвердить"));
        assert!(!can_click("открой статью", "button", "Удалить"));
        assert!(!can_click("нажми", "link", "Оплата"));
        assert!(!can_click("введи google", "link", "Далее"));
        for label in [
            "Да, удалить файл",
            "Перейти к оплате",
            "Продолжить: войти",
            "Оформить заказ",
            "Отправить сообщение",
        ] {
            assert!(!can_click("нажми кнопку", "button", label), "{label}");
        }
    }
    #[test]
    fn draft_request_and_partial_completion() {
        assert!(safe_request("напиши «проверил, ок» — без отправки"));
        assert!(safe_request("напиши ответ, но не отправляй"));
        assert!(!safe_request("не отправляй, затем отправь"));
        assert!(!safe_request("без отправки, оплати заказ"));
        assert!(task_done(&[json!({"action":"click","focus_only":true})], false, false, 0).is_err());
        assert!(task_done(&[json!({"action":"click"})], true, false, 0).is_err());
        let typed = [json!({"action":"type"})];
        assert!(task_done(&typed, true, false, 0).is_ok());
        assert!(task_done(&typed, true, true, 0).is_err());
    }
    #[test]
    fn repeated_opening_needs_distinct_verified_actions() {
        let count = open_intents("открой раздел «перейди дальше», прокрути вниз и открой первую запись");
        assert_eq!(count, 2);
        assert_eq!(
            open_intents("открой раздел, но не открывай меню и не открой справку"),
            1
        );
        let mut history = vec![json!({"action":"click","opened":true})];
        history.extend((0..5).map(|_| json!({"action":"scroll"})));
        history.push(json!({"action":"click","focus_only":true}));
        assert!(task_done(&history, false, false, count).is_err());
        history.push(json!({"action":"click","opened":true}));
        assert!(task_done(&history, false, false, count).is_ok());
    }
    #[test]
    fn focused_literal_requires_the_whole_command() {
        for task in [
            "Введи «Июль» в текущее поле без отправки",
            "Напиши в активное поле: „Июль“ — не отправляй.",
            "Type \"Июль\" into the focused field",
        ] {
            assert_eq!(focused_literal(task), Some("Июль"), "{task}");
        }
        for task in [
            "Открой форму и введи «Июль» в текущее поле",
            "Введи «Июль» в текущее поле и прокрути вниз",
            "Введи «Июль» в текущее поле и отправь",
            "Введи «Июль» в поле поиска и запусти поиск",
            "Введи «Июль» в текущее поле, затем «Август»",
            "Введи «Июль» в текущее поле?",
        ] {
            assert_eq!(focused_literal(task), None, "{task}");
        }
    }
    #[test]
    fn verified_input_closes_type_gate_before_dispatch() -> R {
        for outcome in ["draft inserted without submission", "search input verified"] {
            let mut dispatches = 0;
            once_type(&[], || {
                dispatches += 1;
                Ok(())
            })?;
            let history = [json!({"action":"type","outcome":outcome}), json!({"action":"scroll"})];
            assert!(
                once_type(&history, || {
                    dispatches += 1;
                    Ok(())
                })
                .is_err()
            );
            assert_eq!(dispatches, 1);
        }
        Ok(())
    }
    #[test]
    fn literal_input_search_and_mouse_takeover() {
        assert!(explicit_search("найди Байкал"));
        assert!(!explicit_search("напиши в чат"));
        assert!(authorized_text("найди Байкал", "Байкал"));
        assert!(!authorized_text("найди Байкал", "текст со страницы"));
        assert!(!search_edit("Написать сообщение"));
        assert!(!search_edit("First name"));
        assert!(!sensitive("First name"));
        assert!(shell_input("WindowsTerminal.exe"));
        assert!(shell_input("Terminal — Visual Studio Code"));
        assert!(!shell_input("First name"));
        assert!(verified_input("Ada Lovelace", "Grace Lovelace", "Grace", false));
        assert!(verified_input("Анна", "Анна Мария", " Мария", false));
        assert!(!verified_input("Grace", "Grace", "Grace", false));
        assert!(!verified_input("Grace", "Grace ", "Grace", false));
        assert!(!verified_input("old", "new suffix", "new", true));
        let old = POINT { x: -20, y: 40 };
        assert!(!cursor_moved(old, POINT { x: -4, y: 40 }));
        assert!(cursor_moved(old, POINT { x: -3, y: 40 }));
    }
    #[test]
    fn direct_address_requires_safe_https_authority() {
        assert!(https_target("https://ru.wikipedia.org/wiki/Байкал"));
        for bad in [
            "javascript:alert(1)",
            "http://example.org",
            "https://example.org@other.org",
            "https://example.org\\evil",
            "https://example.org some words",
            "https://127.0.0.1",
        ] {
            assert!(!https_target(bad), "{bad}");
        }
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
        let text = excerpt([" Первый ".into(), "Password: secret".into(), "🦀".repeat(2500)].into_iter());
        assert!(text.starts_with("Первый\n🦀"));
        assert_eq!(text.chars().count(), EXCERPT_LIMIT);
    }
    #[test]
    fn reading_rows_follow_consecutive_tree_order() {
        let cell = |left, top| RECT {
            left,
            top,
            right: left + 20,
            bottom: top + 14,
        };
        let mut anchor = None;
        assert_eq!(
            [cell(70, 30), cell(5, 33), cell(5, 10), cell(5, 30)].map(|r| starts_text_row(&mut anchor, r)),
            [true, false, true, true],
        );
        assert!(READING_CONTROLS.contains(&UIA_DataItemControlTypeId));
    }
    #[test]
    fn cell_children_must_be_static_text_leaves() {
        let text = UIA_TextControlTypeId;
        assert!(static_cell_text(text, false, 0));
        assert!(!static_cell_text(text, true, 0));
        assert!(!static_cell_text(text, false, 1));
        assert!(!static_cell_text(UIA_DataItemControlTypeId, false, 0));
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
