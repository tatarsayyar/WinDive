//! Task-local feedback. Never propagate verbatim edits, parse errors or UIA values.
use super::*;
use freefall_windows::uia::control::EDIT;
use std::collections::BTreeSet;

#[derive(Default)]
pub(super) struct Views {
    opened_views: BTreeSet<&'static str>,
    extra: BTreeSet<&'static str>,
}
impl Views {
    pub fn repeat(&self, key: &'static str, task: &str) -> bool {
        if !self.opened_views.contains(key) {
            return false;
        }
        let task = task.to_lowercase().replace('ё', "е");
        let plural = [
            "несколько окон",
            "несколько вкладок",
            "два окна",
            "две вкладки",
            " и еще од",
            "затем еще од",
            "two windows",
            "two tabs",
            "and another",
            "multiple tabs",
            "multiple windows",
        ]
        .iter()
        .any(|s| task.contains(s));
        !plural || self.extra.contains(key)
    }
    pub fn commit(&mut self, key: &'static str) {
        if !self.opened_views.insert(key) {
            self.extra.insert(key);
        }
    }
}

fn safe(n: &LiveControl, task: &str) -> bool {
    !private_text(&n.name) && !sensitive(&n.name) && !session::denied(&n.name, task)
}

pub(super) fn focused(m: &LiveControl, n: &LiveControl, task: &str) -> bool {
    if !m.focus || m.kind != EDIT || n.kind != EDIT || !safe(m, task) || !safe(n, task) {
        return false;
    }
    // Require most of both fields to overlap. Touching borders and nested controls are not witnesses.
    let area = |[l, t, r, b]: [i32; 4]| i64::from(r.saturating_sub(l).max(0)) * i64::from(b.saturating_sub(t).max(0));
    let [l, t, r, b] = m.rect;
    let [x, y, u, v] = n.rect;
    let common = area([l.max(x), t.max(y), r.min(u), b.min(v)]);
    m.same(n) || common > area(m.rect).max(area(n.rect)) / 2
}

pub(super) fn sanitize(a: &mut Value, field: Option<&LiveControl>, task: &str) {
    let v = a["value"].as_str().unwrap_or_default();
    let kind = a["action"].as_str().unwrap_or_default();
    let edit = kind == "type" || (kind == "ax" && !v.is_empty());
    let private = private_text(v)
        || sensitive(v)
        || field.is_some_and(|n| !safe(n, task))
        || (v.contains("://") && (v.contains(['?', '#', '@', '%']) || v.split('/').any(|p| private_text(p))));
    let redact=edit || private || kind == "open_path" || (kind == "open_url" && destination(a).is_err()) || v.len() > 512;
    if edit && !private {
        let target = a["id"].as_str().unwrap_or("focused control");
        a["effect"] = json!(format!(
            "Entered non-secret text ({} chars) into '{}'; do not retype unless changing.",
            v.chars().count(),
            target
        ));
    }
    if redact {
        a["value"] = json!("[private]");
    }
}

pub(super) fn note(history: &mut Vec<Value>, action: &str, effect: &str) {
    if history.len() >= 20 {
        history.remove(0);
    }
    history.push(json!({"action":action,"effect":effect}));
}

#[derive(Default)]
pub(super) struct Replay(pub bool);
impl Replay {
    pub fn blocked(&mut self, history: &mut Vec<Value>) -> ResultOf<()> {
        if self.0 {
            return Err("Резервная модель повторила выполненный шаг. Повтор отменён.".into());
        }
        self.0 = true;
        note(
            history,
            "duplicate_blocked",
            "That action was already executed. Inspect the screen and verify or finish.",
        );
        Ok(())
    }
}

