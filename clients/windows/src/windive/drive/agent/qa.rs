//! Local postconditions. Never send window captions, raw pixel samples or private fields to logs.
use super::*;

type Rect = [i32; 4];
const DOCUMENT: i32 = 50030;
const TEXT: i32 = 50020;
pub(super) const BLANK: &str = "viewport_unpainted";

fn document(bounds: Rect, nodes: &[LiveControl]) -> Option<Rect> {
    let [l, t, r, b] = bounds;
    nodes
        .iter()
        .filter(|n| n.kind == DOCUMENT)
        .map(|n| {
            let [x, y, u, v] = n.rect;
            [x.max(l), y.max(t), u.min(r), v.min(b)]
        })
        .filter(|[x, y, u, v]| u - x >= (r - l) / 2 && v - y >= (b - t) / 3)
        .max_by_key(|[x, y, u, v]| i64::from(u - x) * i64::from(v - y))
}

// Keep the tab strip, address bar, scrollbar and border out of the signal.
// A single long line near the top (notably a PRE document) must count.
fn blank([x, y, u, v]: Rect, l: impl Fn(i32, i32) -> u8) -> bool {
    if u - x < 64 || v - y < 42 {
        return true;
    }
    let mut hist = [0u32; 256];
    let dx = ((u - x) / 460).max(1) as usize;
    let dy = ((v - y) / 400).max(1) as usize;
    let mut count = 0;
    for j in (y + 2..v - 8).step_by(dy) {
        for i in (x + 4..u - 20).step_by(dx) {
            hist[l(i, j) as usize] += 1;
            count += 1;
        }
    }
    let bg = hist
        .iter()
        .enumerate()
        .max_by_key(|(_, n)| **n)
        .map(|(i, _)| i)
        .unwrap_or_default();
    let flat: u32 = hist[bg.saturating_sub(7)..=(bg + 7).min(255)].iter().sum();
    count - flat < 24
}

// During a navigation even an accessibility document can cover the browser's
// notification strip. Only trust the area starting below both, in physical px.
// Real text above this boundary can still be verified via the document tree.
fn read_region(bounds: Rect, doc: Option<Rect>, browser: bool, dpi: u32) -> Rect {
    let [_, top, _, bottom] = bounds;
    let mut r = doc.unwrap_or(bounds);
    if browser || doc.is_none() {
        let inset = if browser { 156 } else { 78 };
        let edge = top + (inset * dpi.clamp(96, 288) as i32 / 96).min((bottom - top) / 2);
        r[1] = r[1].max(edge);
    }
    r
}

fn excerpt(nodes: &[LiveControl], bounds: Rect, task: &str) -> Vec<String> {
    let Some([x, y, u, v]) = document(bounds, nodes) else {
        return vec![];
    };
    let mut out = Vec::new();
    let mut left = 2000;
    for n in nodes.iter().filter(|n| n.kind == TEXT) {
        let [a, b, c, d] = n.rect;
        if a < x || c > u || b < y || d > v || c <= a || d <= b {
            continue;
        }
        let text = n.name.trim();
        if text.is_empty()
            || private_text(text)
            || sensitive(text)
            || session::denied(text, task)
            || session::blocked(text)
            || text.chars().any(char::is_control)
        {
            continue;
        }
        if left < text.len() || out.len() >= 32 {
            break;
        }
        out.push(text.to_owned());
        left -= text.len();
    }
    out
}

