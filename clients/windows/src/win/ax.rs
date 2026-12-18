//! UI Automation on the bound target only: ElementFromHandleBuildCache on each
//! of the target's top-level windows with one cache request (control view,
//! subtree), then `uia::to_ax`. Field values are read afterwards for plain
//! text fields only; a password field, and anything under one, is never read.
//!
//! A Store app is read from its CoreWindow (winlist::owner), never from the
//! frame host that draws every Store app.
//!
//! Acting never touches the pointer: InvokePattern, TogglePattern,
//! SelectionItemPattern, ExpandCollapsePattern, ValuePattern.SetValue and
//! SetFocus on the element the session picked from the table, and as the last
//! press choice LegacyIAccessible DoDefaultAction (classic Win32 controls with
//! none of those patterns). One action is chosen in `uia::plan_act`; never a
//! password field.

use freefall_client_core::backend::{Accessibility, AxAction};
use freefall_client_core::privacy::{AxNode, TargetBinding};
use freefall_client_core::protocol::AxElement;
use windows::Win32::System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance};
use windows::Win32::UI::Accessibility::{
    CUIAutomation, CUIAutomation8, IUIAutomation, IUIAutomation2, IUIAutomationCacheRequest, IUIAutomationElement,
    IUIAutomationExpandCollapsePattern, IUIAutomationInvokePattern, IUIAutomationLegacyIAccessiblePattern,
    IUIAutomationSelectionItemPattern, IUIAutomationTogglePattern, IUIAutomationValuePattern, TreeScope_Subtree,
    UIA_AutomationIdPropertyId, UIA_BoundingRectanglePropertyId, UIA_ControlTypePropertyId,
    UIA_ExpandCollapsePatternId, UIA_HelpTextPropertyId, UIA_InvokePatternId, UIA_IsEnabledPropertyId,
    UIA_IsPasswordPropertyId, UIA_LegacyIAccessiblePatternId, UIA_NamePropertyId, UIA_PROPERTY_ID,
    UIA_ProcessIdPropertyId, UIA_SelectionItemPatternId, UIA_TogglePatternId, UIA_ValuePatternId,
};
use windows::core::{BSTR, Interface};

use super::probe;

#[path = "live_ax.rs"]
mod live_ax;
use crate::uia::{self, Patterns, UiaAct, UiaElement, property};
use crate::winlist;
pub use live_ax::{DataRole, LiveAction, LiveControl, LiveTree};

// The pure module's ids are the SDK's: checked when this compiles for Windows.
const _: () = {
    assert!(UIA_BoundingRectanglePropertyId.0 == property::BOUNDING_RECTANGLE);
    assert!(UIA_ProcessIdPropertyId.0 == property::PROCESS_ID);
    assert!(UIA_ControlTypePropertyId.0 == property::CONTROL_TYPE);
    assert!(UIA_NamePropertyId.0 == property::NAME);
    assert!(UIA_IsEnabledPropertyId.0 == property::IS_ENABLED);
    assert!(UIA_AutomationIdPropertyId.0 == property::AUTOMATION_ID);
    assert!(UIA_HelpTextPropertyId.0 == property::HELP_TEXT);
    assert!(UIA_IsPasswordPropertyId.0 == property::IS_PASSWORD);
};

/// Bounds of one read, so a huge app cannot stall the session.
const MAX_NODES: usize = 3000;
const MAX_DEPTH: usize = 40;
/// Tighter bounds for full-screen Drive Live grounding so UIA stays under ~30 ms.
const MAX_FOREGROUND_NODES: usize = 450;
const MAX_FOREGROUND_DEPTH: usize = 16;

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("uia: {what}: {e}")
}

pub struct WinAx {
    /// Background mode (#747): focus-stealing UIA actions are refused.
    background: bool,
    uia: IUIAutomation,
    cache: IUIAutomationCacheRequest,
    /// Live elements of the last read, indexed by `UiaElement::handle`.
    store: Vec<IUIAutomationElement>,
    last: Vec<UiaElement>,
}

