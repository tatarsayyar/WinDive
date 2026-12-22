//! Conservative foreground-only desktop control. Never use the clipboard or
//! insert cloud-generated text. Capture stays in memory and is reduced to a
//! fingerprint; no captured pixels, field names, or dictated text are logged.
use crate::{CANCEL, R};
use std::{
    sync::{Mutex, atomic::Ordering},
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    System::Com::{CLSCTX_INPROC_SERVER, COINIT_MULTITHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize},
    UI::{
        Accessibility::{
            CUIAutomation, IUIAutomation, IUIAutomationElement, IUIAutomationValuePattern, UIA_EditControlTypeId,
            UIA_ValuePatternId,
        },
        Input::KeyboardAndMouse::{
            GetAsyncKeyState, INPUT, INPUT_0, INPUT_KEYBOARD, KEYBD_EVENT_FLAGS, KEYBDINPUT, SendInput, VIRTUAL_KEY,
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
    Some(
        match command
            .trim()
            .to_lowercase()
            .trim_end_matches(['.', '!', '?', ' ', '。'])
        {
            "next_tab" | "next tab" | "следующая вкладка" | "следующую вкладку" => {
                Action::Next
            }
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
        },
    )
}
fn sensitive(s: &str) -> bool {
    let s = s.to_lowercase();
    [
        "password",
        "passwd",
        "passcode",
        "one-time",
        "otp",
        "pin code",
        "pin-code",
        "security answer",
        "verification code",
        "security code",
        "credit card",
        "debit card",
        "card number",
        "cardholder",
        "card holder",
        "cardholdername",
        "cc-number",
        "cc-exp",
        "cc-csc",
        "expiry",
        "expiration",
        "payment",
        "billing",
        "checkout",
        "платёж",
        "платеж",
        "оплат",
        "cvv",
        "cvc",
        "iban",
        "bank account",
        "парол",
        "код подтверждения",
        "защитный код",
        "номер карты",
        "банковск",
        "счёт",
        "счет",
    ]
    .iter()
    .any(|x| s.contains(x))
}
fn valid_text(s: &str) -> bool {
    !s.is_empty() && s.encode_utf16().count() <= 1024 && s.chars().all(|c| !c.is_control())
}
// UIA does not reliably expose HTML input types or payment/autofill metadata.
// An unknown or unlabelled edit is therefore not sufficient authorization.
// Even this allowlist cannot protect against a deliberately misleading provider.
fn safe_edit_label(s: &str) -> bool {
    matches!(
        s.trim().to_lowercase().as_str(),
        "search"
            | "search box"
            | "search field"
            | "find"
            | "поиск"
            | "найти"
            | "message"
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

#[repr(C)]
#[derive(Default)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}
#[repr(C)]
#[derive(Default)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bits: u16,
    compression: u32,
    size_image: u32,
    xppm: i32,
    yppm: i32,
    used: u32,
    important: u32,
}
#[repr(C)]
#[derive(Default)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 1],
}
#[link(name = "user32")]
unsafe extern "system" {
    fn GetForegroundWindow() -> isize;
    fn GetWindowThreadProcessId(hwnd: isize, pid: *mut u32) -> u32;
    fn GetWindowRect(hwnd: isize, rect: *mut Rect) -> i32;
    fn GetDC(hwnd: isize) -> isize;
    fn ReleaseDC(hwnd: isize, dc: isize) -> i32;
    fn IsIconic(hwnd: isize) -> i32;
    fn IsWindowVisible(hwnd: isize) -> i32;
    fn GetWindowDisplayAffinity(hwnd: isize, affinity: *mut u32) -> i32;
    fn GetSystemMetrics(index: i32) -> i32;
}
#[link(name = "dwmapi")]
unsafe extern "system" {
    fn DwmGetWindowAttribute(hwnd: isize, attr: u32, value: *mut std::ffi::c_void, size: u32) -> i32;
}
#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(dc: isize) -> isize;
    fn CreateCompatibleBitmap(dc: isize, width: i32, height: i32) -> isize;
    fn SelectObject(dc: isize, object: isize) -> isize;
    fn DeleteObject(object: isize) -> i32;
    fn DeleteDC(dc: isize) -> i32;
    fn StretchBlt(
        dst: isize,
        x: i32,
        y: i32,
        w: i32,
        h: i32,
        src: isize,
        sx: i32,
        sy: i32,
        sw: i32,
        sh: i32,
        op: u32,
    ) -> i32;
    fn GetDIBits(
        dc: isize,
        bitmap: isize,
        start: u32,
        lines: u32,
        bits: *mut std::ffi::c_void,
        info: *mut BitmapInfo,
        usage: u32,
    ) -> i32;
}

// Windows may make the capture unavailable for protected/elevated surfaces.
// Fail closed instead of interpreting a failed capture as a change.
fn fingerprint(hwnd: isize) -> R<u64> {
    const W: i32 = 240;
    const H: i32 = 135;
    let mut r = Rect::default();
    let mut affinity = 0u32;
    let mut cloaked = 0u32;
    if unsafe { GetForegroundWindow() } != hwnd
        || unsafe { IsIconic(hwnd) } != 0
        || unsafe { IsWindowVisible(hwnd) } == 0
        || unsafe { GetWindowRect(hwnd, &mut r) } == 0
        || unsafe { GetWindowDisplayAffinity(hwnd, &mut affinity) } == 0
        || affinity != 0
        || unsafe { DwmGetWindowAttribute(hwnd, 14, (&mut cloaked as *mut u32).cast(), 4) } < 0
        || cloaked != 0
    {
        return Err("foreground capture unavailable".into());
    }
    // Capture the visible desktop, not an application's uncomposited window DC.
    // Clip to the virtual screen, including negative-coordinate monitors.
    let x = unsafe { GetSystemMetrics(76) };
    let y = unsafe { GetSystemMetrics(77) };
    let vw = unsafe { GetSystemMetrics(78) };
    let vh = unsafe { GetSystemMetrics(79) };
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
        let src = GetDC(0);
        if src == 0 {
            return Err("capture unavailable".into());
        }
        let dc = CreateCompatibleDC(src);
        if dc == 0 {
            ReleaseDC(0, src);
            return Err("capture unavailable".into());
        }
        let bmp = CreateCompatibleBitmap(src, W, H);
        if bmp == 0 {
            DeleteDC(dc);
            ReleaseDC(0, src);
            return Err("capture unavailable".into());
        }
        let old = SelectObject(dc, bmp);
        if old == 0 || old == -1 {
            DeleteObject(bmp);
            DeleteDC(dc);
            ReleaseDC(0, src);
            return Err("capture unavailable".into());
        }
        let ok = StretchBlt(dc, 0, 0, W, H, src, r.left, r.top, w, h, 0x00cc0020);
        SelectObject(dc, old);
        let mut pixels = vec![0u32; (W * H) as usize];
        let mut info = BitmapInfo::default();
        info.header.size = std::mem::size_of::<BitmapInfoHeader>() as u32;
        info.header.width = W;
        info.header.height = -H;
        info.header.planes = 1;
        info.header.bits = 32;
        let rows = if ok != 0 {
            GetDIBits(dc, bmp, 0, H as u32, pixels.as_mut_ptr().cast(), &mut info, 0)
        } else {
            0
        };
        DeleteObject(bmp);
        DeleteDC(dc);
        ReleaseDC(0, src);
        if rows != H || GetForegroundWindow() != hwnd {
            return Err("capture unavailable or focus changed".into());
        }
        // Protected or unavailable surfaces can produce a uniform black frame.
        if pixels.iter().all(|p| p & 0x00ffffff == 0) {
            return Err("blank capture".into());
        }
        let mut hash = 0xcbf29ce484222325u64;
        for p in pixels {
            hash = (hash ^ (p & 0x00ffffff) as u64).wrapping_mul(0x100000001b3);
        }
        Ok(hash)
    }
}