pub(super) enum Read {
    Pixels(Vec<String>),
    Retry(u64),
    Text(Vec<String>),
}
#[derive(Default)]
pub(super) struct Viewport {
    attempt: u8,
    owner: Option<isize>,
}
// A cold HTTPS document can easily outlive one compositor frame or
// the first 540 ms of composition probes. Never resubmit the address.
fn paint_delay(browser: bool, n: u8) -> Option<u64> {
    let wait: &[u64] = if browser {
        &[75, 155, 310, 385, 460, 550, 640]
    } else {
        &[75, 155, 310]
    };
    wait.get(n as usize).copied()
}
#[test]
fn slow_first_document_has_a_bounded_read_only_fallback() {
    assert_eq!((0..12).filter_map(|i| paint_delay(true, i)).sum::<u64>(), 2575);
    assert_eq!(paint_delay(false, 3), None);
    assert_eq!(paint_delay(true, 7), None);
}
impl Viewport {
    pub fn check(
        &mut self,
        watcher: &scene::Watcher,
        scene: &panorama::Scene,
        view: &panorama::View,
        task: &str,
        browser: bool,
        trace: bool,
    ) -> ResultOf<Read> {
        let window = scene.window;
        // A title change while a newly opened page is painting is expected.
        // No answer has been requested yet; the task guard pins physical input.
        if self.owner.is_some_and(|w| w != window) {
            return Err(STALE.into());
        }
        let snap = watcher.cached().filter(|f| f.window == window && f.valid());
        let bounds = view.bounds;
        // SAFETY: read-only query on the bound foreground window.
        let dpi = unsafe { windows::Win32::UI::HiDpi::GetDpiForWindow(probe::hwnd(window)) };
        let doc = snap.as_ref().and_then(|f| document(bounds, &f.nodes));
        let region = read_region(bounds, doc, browser, dpi);
        if !blank(region, scene.lightness().ok_or(STALE)?) {
            if trace && self.attempt > 0 {
                println!("qa_viewport=painted retry={}", self.attempt);
            }
            *self = Self::default();
            let rows = snap.as_ref().map(|f| excerpt(&f.nodes,bounds,task)).unwrap_or_default();
            return Ok(Read::Pixels(rows));
        }
        self.owner = Some(window);
        if let Some(delay) = paint_delay(browser, self.attempt) {
            self.attempt += 1;
            // First allow ordinary composition; then remove only our own
            // overlays for a bounded occlusion probe. Never change Chrome flags.
            if self.attempt == 2 {
                crate::overlay::hide();
                if browser && scene.current() {
                    use windows::Win32::Graphics::Gdi::{RedrawWindow, RDW_ALLCHILDREN, RDW_INVALIDATE};
                    // Ask the owner to repaint asynchronously. Never refresh, navigate
                    // or repeat an input operation, even on a stalled renderer.
                    unsafe {
                        let _ = RedrawWindow(Some(probe::hwnd(window)), None, None,
                            RDW_INVALIDATE | RDW_ALLCHILDREN);
                    }
                }
            }
            if trace {
                println!(
                    "qa_viewport=blank retry={} overlay_hidden={}",
                    self.attempt,
                    self.attempt >= 2
                );
            }
            return Ok(Read::Retry(delay));
        }
        let rows = watcher
            .read(450)
            .ok()
            .filter(|f| f.window == window && f.valid())
            .map(|f| excerpt(&f.nodes, bounds, task))
            .unwrap_or_default();
        if rows.is_empty() {
            if trace {
                println!("qa_viewport=unpainted");
            }
            return Err(BLANK.into());
        }
        if trace {
            println!("qa_viewport=uia rows={}", rows.len());
        }
        Ok(Read::Text(rows))
    }
}

pub(in crate::drive) fn proves(rows: &[String], reply: &str) -> bool {
    let normalized = |s: &str| s.split_whitespace().collect::<Vec<_>>().join(" ").to_lowercase();
    let s = normalized(reply);
    let text = normalized(&rows.join(" "));
    !s.is_empty()
        && text.match_indices(&s).any(|(at, part)| {
            let cuts_word = |a: Option<char>, b: Option<char>| {
                a.is_some_and(char::is_alphanumeric) && b.is_some_and(char::is_alphanumeric)
            };
            !cuts_word(text[..at].chars().next_back(), part.chars().next())
                && !cuts_word(part.chars().next_back(), text[at + part.len()..].chars().next())
        })
}
pub(super) fn confirm_text(
    rows: &[String],
    reply: &str,
    watcher: &scene::Watcher,
    view: &panorama::View,
    g: &scene::Guard,
    task: &str,
) -> bool {
    proves(rows, reply)
        && watcher.read(460).is_ok_and(|f| {
            f.window == g.window && f.valid() && g.valid() && excerpt(&f.nodes, view.bounds, task) == rows
        })
}