// Count visible strokes only on explicit drawing requests. A question about
// a canvas, tool, or existing drawing must never encourage an input action.
pub(super) fn requested_strokes(task: &str) -> usize {
    let s = task.to_lowercase();
    let mut previous = "";
    let mut draw = false;
    let mut drags = 0;
    for word in s.split(|c:char| !c.is_alphanumeric() && !matches!(c, '\'' | '’')).filter(|w| !w.is_empty()) {
        if matches!(word, "как" | "почему" | "how" | "why" | "можно" | "explain" | "объясни") && !draw {
            return 0;
        }
        if !matches!(previous, "не" | "not" | "never" | "don't" | "don’t") {
            draw |= matches!(word, "нарисуй" | "нарисуйте" | "начерти" | "изобрази" | "draw" | "sketch");
            drags += usize::from(word == "drag");
        }
        previous = word;
    }
    if draw { drags.max(1) } else { 0 }
}

#[derive(Default)]
pub(super) struct Canvas {
    strokes: usize,
    blank: bool,
    warned: bool,
}
impl Canvas {
    pub fn witnessed(&self, required: usize) -> bool {
        required > 0 && !self.blank && self.strokes >= required
    }
    pub fn missing(&self, required: usize) -> bool {
        !self.blank && self.strokes < required
    }

    pub fn drag(&mut self, changed: bool) {
        self.strokes += usize::from(changed);
        self.blank = !changed;
        if changed {
            self.warned = false;
        }
    }
    pub fn retry(&mut self, history: &mut Vec<Value>) -> ResultOf<bool> {
        if !self.blank {
            return Ok(false);
        }
        if self.warned {
            return Err("После перетаскивания изменений на холсте не видно.".into());
        }
        self.warned = true;
        note(
            history,
            "verify",
            "No visible change detected on canvas after drag. Verify target or retry differently before done.",
        );
        Ok(true)
    }
}