struct Com;
impl Com {
    fn new() -> R<Self> {
        unsafe {
            CoInitializeEx(None, COINIT_MULTITHREADED).ok()?;
        }
        Ok(Self)
    }
}
impl Drop for Com {
    fn drop(&mut self) {
        unsafe {
            CoUninitialize();
        }
    }
}
struct Focus {
    automation: IUIAutomation,
    element: IUIAutomationElement,
    hwnd: isize,
}
impl Focus {
    fn inspect(typing: bool) -> R<Self> {
        let hwnd = unsafe { GetForegroundWindow() };
        let mut pid = 0;
        if hwnd == 0
            || unsafe { GetWindowThreadProcessId(hwnd, &mut pid) } == 0
            || pid == 0
            || pid == std::process::id()
        {
            return Err("no eligible foreground window".into());
        }
        let automation: IUIAutomation = unsafe { CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER)? };
        let element = unsafe { automation.GetFocusedElement()? };
        let f = Self {
            automation,
            element,
            hwnd,
        };
        f.check(typing)?;
        Ok(f)
    }
    fn check(&self, typing: bool) -> R {
        if CANCEL.load(Ordering::Relaxed) || unsafe { GetForegroundWindow() } != self.hwnd {
            return Err("cancelled or focus changed".into());
        }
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
            if unsafe { value.CurrentIsReadOnly()? }.as_bool() {
                return Err("read-only field".into());
            }
        }
        // Renderer PIDs may differ. Revalidate ancestry on every input, including
        // sensitive metadata on each ancestor, rather than trusting a stale HWND.
        let root = unsafe {
            self.automation
                .ElementFromHandle(windows::Win32::Foundation::HWND(self.hwnd as *mut _))?
        };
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
                    if sensitive(&text.to_string()) {
                        return Err("sensitive context".into());
                    }
                }
                if unsafe { node.CurrentIsPassword()? }.as_bool() {
                    return Err("sensitive context".into());
                }
            }
            if unsafe { self.automation.CompareElements(&node, &root)? }.as_bool() {
                found = true;
                break;
            }
            node = unsafe { walker.GetParentElement(&node)? };
        }
        if !found {
            return Err("focused element is outside foreground window".into());
        }
        if [0x10, 0x11, 0x12, 0x5b, 0x5c]
            .iter()
            .any(|&k| unsafe { GetAsyncKeyState(k) } < 0)
        {
            return Err("release modifier keys first".into());
        }
        if CANCEL.load(Ordering::Relaxed) || unsafe { GetForegroundWindow() } != self.hwnd {
            return Err("cancelled or focus changed".into());
        }
        let focused = unsafe { self.automation.GetFocusedElement()? };
        if !unsafe { self.automation.CompareElements(&focused, &self.element)? }.as_bool() {
            return Err("focus changed".into());
        }
        Ok(())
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
fn act(action: Action) -> R {
    let _com = Com::new()?;
    let focus = Focus::inspect(false)?;
    let before = fingerprint(focus.hwnd)?;
    {
        let mut guard = HISTORY.lock().unwrap_or_else(|e| e.into_inner());
        let now = Instant::now();
        if guard
            .as_ref()
            .is_some_and(|g| g.matches(focus.hwnd, action, before, now))
        {
            if guard.as_ref().is_some_and(|g| g.blocked) {
                return Err("repeated navigation cycle stopped".into());
            }
        } else {
            *guard = Some(Guard {
                hwnd: focus.hwnd,
                action,
                states: vec![before],
                at: now,
                blocked: false,
            });
        }
    }
    let (modifier, vk, count) = match action {
        Action::Next => (0x11, 0x09, 1),
        Action::Previous => (0x11, 0x21, 1),
        Action::Back => (0x12, 0x25, 1),
        Action::Forward => (0x12, 0x27, 1),
        Action::Down => (0, 0x28, 3),
        Action::Up => (0, 0x26, 3),
        Action::Top => (0x11, 0x24, 1),
        Action::Bottom => (0x11, 0x23, 1),
    };
    for _ in 0..count {
        focus.check(false)?;
        chord(modifier, vk)?;
        thread::sleep(Duration::from_millis(35));
    }
    // One act, bounded observation. Never blindly repeat a navigation chord.
    let mut after = before;
    for _ in 0..10 {
        if CANCEL.load(Ordering::Relaxed) || unsafe { GetForegroundWindow() } != focus.hwnd {
            return Err("cancelled or focus changed".into());
        }
        thread::sleep(Duration::from_millis(70));
        after = fingerprint(focus.hwnd)?;
        if after != before {
            break;
        }
    }
    let cycle = HISTORY
        .lock()
        .unwrap_or_else(|e| e.into_inner())
        .as_mut()
        .ok_or("navigation guard unavailable")?
        .record(after, Instant::now());
    if after == before {
        return Err("no visible change verified".into());
    }
    if cycle {
        return Err("navigation cycle detected".into());
    }
    Ok(())
}
fn dictate(text: &str) -> R {
    if !valid_text(text) {
        return Err("invalid dictation length or control characters".into());
    }
    let _com = Com::new()?;
    let focus = Focus::inspect(true)?;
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
/// A fixed-vocabulary snapshot, with no titles, text, IDs, URLs or pixels.
/// Actions are supported commands, not a guarantee they will succeed.
pub fn observe() -> R<String> {
    fn snapshot() -> R<String> {
        use windows::Win32::UI::Accessibility::*;
        let _com = Com::new()?;
        let focus = Focus::inspect(false)?;
        let control = unsafe { focus.element.CurrentControlType()? };
        let kind = [
            (UIA_EditControlTypeId, "edit"),
            (UIA_ButtonControlTypeId, "button"),
            (UIA_CheckBoxControlTypeId, "checkbox"),
            (UIA_ComboBoxControlTypeId, "combobox"),
            (UIA_DocumentControlTypeId, "document"),
            (UIA_HyperlinkControlTypeId, "link"),
            (UIA_ListControlTypeId, "list"),
            (UIA_ListItemControlTypeId, "list"),
            (UIA_MenuControlTypeId, "menu"),
            (UIA_MenuItemControlTypeId, "menu"),
            (UIA_TabControlTypeId, "tab"),
            (UIA_TabItemControlTypeId, "tab"),
            (UIA_TextControlTypeId, "text"),
            (UIA_TreeControlTypeId, "tree"),
            (UIA_TreeItemControlTypeId, "tree"),
        ]
        .iter()
        .find_map(|(id, kind)| (*id == control).then_some(*kind))
        .unwrap_or("other");
        focus.check(false)?;
        Ok(serde_json::json!({"focus_kind":kind,"supported_actions":
            actions().iter().map(|(id, _)| *id).collect::<Vec<_>>()})
        .to_string())
    }
    snapshot().map_err(|_| "desktop observation unavailable".into())
}

/// Execute only a known local action or explicit local dictation. Unknown
/// commands are not interpreted as keyboard input or URLs.
pub fn execute(command: &str, dictation: bool) -> R<bool> {
    let _guard = EXECUTION.lock().unwrap_or_else(|e| e.into_inner());
    if dictation {
        dictate(command)?;
        return Ok(true);
    }
    if CANCEL.load(Ordering::Relaxed) {
        return Err("cancelled".into());
    }
    if crate::ui::settings_cmd(command) {
        return Ok(true);
    }
    let Some(action) = parse(command) else {
        return Ok(false);
    };
    act(action)?;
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
#[link(name = "kernel32")]
unsafe extern "system" {
    fn OpenProcess(access: u32, inherit: i32, pid: u32) -> isize;
    fn QueryFullProcessImageNameW(process: isize, flags: u32, name: *mut u16, size: *mut u32) -> i32;
    fn CloseHandle(handle: isize) -> i32;
}
fn browser_pid(hwnd: isize) -> R<u32> {
    let mut pid = 0;
    if hwnd == 0
        || unsafe { GetForegroundWindow() } != hwnd
        || unsafe { GetWindowThreadProcessId(hwnd, &mut pid) } == 0
        || pid == 0
        || pid == std::process::id()
    {
        return Err("select a browser window first".into());
    }
    let process = unsafe { OpenProcess(0x1000, 0, pid) };
    if process == 0 {
        return Err("cannot inspect selected browser".into());
    }
    let mut path = vec![0u16; 32768];
    let mut len = path.len() as u32;
    let ok = unsafe { QueryFullProcessImageNameW(process, 0, path.as_mut_ptr(), &mut len) };
    unsafe {
        CloseHandle(process);
    }
    if ok == 0 {
        return Err("cannot inspect selected browser".into());
    }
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
fn browser_version(port: u16, hwnd: isize, pid: u32) -> R<String> {
    use std::io::{Read, Write};
    let address = std::net::SocketAddr::from(([127, 0, 0, 1], port));
    let mut stream = std::net::TcpStream::connect_timeout(&address, Duration::from_secs(2))?;
    if CANCEL.load(Ordering::Relaxed) || browser_pid(hwnd)? != pid || !owned_connection(&stream, port, pid)? {
        return Err("selected browser connection changed".into());
    }
    stream.set_write_timeout(Some(Duration::from_secs(2)))?;
    stream.write_all(
        format!("GET /json/version HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n").as_bytes(),
    )?;
    let deadline = Instant::now() + Duration::from_secs(2);
    let mut data = Vec::new();
    let mut buf = [0u8; 2048];
    loop {
        let remain = deadline
            .checked_duration_since(Instant::now())
            .ok_or("CDP request timed out")?;
        stream.set_read_timeout(Some(remain))?;
        let n = stream.read(&mut buf)?;
        if n == 0 {
            break;
        }
        if data.len() + n > 32768 {
            return Err("CDP response too large".into());
        }
        data.extend_from_slice(&buf[..n]);
    }
    let split = data
        .windows(4)
        .position(|x| x == b"\r\n\r\n")
        .ok_or("invalid CDP response")?;
    let header = std::str::from_utf8(&data[..split])?;
    if !header
        .lines()
        .next()
        .is_some_and(|x| x == "HTTP/1.1 200 OK" || x == "HTTP/1.0 200 OK")
        || header.to_ascii_lowercase().contains("transfer-encoding:")
    {
        return Err("invalid CDP response".into());
    }
    let body = &data[split + 4..];
    let mut lengths = header.lines().skip(1).filter_map(|line| {
        let (k, v) = line.split_once(':')?;
        k.eq_ignore_ascii_case("content-length").then_some(v.trim())
    });
    let len: usize = lengths.next().ok_or("missing CDP content length")?.parse()?;
    if lengths.next().is_some() || len != body.len() {
        return Err("invalid CDP response length".into());
    }
    let json: serde_json::Value = serde_json::from_slice(body)?;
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