impl WinAx {
    pub fn new(background: bool) -> Result<WinAx, String> {
        // SAFETY: COM is initialized (MTA) by win::init.
        // Prefer CUIAutomation8 (IUIAutomation2) so hung/slow COM providers fail
        // within 500–800 ms instead of stalling for the default 20 seconds.
        unsafe {
            let uia: IUIAutomation =
                match CoCreateInstance::<_, IUIAutomation2>(&CUIAutomation8, None, CLSCTX_INPROC_SERVER) {
                    Ok(uia2) => {
                        let _ = uia2.SetConnectionTimeout(500);
                        let _ = uia2.SetTransactionTimeout(800);
                        uia2.cast().map_err(err("IUIAutomation2 cast"))?
                    }
                    Err(_) => {
                        CoCreateInstance(&CUIAutomation, None, CLSCTX_INPROC_SERVER).map_err(err("CUIAutomation"))?
                    }
                };
            let cache = uia.CreateCacheRequest().map_err(err("cache request"))?;
            for id in property::CACHED {
                cache.AddProperty(UIA_PROPERTY_ID(id)).map_err(err("cache property"))?;
            }
            cache.SetTreeScope(TreeScope_Subtree).map_err(err("tree scope"))?;
            cache
                .SetTreeFilter(&uia.ControlViewCondition().map_err(err("control view"))?)
                .map_err(err("tree filter"))?;
            Ok(WinAx {
                background,
                uia,
                cache,
                store: Vec::new(),
                last: Vec::new(),
            })
        }
    }

    /// One cached element to the pure struct; its value read only when allowed.
    fn read_bounded(
        &mut self,
        e: &IUIAutomationElement,
        under_password: bool,
        depth: usize,
        max_nodes: usize,
        max_depth: usize,
    ) -> Result<UiaElement, String> {
        // SAFETY: cached reads on an element from this thread's UIA client.
        unsafe {
            let control_type = e.CachedControlType().map(|c| c.0).unwrap_or(0); // unknown: "group", never listed as a control
            let is_password = e.CachedIsPassword().map(|b| b.as_bool()).unwrap_or(true); // unknown: treat as secret
            let r = e.CachedBoundingRectangle().unwrap_or_default();
            let mut out = UiaElement {
                handle: self.store.len(),
                control_type,
                name: e.CachedName().map(|s| s.to_string()).unwrap_or_default(),
                automation_id: e.CachedAutomationId().map(|s| s.to_string()).unwrap_or_default(),
                help_text: e.CachedHelpText().map(|s| s.to_string()).unwrap_or_default(),
                is_enabled: e.CachedIsEnabled().map(|b| b.as_bool()).unwrap_or(false),
                is_password,
                process_id: e.CachedProcessId().unwrap_or(0) as u32,
                // Screen rect for now; mapped to frame pixels by `tree`.
                rect: [
                    r.left as i64,
                    r.top as i64,
                    (r.right - r.left) as i64,
                    (r.bottom - r.top) as i64,
                ],
                ..Default::default()
            };
            self.store.push(e.clone());
            if uia::reads_value(control_type, is_password, under_password)
                && let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                && let Ok(v) = p.CurrentValue()
            {
                out.value = Some(uia::clip_value(&v.to_string()));
            }
            if depth < max_depth
                && self.store.len() < max_nodes
                && let Ok(children) = e.GetCachedChildren()
            {
                let n = children.Length().unwrap_or(0);
                for i in 0..n {
                    if self.store.len() >= max_nodes {
                        break;
                    }
                    if let Ok(c) = children.GetElement(i) {
                        let child =
                            self.read_bounded(&c, under_password || is_password, depth + 1, max_nodes, max_depth)?;
                        out.children.push(child);
                    }
                }
            }
            Ok(out)
        }
    }

    fn read(&mut self, e: &IUIAutomationElement, under_password: bool, depth: usize) -> Result<UiaElement, String> {
        self.read_bounded(e, under_password, depth, MAX_NODES, MAX_DEPTH)
    }

