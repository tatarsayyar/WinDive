//! A separate cache for WinDive Live. Never request ValuePattern or document contents.
use super::*;
use windows::Win32::Foundation::POINT;
use windows::Win32::UI::Accessibility::{
    UIA_AriaRolePropertyId, UIA_ExpandCollapseExpandCollapseStatePropertyId, UIA_HasKeyboardFocusPropertyId,
    UIA_IsKeyboardFocusablePropertyId, UIA_IsOffscreenPropertyId, UIA_RuntimeIdPropertyId,
    UIA_SelectionItemIsSelectedPropertyId, UIA_ToggleToggleStatePropertyId,
};
use windows::Win32::UI::WindowsAndMessaging::{
    ASFW_ANY, AllowSetForegroundWindow, BringWindowToTop, GA_ROOT, GetAncestor, GetForegroundWindow,
    GetWindowThreadProcessId, LSFW_LOCK, LSFW_UNLOCK, LockSetForegroundWindow, SetForegroundWindow,
    SwitchToThisWindow, WindowFromPoint,
};
use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};

struct FgLock(bool);
impl FgLock {
    fn acquire() -> Self { Self(unsafe { LockSetForegroundWindow(LSFW_LOCK).is_ok() }) }
}
impl Drop for FgLock {
    fn drop(&mut self) { if self.0 { unsafe { let _ = LockSetForegroundWindow(LSFW_UNLOCK); } } }
}

