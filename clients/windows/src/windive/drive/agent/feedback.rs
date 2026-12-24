//! Task-local feedback. Keep non-sensitive edits in memory. Exclude protected values and raw errors.
use super::*;
use crate::platform::uia::control::EDIT;
use std::collections::BTreeMap;

#[derive(Default)]
pub(super) struct Views {
    opened: BTreeMap<&'static str, u8>,
}
impl Views {
    pub fn repeat(&self, key: &'static str, task: &str) -> bool {
        let Some(&count) = self.opened.get(key) else { return false };
        if count >= 3 { return true; }
        let task = task.to_lowercase().replace('ё', "е");
        let words: Vec<_> = task.split(|c: char| !c.is_alphanumeric() && !matches!(c, '\'' | '’'))
            .filter(|w| !w.is_empty()).collect();
        let tabs = key == "ctrl+t";
        let mut limit = 1;
        for (i, &word) in words.iter().enumerate() {
            let relevant = if tabs { matches!(word, "вкладки" | "вкладок" | "tabs") }
                else { matches!(word, "окна" | "окон" | "windows") };
            if !relevant { continue; }
            let mut prefix = &words[..i];
            if matches!(prefix.last().copied(), Some("новые" | "новых" | "пустые" | "пустых" | "new" | "blank")) {
                prefix = &prefix[..prefix.len() - 1];
            }
            if prefix.iter().rev().take(4).any(|w| matches!(*w, "не" | "без" | "not" | "never" | "don't" | "don’t")) {
                continue;
            }
            limit = match prefix.last().copied() {
                Some("три" | "3" | "three") if tabs => 3,
                Some("два" | "две" | "2" | "two" | "несколько" | "multiple") => 2,
                _ => continue,
            };
            break;
        }
        let noun = if tabs { ["вкладку", "tab"] } else { ["окно", "window"] };
        if limit == 1 && words.iter().enumerate().any(|(i, w)| noun.contains(w) &&
            matches!(&words[i+1..], ["и" | "затем", "еще", "одну" | "одно", ..] | ["and", "another", ..])) {
            limit = 2;
        }
        count >= limit
    }
    pub fn commit(&mut self, key: &'static str) {
        let count = self.opened.entry(key).or_default();
        *count = count.saturating_add(1);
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
    let redact=private || kind == "open_path" || (kind == "open_url" && destination(a).is_err()) || v.len() > 512;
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
    let (mut boxes, mut rounded, mut roof, mut walls) = (false, false, false, false);
    for word in s.split(|c:char| !c.is_alphanumeric() && !matches!(c, '\'' | '’')).filter(|w| !w.is_empty()) {
        if matches!(word, "как" | "почему" | "how" | "why" | "можно" | "explain" | "объясни") && !draw {
            return 0;
        }
        if !matches!(previous, "не" | "без" | "not" | "never" | "don't" | "don’t" | "without" | "no") {
            draw |= matches!(word, "нарисуй" | "нарисуйте" | "начерти" | "изобрази" | "draw" | "sketch");
            drags += usize::from(word == "drag");
            boxes |= word.starts_with("квадрат") || word.starts_with("прямоугол")
                || matches!(word, "square" | "squares" | "rectangle" | "rectangles");
            rounded |= word.starts_with("окружност") || word.starts_with("эллипс")
                || matches!(word, "круг" | "круга" | "круги" | "кругов" | "кругом" | "круге" | "кругу"
                    | "кружок" | "circle" | "circles" | "ellipse" | "ellipses");
            roof |= word.starts_with("крыш") || word == "roof";
            walls |= word.starts_with("стен") || matches!(word, "дом" | "домик" | "дома" | "house" | "wall" | "walls");
        }
        previous = word;
    }
    if !draw { return 0; }
    drags.max(usize::from(boxes)+usize::from(rounded)).max(if roof && walls {3} else {1})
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
    local_area: Option<[i32; 4]>,
    local_gray: Vec<u8>,
    ink: Vec<Point>,
}
fn changed(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).filter(|(x, y)| x.abs_diff(**y) > 32).take(8).count() >= 8
}
fn changed_local(a: &[u8], b: &[u8]) -> bool {
    a.len() == b.len() && a.iter().zip(b).filter(|(x, y)| x.abs_diff(**y) > 14).take(12).count() >= 12
}
// A consecutive missing run means something different from scattered
// antialiasing misses. Never credit pixels without a change in this ROI.
fn ink_proof(path:&[Point], light:impl Fn(i32,i32)->u8)->(usize,usize,bool){
    let (mut hit,mut gap,mut longest)=(0usize,0usize,0usize);
    for &(x,y) in path {
        if (x-2..=x+2).any(|u|(y-2..=y+2).any(|v|light(u,v)<213)){
            hit+=1;
            gap=0;
        } else {
            gap+=1;
            longest=longest.max(gap);
        }
    }
    (hit,longest,!path.is_empty() && hit*4>=path.len()*3 && longest<4)
}