    fn patterns(e: &IUIAutomationElement) -> Patterns {
        // SAFETY: pattern queries on a live element; failures mean "not supported".
        unsafe {
            Patterns {
                invoke: e
                    .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .is_ok(),
                toggle: e
                    .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                    .is_ok(),
                selection_item: e
                    .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
                    .is_ok(),
                expand_collapse: e
                    .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                    .is_ok(),
                value: e
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .is_ok(),
                default_action: e
                    .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId)
                    .and_then(|p| p.CurrentDefaultAction())
                    .is_ok_and(|a| !a.is_empty()),
            }
        }
    }
}

fn map_rects(e: &mut UiaElement, region: [f64; 4], frame: [u32; 2]) {
    let r = e.rect;
    e.rect = uia::frame_rect([r[0] as f64, r[1] as f64, r[2] as f64, r[3] as f64], region, frame);
    for c in &mut e.children {
        map_rects(c, region, frame);
    }
}

fn is_calculator(path: &str) -> bool {
    let exe = path.rsplit(['\\', '/']).next().unwrap_or("");
    ["win32calc.exe", "CalculatorApp.exe", "calc.exe"]
        .iter()
        .any(|name| exe.eq_ignore_ascii_case(name))
}

fn is_slow_uia_process(stem: &str) -> bool {
    matches!(
        stem.to_ascii_lowercase().as_str(),
        "chrome"
            | "msedge"
            | "firefox"
            | "browser"
            | "opera"
            | "brave"
            | "code"
            | "codex"
            | "antigravity"
            | "electron"
            | "discord"
            | "slack"
            | "teams"
            | "ms-teams"
            | "telegram"
            | "explorer"
    )
}

#[test]
fn only_native_calculator_names_match() {
    assert!(is_calculator(r"C:\Windows\System32\WIN32CALC.EXE"));
    assert!(is_calculator("CalculatorApp.exe"));
    assert!(!is_calculator("user-calc.exe"));
    assert!(!is_calculator("Calculator"));
}

impl Accessibility for WinAx {
    fn drive_focus(&self) -> Option<(&'static str, String, isize)> {
        use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
        // SAFETY: read-only queries on this thread's live UIA client.
        unsafe {
            let front = GetForegroundWindow();
            if front.is_invalid() {
                return None;
            }
            let front_pid = probe::owner_of(front).0;
            if let Some(path) = probe::image_path(front_pid)
                && let Some(stem) = std::path::Path::new(&path).file_stem().and_then(|s| s.to_str())
                && is_slow_uia_process(stem)
            {
                return None;
            }
            let field = self.uia.GetFocusedElement().ok()?;
            if front_pid != field.CurrentProcessId().ok()? as u32 || !field.CurrentHasKeyboardFocus().ok()?.as_bool() {
                return None;
            }
            // A secret field is never ordinary unknown focus. Only send a
            // generic label, without querying its name or value.
            if field.CurrentIsPassword().ok()?.as_bool() {
                return (GetForegroundWindow() == front).then_some(("field", "Password".into(), front.0 as isize));
            }
            let mut role = uia::role(field.CurrentControlType().ok()?.0);
            let front_class = probe::class_name(front);
            // Distinguish multi-line text editors (classic and Win11 Notepad,
            // Microsoft Word) from single-line chat or dialog fields.
            if matches!(role, "field" | "document") && front_class == "Notepad" {
                use windows::Win32::UI::WindowsAndMessaging::{GWL_STYLE, GetWindowLongPtrW};
                if let Ok(edit) = field.CurrentNativeWindowHandle() {
                    let cls = probe::class_name(edit);
                    if cls == "RichEditD2DPT"
                        || (cls == "Edit" && GetWindowLongPtrW(edit, GWL_STYLE) & 0x0004 != 0)
                        || role == "document"
                    {
                        role = "editor";
                    }
                } else if role == "document" {
                    role = "editor";
                }
            } else if role == "document" && front_class == "OpusApp" {
                role = "editor";
            }
            // A display label alone is not a reliable calculator target. Only
            // identify the native foreground app, never a field or a dialog.
            if !matches!(role, "editor" | "field" | "document")
                && front_class != "#32770"
                && probe::image_path(probe::owner_of(front).0).is_some_and(|path| is_calculator(&path))
            {
                role = "calculator";
            }
            if role == "group" {
                return None;
            }
            let title = field.CurrentName().ok()?.to_string().chars().take(120).collect();
            (GetForegroundWindow() == front).then_some((role, title, front.0 as isize))
        }
    }