// Only a single, proven pencil gesture in a measured canvas may be rolled back.
// A missing delta, scattered aliasing or unknown undo scope cannot justify Ctrl+Z.
pub(super) struct Stroke {
    owner: isize,
    title: Vec<u16>,
    path: Vec<Point>,
    prior: Vec<u8>,
}
fn path_sample(path: &[Point], light: impl Fn(i32, i32) -> u8) -> Vec<u8> {
    path.iter()
        .map(|&(x, y)| {
            let mut z = 255;
            for i in x - 2..=x + 2 {
                for j in y - 2..=y + 2 {
                    z = z.min(light(i, j));
                }
            }
            z
        })
        .collect()
}
fn torn(before: &[u8], after: &[u8]) -> bool {
    if before.len() != after.len() || before.len() < 12 {
        return false;
    }
    let mut gap = 0;
    let mut longest = 0;
    let mut ink = 0;
    for (&old, &new) in before.iter().zip(after) {
        if old > 226 && new < 160 {
            ink += 1;
        }
        if old > 226 && new > 226 {
            gap += 1;
            longest = longest.max(gap);
        } else {
            gap = 0;
        }
    }
    ink >= 6 && longest >= 5
}
impl Stroke {
    pub fn begin(s: &panorama::Scene, path: &[Point]) -> ResultOf<Self> {
        Ok(Self {
            owner: s.window,
            title: browsing::caption(s.window),
            path: path.to_vec(),
            prior: path_sample(path, s.lightness().ok_or(STALE)?),
        })
    }
    pub fn owns(&self, s: &panorama::Scene) -> bool {
        // Saving status can add the standard unsaved marker on first stroke.
        fn doc(t: &[u16]) -> &[u16] {
            t.strip_prefix(&[42]).unwrap_or(t)
        }
        self.owner == s.window && doc(&self.title) == doc(&browsing::caption(s.window)) && s.current()
    }
    pub fn unobstructed(&self) -> bool {
        use windows::Win32::{
            Foundation::POINT,
            UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, WindowFromPoint},
        };
        // SAFETY: read-only hit tests. Never undo through another HWND or a popup.
        !self.title.is_empty()
            && self.path.iter().all(|&(x, y)| unsafe {
                GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT).0 as isize == self.owner
            })
            && crate::duplex::focused_edit(self.owner).is_none()
    }
    pub fn broken(&self, s: &panorama::Scene) -> ResultOf<bool> {
        Ok(torn(&self.prior, &path_sample(&self.path, s.lightness().ok_or(STALE)?)))
    }
    pub fn restored(&self, s: &panorama::Scene) -> ResultOf<bool> {
        let now = path_sample(&self.path, s.lightness().ok_or(STALE)?);
        Ok(now.iter().zip(&self.prior).all(|(a, b)| a.abs_diff(*b) <= 12))
    }
}