#[test]
fn ink_verification_distinguishes_a_break_from_scattered_misses(){
    let points=(0..20).map(|x|(x*8,8)).collect::<Vec<_>>();
    assert!(ink_proof(&points,|x,_| if (x+2)/8%5==2{255}else{0}).2);
    assert_eq!(ink_proof(&points,|x,_| if (40..72).contains(&(x+2)){255}else{0}),(16,4,false));
    assert!(!ink_proof(&points,|_,_|255).2);
}

impl Before {
    pub fn sample_ink(scene:&mut panorama::Scene,path:&[Point])->ResultOf<Option<Self>>{
        let &(x,y)=path.first().ok_or(STALE)?;
        let bounds=path.iter().fold([x,y,x,y],|[l,t,r,b],&(u,v)|[l.min(u),t.min(v),r.max(u),b.max(v)]);
        let area=Some([bounds[0]-3,bounds[1]-3,bounds[2]+4,bounds[3]+4]);
        Ok(Some(Self{owner:scene.window,area,gray:scene.grayscale(area)?,local_area:None,local_gray:Vec::new(),ink:path.to_vec()}))
    }
    pub fn sample(scene: &mut panorama::Scene, ax: &Targets, step: &Value) -> ResultOf<Option<Self>> {
        let mut local_area = None;
        let area = match step["action"].as_str() {
            Some("drag") => {
                let (x, y) = ax.point(step, false)?;
                let (u, v) = ax.point(step, true)?;
                Some([x.min(u) - 3, y.min(v) - 3, x.max(u) + 4, y.max(v) + 4])
            }
            Some("click" | "double_click") => {
                if let Ok((x, y)) = ax.point(step, false) {
                    local_area = Some([x - 28, y - 28, x + 28, y + 28]);
                }
                None
            }
            Some("type") => None,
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
            ink: Vec::new(),
        }))
    }
    pub fn awaiting_change(&self, scene:&mut panorama::Scene) -> ResultOf<bool> {
        if self.owner != scene.window {return Ok(false);}
        let global_hit = changed(&self.gray, &scene.grayscale(self.area)?);
        let local_hit = self.local_area.is_some()
            && changed_local(&self.local_gray, &scene.grayscale(self.local_area)?);
        if !global_hit && !local_hit {return Ok(true);}
        // WGC may deliver a partially drawn stroke: a delta in the first
        // few pixels alone does not prove Paint has presented the mouse-up.
        Ok(!self.ink.is_empty() && !ink_proof(&self.ink,scene.lightness().ok_or(STALE)?).2)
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
            if kind == "drag" {
                if !self.ink.is_empty() {
                    let (hits,gap,proved)=ink_proof(&self.ink,scene.lightness().ok_or(STALE)?);
                    if trace {
                        let miss=match gap {0=>"none",1..=3=>"scattered",_=>"continuous"};
                        println!("sent_points={} hit_ratio={hits}/{} longest_gap={gap} misses={miss} changed={delta}",self.ink.len(),self.ink.len());
                    }
                    a["_ink_proved"]=json!(if delta {Some(proved)} else {None});
                }
                canvas.drag(delta);
            }
            if trace {
                println!("delta={kind} changed={delta}");
            }
            let effect = if delta {
                if matches!(kind.as_str(), "click" | "double_click" | "drag") {
                    format!(
                        "Executed {kind} and visible change detected on screen. If this satisfied the user's goal, return done now; do not look for the pre-action state."
                    )
                } else {
                    "Visible change detected.".to_owned()
                }
            } else if matches!(kind.as_str(), "click" | "double_click" | "right_click" | "drag") {
                format!(
                    "No visible change on screen after {kind}. Coordinates x,y,x2,y2 are normalized 0..1000 (use the 200/400/600/800 ruler on the image), NOT raw pixels."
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
    fn explicit_tabs_are_bounded_and_do_not_authorize_windows() {
        for (task, allowed) in [
            ("Открой три новые вкладки", 3),
            ("Создай 3 вкладки", 3),
            ("Open three new tabs", 3),
            ("Открой две новые вкладки", 2),
            ("Open multiple tabs", 2),
            ("Открой вкладку и ещё одну", 2),
            ("Открой 23 вкладки", 1),
            ("Не открывай три вкладки", 1),
            ("Открой два окна", 1),
            ("Открой новую вкладку", 1),
        ] {
            let mut views = Views::default();
            for _ in 0..allowed {
                assert!(!views.repeat("ctrl+t", task), "{task}");
                views.commit("ctrl+t");
            }
            assert!(views.repeat("ctrl+t", task), "{task}");
        }
        let mut views = Views::default();
        views.commit("ctrl+n");
        assert!(views.repeat("ctrl+n", "Открой три новые вкладки"));
    }
    #[test]
    fn strokes_count_shapes_not_prepositions() {
        for task in ["Нарисуй квадрат вокруг текста", "Нарисуй квадрат без круга",
            "Нарисуй прямоугольник в центре, вокруг пусто", "Draw a square without circles"] {
            assert_eq!(requested_strokes(task), 1, "{task}");
        }
        assert_eq!(requested_strokes("Нарисуй квадрат вокруг круга"), 2);
        assert_eq!(requested_strokes("Нарисуй домик с крышей"), 3);
    }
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
            assert!(a.to_string().contains("5 chars") && a["value"]=="поиск");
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
        assert!(!changed(&[255; 100], &[0; 99]));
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
