//! Task-local visual delta & secret-sanitized action feedback.
use super::*;
use crate::platform::uia::control::EDIT;

fn safe(n: &LiveControl, task: &str) -> bool {
    !private_text(&n.name) && !sensitive(&n.name) && !session::denied(&n.name, task)
}

pub(super) fn focused(m: &LiveControl, n: &LiveControl, task: &str) -> bool {
    if !m.focus || m.kind != EDIT || n.kind != EDIT || !safe(m, task) || !safe(n, task) {
        return false;
    }
    let area = |[l, t, r, b]: [i32; 4]| {
        i64::from(r.saturating_sub(l).max(0)) * i64::from(b.saturating_sub(t).max(0))
    };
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
    let redact = private || kind == "open_path" || (kind == "open_url" && destination(a).is_err()) || v.len() > 512;
    if edit && !private && a.get("effect").is_none() {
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

pub(super) struct Before {
    owner: isize,
    area: Option<[i32; 4]>,
    gray: Vec<u8>,
    local_area: Option<[i32; 4]>,
    local_gray: Vec<u8>,
}

fn changed(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).filter(|(x, y)| x.abs_diff(**y) > 32).take(8).count() >= 8
}

fn changed_local(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).filter(|(x, y)| x.abs_diff(**y) > 14).take(12).count() >= 12
}

impl Before {
    pub fn sample(scene: &mut panorama::Scene, ax: &Targets, step: &Value) -> ResultOf<Option<Self>> {
        let mut local_area = None;
        let area = match step["action"].as_str() {
            Some("drag") => {
                let (x, y) = ax.point(step, false)?;
                let (u, v) = ax.point(step, true)?;
                Some([x.min(u) - 3, y.min(v) - 3, x.max(u) + 4, y.max(v) + 4])
            }
            Some("stroke") => {
                if let Some(arr) = step["points"].as_array()
                    && arr.len() >= 4
                {
                    let mut pts = Vec::new();
                    for pair in arr.chunks_exact(2) {
                        if let Ok(p) = ax.point(&json!({"x": pair[0], "y": pair[1]}), false) {
                            pts.push(p);
                        }
                    }
                    pts.first().map(|&(x, y)| {
                        let [l, t, r, b] = pts.iter().fold([x, y, x, y], |[l, t, r, b], &(u, v)| {
                            [l.min(u), t.min(v), r.max(u), b.max(v)]
                        });
                        [l - 4, t - 4, r + 5, b + 5]
                    })
                } else {
                    None
                }
            }
            Some("click" | "double_click" | "right_click") => {
                if let Ok((x, y)) = ax.point(step, false) {
                    local_area = Some([x - 28, y - 28, x + 28, y + 28]);
                }
                None
            }
            Some("type" | "ax" | "press") => None,
            _ => return Ok(None),
        };
        let local_gray = match local_area {
            Some(r) => scene.grayscale(Some(r))?,
            None => Vec::new(),
        };
        Ok(Some(Self {
            owner: scene.window,
            area,
            gray: scene.grayscale(area)?,
            local_area,
            local_gray,
        }))
    }

    pub fn observe(
        self,
        scene: &mut panorama::Scene,
        history: &mut [Value],
        trace: bool,
        index: usize,
    ) -> ResultOf<bool> {
        let delta = if self.owner != scene.window {
            self.area.is_none()
        } else {
            changed(&self.gray, &scene.grayscale(self.area)?)
                || (self.local_area.is_some()
                    && changed_local(&self.local_gray, &scene.grayscale(self.local_area)?))
        };
        for a in history.iter_mut() {
            if a["_pending"] != index {
                continue;
            }
            if let Some(o) = a.as_object_mut() {
                o.remove("_pending");
            }
            let kind = a["action"].as_str().unwrap_or_default().to_owned();
            if trace {
                println!("delta={kind} changed={delta}");
            }
            let effect = if delta {
                if matches!(kind.as_str(), "click" | "double_click" | "drag") {
                    format!("{kind} changed the view. Check the requested outcome.")
                } else {
                    "Visible change detected.".to_owned()
                }
            } else if matches!(kind.as_str(), "click" | "double_click" | "right_click" | "drag") {
                format!(
                    "No visible change on screen after {kind}. Coordinates x,y,x2,y2 are normalized 0..1000 (use the 200/400/600/800 ruler and red + marker), NOT raw pixels."
                )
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
    fn history_preserves_only_non_secret_edits() {
        for url in [
            "https://site/a?b",
            "https://site/a#tab",
            "https://name@site/a",
            "https://site/token=secret",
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
            assert!(a.to_string().contains("5 chars") && a["value"] == "поиск");
            let mut a = action(kind, "demo");
            sanitize(&mut a, Some(&LiveControl { name: "Password".into(), ..Default::default() }), "");
            assert_eq!(a["value"], "[private]");
            assert!(a.get("effect").is_none());
        }
    }

    #[test]
    fn edit_identity_can_refresh() {
        let n = LiveControl { rect: [10, 10, 200, 35], kind: EDIT, ..Default::default() };
        let mut m = LiveControl { focus: true, rect: [11, 10, 205, 35], runtime_id: vec![42], ..n.clone() };
        assert!(focused(&m, &n, ""));
        m.name = "Пароль".into();
        assert!(!focused(&m, &n, ""));
        m.name.clear();
        m.rect = [10, 34, 200, 55];
        assert!(!focused(&m, &n, ""));
    }
}