// Check the same control on a fresh tree. Caret or spinner pixels are not evidence.
enum Expected {
    Checked(bool),
    Expanded(bool),
    Slider(u64),
}
pub(super) struct ControlChange {
    owner: isize,
    id: Vec<i32>,
    kind: i32,
    expected: Expected,
}
impl ControlChange {
    pub fn receipt(&self) -> Option<&'static str> {
        Some(match self.expected {
            Expected::Checked(true) => "checked",
            Expected::Checked(false) => "unchecked",
            Expected::Expanded(true) => "expanded",
            Expected::Expanded(false) => "collapsed",
            Expected::Slider(_) => return None,
        })
    }
    pub fn would_reverse(&self, next: &Self) -> bool {
        self.owner==next.owner && self.kind==next.kind && self.id==next.id &&
        matches!((&self.expected,&next.expected),
            (Expected::Checked(a),Expected::Checked(b)) |
            (Expected::Expanded(a),Expected::Expanded(b)) if a!=b)
    }

    pub fn arm(ax: &Targets, a: &Value) -> Option<Self> {
        use crate::platform::uia::control as c;
        let action = a["action"].as_str()?;
        let key = a["value"].as_str().unwrap_or("");
        let expected = |n: &LiveControl| -> Option<Expected> {
            if n.runtime_id.is_empty() || action=="drag" && n.kind!=c::SLIDER { return None; }
            if a["op"]=="toggle" || n.kind==c::CHECK_BOX {
                if action=="press" && key!="space" {return None;}
                return Some(Expected::Checked(!n.toggle?));
            }
            match n.kind {
                c::BUTTON if n.toggle.is_none() && (action!="press" || matches!(key,"space"|"enter")) =>
                    Some(Expected::Expanded(!n.expanded?)),
                c::SLIDER if action=="drag" || action=="press" && matches!(key,"left"|"right"|"up"|"down"|"pageup"|"pagedown") =>
                    Some(Expected::Slider(n.range?)),
                _ => None,
            }
        };
        let key_target = match action {
            "ax" if key.is_empty() && a["op"]!="focus" => Some(ax.get(&a["id"]).ok()?),
            "click" | "press" | "drag" => None,
            _ => return None,
        };
        let (x,y) = if matches!(action,"click"|"drag") {ax.point(a,false).ok()?} else {(0,0)};
        let mut hits=ax.nodes.iter().filter(|n| {
            if let Some(target)=key_target {return std::ptr::eq(*n,target);}
            if action=="press" {return n.focus;}
            let [l,t,r,b]=n.rect;
            (l..r).contains(&x) && (t..b).contains(&y)
        }).filter_map(|n| Some((n,expected(n)?)));
        let (n,expected)=hits.next()?;
        if hits.next().is_some() {return None;}
        Some(Self{owner:ax.window,id:n.runtime_id.clone(),kind:n.kind,expected})
    }
    pub fn verified(&self, ax: &Targets) -> bool {
        if self.owner!=ax.window {return false;}
        let mut hits=ax.nodes.iter().filter(|n| n.runtime_id==self.id);
        let Some(n)=hits.next() else {return false;};
        hits.next().is_none() && n.kind==self.kind && match self.expected {
            Expected::Checked(value)=>n.toggle==Some(value),
            Expected::Expanded(value)=>n.expanded==Some(value),
            Expected::Slider(bits)=>n.range.is_some_and(|v| f64::from_bits(v)!=f64::from_bits(bits)),
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn control_change_requires_fresh_state_and_identity() {
        use crate::platform::uia::control as c;
        let mut ax=Targets{window:7,bounds:[0.,0.,800.,600.],nodes:vec![LiveControl{
            runtime_id:vec![21],rect:[10,10,100,100],focus:true,kind:c::BUTTON,
            expanded:Some(false),..Default::default()}]};
        let press=|key:&str| serde_json::json!({"action":"press","value":key});
        let drag=serde_json::json!({"action":"drag","x":50,"y":50,"x2":500,"y2":500});
        assert!(ControlChange::arm(&ax,&drag).is_none());
        let p=ControlChange::arm(&ax,&press("enter")).unwrap();
        assert!(!p.verified(&ax));
        ax.nodes[0].expanded=Some(true);
        assert!(p.verified(&ax));
        assert_eq!(p.receipt(),Some("expanded"));
        let reverse=ControlChange::arm(&ax,&press("enter")).unwrap();
        assert!(p.would_reverse(&reverse));
        assert!(!p.would_reverse(&p));
        ax.nodes[0].kind=c::SLIDER;
        ax.nodes[0].range=Some(2f64.to_bits());
        let slider=ControlChange::arm(&ax,&press("right")).unwrap();
        assert!(!slider.verified(&ax));
        ax.nodes[0].range=Some(3f64.to_bits());
        assert!(slider.verified(&ax));
        ax.nodes[0].runtime_id=vec![22];
        assert!(!slider.verified(&ax));
    }
    #[test]
    fn browser_infobar_is_not_document_evidence() {
        let bounds = [-1297, 0, 0, 1108];
        let sample = |_: i32, y: i32| if (174..185).contains(&y) { 205 } else { 255 };
        assert!(!blank([-1297, 160, 0, 1108], sample));
        for doc in [None, Some(bounds), Some([-1297, 110, 0, 1108])] {
            let region = read_region(bounds, doc, true, 120);
            assert!(blank(region, sample));
            assert!(!blank(region, |x,y| if (221..242).contains(&y) && x < -900 { 45 } else { sample(x,y) }));
        }
        assert_eq!(read_region(bounds, Some(bounds), false, 120), bounds);
    }
    #[test]
    fn flat_document_excludes_browser_chrome_but_accepts_short_pre() {
        let area = [-1200, 150, -10, 810];
        for bg in [0, 117, 255] {
            assert!(blank(area, |_, y| if y < 150 { 63 } else { bg }));
        }
        assert!(!blank(area, |x, y| if y < 168 && x < -1050 && x % 3 == 0 {
            15
        } else {
            255
        }));
    }
    #[test]
    fn only_in_document_text_can_prove_an_answer() {
        let mut n = LiveControl {
            kind: DOCUMENT,
            rect: [0, 100, 900, 800],
            ..Default::default()
        };
        let mut nodes = vec![n.clone()];
        n.kind = TEXT;
        n.rect = [10, 44, 430, 70];
        n.name = "Window title".into();
        nodes.push(n.clone());
        n.rect = [10, 170, 430, 188];
        n.name = "Current Document".into();
        nodes.push(n);
        let rows = excerpt(&nodes, [0, 0, 900, 800], "Read the heading");
        assert!(proves(&rows, "current document"));
        assert!(!proves(&rows, "window title"));
        assert!(!proves(&rows, ""));
        assert!(!proves(&["June 1997".into()], "199"));
    }
    #[test]
    fn toggle_proof_is_bound_to_control_state_and_owner() {
        let mut ax = Targets {
            window: 1,
            bounds: [0., 0., 800., 600.],
            nodes: vec![LiveControl {
                runtime_id: vec![42],
                toggle: Some(false),
                ..Default::default()
            }],
        };
        let click = serde_json::json!({"action":"click","x":500,"y":500});
        ax.nodes[0].rect = [380,280,420,320];
        ax.nodes[0].kind = crate::platform::uia::control::BUTTON;
        assert!(ControlChange::arm(&ax, &click).is_none());
        ax.nodes[0].kind = crate::platform::uia::control::CHECK_BOX;
        let p = ControlChange::arm(&ax, &click).unwrap();
        assert!(!p.verified(&ax));
        ax.nodes[0].toggle = Some(true);
        assert!(p.verified(&ax));
        let reverse=ControlChange::arm(&ax,&click).unwrap();
        assert!(p.would_reverse(&reverse));
        ax.window = 2;
        assert!(!p.would_reverse(&ControlChange::arm(&ax,&click).unwrap()));
        assert!(!p.verified(&ax));
    }

    #[test]
    fn undo_requires_new_ink_and_a_continuous_break() {
        let before = [255; 24];
        assert!(!torn(&before, &before));
        let mut after = [0; 24];
        for i in (0..24).step_by(3) {
            after[i] = 255;
        }
        assert!(!torn(&before, &after));
        after[12..18].fill(255);
        assert!(torn(&before, &after));
        assert!(!torn(&[0; 24], &after));
    }
}

pub(super) fn input_failure(error: &str, foreground: bool) -> &'static str {
    let e = error.to_lowercase();
    if !foreground {
        "focus_lost"
    } else if e.contains("release shift, ctrl") || e.contains("modifier") || e.contains("модификатор") {
        "modifier"
    } else if e.contains("bounds") || e.contains("границ") {
        "bounds"
    } else if e.contains("элемент изменились") {
        "occlusion"
    } else {
        "input_failed"
    }
}