unsafe fn restore_fg(fg_before: windows::Win32::Foundation::HWND, settle_ms: u64) -> (bool, bool) {
    unsafe {
        if fg_before.is_invalid() { return (true, false); }
        let mut fg_after = GetForegroundWindow();
        if fg_after == fg_before && settle_ms > 0 {
            std::thread::sleep(std::time::Duration::from_millis(settle_ms));
            fg_after = GetForegroundWindow();
        }
        if fg_after == fg_before { return (true, false); }
        let _ = AllowSetForegroundWindow(ASFW_ANY);
        let cur = GetCurrentThreadId();
        for attempt in 0..2 {
            let after_tid = GetWindowThreadProcessId(fg_after, None);
            let before_tid = GetWindowThreadProcessId(fg_before, None);
            let a1 = after_tid != 0 && after_tid != cur && AttachThreadInput(cur, after_tid, true).as_bool();
            let a2 = before_tid != 0 && before_tid != cur && before_tid != after_tid && AttachThreadInput(cur, before_tid, true).as_bool();
            let _ = BringWindowToTop(fg_before);
            let _ = SetForegroundWindow(fg_before);
            if GetForegroundWindow() != fg_before { SwitchToThisWindow(fg_before, true); }
            if a2 { let _ = AttachThreadInput(cur, before_tid, false); }
            if a1 { let _ = AttachThreadInput(cur, after_tid, false); }
            fg_after = GetForegroundWindow();
            if fg_after == fg_before { break; }
            if attempt == 0 { std::thread::sleep(std::time::Duration::from_millis(30)); }
        }
        (false, fg_after == fg_before)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LiveAction {
    Verify,
    Focus,
    Activate,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum DataRole {
    #[default]
    Unknown,
    Row,
    Cell,
    Wrapper,
}
impl DataRole {
    fn parse(role: &str) -> Self {
        match role {
            "row" => Self::Row,
            "cell" | "gridcell" | "columnheader" | "rowheader" => Self::Cell,
            _ => Self::Unknown,
        }
    }
}

fn passive_part(kind: i32, focusable: bool, password: bool) -> bool {
    !focusable && !password && matches!(kind, uia::control::TEXT | uia::control::IMAGE | uia::control::GROUP)
}

// Only inspect descendants of this row, never the flat set of lookalikes.
// Keep independent rows and cells, even if their bounds and labels collide.
fn structural_row(parent: &LiveControl, descendants: &[LiveControl], independent: bool) -> bool {
    if parent.kind != uia::control::DATA_ITEM
        || parent.data_role == DataRole::Cell
        || independent
        || parent.focus
        || parent.selected.is_some()
        || parent.toggle.is_some()
        || parent.expanded.is_some()
        || !parent.enabled
        || parent.name.is_empty()
    {
        return false;
    }
    let mut items = descendants.iter().filter(|n| n.kind == uia::control::DATA_ITEM);
    let Some(child) = items.next() else { return false };
    items.next().is_none()
        && child.enabled
        && child.name == parent.name
        && child.rect == parent.rect
        && !matches!(child.data_role, DataRole::Row | DataRole::Wrapper)
        && (parent.data_role == DataRole::Row
            || child.data_role == DataRole::Cell
            || (parent.id.is_empty() && !child.id.is_empty()))
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct LiveControl {
    pub name: String,
    pub id: String,
    // UIA runtime IDs distinguish replacements with identical text and bounds.
    pub runtime_id: Vec<i32>,
    pub kind: i32,
    pub data_role: DataRole,
    pub rect: [i32; 4],
    pub focus: bool,
    pub enabled: bool,
    pub toggle: Option<bool>,
    pub selected: Option<bool>,
    pub expanded: Option<bool>,
    pub range: Option<u64>, // finite slider reading, local verification only
}
impl LiveControl {
    pub fn center(&self) -> (i32, i32) {
        let [x, y, r, b] = self.rect;
        (x.midpoint(r), y.midpoint(b))
    }
    pub fn same(&self, other: &Self) -> bool {
        self.runtime_id == other.runtime_id
            && self.kind == other.kind
            && self.data_role == other.data_role
            && self.id == other.id
            && self.name == other.name
            && self.rect == other.rect
    }
    pub fn actionable(&self) -> bool {
        self.enabled
            && self.data_role != DataRole::Wrapper
            && !matches!(uia::role(self.kind), "group" | "text" | "image" | "window" | "document")
    }
}

pub struct LiveTree {
    base: WinAx,
    nodes: Vec<LiveControl>,
    front: isize,
}
impl LiveTree {
    pub fn new() -> Result<Self, String> {
        let base = WinAx::connect().map_err(err("connect"))?;
        // SAFETY: dedicated cache and COM client, confined to this MTA thread.
        unsafe {
            for id in [
                UIA_IsOffscreenPropertyId,
                UIA_AriaRolePropertyId,
                UIA_IsKeyboardFocusablePropertyId,
                UIA_RuntimeIdPropertyId,
                UIA_HasKeyboardFocusPropertyId,
                UIA_ToggleToggleStatePropertyId,
                UIA_SelectionItemIsSelectedPropertyId,
                UIA_ExpandCollapseExpandCollapseStatePropertyId,
                UIA_RangeValueValuePropertyId,
            ] {
                base.cache.AddProperty(id).map_err(err("live property"))?;
            }
            for pattern in [
                UIA_InvokePatternId,
                UIA_TogglePatternId,
                UIA_SelectionItemPatternId,
                UIA_ExpandCollapsePatternId,
                UIA_RangeValuePatternId,
                UIA_ValuePatternId,
                UIA_ScrollItemPatternId,
            ] {
                base.cache.AddPattern(pattern).map_err(err("live pattern"))?;
            }
        }
        Ok(Self {
            base,
            nodes: Vec::new(),
            front: 0,
        })
    }

    fn visit(&mut self, e: &IUIAutomationElement, depth: usize, left: &mut usize) {
        if *left == 0 || depth > 40 {
            return;
        }
        *left -= 1;
        // SAFETY: only properties present in the cache request are inspected.
        unsafe {
            if e.CachedIsPassword().map_or(true, |v| v.as_bool()) {
                return;
            }
            let first = self.nodes.len();
            let kind = e.CachedControlType().map_or(0, |c| c.0);
            let r = e.CachedBoundingRectangle().unwrap_or_default();
            if r.left < r.right
                && r.top < r.bottom
                && !e.CachedIsOffscreen().map_or(true, |v| v.as_bool())
                && (uia::role(kind) != "group"
                    || matches!(
                        kind,
                        50001 | 50005 | 50009 | 50017 | 50025 | 50031 | 50034 | 50035 | 50037
                    ))
            {
                let name = e.CachedName().map(|v| v.to_string()).unwrap_or_default();
                let runtime_id = e
                    .GetCachedPropertyValue(UIA_RuntimeIdPropertyId)
                    .ok()
                    .and_then(|v| {
                        let mut ids = [0i32; 64];
                        let mut count = 0;
                        windows::Win32::System::Variant::VariantToInt32Array(&v, &mut ids, &mut count).ok()?;
                        ids.get(..count as usize).map(|v| v.to_vec())
                    })
                    .unwrap_or_default();
                let node = LiveControl {
                    runtime_id,
                    data_role: if kind == uia::control::DATA_ITEM {
                        e.CachedAriaRole()
                            .map(|v| DataRole::parse(&v.to_string()))
                            .unwrap_or_default()
                    } else {
                        DataRole::Unknown
                    },
                    name: name.chars().take(160).collect(),
                    id: e
                        .CachedAutomationId()
                        .map(|v| v.to_string().chars().take(128).collect())
                        .unwrap_or_default(),
                    kind,
                    rect: [r.left, r.top, r.right, r.bottom],
                    focus: e.CachedHasKeyboardFocus().is_ok_and(|v| v.as_bool()),
                    enabled: e.CachedIsEnabled().is_ok_and(|v| v.as_bool()),
                    toggle: e
                        .GetCachedPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                        .and_then(|v| v.CachedToggleState())
                        .ok()
                        .filter(|s| s.0 < 2)
                        .map(|s| s.0 == 1),
                    selected: e
                        .GetCachedPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId)
                        .and_then(|v| v.CachedIsSelected())
                        .ok()
                        .map(|v| v.as_bool()),
                    range: if kind == uia::control::SLIDER {
                        e.GetCachedPatternAs::<IUIAutomationRangeValuePattern>(UIA_RangeValuePatternId)
                            .and_then(|p| p.CachedValue()).ok().filter(|v| v.is_finite()).map(f64::to_bits)
                    } else { None },
                    expanded: e
                        .GetCachedPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId)
                        .and_then(|v| v.CachedExpandCollapseState())
                        .ok()
                        .filter(|s| s.0 < 2)
                        .map(|s| s.0 == 1),
                };
                self.base.store.push(e.clone());
                self.nodes.push(node);
            }
            let data_item = kind == uia::control::DATA_ITEM && first < self.nodes.len();
            if let Ok(kids) = e.GetCachedChildren() {
                for i in 0..kids.Length().unwrap_or(0).min(*left as i32) {
                    if *left == 0 {
                        break;
                    }
                    if let Ok(child) = kids.GetElement(i) {
                        self.visit(&child, depth + 1, left)
                    }
                }
            }
            if data_item
                && *left > 0
                && self.nodes.len() > first + 1
                && structural_row(
                    &self.nodes[first],
                    &self.nodes[first + 1..],
                    e.CachedIsKeyboardFocusable().map_or(true, |v| v.as_bool())
                        || e.GetCachedPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId)
                            .is_ok(),
                )
            {
                // Keep the same node/store indices for later identity checks.
                self.nodes[first].data_role = DataRole::Wrapper;
            }
        }
    }

    pub fn snapshot(&mut self, window: isize) -> Result<Vec<LiveControl>, String> {
        let h = probe::hwnd(window);
        if h.is_invalid() || unsafe { GetForegroundWindow() } != h {
            return Err("Сменилось окно".into());
        }
        let nodes = self.snapshot_any(window)?;
        if unsafe { GetForegroundWindow() } != h {
            self.front = 0;
            return Err("Сменилось окно".into());
        }
        Ok(nodes)
    }

    /// Snapshot any top-level window (foreground OR background) without changing OS focus.
    pub fn snapshot_any(&mut self, window: isize) -> Result<Vec<LiveControl>, String> {
        self.front = 0;
        self.base.store.clear();
        self.nodes.clear();
        let h = probe::hwnd(window);
        if h.is_invalid() || probe::pid_of(h) == 0 {
            return Err("Окно недоступно".into());
        }
        unsafe {
            let (_, root) = probe::owner_of(h);
            let node = self
                .base
                .uia
                .ElementFromHandleBuildCache(probe::hwnd(root), &self.base.cache)
                .map_err(err("live tree"))?;
            self.visit(&node, 0, &mut 1800);
        }
        self.front = window;
        Ok(self.nodes.clone())
    }

    /// Execute a native UIA Pattern directly on a background (or foreground) window
    /// WITHOUT activating it or stealing OS foreground focus. Fails closed on password,
    /// read-only, disabled, offscreen, or ambiguous controls.
    pub fn bg_perform(
        &mut self,
        window: isize,
        name: Option<&str>,
        id: Option<&str>,
        op: &str,
        text: Option<&str>,
        dy: Option<i32>,
    ) -> Result<serde_json::Value, String> {
        use windows::Win32::UI::Accessibility::{
            IUIAutomationScrollItemPattern, IUIAutomationScrollPattern, IUIAutomationValuePattern,
            ScrollAmount_LargeDecrement, ScrollAmount_LargeIncrement, ScrollAmount_NoAmount,
            ScrollAmount_SmallDecrement, ScrollAmount_SmallIncrement, TreeScope_Subtree,
            UIA_IsScrollPatternAvailablePropertyId, UIA_ScrollItemPatternId, UIA_ScrollPatternId,
            UIA_ValuePatternId,
        };
        let pid = probe::pid_of(probe::hwnd(window));
        if window == 0 || pid == 0 || pid == std::process::id() { return Err("Invalid target hwnd".into()); }
        let fg_before = unsafe { GetForegroundWindow() };
        let _fg_lock = FgLock::acquire();
        self.snapshot_any(window)?;
        let want_id = id.map(str::trim).filter(|s| !s.is_empty());
        let want_name = name.map(str::trim).filter(|s| !s.is_empty());
        if op == "scroll" && want_id.is_none() && want_name.is_none() {
            let delta = dy.unwrap_or(360);
            let amt = if delta >= 300 { ScrollAmount_LargeIncrement } else if delta > 0 { ScrollAmount_SmallIncrement } else if delta <= -300 { ScrollAmount_LargeDecrement } else if delta < 0 { ScrollAmount_SmallDecrement } else { ScrollAmount_NoAmount };
            unsafe {
                let (_, root_h) = probe::owner_of(probe::hwnd(window));
                let root = self.base.uia.ElementFromHandle(probe::hwnd(root_h)).map_err(err("root"))?;
                let cond = self.base.uia.CreatePropertyCondition(UIA_IsScrollPatternAvailablePropertyId, &windows::Win32::System::Variant::VARIANT::from(true)).map_err(err("scroll_cond"))?;
                let arr = root.FindAll(TreeScope_Subtree, &cond).map_err(err("scroll_find"))?;
                let mut cands: Vec<(f64, IUIAutomationScrollPattern)> = Vec::new();
                let mut fit = false;
                for i in 0..arr.Length().unwrap_or(0).min(96) {
                    let Ok(cand) = arr.GetElement(i) else { continue };
                    if cand.CurrentIsOffscreen().is_ok_and(|b| b.as_bool()) { continue; }
                    let Ok(p) = cand.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId) else { continue };
                    if p.CurrentVerticallyScrollable().is_ok_and(|b| b.as_bool()) {
                        let vs = p.CurrentVerticalViewSize().unwrap_or(100.0);
                        cands.push((vs, p));
                    } else {
                        fit = true;
                    }
                }
                // Prefer real inner scrollable containers (smallest viewport % < 99.5%) over outer shells (e.g. Task Manager).
                cands.sort_by(|a, b| a.0.total_cmp(&b.0));
                let mut fallback_out = None;
                for (_, p) in cands {
                    let before_pct = p.CurrentVerticalScrollPercent().unwrap_or(-1.0);
                    let mut after_pct = before_pct;
                    if before_pct >= 0.0 {
                        let mag = ((delta.abs() as f64) / 30.0).clamp(if delta.abs() >= 300 { 12.0 } else { 5.0 }, 45.0);
                        let step = if delta >= 0 { mag } else { -mag };
                        let target = (before_pct + step).clamp(0.0, 100.0);
                        if p.SetScrollPercent(windows::Win32::UI::Accessibility::UIA_ScrollPatternNoScroll, target).is_ok() {
                            std::thread::sleep(std::time::Duration::from_millis(60));
                            after_pct = p.CurrentVerticalScrollPercent().unwrap_or(-1.0);
                        }
                    }
                    if before_pct < 0.0 || (after_pct - before_pct).abs() < 0.5 {
                        for _ in 0..(delta.abs() / 360).clamp(1, 4) { let _ = p.Scroll(ScrollAmount_NoAmount, amt); }
                        std::thread::sleep(std::time::Duration::from_millis(75));
                        after_pct = p.CurrentVerticalScrollPercent().unwrap_or(-1.0);
                    }
                    let moved = (after_pct - before_pct).abs() >= 0.1;
                    if moved {
                        let (fg_unchanged, fg_restored) = restore_fg(fg_before, 0);
                        return Ok(serde_json::json!({"ok":true,"background":true,"hwnd":window,"op":"scroll","dy":delta,"before_pct":before_pct,"after_pct":after_pct,"fg_unchanged":fg_unchanged,"fg_restored":fg_restored}));
                    }
                    if fallback_out.is_none() { fallback_out = Some((before_pct, after_pct)); }
                }
                if let Some((before_pct, after_pct)) = fallback_out {
                    let (fg_unchanged, fg_restored) = restore_fg(fg_before, 0);
                    return Ok(serde_json::json!({"ok":true,"background":true,"hwnd":window,"op":"scroll","dy":delta,"before_pct":before_pct,"after_pct":after_pct,"fg_unchanged":fg_unchanged,"fg_restored":fg_restored}));
                }
                if fit {
                    return Ok(serde_json::json!({"ok":true,"background":true,"hwnd":window,"op":"scroll","dy":delta,"scrolled":false,"reason":"content_fits_viewport","fg_unchanged":fg_before==GetForegroundWindow()}));
                }
            }
            return Err("no_scrollable_container".into());
        }
        if want_id.is_none() && want_name.is_none() { return Err("Specify name or id".into()); }
        let mut matches: Vec<usize> = self
            .nodes
            .iter()
            .enumerate()
            .filter(|(_, n)| {
                n.enabled
                    && want_id.is_none_or(|wi| n.id.eq_ignore_ascii_case(wi))
                    && want_name.is_none_or(|wn| n.name.eq_ignore_ascii_case(wn))
            })
            .map(|(i, _)| i)
            .collect();
        if matches.len() > 1 {
            let act: Vec<usize> = matches.iter().copied().filter(|&i| self.nodes[i].actionable()).collect();
            if act.len() == 1 { matches = act; }
        }
        let idx = match matches.as_slice() {
            [i] => *i,
            [] => return Err("control_not_found".into()),
            _ => return Err("ambiguous_control".into()),
        };
        let node = self.nodes[idx].clone();
        let e = self.base.store.get(idx).ok_or("Control stale")?;
        unsafe {
            if probe::pid_of(probe::hwnd(window)) != pid {
                return Err("Target closed".into());
            }
            if !e.CurrentIsEnabled().map_err(err("enabled"))?.as_bool() {
                return Err("Control disabled".into());
            }
            if e.CurrentIsPassword().map_err(err("password"))?.as_bool() {
                return Err("Protected password field".into());
            }
            if op != "scroll" && e.CurrentIsOffscreen().map_err(err("offscreen"))?.as_bool() {
                return Err("Control offscreen".into());
            }
            let mut extra = serde_json::Map::new();
            match op {
                "invoke" => {
                    use windows::Win32::Foundation::{LPARAM, WPARAM};
                    use windows::Win32::UI::WindowsAndMessaging::{
                        GetDlgCtrlID, GetParent, SMTO_ABORTIFHUNG, SMTO_BLOCK, SendMessageTimeoutW, WM_COMMAND,
                    };
                    let ctrl_h = e.CurrentNativeWindowHandle().ok().unwrap_or_default();
                    let sent_cmd = if !ctrl_h.is_invalid()
                        && probe::class_name(ctrl_h).eq_ignore_ascii_case("Button")
                        && let Ok(parent) = GetParent(ctrl_h)
                        && !parent.is_invalid()
                    {
                        let cid = GetDlgCtrlID(ctrl_h);
                        let mut out = 0usize;
                        cid > 0
                            && SendMessageTimeoutW(
                                parent, WM_COMMAND, WPARAM(cid as usize), LPARAM(ctrl_h.0 as isize),
                                SMTO_ABORTIFHUNG | SMTO_BLOCK, 500, Some(&mut out),
                            ).0 != 0
                    } else {
                        false
                    };
                    if !sent_cmd {
                        let p = e.GetCurrentPatternAs::<IUIAutomationInvokePattern>(UIA_InvokePatternId).map_err(err("invoke"))?;
                        p.Invoke().map_err(err("invoke"))?;
                    }
                }
                "toggle" => {
                    let p = e.GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId).map_err(err("toggle"))?;
                    let before = p.CurrentToggleState().map_err(err("state"))?.0;
                    p.Toggle().map_err(err("toggle"))?;
                    let after = p.CurrentToggleState().ok().map(|s| s.0);
                    extra.insert("before".into(), serde_json::json!(before));
                    extra.insert("after".into(), serde_json::json!(after));
                }
                "select" => {
                    let p = e.GetCurrentPatternAs::<IUIAutomationSelectionItemPattern>(UIA_SelectionItemPatternId).map_err(err("select"))?;
                    p.Select().map_err(err("select"))?;
                }
                "expand" => {
                    let p = e.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId).map_err(err("expand"))?;
                    p.Expand().map_err(err("expand"))?;
                }
                "collapse" => {
                    let p = e.GetCurrentPatternAs::<IUIAutomationExpandCollapsePattern>(UIA_ExpandCollapsePatternId).map_err(err("collapse"))?;
                    p.Collapse().map_err(err("collapse"))?;
                }
                "set_value" => {
                    let val = text.filter(|s| s.len() <= 8192 && !crate::drive::private_text(s)).ok_or("Invalid or protected value")?;
                    let p = e.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId).map_err(err("value"))?;
                    if p.CurrentIsReadOnly().map_err(err("readonly"))?.as_bool() {
                        return Err("Control is read-only".into());
                    }
                    p.SetValue(&windows::core::BSTR::from(val)).map_err(err("set_value"))?;
                }
                "scroll" => {
                    if let Ok(p) = e.GetCurrentPatternAs::<IUIAutomationScrollPattern>(UIA_ScrollPatternId)
                        && p.CurrentVerticallyScrollable().is_ok_and(|b| b.as_bool())
                    {
                        let delta = dy.unwrap_or(360);
                        let amt = if delta >= 300 { ScrollAmount_LargeIncrement } else if delta > 0 { ScrollAmount_SmallIncrement } else if delta <= -300 { ScrollAmount_LargeDecrement } else { ScrollAmount_SmallDecrement };
                        let before_pct = p.CurrentVerticalScrollPercent().unwrap_or(-1.0);
                        let mut after_pct = before_pct;
                        if before_pct >= 0.0 {
                            let mag = ((delta.abs() as f64) / 30.0).clamp(if delta.abs() >= 300 { 12.0 } else { 5.0 }, 45.0);
                            let step = if delta >= 0 { mag } else { -mag };
                            let target = (before_pct + step).clamp(0.0, 100.0);
                            if p.SetScrollPercent(windows::Win32::UI::Accessibility::UIA_ScrollPatternNoScroll, target).is_ok() {
                                std::thread::sleep(std::time::Duration::from_millis(60));
                                after_pct = p.CurrentVerticalScrollPercent().unwrap_or(-1.0);
                            }
                        }
                        if before_pct < 0.0 || (after_pct - before_pct).abs() < 0.5 {
                            p.Scroll(ScrollAmount_NoAmount, amt).map_err(err("scroll"))?;
                            after_pct = p.CurrentVerticalScrollPercent().unwrap_or(-1.0);
                        }
                        extra.insert("before_pct".into(), serde_json::json!(before_pct));
                        extra.insert("after_pct".into(), serde_json::json!(after_pct));
                    } else {
                        let p = e.GetCurrentPatternAs::<IUIAutomationScrollItemPattern>(UIA_ScrollItemPatternId).map_err(err("scroll"))?;
                        p.ScrollIntoView().map_err(err("scroll"))?;
                    }
                }
                _ => return Err("Unsupported bg_ax op".into()),
            }
            let (fg_unchanged, fg_restored) = restore_fg(fg_before, if op == "invoke" { 45 } else { 0 });
            let mut out = serde_json::json!({
                "ok": true, "background": true, "hwnd": window, "op": op,
                "name": node.name, "id": node.id, "fg_unchanged": fg_unchanged, "fg_restored": fg_restored,
            });
            if let Some(obj) = out.as_object_mut() { obj.extend(extra); }
            Ok(out)
        }
    }

    fn owns_point(&self, target: &IUIAutomationElement, pt: POINT) -> bool {
        // SAFETY: this is the Live UIA apartment. Never accept a sibling, the
        // provider's document root, or a separately interactive descendant.
        unsafe {
            let ui = &self.base.uia;
            let Ok(mut hit) = ui.ElementFromPoint(pt) else {
                return false;
            };
            if ui.CompareElements(&hit, target).is_ok_and(|v| v.as_bool()) {
                return true;
            }
            let Ok(walker) = ui.RawViewWalker() else { return false };
            for _ in 0..8 {
                let Ok(kind) = hit.CurrentControlType() else {
                    return false;
                };
                if !passive_part(
                    kind.0,
                    hit.CurrentIsKeyboardFocusable().map_or(true, |v| v.as_bool()),
                    hit.CurrentIsPassword().map_or(true, |v| v.as_bool()),
                ) {
                    return false;
                }
                let Ok(parent) = walker.GetParentElement(&hit) else {
                    return false;
                };
                if ui.CompareElements(&parent, target).is_ok_and(|v| v.as_bool()) {
                    return true;
                }
                hit = parent;
            }
            false
        }
    }

    /// Recheck the live element, its bounds and the window at the intended point.
    /// No click fallback after a failed Invoke, since a provider might already have acted.
    pub fn perform(&self, node: &LiveControl, action: LiveAction, guard: impl Fn() -> bool) -> Result<bool, String> {
        let stale = "Элемент изменился или закрыт другим окном";
        let mut candidates = self.nodes.iter().enumerate().filter(|(_, n)| n.same(node));
        let (i, _) = candidates.next().ok_or(stale)?;
        if candidates.next().is_some() {
            return Err(stale.into());
        }
        let e = self.base.store.get(i).ok_or(stale)?;
        let (x, y) = node.center();
        // SAFETY: no UIA reference crosses apartments. Recheck right before commit.
        unsafe {
            let h = probe::hwnd(self.front);
            let (_, core) = probe::owner_of(h);
            let visible = || {
                let hit = GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT);
                if hit.is_invalid() || (hit != h && hit != probe::hwnd(core)) {
                    return false;
                }
                // A sibling panel can completely obscure a control inside the same
                // HWND. Never authorize Invoke or physical fallback on an HWND alone.
                self.owns_point(e, POINT { x, y })
            };
            let valid = || guard() && !h.is_invalid() && GetForegroundWindow() == h && visible() && guard();
            if !guard() {
                return Err("Команда устарела или пользователь вмешался".into());
            }
            if h.is_invalid() || GetForegroundWindow() != h {
                return Err("Сменилось активное окно".into());
            }
            if !visible() {
                let hit = GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT);
                return Err(format!("Точка нажатия перекрыта · {}", probe::class_name(hit)));
            }
            if !node.runtime_id.is_empty() {
                let id = e
                    .GetCurrentPropertyValue(UIA_RuntimeIdPropertyId)
                    .map_err(err("identity"))?;
                let mut ids = [0i32; 64];
                let mut count = 0;
                windows::Win32::System::Variant::VariantToInt32Array(&id, &mut ids, &mut count)
                    .map_err(err("identity"))?;
                if ids.get(..count as usize) != Some(node.runtime_id.as_slice()) {
                    return Err(stale.into());
                }
            }
            if !e.CurrentIsEnabled().map_err(err("enabled"))?.as_bool() {
                return Err("Кнопка недоступна".into());
            }
            if e.CurrentIsOffscreen().map_err(err("offscreen"))?.as_bool() {
                return Err("Вне экрана".into());
            }
            if e.CurrentIsPassword().map_err(err("password"))?.as_bool() {
                return Err("Защищённое поле".into());
            }
            if e.CurrentName()
                .map_err(err("name"))?
                .to_string()
                .chars()
                .take(160)
                .ne(node.name.chars())
            {
                return Err("Изменилось имя элемента".into());
            }
            let r = e.CurrentBoundingRectangle().map_err(err("rectangle"))?;
            if [r.left, r.top, r.right, r.bottom] != node.rect {
                return Err("Изменилось положение элемента".into());
            }
            if action == LiveAction::Verify {
                return if valid() { Ok(true) } else { Err(stale.into()) };
            }
            macro_rules! try_pattern {
                ($t:ty,$id:ident,$method:ident) => {
                    if let Ok(p) = e.GetCurrentPatternAs::<$t>($id) {
                        if !valid() {
                            return Err(stale.into());
                        }
                        p.$method().map_err(err("live action"))?;
                        return Ok(true);
                    }
                };
            }
            if action == LiveAction::Focus || node.kind == uia::control::EDIT {
                if !valid() {
                    return Err(stale.into());
                }
                e.SetFocus().map_err(err("focus"))?;
                return Ok(true);
            }
            if let Some(before) = node.toggle {
                let p = e
                    .GetCurrentPatternAs::<IUIAutomationTogglePattern>(UIA_TogglePatternId)
                    .map_err(err("toggle"))?;
                if p.CurrentToggleState().map_err(err("state"))?.0 != before as i32 || !valid() {
                    return Err(stale.into());
                }
                p.Toggle().map_err(err("toggle"))?;
                return Ok(true);
            }
            use uia::control::{LIST_ITEM, RADIO_BUTTON, TAB_ITEM, TREE_ITEM};
            if matches!(node.kind, RADIO_BUTTON | TAB_ITEM | LIST_ITEM | TREE_ITEM) {
                try_pattern!(IUIAutomationSelectionItemPattern, UIA_SelectionItemPatternId, Select);
            }
            try_pattern!(IUIAutomationInvokePattern, UIA_InvokePatternId, Invoke);
            if node.expanded == Some(false) {
                try_pattern!(IUIAutomationExpandCollapsePattern, UIA_ExpandCollapsePatternId, Expand);
            }
            if !valid() {
                return Err(stale.into());
            }
            Ok(false)
        }
    }
}
