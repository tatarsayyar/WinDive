//! A plan is bound to one display, one foreground owner and one UIA snapshot.
//! Only completed steps survive a recapture. No element handle crosses threads.
pub(crate) mod live;
pub(crate) mod prefetch;
mod feedback;
pub(super) mod browsing;
mod scroll;
pub(super) mod qa;
use super::*;
use crate::{navigator, panorama, scene};
use crate::platform::win::{ax::LiveControl, probe};
use std::time::Instant;
use windows::{
    Win32::{
        System::Com::CoTaskMemFree,
        UI::{
            Shell::{FOLDERID_Downloads, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellExecuteW},
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    },
    core::{PCWSTR, w},
};

fn trace_step(entry: &Value) {
    if std::env::var_os("WINDIVE_TRACE_STEPS").is_none() {
        return;
    }
    let Some(local) = std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
    else {
        return;
    };
    let dir = local.join("WinDive");
    if std::fs::create_dir_all(&dir).is_ok()
        && let Ok(mut f) = std::fs::OpenOptions::new().create(true).append(true).open(dir.join("trace-steps.jsonl"))
    {
        use std::io::Write;
        let mut metadata=entry.clone();
        if let Some(row)=metadata.as_object_mut() {
            row.retain(|k,_|matches!(k.as_str(),"event"|"turn"|"t_ms"|"slot"|"ui"|"stagnant"|"no_delta"|"steps"|"last_note"|"invalid_plan"));
        }
        let _ = writeln!(f, "{metadata}");
    }
}

fn summarize_steps(steps: &[Value]) -> Vec<Value> {
    steps
        .iter()
        .map(|s| {
            let mut o = serde_json::Map::new();
            for k in ["action", "x", "y", "x2", "y2", "id", "op", "finish", "hwnd", "exe"] {
                if let Some(v) = s.get(k) {
                    o.insert(k.into(), v.clone());
                }
            }
            Value::Object(o)
        })
        .collect()
}

const STALE: &str = "Цель устарела. Проверяю экран заново.";
const BLOCKED: &str = "Опасное действие остановлено. Подтвердите его самостоятельно.";
type ResultOf<T> = Result<T, String>;
type Point = (i32, i32);

struct Transition {
    window:isize,
    hash:[u8;32],
    limit:u64,
    started:Instant,
}
impl Transition {
    fn new(window:isize,hash:[u8;32],limit:u64)->Self {
        Self{window,hash,limit,started:Instant::now()}
    }
    fn pending(&self,window:isize,hash:[u8;32],elapsed:u64)->bool {
        self.window==window && self.hash==hash && elapsed<self.limit
    }
}
#[test]
fn polling_ends_on_change_or_timeout() {
    let p=Transition::new(2,[1;32],95);
    assert!(p.pending(2,[1;32],16));
    assert!(!p.pending(2,[2;32],16));
    assert!(!p.pending(3,[1;32],16));
    assert!(!p.pending(2,[1;32],95));
}

fn address_field(n:&LiveControl, task:&str, url:&str, browser:&str, top:i32)->bool {
    feedback::focused(n,n,task) && address_candidate(n,task,url,browser,top)
}
// A candidate can be focused via UIA, but never authorizes typing by itself.
fn address_candidate(n:&LiveControl, task:&str, url:&str, browser:&str, top:i32)->bool {
    if !crate::apps::is_browser_exe(browser)
        || n.kind!=crate::platform::uia::control::EDIT || !n.enabled
        || private_text(&n.name) || sensitive(&n.name) || session::denied(&n.name,task)
        || !url.starts_with("https://") && !url.starts_with("http://")
        || private_text(url) || url.contains('@') || url.chars().any(char::is_whitespace) {return false;}
    let name=n.name.trim().to_lowercase();
    let offset=n.rect[1]-top;
    (0..=200).contains(&offset) && (matches!(name.as_str(),"address and search bar"|"адресная строка"|"адресная строка и строка поиска"|"адресная и поисковая строка"|"search or enter address"|"адресная строка и поиск")
        || name=="url" && (offset<90 || n.id.to_lowercase().contains("urlbar")))
}
#[test]
fn replace_only_a_focused_browser_address() {
    let mut n=LiveControl{enabled:true,focus:true,name:"Address and search bar".into(),rect:[90,40,950,80],
        kind:crate::platform::uia::control::EDIT,..Default::default()};
    let url="https://en.wikipedia.org";
    assert!(address_field(&n,"",url,"chrome.exe",0));
    assert!(!address_field(&n,"",url,"notepad.exe",0));
    assert!(!address_field(&n,"","some text","chrome.exe",0));
    for s in ["Search Wikipedia","Password","Пароль","Комментарий"] {
        n.name=s.into();
        assert!(!address_field(&n,"",url,"chrome.exe",0));
    }
    n.name="Адресная строка".into();
    assert!(address_field(&n,"",url,"chrome.exe",0));
    n.name="Адресная и поисковая строка".into();
    assert!(address_field(&n,"",url,"chrome.exe",0));
    n.focus=false;
    assert!(address_candidate(&n,"",url,"chrome.exe",0));
    assert!(!address_candidate(&n,"",url,"chrome.exe",-300));
    assert!(!address_field(&n,"",url,"chrome.exe",0));
}

// A new window or tab changes the screenshot even when the same shortcut
// is being replayed. Track the effect across observations of this task.
fn outside_quotes(request: &str) -> String {
    let mut out = String::with_capacity(request.len());
    let (mut dq, mut guil) = (false, false);
    for ch in request.chars() {
        match ch {
            '"' if !guil => dq = !dq,
            '«' if !dq => guil = true,
            '»' if !dq => guil = false,
            _ if !dq && !guil => out.push(ch),
            _ => out.push(' '),
        }
    }
    out
}

pub(super) fn guidance(task: &str) -> bool {
    let lower = task.trim().to_lowercase();
    let q = lower.trim_start_matches("компьютер").trim_start_matches([',', ' ']);
    if q.starts_with("укажи ") && outside_quotes(q).split_whitespace().any(|w|matches!(w,"нажми"|"введи"|"заполни"|"сохрани")) {
        return false;
    }
    if [
        "покажи, не нажимая",
        "show me without clicking",
        "обведи",
        "подсвети",
        "укажи",
        "куда нажать",
        "где нажать",
        "highlight",
    ]
    .iter()
    .any(|v| q.starts_with(v))
    {
        return true;
    }
    if (q.starts_with("покажи") || q.starts_with("show me"))
        && super::window::registry::explicit(task).is_none()
        && ![
            "окно", "окошк", "передн", "панел", "трея", "трее", "свёрн", "сверн",
            "window", "taskbar", "foreground", "to front",
        ]
        .iter()
        .any(|w| q.contains(w))
    {
        let rest = q
            .strip_prefix("покажи")
            .or_else(|| q.strip_prefix("show me"))
            .unwrap_or("")
            .trim()
            .trim_end_matches(['.', '!', '?']);
        return apps::alias(rest).is_none();
    }
    false
}

// Guidance has no input path. Keep only the first visible target and
// discard the entire batch, including any focus text or subsequent key.
fn guide_steps(steps: Vec<Value>) -> ResultOf<Vec<Value>> {
    let Some(a) = steps.first() else { return Err(brain::INVALID_ACTION.into()) };
    let hint = match a["action"].as_str() {
        Some("answer" | "say" | "done" | "error" | "highlight") if steps.len() == 1 => return Ok(steps),
        Some("ax") => json!({"action":"highlight","id":a["id"]}),
        Some("click" | "double_click" | "right_click" | "move") => {
            json!({"action":"highlight","x":a["x"],"y":a["y"]})
        }
        _ => return Err(crate::i18n::bi(
            "No visible target found. Open the relevant window and ask which button to highlight.",
            "Не нашёл видимую цель. Откройте нужное окно и укажите, какую кнопку подсветить.",
        ).into()),
    };
    brain::normalize_plan(&hint.to_string())
}

#[test]
fn guide_never_dispatches_model_input() {
    let run = |s| guide_steps(brain::normalize_plan(s).unwrap());
    let h = run(r#"{"steps":[{"action":"ax","id":"@7","op":"focus","value":"draft"},{"action":"press","value":"enter"}]}"#).unwrap();
    assert_eq!(h, vec![json!({"action":"highlight","shape":"rect","id":"@7","value":""})]);
    let spot = run(r#"{"action":"click","x":445,"y":100}"#).unwrap();
    assert_eq!(spot, vec![json!({"action":"highlight","shape":"ring","x":445,"y":100,"value":""})]);
    assert!(run(r#"{"action":"open","value":"Browser"}"#).is_err());
    assert_eq!(run(r#"{"action":"answer","value":"Here"}"#).unwrap()[0]["value"], "Here");
}

// Only positive requests to transfer text require an observed edit.
// Guidance, negative instructions and a pure switch must not cause typing.
// A request to select text grants no permission to enter it. Enforce this
// before dispatch, including batches, irrespective of the planner/provider.
#[test]
fn empty_canvas_uses_crop_coordinates(){
    let t=Targets{window:1,nodes:vec![],bounds:[210.,110.,801.,401.]};
    assert!(t.map().is_empty() && t.witness(&[],false).is_none() && t.witness(&[],true).is_none());
    let a=brain::normalize_plan(r#"{"action":"highlight","shape":"arrow","x":500,"y":500}"#).unwrap();
    assert_eq!(t.annotation(&a[0]).unwrap(),crate::overlay::Mark::Arrow(610,310));
    let a=brain::normalize_plan(r#"{"action":"click","x":1000,"y":1000}"#).unwrap();
    assert_eq!(t.point(&a[0],false).unwrap(),(1010,510));
}
#[test]
fn confirmed_focus_and_annotation_coordinates() {
    let field = LiveControl {
        rect: [-170, 20, -70, 60],
        ..Default::default()
    };
    let t = Targets {
        window: 1,
        nodes: vec![field],
        bounds: [-400., 0., 400., 200.],
    };
    for (plan, expected) in [
        (
            r#"{"action":"highlight","id":"@1"}"#,
            crate::overlay::Mark::Rect([-170, 20, -70, 60]),
        ),
        (
            r#"{"action":"highlight","x":1000,"y":0}"#,
            crate::overlay::Mark::Ring(-1, 0),
        ),
        (
            r#"{"action":"highlight","shape":"arrow","x":0,"y":1000}"#,
            crate::overlay::Mark::Arrow(-400, 199),
        ),
    ] {
        let a = &brain::normalize_plan(plan).unwrap()[0];
        t.check(a).unwrap();
        assert_eq!(t.annotation(a).unwrap(), expected);
    }
    assert!(guidance("Компьютер, покажи, куда нажать"));
    assert!(guidance("Покажи кнопку Сохранить"));
    assert!(!guidance("Покажи на переднем плане окно Проводника Metki523 из панели задач."));
    assert!(!guidance("Покажи ChatGPT"));
}

#[test]
fn scoped_clicks() {
    for (label, grant, ok) in [
        ("Войти", true, true), ("Войти", false, false), ("Профиль 1", true, true),
        ("Allow", true, true), ("Разрешить", false, false),
        ("Оплатить", true, false), ("Checkout", true, false), ("Buy now", true, false),
    ] {
        let target = Targets {
            window: 1,
            nodes: vec![LiveControl {name:label.into(), enabled:true, kind:crate::platform::uia::control::BUTTON, rect:[12,12,60,50], ..Default::default()}],
            bounds: [0.,0.,100.,100.],
        };
        for a in [json!({"action":"ax","id":"@1","op":"activate"}),json!({"action":"click","x":320,"y":300})] {
            assert_eq!(target.check_request(&a, if grant {"Войди в аккаунт и разреши доступ"} else {"Проверь вкладку"}).is_ok(),ok,"{label}");
        }
    }
}

struct Targets {
    window: isize,
    nodes: Vec<LiveControl>,
    bounds: [f64; 4],
}
#[cfg(test)]
pub(crate) fn edit_keys() -> ([u8; 32], [u8; 32]) {
    let field = |x| LiveControl {
        kind: crate::platform::uia::control::EDIT,
        rect: [x, 20, x + 100, 60],
        ..Default::default()
    };
    let t = Targets {
        window: 1,
        nodes: vec![field(10), field(170)],
        bounds: [0., 0., 400., 200.],
    };
    for (x, y) in [(0, 0), (500, 500), (1000, 1000)] {
        let a = json!({"action":"click","x":x,"y":y});
        let point = t.point(&a, false).unwrap();
        assert_eq!(point, ((399 * x + 500) / 1000, (199 * y + 500) / 1000));
    }
    let key = |i| {
        t.signature(&json!({"action":"ax","id":format!("@{i}"),"value":"Москва"}), None)
            .unwrap()
    };
    assert_eq!(
        key(1),
        t.signature(&json!({"action":"type","value":"Москва"}), Some(&t.nodes[0]))
            .unwrap()
    );
    (key(1), key(2))
}
fn exe_of(window: isize) -> String {
    probe::image_path(probe::pid_of(probe::hwnd(window)))
        .and_then(|s| s.rsplit('\\').next().map(str::to_ascii_lowercase)).unwrap_or_default()
}
// Observe changes only. Never enumerate Downloads or send file names to a model.
// One outstanding read per private directory handle. No worker or background scan.
fn downloads_dir() -> ResultOf<String> {
    // SAFETY: the Known Folder API allocates a caller-owned string.
    unsafe {
        let dir=SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None).map_err(|_| "Нет папки загрузок")?;
        let path=dir.to_string();
        CoTaskMemFree(Some(dir.0.cast()));
        path.map_err(|_| "Не удалось прочитать путь".into())
    }
}

// A web export is not permission to inspect a local folder. A separate
// destination or an explicit request to use Explorer remains actionable.
fn finish_check(notes:&mut Vec<Value>, last:Option<&Value>, observed:bool) {
    // A rejected plan did not supersede the last observed effect.
    if !observed && last.is_some() {return;}
    notes.retain(|n| n["action"]!="finish_check");
    if observed && let Some(a)=last.filter(|a| matches!(a["action"].as_str(),
        Some("click"|"double_click"|"right_click"|"drag"|"stroke"|"ax"|"press"|"type"|"scroll"))) {
        let msg = if a["finish"] == true {
            "Terminal action changed the view. Verify every outcome and preserved item. If complete reply alone now. Never repeat the effect."
        } else {
            "Check the actual outcome. Finish if complete; otherwise continue only missing steps. Focus or an open menu alone is insufficient."
        };
        feedback::note(notes,"finish_check",msg);
    }
}

#[test]
fn fresh_effect_supersedes_review_without_losing_other_notes() {
    let mut notes=vec![json!({"action":"pending_edit"})];
    for kind in ["type","press","click"] {
        finish_check(&mut notes, Some(&action(kind,"")), true);
        assert_eq!(notes.len(),2);
        assert_eq!(notes[0]["action"],"pending_edit");
    }
    finish_check(&mut notes, None, false);
    assert_eq!(notes.len(),1);
}

// A changed frame does not make a committed single click safe to replay.
fn browser(window: isize) -> bool {
    window::is_browser(window)
}
fn transient_uia(error:&str)->bool {
    error==scene::BUSY || error==STALE || error==panorama::MOVED || error.contains("0x80131505")
}
#[test]
fn transient_uia_never_includes_denials(){
    assert!(transient_uia("uia: live tree: 0x80131505"));
    assert!(transient_uia(scene::BUSY) && transient_uia(STALE));
    assert!(!transient_uia(BLOCKED));
}
// Authority comes from the original user request, never from planner history,
// the newly focused window or a fallback after a failed local operation.
fn requested_web(task:&str)->bool{
    let s=task.to_lowercase();
    s.contains("https://") || s.contains("http://") || s.contains("www.") ||
    s.split(|c:char|!c.is_alphanumeric()&&c!='.').any(|w|{
        let word=w.trim_matches('.');
        matches!(word,"web"|"website"|"browser"|"online"|"internet"|"url"|"веб"|"онлайн") ||
        ["браузер","сайт","интернет"].iter().any(|p|word.starts_with(p)) ||
        apps::alias(word).is_some_and(apps::is_browser_exe) ||
        word.rsplit_once('.').is_some_and(|(host,tld)|!host.is_empty()&&matches!(tld,"org"|"net"|"com"|"ru"|"io"|"dev"|"edu"|"gov"))
    })
}
fn needs_web(a:&Value)->bool{
    let v=a["value"].as_str().unwrap_or("");
    match a["action"].as_str(){
        Some("browser_read"|"open_url")=>true,
        Some("open"|"switch"|"focus_window")=>apps::is_browser_exe(v) || requested_web(v),
        _=>false
    }
}
#[test]
fn local_failure_cannot_grant_web_access(){
    assert!(!requested_web("Нарисуй портрет в текущем окне"));
    assert!(!requested_web("Find a number in the file"));
    assert!(requested_web("Поищи в интернете"));
    assert!(requested_web("Open https://example.org"));
    for a in ["browser_read","open_url"]{assert!(needs_web(&json!({"action":a})));}
    assert!(!needs_web(&json!({"action":"type","value":"a website"})));
}
fn browser_shortcut(a:&Value)->bool {
    a["action"]=="press" && matches!(a["value"].as_str().unwrap_or("").to_ascii_lowercase()
        .replace("control","ctrl").replace(' ',"").as_str(),"ctrl+t"|"ctrl+l"|"ctrl+tab"|"alt+left"|"alt+right"|"ctrl+shift+tab")
}
#[test]
fn browser_shortcuts_are_detected() {
    for v in ["Control + T","ctrl+l","Ctrl+Tab","Alt+Left"] {assert!(browser_shortcut(&action("press",v)))}
    assert!(!browser_shortcut(&action("type","ctrl+t")));
}
impl Targets {
    fn read(
        nav: &mut navigator::Navigator,
        scene: &panorama::Scene,
        view: &panorama::View,
        guard: &scene::Guard,
        opening: bool,
        task: &str,
    ) -> Self {
        let browser = browser(guard.window);
        // Vision-first UIA budget: never stall multi-step turns for 1.1s waiting on a huge Chromium tree.
        let budget_total = if browser && opening { 420 } else { 260 };
        let deadline = Instant::now() + Duration::from_millis(budget_total);
        let mut nodes = Vec::new();
        let watcher = nav.observer();
        let budgets = if browser { [220, 140] } else { [180, 90] };
        for (attempt, ms) in budgets.into_iter().enumerate() {
            let remaining = deadline.saturating_duration_since(Instant::now()).as_millis() as u64;
            if remaining == 0 || !guard.valid() || !scene.current() {
                break;
            }
            if browser && opening && let Some(n)=crate::duplex::focused_edit(guard.window)
                && view.contains(n.center()) && feedback::focused(&n,&n,task) {
                nodes=vec![n];
                break;
            }
            let read=watcher.read(ms.min(remaining)).ok().or_else(|| {
                // Do not enqueue a storm of reads behind a slow Chrome tree build.
                watcher.cached().filter(|f|browser && f.time>=deadline-Duration::from_millis(budget_total))
            });
            if let Some(f) = read
                && f.window == guard.window
                && f.valid()
            {
                nodes = f.nodes;
                view.filter(&mut nodes);
                nodes.retain(|n| n.actionable() && n.rect[0] < n.rect[2] && n.rect[1] < n.rect[3]);
                if !nodes.is_empty() || !opening {
                    break;
                }
            }
            if attempt == 0 && guard.valid() {
                thread::sleep(Duration::from_millis(20).min(deadline.saturating_duration_since(Instant::now())));
            }
        }
        Self::rank(&mut nodes,task);
        // Keep all visible controls for sensitive hit tests. Only expose the ranked prefix.
        Self {
            window: guard.window,
            nodes,
            bounds: scene.image_bounds,
        }
    }
    fn rank(nodes:&mut [LiveControl], task:&str){
        let original = crate::lab::baseline();
        let task = task.to_lowercase();
        let words: Vec<_> = task
            .split(|c: char| !c.is_alphanumeric())
            .filter(|w| w.chars().count() >= 2)
            .take(64)
            .collect();
        nodes.sort_by_cached_key(|n| {
            let primary = matches!(
                crate::platform::uia::role(n.kind),
                "button" | "field" | "link" | "tab" | "menuitem" | "checkbox" | "radio" | "combobox"
            );
            let score = if original || words.is_empty() {
                0
            } else {
                let label = n.name.to_lowercase();
                words.iter().filter(|w| label.contains(**w)).count()
            };
            (!n.focus, crate::platform::uia::role(n.kind) != "menuitem", std::cmp::Reverse(score), !primary, n.name.trim().is_empty())
        });
    }
    fn witness(&self, now: &[LiveControl], field: bool) -> Option<Option<LiveControl>> {
        let [x,y,w,h]=self.bounds;
        let visible = |n: &&LiveControl| {
            let (a,b)=n.center();
            n.actionable() && (x..x+w).contains(&(a as f64)) && (y..y+h).contains(&(b as f64))
        };
        if !field {
            if self.nodes.iter().any(|old| !now.iter().any(|n|n.same(old))) && now.iter().any(|n|visible(&n)) {return Some(None)}
            return now.iter().filter(visible).any(|n| !self.nodes.iter().any(|b|b.same(n)
                && b.selected==n.selected && b.expanded==n.expanded && b.toggle==n.toggle)).then_some(None);
        }
        let mut fields=now.iter().filter(visible).filter(|n|n.focus && n.kind==crate::platform::uia::control::EDIT);
        let n=fields.next()?;
        if fields.next().is_some() || private_text(&n.name) || sensitive(&n.name)
            || self.nodes.iter().any(|b|b.focus && b.same(n)) {return None}
        Some(Some(n.clone()))
    }

    fn coords(&self, (x, y): Point) -> [i64; 2] {
        let [l, t, w, h] = self.bounds;
        let axis =
            |x: i32, o: f64, s: f64| (((f64::from(x) - o) * 1000. / (s - 1.).max(1.)).round() as i64).clamp(0, 1000);
        [axis(x, l, w), axis(y, t, h)]
    }
    fn limit(&self) -> usize {
        if crate::lab::baseline() { 200 } else { 96 }
    }
    fn map(&self) -> Vec<Value> {
        let name_limit = if crate::lab::baseline() { 96 } else { 56 };
        self.nodes
            .iter()
            .take(self.limit())
            .enumerate()
            .map(|(i, n)| {
                let [l, t, r, b] = n.rect;
                let [x, y] = self.coords((l, t));
                let [x2, y2] = self.coords((r, b));
                let role=match n.data_role {
                    crate::platform::win::ax::DataRole::Cell=>"cell",
                    crate::platform::win::ax::DataRole::Row=>"row",
                    _=>crate::platform::uia::role(n.kind),
                };
                let mut row=json!({"id":format!("@{}",i+1),"role":role,
                    "name":if private_text(&n.name) {String::from("[private]")} else {n.name.chars().take(name_limit).collect::<String>()},"bounds":[x,y,x2,y2],"focus":n.focus});
                // Unknown pattern support is not a negative state. Keep names intact
                // for exact matching and never transmit an editable control's value.
                for (key,state) in [("selected",n.selected),("checked",n.toggle),("expanded",n.expanded)] {
                    if let Some(value)=state {row[key]=json!(value);}
                }
                row
            })
            .collect()
    }
    fn get(&self, id: &Value) -> ResultOf<&LiveControl> {
        id.as_str()
            .and_then(|s| s.strip_prefix('@'))
            .and_then(|s| s.parse::<usize>().ok())
            .and_then(|i| i.checked_sub(1))
            .filter(|i| *i < self.limit())
            .and_then(|i| self.nodes.get(i))
            .ok_or_else(|| "Нет такого элемента на текущем экране".into())
    }
    fn point(&self, a: &Value, end: bool) -> ResultOf<Point> {
        let id = if end {
            "to_id"
        } else if a["action"] == "drag" {
            "from_id"
        } else {
            "id"
        };
        if let Some(n) = a.get(id) {
            return Ok(self.get(n)?.center());
        }
        let axis = |k: &str, i: usize| -> ResultOf<i32> {
            let n = a[k].as_u64().filter(|n| *n <= 1000).ok_or(STALE)?;
            Ok((self.bounds[i] + (n as f64 * (self.bounds[i + 2] - 1.) / 1000.).round()) as i32)
        };
        Ok((
            axis(if end { "x2" } else { "x" }, 0)?,
            axis(if end { "y2" } else { "y" }, 1)?,
        ))
    }
    // Coordinate clicks and UIA Invoke can activate the same button.
    fn annotation(&self, a: &Value) -> ResultOf<crate::overlay::Mark> {
        use crate::overlay::Mark;
        let (x, y) = self.point(a, false)?;
        Ok(match a["shape"].as_str() {
            Some("arrow") => Mark::Arrow(x, y),
            Some("ring") => Mark::Ring(x, y),
            Some("rect") if a.get("id").is_some() => {
                let [l, t, r, b] = self.get(&a["id"])?.rect;
                let [left, top, w, h] = self.bounds;
                Mark::Rect([
                    l.max(left as i32),
                    t.max(top as i32),
                    r.min((left + w) as i32),
                    b.min((top + h) as i32),
                ])
            }
            Some("rect") => {
                let (r, b) = self.point(a, true)?;
                Mark::Rect([x, y, r, b])
            }
            _ => return Err(STALE.into()),
        })
    }
    fn indicate(&self, a:&Value, _focused:Option<&LiveControl>) {
        use crate::overlay::{self,Mark};
        let action=a["action"].as_str().unwrap_or_default();
        if !matches!(action,"type" | "open" | "open_url" | "open_path" | "switch" | "scroll"
            | "move" | "drag" | "ax" | "click" | "double_click" | "right_click" | "press") { return; }
        let mark=match action {
            "click" | "double_click" | "right_click" | "ax" =>
                self.point(a,false).ok().map(|(x,y)|Mark::Ring(x,y)),
            _ => None,
        };
        overlay::working(self.window,mark);
    }
    // UIA @numbers are local to one frame. Remember the target, not its number.
    fn signature(&self, a: &Value, focused: Option<&LiveControl>) -> ResultOf<[u8; 32]> {
        // A fallback can express the same edit as ax+value or a separate type.
        let value = a["value"].as_str().unwrap_or_default();
        if (a["action"] == "type" || a["action"] == "ax") && !value.is_empty() {
            let field = if a["action"] == "ax" {
                Some(self.get(&a["id"])?)
            } else {
                focused.or_else(|| self.nodes.iter().find(|n| n.focus))
            };
            let key = field.map(|n| {
                json!([
                    n.kind,
                    n.id,
                    n.runtime_id,
                    if n.runtime_id.is_empty() { Some(n.rect) } else { None }
                ])
            });
            return settings::digest(json!(["edit", self.window, key, value.trim()]).to_string().as_bytes());
        }
        let mut stable = a.clone();
        if let Some(obj) = stable.as_object_mut() {
            obj.remove("single");
            for key in ["id", "from_id", "to_id"] {
                if let Some(id) = obj.get_mut(key) {
                    let node = self.get(id)?;
                    *id = json!([node.kind, node.name, node.id]);
                }
            }
        }
        settings::digest(stable.to_string().as_bytes())
    }
    fn check(&self, a: &Value) -> ResultOf<()> {
        self.check_request(a, "")
    }
    fn check_request(&self, a: &Value, task: &str) -> ResultOf<()> {
        if brain::forbidden_input(a) {
            return Err(BLOCKED.into());
        }
        let v = a["value"].as_str().unwrap_or("");
        if matches!(a["action"].as_str(), Some("type"|"ax"|"open_url"|"open_path")) &&
            (session::blocked(v) || private_text(v)) {
            return Err(BLOCKED.into());
        }
        if a["action"] == "press" && brain::activation_key(v)
            && self.nodes.iter().any(|n| n.focus && session::denied(&n.name, task)) {
            return Err(BLOCKED.into());
        }
        if let Some(h) = a.get("highlight") {
            self.annotation(h)?;
        }
        match a["action"].as_str().unwrap_or("") {
            "open_path" | "open_url" => {
                destination(a)?;
            }
            "ax" => {
                let n = self.get(&a["id"])?;
                if !n.actionable() {
                    return Err("Элемент не поддерживает ax".into());
                }
                if !v.is_empty() && n.kind != crate::platform::uia::control::EDIT {
                    return Err("Ввод доступен только для поля".into());
                }
                if a["op"] == "toggle" && n.toggle.is_none() {
                    return Err("Элемент не поддерживает переключение".into());
                }
            }
            "stroke" => {
                let arr = a["points"].as_array().ok_or(STALE)?;
                if arr.len() < 4 || arr.len() % 2 != 0 {
                    return Err(STALE.into());
                }
                for pair in arr.chunks_exact(2) {
                    self.point(&json!({"x": pair[0], "y": pair[1]}), false)?;
                }
            }
            "drag" => {
                self.point(a, false)?;
                self.point(a, true)?;
            }
            "scroll" => { scroll::count(a)?; if a.get("id").is_some() || a.get("x").is_some() { self.point(a, false)?; } }
            "wait_for" => return Ok(()),
            "highlight" => return self.annotation(a).map(|_| ()),
            "done" | "say" | "answer" | "error" | "wait" | "switch" => return Ok(()),
            "open" => {}
            _ => {
                events(a, self.bounds)?;
            }
        }
        if matches!(a["action"].as_str(), Some("click" | "double_click" | "right_click" | "ax" | "drag")) {
            let start = self.point(a, false)?;
            let end = if a["action"]=="drag" {self.point(a,true)?} else {start};
            let win_area = (self.bounds[2].max(1.0) * self.bounds[3].max(1.0)) as f64;
            for n in &self.nodes {
                let [l, t, r, b] = n.rect;
                let node_area = f64::from((r - l).max(0)) * f64::from((b - t).max(0));
                if !n.actionable() && node_area > win_area * 0.6 {
                    continue;
                }
                if [start,end].iter().any(|(x,y)| (l..r).contains(x) && (t..b).contains(y)) && session::denied(&n.name, task) {
                    return Err(BLOCKED.into());
                }
            }
        }
        if let Some(id) = a.get("id") {
            self.get(id)?;
        }
        Ok(())
    }
}

pub(crate) fn sensitive(name: &str) -> bool {
    if session::blocked(name) { return true; }
    let s = name.trim().to_lowercase();
    [
        "send",
        "pay",
        "buy",
        "purchase",
        "post",
        "отправить",
        "оплатить",
        "купить",
        "перевести деньги",
        "опубликовать",
    ]
    .iter()
    .any(|w| {
        s == *w
            || s.strip_prefix(w)
                .is_some_and(|rest| rest.starts_with(char::is_whitespace))
    })
}

fn normalized_local(value:&str)->ResultOf<String> {
    let s=value.replace('/',"\\");
    if s.starts_with('\\') || s.contains(['"','\0']) || s.chars().any(char::is_control) ||
       s.split('\\').any(|p|p.ends_with(['.',' ']) || p.trim()=="..") {return Err(BLOCKED.into());}
    let mut parts=s.split('\\').filter(|p| !p.is_empty());
    let root=parts.next().ok_or(BLOCKED)?;
    let alias=root.eq_ignore_ascii_case("Downloads");
    let b=s.as_bytes();
    if !alias && (b.len()<3 || !b[0].is_ascii_alphabetic() || b[1]!=b':' || b[2]!=b'\\') {
        return Err("Нужен абсолютный локальный путь".into());
    }
    let mut out=if alias {"Downloads".into()} else {format!("{}:",&s[..1])};
    for part in parts {
        if part.contains(':') {return Err(BLOCKED.into());}
        out.push('\\');out.push_str(part);
    }
    if out.len()==2 {out.push('\\');}
    Ok(out)
}

#[test]
fn paths_accept_mixed_slashes_not_traversal() {
    assert_eq!(normalized_local(r"C:/folder\\дата/").unwrap(),r"C:\folder\дата");
    assert_eq!(normalized_local("downloads/one").unwrap(),r"Downloads\one");
    for bad in [r"Downloads\..\file",r"C:/dir/../file",r"//server/share",r"C:relative",r"C:\dir\file:alt"] {
        assert!(normalized_local(bad).is_err());
    }
    let exe=std::env::current_exe().unwrap();
    assert!(destination(&json!({"action":"open_path","value":exe})).is_err());
}

fn destination(a: &Value) -> ResultOf<String> {
    let value = a["value"].as_str().ok_or(BLOCKED)?;
    if value.contains(['\0', '"', '\r', '\n']) {
        return Err(BLOCKED.into());
    }
    if a["action"] == "open_url" {
        let rest = value
            .strip_prefix("https://")
            .or_else(|| value.strip_prefix("http://"))
            .ok_or(BLOCKED)?;
        let host = rest.split(['/', '#', '?']).next().unwrap_or_default();
        if host.is_empty()
            || host.starts_with(['.', '-'])
            || host.contains('@')
            || value.contains('\\')
            || value.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(BLOCKED.into());
        }
        return Ok(value.into());
    }
    let normalized=normalized_local(value)?;
    let value=normalized.as_str();
    let path = if value == "Downloads" || value.starts_with("Downloads\\") {
        let mut base=downloads_dir()?;
        if let Some(tail) = value.strip_prefix("Downloads") {
            if tail.contains("..") { return Err(BLOCKED.into()); }
            base.push_str(tail);
        }
        base
    } else {
        value.to_owned()
    };
    let invalid = "Выберите существующий локальный файл или папку.";
    let bytes = path.as_bytes();
    if bytes.len() < 3
        || !bytes[0].is_ascii_alphabetic()
        || bytes[1] != b':'
        || !matches!(bytes[2], b'/' | b'\\')
        || path[2..].contains(':')
    {
        return Err(invalid.into());
    }
    let local_disk = |s: &str| {
        let root = [s.as_bytes()[0] as u16, 58, 92, 0];
        // SAFETY: the only argument is a terminated drive root.
        matches!(
            unsafe { windows::Win32::Storage::FileSystem::GetDriveTypeW(PCWSTR(root.as_ptr())) },
            2 | 3 | 5 | 6
        )
    };
    if !local_disk(&path) {
        return Err(invalid.into());
    }
    let canon = std::fs::canonicalize(&path).map_err(|e| {
        if std::env::var_os("WINDIVE_PROFILE").is_some(){println!("path_reject os={} slash={} unicode={}",e.raw_os_error().unwrap_or_default(),path.contains('/'),!path.is_ascii());}
        invalid
    })?;
    let s = canon.to_str().ok_or(invalid)?;
    let local = s.strip_prefix(r"\\?\").unwrap_or(s);
    if local.as_bytes().get(1) != Some(&b':') || !matches!(local.as_bytes().get(2), Some(b'\\')) {
        return Err(invalid.into());
    }
    if !local_disk(local) {
        return Err(invalid.into());
    }
    if !canon.is_dir() {
        let ext = canon
            .extension()
            .and_then(|s| s.to_str())
            .unwrap_or("")
            .to_ascii_lowercase();
        if !canon.is_file()
            || matches!(
                ext.as_str(),
                "" | "exe"
                    | "com"
                    | "msi"
                    | "msp"
                    | "cmd"
                    | "bat"
                    | "lnk"
                    | "url"
                    | "reg"
                    | "ps1"
                    | "vbs"
                    | "js"
                    | "jse"
                    | "wsf"
                    | "hta"
                    | "scr"
                    | "pif"
                    | "cpl"
                    | "msc"
                    | "dll"
                    | "scf"
                    | "application"
                    | "jar"
                    | "py"
                    | "wsh"
                    | "vbe"
            )
        {
            return Err(BLOCKED.into());
        }
    }
    Ok(local.to_owned())
}

pub(crate) fn start_url(url: &str) -> ResultOf<()> {
    open(&destination(&json!({"action":"open_url","value":url}))?)
}

pub(crate) fn title_matches(h: windows::Win32::Foundation::HWND, expected: &str) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::GetWindowTextW;
    let mut name = [0u16; 512];
    // SAFETY: Windows copies a bounded window caption. Never log the title.
    let n = unsafe { GetWindowTextW(h, &mut name) };
    String::from_utf16_lossy(&name[..n.max(0) as usize])
        .to_lowercase()
        .contains(&expected.to_lowercase())
}

pub(crate) fn activate_named(title: &str, folder: bool, allowed: impl Fn() -> bool) -> bool {
    let mut matches = probe::raw_windows().into_iter().filter(|w| {
        if !w.visible || w.cloaked || w.tool || !title_matches(probe::hwnd(w.hwnd), title) {
            return false;
        }
        if folder {
            w.class == "CabinetWClass"
                && probe::image_path(w.pid).is_some_and(|p| p.to_ascii_lowercase().ends_with(r"\explorer.exe"))
        } else {
            window::is_browser(w.hwnd) && String::from_utf16_lossy(&browsing::caption(w.hwnd)).eq_ignore_ascii_case(title)
        }
    });
    let Some(w) = matches.next() else {
        return false;
    };
    let h = probe::hwnd(w.hwnd);
    if matches.next().is_some() || probe::pid_of(h) != w.pid || !title_matches(h, title) || !allowed() {
        return false;
    }
    crate::platform::win::input::activate_window(h);
    true
}

fn open(target: &str) -> ResultOf<()> {
    let path: Vec<_> = target.encode_utf16().chain([0]).collect();
    // SAFETY: single validated file/URL, no shell, arguments or verb from the model.
    let r = unsafe {
        ShellExecuteW(
            None,
            w!("open"),
            PCWSTR(path.as_ptr()),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if r.0 as isize <= 32 {
        return Err("Windows не открыла адрес или путь".into());
    }
    Ok(())
}

fn validate(scene: &mut panorama::Scene, cap: &mut WinCapture, ax: &Targets, a: &Value) -> ResultOf<()> {
    if let Some(h) = a.get("highlight") {
        return validate(scene, cap, ax, h);
    }
    if matches!(a["action"].as_str(), Some("drag" | "ax" | "highlight")) || a.get("id").is_some() {
        for end in [false, true] {
            if end && a["action"] != "drag" && a.get("x2").is_none() {
                break;
            }
            let [x, y] = ax.coords(ax.point(a, end)?);
            scene.validate(cap, &json!({"action":"move","x":x,"y":y}))?;
        }
        Ok(())
    } else {
        scene.validate(cap, a)
    }
}

struct Cancel(Arc<AtomicBool>);
impl Drop for Cancel {
    fn drop(&mut self) {
        self.0.store(true, SeqCst)
    }
}

thread_local! { static DEVICE: std::cell::RefCell<Option<WinCapture>>=const{std::cell::RefCell::new(None)}; }
// WinCapture owns COM references. Dispose them before CoUninitialize rather
// than letting a TLS destructor release the D3D device under the loader lock.
pub(crate) fn clear_device() {
    let _ = DEVICE.try_with(|slot| slot.take());
}

impl Drive {
    fn active(&mut self) -> ResultOf<()> {
        self.check(true)?;
        let mut w = unsafe { GetForegroundWindow() };
        if w.is_invalid() {
            // Windows may publish NULL during activation. Never capture or type
            // in that interval. An unrelated nonzero owner still fails below.
            for _ in 0..10 {
                self.wait(10)?;
                w=unsafe {GetForegroundWindow()};
                if !w.is_invalid(){break;}
            }
            if w.is_invalid(){return Err(STALE.into());}
        }
        if self.trace && let Some(ok) = live::fixture_window(w) {
            return if ok { Ok(()) } else { Err("Окно проверки сменилось.".into()) };
        }
        if self.trace && crate::lab::bound_pid().is_some_and(|pid|pid==0 || probe::pid_of(w)!=pid) {
            println!("bound_mismatch=pid");
            return Err("Окно проверки сменилось.".into());
        }
        if self.trace
            && let Ok(title) = std::env::var("WINDIVE_BOUND_WINDOW")
            && !title.is_empty()
            && !title_matches(w, &title)
        {
            println!("bound_mismatch=title");
            return Err("Окно проверки сменилось.".into());
        }
        if !w.is_invalid() && probe::pid_of(w) == std::process::id() {
            return self.leave_window();
        }
        Ok(())
    }
    // A window can change between capture, monitor selection and UI Automation.
    // Retry observation only. Never retry a committed action.
    fn capture_view(
        &mut self,
        cap: &mut WinCapture,
        crop: bool, planner: bool, tray: bool,
    ) -> ResultOf<(panorama::Scene, crate::platform::backend::Frame, panorama::View)> {
        let start = Instant::now();
        loop {
            self.active()?;
            let number=self.nav.screen.number()?;
            let image=if tray { panorama::Scene::tray(cap) } else if planner { panorama::Scene::planner(cap,number) }
                else { panorama::Scene::capture_mode(cap,number,crop) };
            let result = image.and_then(|(s, f)| {
                let view = self.nav.screen.bind(s.window)?;
                if !s.current() {
                    return Err(panorama::MOVED.into());
                }
                Ok((s, f, view))
            });
            match result {
                Err(e) if e == panorama::MOVED && start.elapsed() < Duration::from_millis(900) => self.wait(15)?,
                other => return other,
            }
        }
    }
    // None means timeout/changed owner. Some(None) is a witnessed UI
    // transition. Only a newly focused, enabled edit can carry text.
    fn wait_for(&mut self, step: &Value, before: &Targets, g: &scene::Guard)
        -> ResultOf<Option<Option<LiveControl>>> {
        let until = Instant::now() + Duration::from_millis(step["timeout_ms"].as_u64().ok_or(STALE)?.min(1200));
        loop {
            self.active()?;
            let left=until.saturating_duration_since(Instant::now()).as_millis() as u64;
            if left==0 || !g.valid() {return Ok(None)}
            if step["value"]=="field" && let Some(edit)=crate::duplex::focused_edit(g.window)
                && g.valid() && Instant::now()<until
                && let Some(result)=before.witness(std::slice::from_ref(&edit),true) {
                return Ok(Some(result));
            }
            if let Ok(f)=self.nav.observer().read(left.min(240))
                && f.window==g.window && f.valid() && g.valid() && Instant::now()<until {
                self.active()?;
                if let Some(result) = before.witness(&f.nodes, step["value"]=="field") {
                    return Ok(Some(result));
                }
            }
            // Canvas windows can legitimately have no accessible controls.
            // Re-observe pixels without guessing focus or replaying a click.
            if before.nodes.is_empty(){return Ok(None)}
            if Instant::now()+Duration::from_millis(15)>=until {return Ok(None)}
            self.wait(14)?;
        }
    }

    fn confirm_edit(&mut self, g:&scene::Guard, n:&LiveControl, task:&str, timeout:u64) -> ResultOf<LiveControl> {
        let started=Instant::now();
        let mut full_reads=0;
        loop {
            self.active()?;
            if !g.valid() {return Err(STALE.into());}
            if let Some(m)=crate::duplex::focused_edit(g.window) {
                if g.valid() && feedback::focused(&m,n,task) {return Ok(m);}
            } else if full_reads<2 {
                let left=timeout.saturating_sub(started.elapsed().as_millis() as u64);
                if left==0 {break;}
                full_reads+=1;
                let watcher=self.nav.observer();
                match watcher.read(left.min(240)) {
                    Ok(f) if f.valid() && f.window==g.window && g.valid() => {
                        if let Some(m)=f.nodes.into_iter().find(|m|feedback::focused(m,n,task)) {return Ok(m);}
                    }
                    Err(e) if transient_uia(&e)=>(),
                    _=>return Err(STALE.into()),
                }
            }
            if started.elapsed()>=Duration::from_millis(timeout) {break;}
            self.wait(20)?;
        }
        Err(STALE.into())
    }
    // A slow Chromium document can detach the UIA tree during Ctrl+L or
    // Ctrl+A. Only retry the read, never the input. Retain the original field
    // identity and physical-input epoch across the retry.
    fn address_witness(&mut self,g:&scene::Guard,n:&LiveControl,task:&str,selected:bool)->ResultOf<LiveControl>{
        let first=self.confirm_edit(g,n,task,if selected {700} else {480});
        if let Err(e)=&first && transient_uia(e) && g.valid() {
            if self.trace {println!("omnibox_retry selected={selected}");}
            self.active()?;
            return self.confirm_edit(g,n,task,900);
        }
        first
    }
    fn replace_address(&mut self, g:&scene::Guard, n:&LiveControl, value:&str, task:&str, bounds:[f64;4]) -> ResultOf<bool> {
        if !value.starts_with("https://") && !value.starts_with("http://") {return Ok(false);}
        let h=probe::hwnd(g.window);
        let Some(path)=probe::image_path(probe::pid_of(h)) else{return Ok(false)};
        let exe=path.rsplit('\\').next().unwrap_or_default().to_ascii_lowercase();
        let mut rect=windows::Win32::Foundation::RECT::default();
        // SAFETY: read the owning top-level window bounds, never the field value.
        unsafe{windows::Win32::UI::WindowsAndMessaging::GetWindowRect(h,&mut rect)}.map_err(|_|STALE)?;
        if !crate::apps::is_browser_exe(&exe) {return Ok(false)}
        // An ax focus step can leave a pre-focus snapshot as the witness.
        // Re-resolve it before selecting anything, including after Ctrl+L.
        if self.trace { println!("omnibox_probe"); }
        let refreshed=self.address_witness(g,n,task,false)?;
        if !address_field(&refreshed,task,value,&exe,rect.top) {
            if address_candidate(n,task,value,&exe,rect.top) {return Err(STALE.into());}
            return Ok(false);
        }
        let n=&refreshed;
        if !g.valid() {return Err(STALE.into());}
        self.execute(&action("press","ctrl+a"),bounds)?;
        let selected=self.address_witness(g,n,task,true)?;
        if !address_field(&selected,task,value,&exe,rect.top) || !g.valid() { return Err(STALE.into()); }
        if self.trace {println!("omnibox_replace");}
        Ok(true)
    }
    fn apply(&mut self, a: &Value, targets: &Targets, g: &scene::Guard, task:&str) -> ResultOf<()> {
        self.apply_focused(a, targets, g, task, None)
    }
    fn apply_focused(&mut self, a:&Value, targets:&Targets, g:&scene::Guard, task:&str, field:Option<&LiveControl>) -> ResultOf<()> {
        self.active()?;
        if !g.valid() {
            return Err(STALE.into());
        }
        if a["action"] == "highlight" || a.get("highlight").is_some() {
            let hint = a.get("highlight").unwrap_or(a);
            crate::overlay::answer(
                g.window,
                a["value"].as_str().filter(|s| !s.is_empty()).unwrap_or(crate::i18n::hint(crate::i18n::Key::Here)),
                if guidance(task) {Some(targets.annotation(hint)?)} else {None},
            );
            return Ok(());
        }
        if let Err(e)=live::check_switch(a,g.window) {
            if self.trace {println!("switch_rejected=unconfirmed_target");}
            return Err(e);
        }
        self.check_activation(a,task)?;
        if !g.valid() {return Err(STALE.into());}
        targets.indicate(a,field);
        let value = a["value"].as_str().unwrap_or_default();
        match a["action"].as_str().unwrap_or_default() {
            "open_url" | "open_path" => {
                let target = destination(a)?;
                self.active()?;
                if !g.valid() {
                    return Err(STALE.into());
                }
                open(&target)?;
                // ShellExecute may return before Explorer shows a window, or reuse a background one.
                if a["action"] == "open_path"
                    && std::path::Path::new(&target).is_dir()
                    && let Some(name) = std::path::Path::new(&target).file_name().and_then(|n| n.to_str())
                {
                    let start = Instant::now();
                    let mut activated = false;
                    while start.elapsed() < Duration::from_millis(1800) {
                        self.active()?;
                        let front = unsafe { GetForegroundWindow() };
                        if title_matches(front, name) {
                            break;
                        }
                        if !activated && start.elapsed().as_millis() >= 180 && g.valid() {
                            activated = activate_named(name, true, || g.valid());
                        }
                        self.wait(20)?;
                    }
                }
                Ok(())
            }
            "ax" => {
                let n = targets.get(&a["id"])?;
                if !n.actionable() {return Err(BLOCKED.into());}
                let typing = !value.is_empty();
                let focus = typing || a["op"] == "focus";
                let watcher = self.nav.observer();
                if !watcher.act(n.clone(), focus, g.clone())? {
                    // Only absent patterns are a safe fallback. Never replay an ambiguous Invoke.
                    watcher.verify(n, g)?;
                    navigator::click(&mut self.input, g, n.center())?;
                }
                if typing {
                    let focused=self.confirm_edit(g,n,task,700)?;
                    self.active()?;
                    if !g.valid() {return Err(STALE.into());}
                    let address=self.replace_address(g,&focused,value,task,targets.bounds)?;
                    self.execute_target(&action("type", value), targets.bounds, address)?;
                }
                Ok(())
            }
            "stroke" => {
                let arr = a["points"].as_array().ok_or(STALE)?;
                let mut raw = Vec::with_capacity(arr.len() / 2);
                for pair in arr.chunks_exact(2) {
                    let (x, y) = targets.point(&json!({"x": pair[0], "y": pair[1]}), false)?;
                    raw.push(windows::Win32::Foundation::POINT { x, y });
                }
                let deadline = Instant::now() + Duration::from_secs(5);
                super::spinal::execute_strokes(
                    &mut self.input,
                    &[raw],
                    |p| {
                        if !g.valid() || !g.view.is_some_and(|v| v.contains((p.x, p.y))) {
                            return Err(STALE.into());
                        }
                        Ok(())
                    },
                    deadline,
                )
            }
            "drag" => {
                if let Some(id) = a.get("from_id") {
                    navigator::drag(
                        &mut self.input,
                        g,
                        self.nav.observer(),
                        targets.get(id)?,
                        targets.get(&a["to_id"])?,
                    )
                } else {
                    navigator::drag_points(
                        &mut self.input,
                        g,
                        targets.point(a, false)?,
                        targets.point(a, true)?,
                        |_| Ok(()),
                    )
                }
            }
            "scroll" => {
                if let Some(id) = a.get("id") {
                    self.nav.observer().verify(targets.get(id)?, g)?;
                }
                if a.get("id").is_some() || a.get("x").is_some() {
                    let (x, y) = targets.point(a, false)?;
                    self.input.post(
                        &[E::MouseMove {
                            x: x.into(),
                            y: y.into(),
                        }],
                    )?;
                    self.active()?;
                    if !g.valid() {
                        return Err(STALE.into());
                    }
                }
                self.scroll_gesture(a, targets, g)
            }
            "wait" => self.wait(value.parse().map_err(|_| "Неверное время ожидания")?),
            "type" if field.is_some() => {
                let address = match self.replace_address(g,field.ok_or(STALE)?,value,task,targets.bounds) {
                    Err(e) if transient_uia(&e) && g.valid() => return Err(crate::duplex::TextWitness::ADDRESS_BUSY.into()),
                    other => other?,
                };
                self.execute_target(a,targets.bounds,address)
            }
            _ => self.execute(a, targets.bounds),
        }
    }

    pub(crate) fn observation(&self, task: &str, history: Vec<Value>, ui: Vec<Value>,
        jpeg: Vec<u8>) -> brain::Observation {
        brain::Observation { task: task.to_owned(), history,
            session_memory: self.session_memory.snapshot(), ui, jpeg, windows: Value::Null,
            encoded:Default::default() }
    }

    pub(super) fn agent(&mut self, cfg: &Settings, task: &str, emit: &mut impl FnMut(String)) -> ResultOf<()> {
        // Reuse the device only on its COM thread. Never retain a WGC stream,
        // owner, JPEG or screen pixels between commands (including errors).
        let mut device=DEVICE.with(|d|d.take());
        let result=self.plan_turns(cfg,task,emit,&mut device);
        if let Err(ref e) = result {
            trace_step(&json!({"event":"exit_err","err":e}));
        } else {
            trace_step(&json!({"event":"exit_ok","result":self.result}));
        }
        if let Some(mut cap)=device {
            cap.end_preview();
            // An active managed tab normally needs no further WGC frames.
            // Release staging textures and the D3D context on this COM thread.
            if !self.browser.active() && result.is_ok(){DEVICE.with(|d|d.replace(Some(cap)));}
            else {crate::panorama::clear_jpeg();}
        }
        result
    }

    fn plan_turns(&mut self,cfg:&Settings,task:&str,emit:&mut impl FnMut(String),device:&mut Option<WinCapture>)->ResultOf<()> {
        let capture=|slot:&mut Option<WinCapture>|->ResultOf<()>{
            if slot.is_none(){
                let t=Instant::now();
                *slot=Some(WinCapture::new()?);
                if std::env::var_os("WINDIVE_PROFILE").is_some(){println!("device init_ms={}",t.elapsed().as_millis());}
            }
            Ok(())
        };
        let mut history: Vec<Value> = Vec::new();
        let mut working_memo = String::new();
        let mut last_note: Option<Value> = None;
        let mut last_pointer: Option<(panorama::View,(u32,u32))> = None;
        let mut recent_clicks: std::collections::VecDeque<(i64, i64)> = std::collections::VecDeque::new();
        let mut pending = Vec::<feedback::Before>::new();
        let mut transition = None::<Transition>;
        let mut signal = None::<panorama::Signal>;
        let mut last_wheel: Option<(isize, [u8; 32])> = None;
        let started = Instant::now();
        let mut turns = 0u32;
        let mut retries = 0u32;
        let mut transient = 0u32;
        let mut stagnant_turns = 0u8;
        let mut veto_retries = 0u8;
        let mut malformed = false;
        let mut fallback = false;
        let mut done_verified = false;
        let mut completed_steps = 0u32;
        let mut changed_at: Option<u32> = None;
        let mut last_failure: Option<(u32, String, String)> = None;
        let mut planner_requests = 0u32;
        let mut previous_slot = None;
        #[cfg(feature="desktop-lab")]
        let mut fault_injected = false;

        let guide_only = super::guidance_only(task) || guidance(task);
        let request = task.to_lowercase();
        let tray = ["трей","трее","трея","областях уведомлений","области уведомлений","область уведомлений","system tray","notification area"]
            .iter().any(|word| request.contains(word));
        let web_authorized=requested_web(task);
        let multi_step = request.matches(',').count() >= 2
            || (request.matches(',').count() >= 1 && [" и ", "чтобы", "два ", "две ", "обе ", "2 ", "3 "].iter().any(|w| request.contains(w)))
            || [
                "затем", "потом", "после этого", "далее", "чтобы",
                "и открой", "и выбер", "и найд", "и скопир", "и встав", "и провер", "и посмотр",
                "and then", "and open", "and pick", "and select", "two ", "два ", "две ",
                "экспорт", "export", "скача", "download", "сохрани", "save", "->", "→",
            ]
                .iter().any(|w| request.contains(w));
        let max_turns: u32 = std::env::var("WINDIVE_MAX_TURNS")
            .ok().and_then(|s| s.parse().ok()).unwrap_or(64).clamp(16, 120);
        let mut cascade = brain::Cascade::new(cfg)?;
        cascade.preheat();

        'observe: loop {
            self.active()?;
            if let (Some(t), Some(probe)) = (transition.take(), signal) {
                capture(device)?;
                let mut changed = false;
                while t.started.elapsed().as_millis() < u128::from(t.limit) {
                    self.active()?;
                    let h = crate::scene::window();
                    if h != t.window { changed = true; break; }
                    let Some(now) = probe.poll(device.as_mut().ok_or(STALE)?) else { break };
                    let elapsed = t.started.elapsed().as_millis() as u64;
                    if !t.pending(h, now, elapsed) { changed = t.hash != now; break; }
                    self.wait((t.limit - elapsed).min(16))?;
                }
                if self.trace { println!("poll wait_ms={} limit_ms={} changed={changed}", t.started.elapsed().as_millis(), t.limit); }
            }
            if last_wheel.is_some() { self.wait(120)?; }

            let turn = Instant::now();
            turns += 1;
            if turns > max_turns {
                return Err("Задача требует уточнения после серии наблюдений.".into());
            }
            if stagnant_turns >= 10 {
                return Err("Нет видимого прогресса после серии попыток. Уточните шаг.".into());
            }
            if retries >= 6 {
                return Err("Экран не стабилизировался. Уточните задачу.".into());
            }
            retries += 1;

            let ready = if !tray && turns == 1 { self.preview.as_ref().and_then(|p| p.take(self)) } else { None };
            if self.trace && turns == 1 { println!("prefetch_read_ms={} ready={}", turn.elapsed().as_millis(), ready.is_some()); }
            let mut prepared = None;
            let (mut scene, frame, view) = if let Some(mut p) = ready {
                Targets::rank(&mut p.targets.nodes, task);
                prepared = Some((p.targets, p.scaled));
                (p.scene, p.frame, p.view)
            } else {
                capture(device)?;
                match self.capture_view(device.as_mut().ok_or(STALE)?, false, !crate::lab::baseline(), tray) {
                    Ok(s) => s,
                    Err(e) if transient_uia(&e) && transient < 6 => {
                        transient += 1;
                        retries = retries.saturating_sub(1);
                        self.wait(35)?;
                        continue;
                    }
                    Err(_) if retries < 4 => {
                        self.wait(35)?;
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            };
            self.active()?;
            signal = scene.signal;
            let hash = match signal { Some(p) => p.hash, None => settings::digest(&frame.jpeg)? };
            let capture_ms = turn.elapsed().as_millis();
            let window = scene.window;
            let is_browser = !tray && browser(window);
            let guard = scene::Guard {
                window,
                view: Some(view),
                physical: self.physical,
                stop: self.stop.clone(),
                generation: self.generation.clone(),
                epoch: self.epoch,
            };

            let opening = history.last().is_some_and(|last: &Value| {
                matches!(last["action"].as_str(), Some("open" | "open_url" | "open_path" | "switch"))
                    || browser_shortcut(last)
            });
            let original = crate::lab::baseline();
            let limit = 1440u32;
            last_pointer = last_pointer.filter(|(owner, _)| *owner == view && !original);
            let pointer = last_pointer.map(|(_, at)| at);

            let early_grid = !original && (!is_browser || multi_step || pointer.is_some());
            let (ax, scaled, uia_ms, scale_ms) = match prepared {
                Some((_, scaled)) if is_browser => {
                    let t = Instant::now();
                    (Targets::read(&mut self.nav, &scene, &view, &guard, opening, task), scaled, t.elapsed().as_millis(), 0)
                }
                Some((ax, scaled)) => (ax, scaled, 0, 0),
                None => {
                    let scale = if original || early_grid { None } else {
                        Some(scene.start_scale(limit, true)?)
                    };
                    let t = Instant::now();
                    let ax = if tray { Targets {window, nodes:vec![], bounds:scene.image_bounds} }
                        else { Targets::read(&mut self.nav, &scene, &view, &guard, opening, task) };
                    let uia = t.elapsed().as_millis();
                    let (jpeg, ms) = match scale {
                        Some(job) => job.finish(|| self.active())?,
                        None => (Vec::new(), 0),
                    };
                    (ax, jpeg, uia, ms)
                }
            };
            if self.trace { println!("profile capture_ms={capture_ms} uia_ms={uia_ms} scale_ms={scale_ms} pixels={limit}"); }
            self.active()?;
            if !scene.current() { continue; }

            let observed_input = !pending.is_empty();
            let mut no_delta = false;
            for (index, before) in pending.drain(..).enumerate() {
                no_delta |= !before.observe(&mut scene, &mut history, self.trace, index)?;
            }
            if no_delta {
                if let Some(last) = history.last() {
                    let act = last["action"].as_str().unwrap_or("input");
                    let msg = if act == "scroll" {
                        "No visible change after scroll. Remember: negative scrolls DOWN (-12), positive scrolls UP (+12), or press PageDown.".to_owned()
                    } else {
                        format!("No pixel change after {act}. Check the red + marker and current screen; adjust coordinates or choose a different control.")
                    };
                    last_note = Some(json!({"action":"no_delta","effect":msg}));
                }
                stagnant_turns = stagnant_turns.saturating_add(1);
                if stagnant_turns >= 2 {
                    cascade.unchanged();
                }
            } else if observed_input {
                stagnant_turns = 0;
                changed_at = Some(completed_steps);
            }

            if let Some((owner, before)) = last_wheel.take()
                && owner == window
                && let Some(last) = history.last_mut().filter(|a| a["action"] == "scroll")
            {
                let changed = before != hash;
                if !multi_step && changed && last["finish"] == true && last["smooth"] == true && last.get("until").is_none()
                    && !guide_only && guard.valid() && scene.current()
                {
                    if self.trace { println!("wheel_view_changed=true"); }
                    self.result = Some(crate::i18n::bi("Scrolled.", "Страница прокручена.").into());
                    return Ok(());
                }
                if changed { stagnant_turns = 0; }
                last["effect"] = json!(if changed {
                    "Viewport changed."
                } else {
                    "No visible change after scroll (possible page boundary)."
                });
            }

            let (slot, planner) = cascade
                .pick()
                .ok_or("Модели временно недоступны. Дождитесь восстановления связи.")?;
            let ui = ax.map();
            let ui_count = ui.len();
            let marks = ui.len() >= 10 && std::env::var("WINDIVE_SET_OF_MARK").as_deref() == Ok("1");
            let client_ui = ui.iter().filter(|n| n["bounds"][1].as_u64().is_some_and(|top| top >= 160)).count();
            let needs_grid = !original && (client_ui < 30 || !is_browser || multi_step || pointer.is_some() || no_delta);
            let jpeg = if marks || needs_grid || pointer.is_some() {
                match scene.annotated(limit, true, marks.then_some(ui.as_slice()), needs_grid, pointer) {
                    Ok((copy, count)) => { if marks && self.trace { println!("marks={count}"); } copy }
                    Err(_) if original => frame.jpeg,
                    Err(_) if !scaled.is_empty() => scaled,
                    Err(e) => return Err(e),
                }
            } else if original { frame.jpeg } else { scaled };
            if jpeg.is_empty() { continue 'observe; }

            let mut context = Vec::new();
            if history.len() > 12 {
                let older = &history[..history.len() - 12];
                let mut counts = std::collections::BTreeMap::<&str, usize>::new();
                for item in older {
                    if let Some(act) = item["action"].as_str() { *counts.entry(act).or_insert(0) += 1; }
                }
                let summary = counts.into_iter().map(|(k, v)| format!("{k}x{v}")).collect::<Vec<_>>().join(", ");
                context.push(json!({"action":"prior_steps","attempts":older.len(),"summary":summary}));
            }
            context.extend(history[history.len().saturating_sub(12)..].iter().cloned());
            if !working_memo.is_empty() {
                context.push(json!({"action":"memo","text":working_memo}));
            }
            if turns == 1
                && let Some(app_name) = probe::image_path(probe::owner_of(probe::hwnd(window)).0)
                    .and_then(|p| std::path::Path::new(&p).file_stem().map(|s| s.to_string_lossy().into_owned()))
                && let Some(hints) = crate::memory::pitfall_hints(&app_name, task)
            {
                // User-turn injection only; system prompt remains immutable for KV-cache hits.
                context.push(json!({"action":"hints","text":hints}));
            }
            if !is_browser && !guide_only && let Some(cell) = crate::excel::active_address() {
                context.push(json!({"action":"excel_cell","active_cell":cell,"hint":"Type value then press Enter to commit."}));
            }
            if !guide_only && let Some(state) = crate::duplex::selection_state(window) {
                context.push(json!({"action":"editor_state","selection":state}));
            }
            if !guide_only {
                finish_check(&mut context, history.last(), changed_at == Some(completed_steps));
            }
            if let Some(note) = last_note.take() {
                context.push(note);
            }

            let registry = window::WindowRegistry::read();
            let mut input = self.observation(task, context, ui, jpeg);
            crate::diagnostic::progress(turns as usize, history.len(), None);
            input.windows = registry.context(&cfg.key);
            if ui_count <= 4 && let Ok(pixels) = scene.bridge_pixels() {
                let lines = crate::ocr::frame(&pixels, scene.image_bounds, ui_count);
                self.active()?;
                if !guard.valid() || !scene.current() { continue 'observe; }
                let labels: Vec<_> = lines.iter().filter(|l| cfg.key.is_empty() || !l.text.contains(&cfg.key))
                    .take(20).map(|l| {
                        let [x,y,w,h] = l.rect;
                        let [cx,cy] = ax.coords((x+w/2, y+h/2));
                        format!("[{cx},{cy}] {}", json!(l.text))
                    }).collect();
                if !labels.is_empty() && let Some(rows) = input.windows.as_array_mut() {
                    if let Some(row) = rows.iter_mut().find(|v| v["hwnd"] == window as i64) {
                        row["ocr"] = json!(labels);
                    } else {
                        rows.push(json!({"hwnd":window,"ocr":labels}));
                    }
                }
            }
            if !cfg.key.is_empty() && input.ui.iter().any(|v| v.to_string().contains(&cfg.key)) {
                return Err(BLOCKED.into());
            }
            if self.trace {
                println!("capture_ms={} ui={} total_ms={}",
                    turn.elapsed().as_millis(), input.ui.len(), started.elapsed().as_millis());
            }
            if previous_slot.replace(slot).is_some_and(|old| old != slot) && self.trace {
                println!("planner_switch slot={slot}");
            }
            crate::overlay::working(window, None);
            let cancel = Cancel(Arc::new(AtomicBool::new(false)));
            let stop = cancel.0.clone();
            let (tx, rx) = mpsc::sync_channel(1);

            #[cfg(feature="desktop-lab")]
            if self.trace && !fault_injected && slot == 0
                && ((turns == 1 && crate::lab::HYBRID.get().is_some()
                     && std::env::var("WINDIVE_SIMULATE_HTTP").as_deref() == Ok("429"))
                    || (completed_steps > 0
                        && crate::lab::ROUTED.get().is_some() && crate::lab::bound_pid().is_some()
                        && std::env::var("WINDIVE_SIMULATE_HTTP").as_deref() == Ok("429-after-action")))
            {
                fault_injected = true;
                println!("injected_http=429");
                if cascade.failed(slot, "HTTP 429 key") { continue 'observe; }
                return Err("HTTP 429 key".into());
            }

            last_pointer = None;
            if cascade.go_only() {
                if planner_requests >= 80 {
                    return Err("Достигнут лимит запросов OpenCode Go для задачи. Проверьте результат и уточните следующий шаг.".into());
                }
                planner_requests += 1;
            }
            let hedge = cascade.hedge(slot);
            thread::spawn(move || {
                let mut log = Vec::new();
                let (slot, plan) = brain::Cascade::plan(slot, planner, hedge, input, &stop, &mut log);
                let _ = tx.send((slot, plan, log));
            });
            let (slot, result, log) = loop {
                self.active()?;
                if !scene.current() { continue 'observe; }
                match rx.recv_timeout(Duration::from_millis(10)) {
                    Ok(reply) => break reply,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    _ => return Err("Прерван запрос к модели".into()),
                }
            };
            drop(cancel);
            if self.trace { println!("planner slot={slot}"); }
            let reason = log.iter().find_map(|s| s.strip_prefix("invalid_plan:")).unwrap_or("invalid_json");
            for line in &log { if self.trace { println!("{line}"); } }
            self.active()?;
            if !scene.current() { continue; }

            let mut steps = match result {
                Err(e) if e == brain::VETO && veto_retries < 2 => {
                    veto_retries += 1;
                    stagnant_turns = stagnant_turns.saturating_add(1);
                    last_note = Some(json!({"action":"forbidden_shortcut","effect":"Win+R / shell launch is blocked for safety. Use app menus, shortcuts, or visible controls instead."}));
                    continue;
                }
                Err(e) if matches!(e.as_str(), brain::INVALID_ACTION | brain::BAD_REPLY) => {
                    trace_step(&json!({"turn": turns, "t_ms": started.elapsed().as_millis(), "slot": slot, "invalid_plan": reason, "err": e}));
                    stagnant_turns = stagnant_turns.saturating_add(1);
                    if stagnant_turns >= 3 && cascade.rejected(slot) && self.trace { println!("planner slot={} fallback", slot + 1); }
                    if self.trace && !log.iter().any(|s| s.starts_with("invalid_plan:")) { println!("invalid_plan:{reason}"); }
                    let hint = brain::invalid_hint(reason);
                    last_note = Some(json!({"action":"invalid_plan","effect":format!("{reason}.{hint} Return one valid JSON object matching schema.")}));
                    continue;
                }
                Err(e) if cascade.failed(slot, &e) => {
                    if self.trace { println!("planner slot={} fallback", slot + 1); }
                    continue;
                }
                result => result?,
            };
            retries = 0;

            let folder_only = self.trace && std::env::var_os("WINDIVE_FOLDER_ONLY").is_some();
            if folder_only && (steps.len() != 1 || steps[0]["action"] != "open_path"
                || !steps[0]["value"].as_str().is_some_and(|s| s.eq_ignore_ascii_case("Downloads")))
            {
                return Err("Ожидалось открытие папки без других действий".into());
            }
            if let Some(first) = steps.first_mut().and_then(Value::as_object_mut)
                && let Some(m) = first.remove("_memo").and_then(|v| v.as_str().map(str::to_owned))
                && !private_text(&m)
                && (cfg.key.is_empty() || !m.contains(&cfg.key))
            {
                working_memo = m;
            }
            trace_step(&json!({
                "turn": turns,
                "t_ms": started.elapsed().as_millis(),
                "slot": slot,
                "ui": ui_count,
                "stagnant": stagnant_turns,
                "no_delta": no_delta,
                "memo": working_memo,
                "steps": summarize_steps(&steps),
            }));

            // Allow web actions when the user is already in a browser OR requested navigation/search;
            // still block unexpected browser launches inside explicit single-window tasks.
            let stay_local = request.contains("в текущем окне") || request.contains("current window");
            if !web_authorized && (!is_browser && stay_local) && steps.iter().any(needs_web) {
                return Err("Задача просит остаться в текущем окне без открытия браузера.".into());
            }
            let mut missing_fact = false;
            for step in &mut steps {
                if step["action"] == "type_text" {
                    if let Some(id) = step["fact"].as_u64() {
                        let Some(answer) = self.session_memory.fact(id as usize) else {
                            missing_fact = true;
                            break;
                        };
                        if guide_only || sensitive(answer) || private_text(answer) {
                            return Err(BLOCKED.into());
                        }
                        step["value"] = json!(answer);
                    }
                    step["action"] = json!("type");
                }
                if !cfg.key.is_empty() && step.to_string().contains(&cfg.key) {
                    return Err(BLOCKED.into());
                }
            }
            if missing_fact {
                stagnant_turns = stagnant_turns.saturating_add(1);
                last_note = Some(json!({"action":"invalid_plan","effect":"No saved fact with that ID. Use type_text with literal text."}));
                continue 'observe;
            }

            #[cfg(feature="desktop-lab")]
            if self.trace && crate::lab::bound_pid().is_some()
                && std::env::var_os("WINDIVE_WINDOW_INSPECTION").is_some()
                && (steps.len() != 1 || !matches!(steps[0]["action"].as_str(),
                    Some("list_windows"|"minimize_window"|"focus_window"|"maximize_window"|"restore_window"|"answer"|"error")))
            {
                return Err(BLOCKED.into());
            }

            if steps.iter().any(native_tool) {
                if guide_only || steps.len() != 1 { return Err(BLOCKED.into()); }
                let step = &steps[0];
                let act = step["action"].as_str().ok_or(BLOCKED)?;
                let is_win = matches!(act, "list_windows"|"focus_window"|"minimize_window"|"maximize_window"|"restore_window"|"close_window");
                if !is_win && (!guard.valid() || !scene.current()) { continue 'observe; }
                let value = step["value"].as_str().unwrap_or("");
                if act == "select_text" {
                    if sensitive(value) || private_text(value) { return Err(BLOCKED.into()); }
                    let selected = crate::duplex::select_unique(window, value, || guard.valid() && self.active().is_ok());
                    if selected != Ok(true) {
                        stagnant_turns = stagnant_turns.saturating_add(1);
                        let app_name = probe::image_path(probe::owner_of(probe::hwnd(window)).0)
                            .and_then(|p| std::path::Path::new(&p).file_stem().map(|s| s.to_string_lossy().into_owned()))
                            .unwrap_or_default();
                        last_failure = Some((turns, app_name, "select_text".into()));
                        last_note = Some(json!({"action":"select_text","effect":"Could not select exact phrase via native edit. Try click/double_click or keyboard selection instead."}));
                        continue 'observe;
                    }
                    if let Some((fail_turn, app, failed_op)) = last_failure.take()
                        && turns.saturating_sub(fail_turn) <= 3
                    {
                        crate::memory::record_pitfall(&app, &failed_op, "select_text");
                    }
                    self.check(true)?;
                    crate::diagnostic::effect(crate::diagnostic::Effect::SelectionVerified);
                    let label = crate::i18n::bi("Text selected.", "Текст выделен.");
                    self.result = Some(label.into());
                    emit(label.into());
                    return Ok(());
                }
                let result = match self.native_step(&registry, act, value, cfg, task) {
                    Ok(r) => r,
                    Err(e) if act == "browser_read" && e.starts_with("CDP:") => {
                        stagnant_turns = stagnant_turns.saturating_add(1);
                        let app_name = probe::image_path(probe::owner_of(probe::hwnd(window)).0)
                            .and_then(|p| std::path::Path::new(&p).file_stem().map(|s| s.to_string_lossy().into_owned()))
                            .unwrap_or_default();
                        last_failure = Some((turns, app_name, "browser_read".into()));
                        last_note = Some(json!({"action":"unavailable","effect":"browser_read (CDP) unavailable in this window. Read from screenshot and UIA instead."}));
                        continue 'observe;
                    }
                    Err(e) if matches!(act, "objects" | "media") && e != BLOCKED => {
                        stagnant_turns = stagnant_turns.saturating_add(1);
                        last_note = Some(json!({"action":"unavailable","effect":format!("{act} unavailable here. Inspect the screenshot and UIA directly instead.")}));
                        continue 'observe;
                    }
                    Err(e) if is_win && e != BLOCKED => {
                        stagnant_turns = stagnant_turns.saturating_add(1);
                        last_note = Some(json!({"action":"unavailable","effect":format!("Window action failed ({e}). Use exact integer hwnd from windows.")}));
                        continue 'observe;
                    }
                    Err(e) => return Err(e),
                };
                if matches!(act, "focus_window" | "restore_window") {
                    self.wait(40)?;
                }
                let now_hwnd = crate::scene::window();
                if matches!(act, "focus_window" | "restore_window") {
                    let cap_raw = String::from_utf16_lossy(&browsing::caption(now_hwnd));
                    let cap: String = if private_text(&cap_raw) || (!cfg.key.is_empty() && cap_raw.contains(&cfg.key)) {
                        "[private]".to_owned()
                    } else {
                        cap_raw.chars().take(80).collect()
                    };
                    if now_hwnd == window {
                        stagnant_turns = stagnant_turns.saturating_add(1);
                        if stagnant_turns >= 2 {
                            cascade.unchanged();
                        }
                        last_note = Some(json!({"action":"already_focused","effect":format!("Window '{cap}' (hwnd={now_hwnd}) is ALREADY foreground. Do NOT call focus_window again. Continue directly in this window (e.g. press ctrl+s, type_text, click) or return done if finished.")}));
                        continue 'observe;
                    }
                    stagnant_turns = 0;
                    history.push(json!({"action":act,"value":value,"effect":format!("Switched foreground to '{cap}' (hwnd={now_hwnd}).")}));
                } else {
                    stagnant_turns = 0;
                    history.push(json!({"action":act,"value":value,"effect":result}));
                }
                completed_steps += 1;
                let fp = crate::settings::digest(step.to_string().as_bytes())?;
                cascade.commit(slot, fp);
                if !multi_step && step["finish"] == true && matches!(act, "maximize_window"|"minimize_window"|"restore_window") {
                    self.check(true)?;
                    let label = match act {
                        "minimize_window" => crate::i18n::bi("Window minimized.", "Окно свёрнуто."),
                        "maximize_window" => crate::i18n::bi("Window maximized.", "Окно развёрнуто."),
                        _ => crate::i18n::bi("Window restored.", "Окно восстановлено."),
                    };
                    self.result = Some(label.into());
                    emit(label.into());
                    return Ok(());
                }
                continue 'observe;
            }

            steps = if guide_only {
                match guide_steps(steps) {
                    Ok(s) => s,
                    Err(_) if !malformed => {
                        malformed = true;
                        last_note = Some(json!({"action":"unavailable","effect":"Guidance only. Return highlight with @id or x,y, or answer in words. No input."}));
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            } else { steps };
            malformed = false;

            for a in &steps {
                if ["id", "from_id", "to_id"].iter().any(|k| a.get(*k).is_some_and(|id| ax.get(id).is_err())) {
                    last_note = Some(json!({"action":"invalid_plan","effect":"Target @id not found on current screen. Use integer x,y (0..1000) instead."}));
                    self.wait(60)?;
                    continue 'observe;
                }
                if let Err(e) = ax.check_request(a, task) {
                    if matches!(e.as_str(), "Нет такого элемента на текущем экране" | "Ввод доступен только для поля"
                        | "Элемент не поддерживает ax" | "Элемент не поддерживает переключение" | "Неизвестное сочетание клавиш")
                    {
                        last_note = Some(json!({"action":"invalid_plan","effect":format!("Step rejected ({e}). Use coordinate click/drag (0..1000), type_text, or valid press key name.")}));
                        continue 'observe;
                    }
                    return Err(e);
                }
            }

            let mut steps_iter = steps.into_iter().peekable();
            let mut batch_idx = 0usize;
            while let Some(mut a) = steps_iter.next() {
                let step_i = batch_idx;
                batch_idx += 1;
                self.active()?;
                if !scene.current() { continue 'observe; }
                let kind = a["action"].as_str().unwrap_or_default().to_owned();
                let v = a["value"].as_str().unwrap_or_default().to_owned();

                if kind == "wait_for" {
                    let _ = self.wait_for(&a, &ax, &guard)?;
                    continue;
                }
                if kind == "error" {
                    if !fallback && !guide_only && !sensitive(&v) && !private_text(&v)
                        && (completed_steps == 0
                            || v.trim().is_empty()
                            || ["not found","cannot find","not visible","не найден","не наш","не вижу"].iter().any(|m| v.to_lowercase().contains(m)))
                    {
                        fallback = true;
                        if completed_steps == 0 || v.trim().is_empty() {
                            cascade.unchanged();
                        }
                        last_note = Some(json!({"action":"unavailable","effect":"Do not give up with an empty error. Inspect the screenshot/UI, dismiss popups/cookies, click a visible target, or use browser_read + open_url to make concrete progress."}));
                        continue 'observe;
                    }
                    return Err(v);
                }
                if kind == "highlight" && !guide_only {
                    stagnant_turns = stagnant_turns.saturating_add(1);
                    last_note = Some(json!({"action":"invalid_plan","effect":"Execution task: do not use highlight. Perform the action directly."}));
                    continue 'observe;
                }
                if matches!(kind.as_str(), "done" | "say" | "answer" | "highlight") {
                    if multi_step && kind == "done" && !guide_only && !done_verified && completed_steps > 0 {
                        done_verified = true;
                        // Escalate verification to the next stronger planner instead of re-asking
                        // the same fast/low-effort slot that just tried to exit early.
                        cascade.unchanged();
                        if self.trace { println!("done_verified=true"); }
                        let needs_typing = ["допиши", "напиши", "введи", "type ", "write ", "add line", "добавь строку"]
                            .iter().any(|w| request.contains(w));
                        let did_type = history.iter().any(|h| h["action"] == "type");
                        let needs_tabs = ["вкладк", "tab", "две статьи", "2 статьи", "два матча", "2 матча", "two articles"]
                            .iter().any(|w| request.contains(w));
                        let extra = if needs_typing && !did_type {
                            " You have NOT typed any text yet! Type the requested text, save if asked, and verify it on screen."
                        } else if needs_tabs && !history.iter().any(|h| matches!(h["action"].as_str(), Some("open_url" | "browser_read"))) {
                            " Confirm ALL requested tabs are actually open in the browser (use browser_read + open_url or ctrl+click links if needed)."
                        } else {
                            ""
                        };
                        last_note = Some(json!({"action":"verify_all","effect":format!("Before finishing this multi-step task, inspect the current screen and confirm EVERY requested step (including typing, saving, opening all tabs, drawing all requested parts, or final state) is visibly complete.{extra} Perform any missing step now, or return done again ONLY if 100% verified.")}));
                        continue 'observe;
                    }
                    let hint = a.get("highlight").or_else(|| (kind == "highlight").then_some(&a));
                    let mark = hint.filter(|_| guide_only).map(|h| ax.annotation(h)).transpose()?;
                    if !guard.valid() || !scene.current() { continue 'observe; }
                    let answer = if !v.is_empty() { v.as_str() }
                        else if mark.is_some() { crate::i18n::hint(crate::i18n::Key::Here) }
                        else { crate::i18n::hint(crate::i18n::Key::Done) };
                    if self.origin.is_none() || mark.is_some() {
                        self.caption = Some((window, answer.to_owned(), mark));
                    }
                    if self.origin.is_some()
                        && answer.chars().count() <= 180
                        && !answer.contains("http")
                        && !answer.contains('@')
                    {
                        self.nav.respond(answer);
                    }
                    let text = format!("Ответ · {answer}");
                    self.result = Some(text.clone());
                    if self.origin.is_none() { emit(text); }
                    if self.trace {
                        println!("action={kind} ms=0 total_ms={}", started.elapsed().as_millis());
                    }
                    return Ok(());
                }

                let tick = Instant::now();
                capture(device)?;
                let cap = device.as_mut().ok_or(STALE)?;
                if tray && (step_i > 0 || !matches!(kind.as_str(),"click"|"right_click"|"double_click"|"move"|"wait")) {
                    last_note = Some(json!({"effect":"Tray crop: one pointer action per observation."}));
                    continue 'observe;
                }
                let valid = if step_i > 0 && matches!(kind.as_str(), "drag" | "stroke") {
                    scene.check(cap)
                } else {
                    validate(&mut scene, cap, &ax, &a)
                };
                if valid.is_err() {
                    self.wait(70)?;
                    continue 'observe;
                }
                self.active()?;
                if kind == "ax" && let Some(id) = a.get("id") {
                    let target = ax.get(id)?;
                    if let Err(e) = self.nav.observer().verify(target, &guard) {
                        if transient_uia(&e) && transient < 6 { transient += 1; retries = retries.saturating_sub(1); }
                        last_note = Some(json!({"action":"unavailable","effect":"Target changed. Use fresh UI or x,y coordinates."}));
                        self.wait(80)?;
                        continue 'observe;
                    }
                }
                let field = if kind == "type" { crate::duplex::focused_edit(window) } else { None };
                if kind == "drag" && a.get("from_id").is_none()
                    && ax.point(&a, false).ok() == ax.point(&a, true).ok()
                {
                    stagnant_turns = stagnant_turns.saturating_add(1);
                    last_note = Some(json!({"action":"invalid_plan","effect":"drag start (x,y) and end (x2,y2) are identical; choose two distinct points."}));
                    continue 'observe;
                }
                let sample = feedback::Before::sample(&mut scene, &ax, &a)?;
                if self.trace { println!("begin={kind} t_ms={}", started.elapsed().as_millis()); }

                match self.apply_focused(&a, &ax, &guard, task, field.as_ref()) {
                    Ok(()) => {}
                    Err(e) if matches!(kind.as_str(), "type" | "ax")
                        && (e.contains("безопасное поле ввода") || e.contains("Ввод прерван. Проверьте поле") || e == crate::duplex::TextWitness::ADDRESS_BUSY || e.contains("проверить введённый адрес"))
                        && guard.valid() =>
                    {
                        stagnant_turns = stagnant_turns.saturating_add(1);
                        let msg = if kind == "type" && field.is_none() {
                            "No editable text box is focused in this window. Click an input field first, OR for non-text apps (like Calculator/games) use 'press' with individual keys or click buttons directly."
                        } else {
                            "Field focus changed or was not ready during typing. Inspect the latest screenshot, click/double-click the exact target (or Ctrl+L for URL), and continue."
                        };
                        last_note = Some(json!({"action":"pending_focus","effect":msg}));
                        continue 'observe;
                    }
                    Err(e) if kind == "switch" && matches!(e.as_str(), "fixture_switch_missing"|"fixture_switch_ambiguous"|"fixture_switch_wrong_peer"|"focus change refused") => {
                        last_note = Some(json!({"action":"unavailable","effect":"No unique matching window. Use exact title or focus_window with hwnd."}));
                        continue 'observe;
                    }
                    Err(e) if !fallback && matches!(kind.as_str(), "open" | "switch") && e.starts_with("open_not_found:") => {
                        fallback = true;
                        last_note = Some(json!({"action":"unavailable","effect":"App not found by that name. Try another app name, Start menu, or browser."}));
                        continue 'observe;
                    }
                    Err(e) => return Err(e),
                }

                if folder_only {
                    let target = destination(&a)?;
                    let name = std::path::Path::new(&target).file_name().and_then(|n| n.to_str()).ok_or(STALE)?;
                    let h = crate::scene::window();
                    if exe_of(h) != "explorer.exe" || !title_matches(probe::hwnd(h), name) { return Err(STALE.into()); }
                    println!("folder_confirmed=true");
                    return Ok(());
                }

                if matches!(kind.as_str(), "click" | "double_click" | "right_click" | "drag") {
                    if let Ok(pt) = ax.point(&a, kind == "drag") {
                        let [x, y] = ax.coords(pt);
                        last_pointer = Some((view, (x as u32, y as u32)));
                    }
                } else if kind == "stroke"
                    && let Some(pts) = a["points"].as_array()
                    && pts.len() >= 2
                    && let (Some(x), Some(y)) = (pts[pts.len() - 2].as_u64(), pts[pts.len() - 1].as_u64())
                {
                    last_pointer = Some((view, (x as u32, y as u32)));
                }
                if kind == "click" && let (Some(cx), Some(cy)) = (a["x"].as_i64(), a["y"].as_i64()) {
                    let hits = recent_clicks.iter().filter(|(px, py)| (px - cx).abs() <= 14 && (py - cy).abs() <= 14).count();
                    if hits >= 2 {
                        last_note = Some(json!({"action":"repeat_hint","effect":format!("Clicked near ({cx},{cy}) {} times recently. Check red + and pick a DIFFERENT visible control or offset.", hits + 1)}));
                    }
                    if recent_clicks.len() >= 10 { recent_clicks.pop_front(); }
                    recent_clicks.push_back((cx, cy));
                }

                if kind != "wait" {
                    if self.trace && completed_steps == 0 { println!("first_action_ms={}", started.elapsed().as_millis()); }
                    completed_steps += 1;
                    if let Ok(fp) = ax.signature(&a, field.as_ref()) {
                        cascade.commit(slot, fp);
                    }
                }
                retries = 0;
                transient = 0;

                let edit = kind == "type" || (kind == "ax" && !v.is_empty());
                let target_node = a.get("id").and_then(|id| ax.get(id).ok()).or(field.as_ref());
                feedback::sanitize(&mut a, target_node, task);
                if edit {
                    a["delivery"] = self.text_result();
                    if self.verified_note && a["value"] != "[private]" {
                        self.session_memory.remember("Entered text", &cfg.key, a["value"].as_str().unwrap_or_default());
                    }
                }
                if let Some(before) = sample {
                    a["_pending"] = json!(pending.len());
                    pending.push(before);
                }
                if history.len() >= 96 { history.remove(0); }
                history.push(a.clone());

                if self.trace {
                    println!("action={kind} ms={} total_ms={}", tick.elapsed().as_millis(), started.elapsed().as_millis());
                }

                if kind == "press" {
                    let key = v.to_ascii_lowercase().replace("control+", "ctrl+");
                    if !multi_step && matches!(key.as_str(), "ctrl+z"|"ctrl+y"|"ctrl+shift+z"|"alt+backspace") && steps_iter.peek().is_none() {
                        self.wait(65)?;
                        if guard.valid() {
                            let label = crate::i18n::bi("Done.", "Готово.");
                            self.result = Some(label.into());
                            emit(label.into());
                            return Ok(());
                        }
                    }
                    if steps_iter.peek().is_some() && guard.valid() {
                        self.wait(65)?;
                        continue;
                    }
                }
                if kind == "scroll" {
                    last_wheel = Some((window, hash));
                    transition = Some(Transition::new(window, hash, 160));
                    continue 'observe;
                }
                if kind == "switch" && self.trace && crate::lab::MEASURE.get().is_some() {
                    live::confirm_switch(window)?;
                }
                if matches!(kind.as_str(), "click" | "double_click")
                    && steps_iter.peek().is_some()
                    && scene.current() && guard.valid()
                {
                    self.wait(if kind == "double_click" { 85 } else { 65 })?;
                    continue;
                }
                if matches!(kind.as_str(), "open"|"open_url"|"open_path"|"switch"|"drag"|"stroke"|"click"|"double_click"|"move")
                    || (kind == "press" && v.eq_ignore_ascii_case("enter"))
                {
                    if steps_iter.peek().is_none() {
                        let ms = if kind == "press" { 220 } else if kind.starts_with("open") { 180 } else if kind == "move" { 150 } else if matches!(kind.as_str(), "drag" | "stroke") { 120 } else { 85 };
                        transition = Some(Transition::new(window, hash, ms));
                        continue 'observe;
                    }
                }
            }
        }
    }
}

fn native_tool(step:&Value)->bool {
    matches!(step["action"].as_str(),Some("list_windows"|"select_text"|"focus_window"|"maximize_window"|"minimize_window"|"restore_window"|"close_window"|"objects"|"browser_read"|"media"))
}
impl Drive {
    fn native_step(&mut self,registry:&window::WindowRegistry,kind:&str,value:&str,cfg:&Settings,task:&str)->ResultOf<Value>{
        self.active()?;
        if (!cfg.key.is_empty() && value.contains(&cfg.key))
            || (!registry.window_id(kind, value) && (private_text(value) || sensitive(value))) {
            return Err(BLOCKED.into());
        }
        let stop=self.stop.clone();
        let output=match kind {
            "objects"=>{
                if !crate::excel::foreground(){return Err(STALE.into())}
                let t=crate::excel::objects::read()?;
                if !t.current(){return Err(STALE.into())}
                json!({"numbers":t.numbers.iter().take(100).collect::<Vec<_>>(),"label":t.label})
            }
            "browser_read"=>{
                let request=cdp::read_request(value)?;
                let mut browser=std::mem::take(&mut self.browser);
                let trace=self.trace;
                let result=browser.run(request,cfg,&stop,||self.check(true),trace);
                self.browser=browser;
                json!(result?.chars().take(2800).collect::<String>())
            }
            "media"=>{
                let src=std::path::Path::new(value);
                if value.is_empty() || !task.contains(value) || !src.is_absolute() || value.starts_with('\\') || !src.is_file(){return Err(BLOCKED.into())}
                json!(crate::media::index(src,"--media-index",None,&stop)?)
            }
            _=>{
                if kind=="close_window" && !task.to_lowercase().split_whitespace().any(|s|matches!(s,"close"|"закрой"|"закрыть")){return Err(BLOCKED.into())}
                self.window_tool(registry,kind,value,task)?;
                json!("Window state checked. Inspect the new window snapshot.")
            }
        };
        let raw=output.to_string();
        if (!cfg.key.is_empty() && raw.contains(&cfg.key)) || private_text(&raw) {return Err(BLOCKED.into())}
        Ok(output)
    }
}