pub(super) struct Before {
    owner: isize,
    area: Option<[i32; 4]>,
    gray: Vec<u8>,
}
fn changed(a: &[u8], b: &[u8]) -> bool {
    a.len() != b.len() || a.iter().zip(b).filter(|(x, y)| x.abs_diff(**y) > 32).take(8).count() >= 8
}
impl Before {
    pub fn sample(scene: &mut panorama::Scene, ax: &Targets, step: &Value) -> ResultOf<Option<Self>> {
        let area = match step["action"].as_str() {
            Some("drag") => {
                let (x, y) = ax.point(step, false)?;
                let (u, v) = ax.point(step, true)?;
                Some([x.min(u) - 3, y.min(v) - 3, x.max(u) + 4, y.max(v) + 4])
            }
            Some("click" | "double_click" | "type") => None,
            Some("ax") if step["value"].as_str().is_some_and(|s| !s.is_empty()) => None,
            Some("press")
                if step["value"]
                    .as_str()
                    .is_some_and(|s| s.eq_ignore_ascii_case("enter") || s.eq_ignore_ascii_case("return")) =>
            {
                None
            }
            _ => return Ok(None),
        };
        Ok(Some(Self {
            owner: scene.window,
            area,
            gray: scene.grayscale(area)?,
        }))
    }
    pub fn observe(
        self,
        scene: &mut panorama::Scene,
        history: &mut [Value],
        canvas: &mut Canvas,
        trace: bool,
        index: usize,
    ) -> ResultOf<bool> {
        let delta = if self.owner != scene.window {
            self.area.is_none()
        } else {
            changed(&self.gray, &scene.grayscale(self.area)?)
        };
        for a in history.iter_mut() {
            if a["_pending"] != index {
                continue;
            }
            if let Some(o) = a.as_object_mut() {
                o.remove("_pending");
            }
            let kind = a["action"].as_str().unwrap_or_default();
            if kind == "drag" {
                canvas.drag(delta);
            }
            if trace {
                println!("delta={kind} changed={delta}");
            }
            let effect = if delta {
                "Visible change detected.".to_owned()
            } else {
                format!("No visible change on screen after {kind}.")
            };
            let prefix = a["effect"].as_str().unwrap_or_default();
            a["effect"] = json!(format!("{prefix} {effect}").trim());
        }
        Ok(delta)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn views_survive_unrelated_steps() {
        let mut views = Views::default();
        for key in ["ctrl+n", "enter", "ctrl+t", "ctrl+l"] {
            if let Some(k) = new_view_key(&action("press", key)) {
                views.commit(k);
            }
        }
        assert!(views.repeat("ctrl+n", "открой ещё одно окно"));
        assert!(views.repeat("ctrl+t", "поиск"));
        assert!(!views.repeat("ctrl+n", "открой окно и ещё одно"));
        views.commit("ctrl+n");
        assert!(views.repeat("ctrl+n", "несколько окон"));
    }
    #[test]
    fn history_has_no_raw_edits() {
        for url in [
            "https://site/a?b",
            "https://site/a#tab",
            "https://name@site/a",
            "https://site/token",
        ] {
            let mut a = action("open_url", url);
            sanitize(&mut a, None, "");
            assert_eq!(a["value"], "[private]");
        }
        let mut a = action("open_url", "https://en.wikipedia.org/wiki/Ada_Lovelace");
        sanitize(&mut a, None, "");
        assert_eq!(a["value"], "https://en.wikipedia.org/wiki/Ada_Lovelace");
        for kind in ["ax", "type"] {
            let mut a = action(kind, "поиск");
            sanitize(&mut a, None, "");
            assert!(a.to_string().contains("5 chars") && !a.to_string().contains("поиск"));
            let mut a = action(kind, "demo");
            sanitize(
                &mut a,
                Some(&LiveControl {
                    name: "Password".into(),
                    ..Default::default()
                }),
                "",
            );
            assert_eq!(a["value"], "[private]");
            assert!(a.get("effect").is_none());
        }
    }
    #[test]
    fn clicking_tools_is_not_drawing() {
        for q in ["Как нарисовать круг?", "How do I draw circles?", "не нарисуй", "Where is the drag tool?"] {
            assert_eq!(requested_strokes(q), 0);
        }
        let n = requested_strokes("Нарисуй две фигуры: click, drag, click, drag");
        assert_eq!(n, 2);
        let mut c = Canvas::default();
        assert!(c.missing(requested_strokes("Draw a rectangle")));
        c.drag(true);
        assert!(c.missing(n));
        c.drag(true);
        assert!(!c.missing(n));
        assert!(c.witnessed(n));
        assert!(!c.witnessed(0));
        c.drag(false);
        assert!(!c.witnessed(n));
    }
    #[test]
    fn blank_drag_requires_proof() {
        assert!(!changed(&[255; 100], &[250; 100]));
        assert!(changed(&[255; 100], &[0; 100]));
        let mut c = Canvas::default();
        let mut h = vec![];
        c.drag(false);
        assert_eq!(c.retry(&mut h), Ok(true));
        c.drag(false);
        assert!(c.retry(&mut h).is_err());
        c.drag(true);
        assert_eq!(c.retry(&mut h), Ok(false));
    }
    #[test]
    fn allow_one_recovery_per_commit() {
        let mut r = Replay::default();
        let mut h = vec![];
        r.blocked(&mut h).unwrap();
        assert_eq!(h[0]["action"], "duplicate_blocked");
        assert!(r.blocked(&mut h).is_err());
        r.0 = false;
        r.blocked(&mut h).unwrap();
    }
    #[test]
    fn edit_identity_can_refresh() {
        let n = LiveControl {
            rect: [10, 10, 200, 35],
            kind: EDIT,
            ..Default::default()
        };
        let mut m = LiveControl {
            focus: true,
            rect: [11, 10, 205, 35],
            runtime_id: vec![42],
            ..n.clone()
        };
        assert!(focused(&m, &n, ""));
        m.name = "Пароль".into();
        assert!(!focused(&m, &n, ""));
        m.name.clear();
        m.rect = [10, 34, 200, 55];
        assert!(!focused(&m, &n, ""));
    }
}