    fn foreground_tree(
        &mut self,
        region: [f64; 4],
        frame: [u32; 2],
    ) -> Result<Option<(String, TargetBinding, Vec<AxNode>)>, String> {
        use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
        // SAFETY: read-only query of the foreground window handle.
        let front = unsafe { GetForegroundWindow() };
        if front.is_invalid() {
            return Ok(None);
        }
        let (pid, root_hwnd) = probe::owner_of(front);
        if pid == 0 || pid == std::process::id() {
            return Ok(None);
        }
        let Some(start_time) = probe::start_time(pid) else {
            return Ok(None);
        };
        let proc_name = probe::image_path(pid)
            .and_then(|p| {
                std::path::Path::new(&p)
                    .file_stem()
                    .map(|s| s.to_string_lossy().into_owned())
            })
            .unwrap_or_default();
        // Skip full-subtree UIA COM reads on Chromium/Electron/browser/IDE windows:
        // ElementFromHandleBuildCache(TreeScope_Subtree) pulls 10k+ DOM nodes
        // synchronously inside UIAutomationCore (3-8 s stall). Returning None lets
        // Resolver skip immediately (<1 ms) to the fast vision grounder.
        if is_slow_uia_process(&proc_name) {
            return Ok(None);
        }
        self.store.clear();
        self.last.clear();
        // SAFETY: foreground window checked just above.
        let root = match unsafe {
            self.uia
                .ElementFromHandleBuildCache(probe::hwnd(root_hwnd), &self.cache)
        } {
            Ok(r) => r,
            Err(_) => return Ok(None),
        };
        let mut e = self.read_bounded(&root, false, 0, MAX_FOREGROUND_NODES, MAX_FOREGROUND_DEPTH)?;
        map_rects(&mut e, region, frame);
        let start = probe::memo_start_time();
        let node = uia::to_ax(&e, &start);
        let name = if !proc_name.is_empty() {
            proc_name
        } else {
            probe::window_title(front)
        };
        Ok(Some((name, TargetBinding { pid, start_time }, vec![node])))
    }

    fn confirm_action(&self, summary: &str) -> Option<std::sync::mpsc::Receiver<bool>> {
        use windows::Win32::UI::WindowsAndMessaging::*;
        use windows::core::HSTRING;
        if summary.len() > 4096 || summary.contains('\0') {
            return None;
        }
        let message = format!("Выполнить это действие один раз?\n\n{summary}\n\nБез ответа действие будет отменено.");
        let is_open_cmd = summary.trim_start().to_ascii_lowercase().starts_with("open ");
        let (tx, rx) = std::sync::mpsc::channel();
        // No command is executed while this question is on-screen. Explicitly
        // restore the previous foreground window after approval. For `open`
        // commands (or when no real app window was focused, e.g. desktop /
        // minimized launcher), an explicit IDYES approval must not be silently
        // dropped just because focus changed around the dialog.
        std::thread::Builder::new()
            .spawn(move || {
                // SAFETY: no owner or borrowed handles escape this thread.
                unsafe {
                    let front = GetForegroundWindow();
                    let front_cls = if !front.is_invalid() {
                        probe::class_name(front)
                    } else {
                        String::new()
                    };
                    let desktop_or_none =
                        front.is_invalid() || matches!(front_cls.as_str(), "Progman" | "WorkerW" | "Shell_TrayWnd");
                    let reply = MessageBoxW(
                        None,
                        &HSTRING::from(message),
                        &HSTRING::from("WinDive · Подтверждение"),
                        MB_YESNO | MB_DEFBUTTON2 | MB_ICONQUESTION | MB_TOPMOST | MB_SETFOREGROUND,
                    );
                    if reply == IDYES && !desktop_or_none {
                        super::input::activate_window(front);
                        for _ in 0..12 {
                            if GetForegroundWindow() == front {
                                break;
                            }
                            std::thread::sleep(std::time::Duration::from_millis(15));
                        }
                    }
                    let approved = reply == IDYES && (is_open_cmd || desktop_or_none || GetForegroundWindow() == front);
                    let _ = tx.send(approved);
                }
            })
            .ok()?;
        Some(rx)
    }

    fn tree(&mut self, target: TargetBinding, region: [f64; 4], frame: [u32; 2]) -> Result<Vec<AxNode>, String> {
        self.store.clear();
        self.last.clear();
        if probe::start_time(target.pid) != Some(target.start_time) {
            return Err("uia: the target app exited".into());
        }
        // Only the target's own top-level windows: no other process is read.
        let windows = probe::windows();
        for (hwnd, _) in winlist::paint_order(&windows, target).into_iter().rev() {
            // A Store app is read from its CoreWindow: the frame around it
            // belongs to the frame host, and to_ax drops other processes' nodes.
            let (pid, root) = probe::owner_of(probe::hwnd(hwnd));
            if pid != target.pid {
                continue; // changed owner between the list and the read
            }
            // SAFETY: a window of the target, checked just above.
            let root = match unsafe { self.uia.ElementFromHandleBuildCache(probe::hwnd(root), &self.cache) } {
                Ok(r) => r,
                Err(_) => continue, // closed between the list and the read
            };
            let mut e = self.read(&root, false, 0)?;
            map_rects(&mut e, region, frame);
            self.last.push(e);
        }
        let start = probe::memo_start_time();
        Ok(self.last.iter().map(|e| uia::to_ax(e, &start)).collect())
    }

    fn act(&mut self, target: TargetBinding, element: &AxElement, action: &AxAction) -> Result<&'static str, String> {
        let start = probe::memo_start_time();
        let found = uia::locate(&self.last, element, &start, target)
            .ok_or("stale_target")?
            .clone();
        let live = self.store.get(found.handle).ok_or("stale_target")?.clone();
        let mut e = found;
        e.patterns = Self::patterns(&live);
        // The current text, to append to (never read for a password field:
        // plan_act refuses those before anything is read or written).
        let current = if matches!(action, AxAction::Insert(_)) && !e.is_password {
            // SAFETY: ValuePattern on a live, non-password element of the target.
            unsafe {
                let p = live
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .ok();
                if let Some(p) = &p
                    && p.CurrentIsReadOnly().map(|b| b.as_bool()).unwrap_or(true)
                {
                    return Err("bad_command: the field is read-only".into());
                }
                p.and_then(|p| p.CurrentValue().ok()).map(|v| v.to_string())
            }
        } else {
            None
        };
        let act = uia::plan_act(&e, action, current.as_deref(), self.background)?;
        // SAFETY: pattern calls on a live element of the bound target.
        unsafe {
            match &act {
                UiaAct::Invoke => live
                    .GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                    .and_then(|p| p.Invoke()),
                UiaAct::Toggle => live
                    .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                    .and_then(|p| p.Toggle()),
                UiaAct::Select => live
                    .GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
                    .and_then(|p| p.Select()),
                UiaAct::Expand => live
                    .GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                    .and_then(|p| p.Expand()),
                UiaAct::DefaultAction => live
                    .GetCurrentPatternAs::<IUIAutomationLegacyIAccessiblePattern>(UIA_LegacyIAccessiblePatternId)
                    .and_then(|p| p.DoDefaultAction()),
                UiaAct::Focus => live.SetFocus(),
                UiaAct::SetValue(v) => live
                    .GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId)
                    .and_then(|p| p.SetValue(&BSTR::from(v.as_str()))),
            }
        }
        .map_err(err("act"))?;
        Ok(act.via())
    }
}
