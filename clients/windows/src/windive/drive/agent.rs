//! A plan is bound to one display, one foreground owner and one UIA snapshot.
//! Only completed steps survive a recapture. No element handle crosses threads.
pub(crate) mod live;
pub(crate) mod prefetch;
mod feedback;
mod arithmetic;
pub(super) mod browsing;
mod sketch;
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
        let _ = writeln!(f, "{entry}");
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
            if let Some(v) = s.get("value").and_then(Value::as_str).filter(|v| !v.is_empty()) {
                let safe = if private_text(v) || sensitive(v) {
                    "[redacted]".to_owned()
                } else {
                    v.chars().take(36).collect()
                };
                o.insert("val".into(), json!(safe));
            }
            Value::Object(o)
        })
        .collect()
}

#[derive(Default)]
pub(super) struct ClickGuard {
    last: Option<(isize, u128, Vec<Point>)>,
}

impl ClickGuard {
    fn reset(&mut self) {
        self.last = None;
    }
    fn check(&mut self, window:isize, layout:u128, at: Point) -> ResultOf<()> {
        if self.last.as_ref().is_none_or(|(w,prev,_)| {
            *w!=window || (layout ^ *prev).count_ones()>8
        }) {
            self.last = Some((window,layout,Vec::new()));
        }
        let (_,_,points)=self.last.as_mut().ok_or(STALE)?;
        let near=points.iter().filter(|p|p.0.abs_diff(at.0)<=18 && p.1.abs_diff(at.1)<=18).count();
        if near>=2 || points.len()>=6 {
            return Err(crate::i18n::bi("Repeated clicks without a visible change. Stopped.",
                "Экран не меняется. Повторные нажатия остановлены.").into());
        }
        points.push(at);
        Ok(())
    }

    fn before(&mut self, scene:&mut panorama::Scene, ax:&Targets, step:&Value)->ResultOf<()> {
        match step["action"].as_str() {
            Some("click"|"double_click"|"right_click") =>
                self.check(scene.window,scene.layout_hash()?,ax.point(step,false)?),
            Some("wait"|"move"|"wait_for")=>Ok(()),
            _=>{self.last=None; Ok(())}
        }
    }
}
#[test]
fn stop_repeated_clicks_despite_jpeg_noise() {
    let mut c=ClickGuard::default();
    c.check(1,0,(110,270)).unwrap();
    c.check(1,1,(115,273)).unwrap();
    assert!(c.check(1,3,(120,268)).is_err());
    c.check(1,u128::MAX,(110,270)).unwrap();
    for x in 1..6 { c.check(1,u128::MAX,(110+x*30,270)).unwrap(); }
    assert!(c.check(1,u128::MAX,(502,8)).is_err());
    c.check(2,u128::MAX,(502,8)).unwrap();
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
fn new_view_key(step: &Value) -> Option<&'static str> {
    if step["action"] != "press" { return None; }
    let key = step["value"].as_str()?.to_ascii_lowercase().replace("control", "ctrl").replace(' ', "");
    match key.as_str() {
        "ctrl+n" => Some("ctrl+n"),
        "ctrl+t" => Some("ctrl+t"),
        "ctrl+shift+n" | "shift+ctrl+n" => Some("ctrl+shift+n"),
        _ => None,
    }
}

// Do not re-open a submitted address in the system browser. The planner
// sees redacted history, so compare only short-lived digests in this task.
#[derive(Default)]
struct Navigation {
    typed: Option<[u8; 32]>,
    submitted: Option<[u8; 32]>,
    destinations: std::collections::BTreeSet<[u8;32]>,
    navigated: bool,
    awaiting_page: bool,
}
impl Navigation {
    fn address(step: &Value) -> ResultOf<Option<[u8; 32]>> {
        let value = step["value"].as_str().unwrap_or("").trim();
        if value.starts_with("https://") || value.starts_with("http://") {
            let (scheme,tail)=value.split_once("://").ok_or(STALE)?;
            let at=tail.find(['/', '?', '#']).unwrap_or(tail.len());
            let (host,path)=tail.split_at(at);
            let path=if path.is_empty(){"/"}else{path};
            let canonical=format!("{scheme}://{}{path}",host.to_ascii_lowercase().trim_end_matches(if scheme=="https"{":443"}else{":80"}));
            return settings::digest(canonical.as_bytes()).map(Some);
        }
        Ok(None)
    }
    fn pending_focus(&self, history:&[Value])->bool {
        self.typed.is_none() && self.submitted.is_none() && !self.awaiting_page
            && history.iter().rev().find(|v|v["action"]!="unavailable")
                .is_some_and(|v|v["action"]=="press" && v["value"]=="ctrl+l")
    }
    fn duplicate(&self, step: &Value) -> ResultOf<bool> {
        if self.awaiting_page && browsing::enter(step) {return Ok(true);}
        Ok(matches!(step["action"].as_str(),Some("open_url"|"type"|"ax"))
            && Self::address(step)?.is_some_and(|url| self.destinations.contains(&url)
                || (step["action"] != "open_url" && self.typed == Some(url))))
    }
    fn committed(&mut self, step: &Value) -> ResultOf<()> {
        self.navigated |= browsing::transition(step);
        match step["action"].as_str() {
            Some("wait"|"move"|"wait_for") => {}
            Some("press") if step["value"]=="ctrl+l" => {}
            _ => self.awaiting_page = step["action"]=="open_url"
                || browsing::enter(step) && self.typed.is_some(),
        }
        match step["action"].as_str() {
            Some("ax" | "type") => self.typed = Self::address(step)?,
            Some("open_url") => {
                self.typed = None;
                self.submitted = Self::address(step)?;
            }
            Some("press") if step["value"].as_str().is_some_and(|k|
                k.eq_ignore_ascii_case("enter") || k.eq_ignore_ascii_case("return")) => {
                if let Some(address) = self.typed.take() { self.submitted = Some(address); }
            }
            Some("wait" | "move" | "wait_for") => {}
            _ => self.typed = None,
        }
        if let Some(url)=self.submitted { self.destinations.insert(url); }
        Ok(())
    }
}

#[test]
fn resume_only_an_unfinished_address_focus() {
    let mut nav=Navigation::default();
    let history=[action("press","ctrl+l")];
    assert!(!nav.pending_focus(&[]));
    assert!(nav.pending_focus(&history));
    nav.committed(&action("type","https://example.org")).unwrap();
    assert!(!nav.pending_focus(&history));
    nav.committed(&action("press","enter")).unwrap();
    assert!(!nav.pending_focus(&history));
    assert!(nav.duplicate(&action("press","enter")).unwrap());
}
#[test]
fn navigation_does_not_repeat_a_submitted_url() {
    let mut nav = Navigation::default();
    let target = json!({"action":"open_url","value":"https://example.org/A"});
    nav.committed(&json!({"action":"type","value":target["value"]})).unwrap();
    assert!(!nav.duplicate(&target).unwrap());
    assert!(nav.duplicate(&json!({"action":"type","value":"https://EXAMPLE.org:443/A"})).unwrap());
    assert!(nav.duplicate(&json!({"action":"ax","value":target["value"]})).unwrap());
    nav.committed(&json!({"action":"press","value":"Enter"})).unwrap();
    assert!(nav.duplicate(&target).unwrap());
    let next = json!({"action":"open_url","value":"https://example.org/a"});
    assert!(!nav.duplicate(&next).unwrap());
    nav.committed(&next).unwrap();
    assert!(nav.duplicate(&next).unwrap());
    assert!(nav.duplicate(&target).unwrap());
    assert!(nav.duplicate(&json!({"action":"type","value":"https://EXAMPLE.org:443/A"})).unwrap());
}

#[test]
fn page_reobservation_cannot_resubmit_enter_without_a_new_edit() {
    let mut nav = Navigation::default();
    let enter=action("press","enter");
    nav.committed(&action("type","https://example.org")).unwrap();
    assert!(!nav.duplicate(&enter).unwrap());
    nav.committed(&enter).unwrap();
    nav.committed(&action("wait","200")).unwrap();
    assert!(nav.duplicate(&action("press","Return")).unwrap());
    nav.committed(&action("press","ctrl+l")).unwrap();
    assert!(nav.duplicate(&enter).unwrap());
    nav.committed(&action("type","other input")).unwrap();
    assert!(!nav.duplicate(&enter).unwrap());
}

#[test]
fn new_view_shortcuts_have_stable_identity() {
    let key = |s| new_view_key(&json!({"action":"press","value":s}));
    assert_eq!(key("Control + N"), Some("ctrl+n"));
    assert_eq!(key("Shift+Ctrl+N"), key("CTRL+SHIFT+N"));
    assert_ne!(key("Ctrl+T"), key("ctrl+n"));
    assert_eq!(key("down"), None);
    assert_eq!(new_view_key(&json!({"action":"type","value":"ctrl+n"})), None);
}

pub(super) fn guidance(task: &str) -> bool {
    let lower = task.trim().to_lowercase();
    let q = lower.trim_start_matches("компьютер").trim_start_matches([',', ' ']);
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
fn selection_only(request:&str) -> bool {
    let mut quote = None;
    let words: String = request.chars().map(|ch| {
        if let Some(end) = quote {
            if ch == end { quote = None; }
            return ' ';
        }
        quote = match ch { '«'=>Some('»'), '“'=>Some('”'), '"'=>Some('"'), _=>None };
        if quote.is_some() {' '} else {ch}
    }).collect();
    !requested_write(&words) && words.split(|c: char| !c.is_alphabetic())
        .any(|w| matches!(w,"выдели"|"выделить"|"выделите"|"select"))
}
fn selection_would_edit(a:&Value)->bool {
    match a["action"].as_str() {
        Some("type"|"type_text") => true,
        Some("ax") => a["op"]!="focus" || a["value"].as_str().is_some_and(|v|!v.is_empty()),
        Some("close_window"|"drag"|"open_path"|"open_url"|"open"|"media"|"sketch") => true,
        Some("press") => {
            let key=a["value"].as_str().unwrap_or_default().to_ascii_lowercase();
            let base=key.rsplit('+').next().unwrap_or("");
            !matches!(base,"home"|"end"|"left"|"right"|"up"|"down"|"pageup"|"pagedown"|"esc"|"escape")
                && !matches!(key.as_str(),"ctrl+a"|"control+a")
        }
        _=>false
    }
}

#[test]
fn selecting_cannot_write_even_in_a_mixed_batch(){
    assert!(selection_only("перейди в редактор и выдели название"));
    assert!(selection_only("слово «пример» выдели"));
    assert!(selection_would_edit(&json!({"action":"ax","op":"activate","value":""})));
    assert!(!selection_only("напечатай select"));
    assert!(!selection_only("вставь запрос «select имя»"));
    for step in [json!({"action":"type","value":"x"}),json!({"action":"ax","value":"x"}),json!({"action":"press","value":"ctrl+v"})] {
        assert!(selection_would_edit(&step));
    }
    assert!(!selection_would_edit(&json!({"action":"press","value":"ctrl+shift+left"})));
}

fn requested_write(request:&str)->bool {
    let mut previous="";
    for w in request.split(|c:char| !c.is_alphabetic() && c!='\'').filter(|s| !s.is_empty()) {
        if matches!(w,"напечатай"|"впиши"|"запиши"|"введи"|"type"|"write") &&
            !matches!(previous,"не"|"нельзя"|"not"|"never"|"don't"|"без") {return true;}
        previous=w;
    }
    false
}

// A single-result handoff is not a generic editor operation. A second
// planner response can target another UIA id for the same document.
// Keep only the target handle as a receipt, never the text that was sent.
fn writes_result(step: &Value, result: Option<&str>) -> bool {
    let Some(n) = result.filter(|n| !n.is_empty()) else { return false; };
    matches!(step["action"].as_str(), Some("type" | "ax"))
        && step["value"].as_str().is_some_and(|s|
            s.split(|c:char| !c.is_ascii_digit() && !matches!(c, '.' | ',' | '-'))
                .any(|word| word.trim_end_matches(['.', ',']) == n))
}

// A successful view change is not a reply to a request for file details.
fn asks_file_size(request: &str) -> bool {
    ["размер", "size"].iter().any(|p| request.contains(p))
        && ["файл", "file"].iter().any(|p| request.contains(p))
        && ["назови", "прочит", "прочти", "сообщи", "read", "report", "tell me"].iter().any(|p| request.contains(p))
}

fn reports_size(step: &Value) -> bool {
    let Some(s) = step["value"].as_str() else { return false; };
    let mut after_digit = false;
    for part in s.split(|c:char| !c.is_alphanumeric()).filter(|s| !s.is_empty()) {
        let unit = part.trim_start_matches(|c:char| c.is_ascii_digit());
        let digit = unit.len() < part.len();
        if (digit || after_digit) && matches!(unit.to_lowercase().as_str(),
            "b"|"bytes"|"byte"|"kb"|"kib"|"mb"|"mib"|"gb"|"gib"|"tb"|"tib"|
            "б"|"байт"|"байта"|"байтов"|"кб"|"киб"|"мб"|"миб"|"гб"|"гиб"|"тб"|"тиб") {return true;}
        after_digit = digit && unit.is_empty();
    }
    false
}

#[test]
fn view_confirmation_is_not_file_metadata() {
    assert!(asks_file_size("прочитай размер файла"));
    assert!(!asks_file_size("измени размер окна"));
    for s in ["Report 10 KB", "Документ 1,4 МБ", "file 200bytes"] {
        assert!(reports_size(&json!({"value":s})));
    }
    for s in ["готово", "Doc123.xlsx", "колонка КБ", "2026"] {
        assert!(!reports_size(&json!({"value":s})));
    }
}

#[test]
fn repeat_result_is_recognized_across_input_methods() {
    for op in ["type", "ax"] {
        assert!(writes_result(&json!({"action":op,"value":"Итог 42."}),Some("42")));
        assert!(!writes_result(&json!({"action":op,"value":"Итог 420"}),Some("42")));
        assert!(!writes_result(&json!({"action":op,"value":"Сумма"}),None));
    }
    assert!(!writes_result(&json!({"action":"answer","value":"42"}),Some("42")));
}

#[test]
fn transfer_needs_an_actual_write_before_completion() {
    assert!(requested_write("переключись в блокнот и запиши результат"));
    assert!(!requested_write("переключись и не вводи, не напечатай ничего"));
    assert!(!requested_write("switch to the window but don't type"));
}

// Shrink only the first post-navigation observation. Keep the full image,
// stable control IDs and focus candidates. Never use a delta as authority to
// perform an action on an omitted control.
#[derive(Default)]
struct UiBase {
    owner: isize,
    rows: Vec<Value>,
    used: bool,
}
impl UiBase {
    fn update(&mut self, owner:isize, rows:&mut Vec<Value>, transitioned:bool) -> Option<std::collections::BTreeSet<String>> {
        if !transitioned {
            self.owner=owner;
            self.rows.clone_from(rows);
            return None;
        }
        if self.used || self.owner!=owner || rows.len()<16 {return None;}
        self.used=true;
        let keep=|i:usize,n:&Value| i<4 || self.rows.get(i)!=Some(n)
            || matches!(n["role"].as_str(), Some("edit"|"text"|"document"));
        let removed=rows.iter().enumerate().filter(|(i,n)| !keep(*i,n)).count();
        if removed<8 {return None;}
        let mut i=0;
        rows.retain(|n| {let v=keep(i,n); i+=1; v});
        Some(rows.iter().filter_map(|n|n["id"].as_str().map(str::to_owned)).collect())
    }
}
#[test]
fn delta_only_skips_unchanged_controls_once_in_the_same_window() {
    let mut base=UiBase::default();
    let mut rows:Vec<_>=(1..=25).map(|i|json!({"id":format!("@{i}"),"role":"button","name":"static"})).collect();
    rows[8]["role"]=json!("edit");
    assert!(base.update(1,&mut rows,false).is_none());
    assert!(base.update(2,&mut rows,true).is_none());
    rows[17]["name"]=json!("updated");
    let mut full=rows.clone();
    let ids=base.update(1,&mut rows,true).unwrap();
    assert!(ids.contains("@9") && ids.contains("@18") && !ids.contains("@17"));
    assert!(base.update(1,&mut full,true).is_none());
    assert_eq!(full.len(),25);
}

fn leaves_view(a:&Value)->bool {
    if matches!(a["action"].as_str(),Some("open"|"open_url"|"open_path"|"switch")) {return true;}
    if a["action"]!="press"{return false;}
    let key=a["value"].as_str().unwrap_or("").to_ascii_lowercase().replace("control","ctrl").replace(' ',"");
    let parts:Vec<_>=key.split('+').collect();
    parts.contains(&"win") || parts.contains(&"alt") && parts.iter().any(|k|matches!(*k,"tab"|"f4"|"esc"))
        || parts.contains(&"ctrl") && parts.iter().any(|k|matches!(*k,"n"|"t"|"tab"|"w"|"f4"|"pageup"|"pagedown"|"pgup"|"pgdn"|"lmouse")
          || k.len()==1 && k.as_bytes()[0].is_ascii_digit())
}

#[test]
fn current_view_contract_rejects_unrelated_processes_and_tab_changes(){
    for a in [action("open","Notepad"),action("open_path","Downloads"),action("switch","Mail"),
        action("press","Alt+Tab"),action("press","ctrl+shift+t"),action("press","ctrl+2"),action("press","control + W")]{
        assert!(leaves_view(&a));
    }
    assert!(!leaves_view(&action("press","ctrl+l")));
    assert!(!leaves_view(&action("press","ctrl+f")));
    assert!(!leaves_view(&action("press","alt+left")));
}

fn canvas_relaunch(steps:&[Value])->bool {
    steps.iter().any(leaves_view)
}
#[test]
fn an_active_canvas_cannot_be_replaced_by_a_second_editor(){
    for a in [action("open","Paint"),action("switch","Paint"),action("press","ctrl+n"),action("open_url","https://example.org")]{
        assert!(canvas_relaunch(&[a]));
    }
    assert!(!canvas_relaunch(&[action("done","ok")]));
}
// Reduced browser observation is never sufficient for clicks, field IDs,
// free text or arbitrary shortcuts. Every other plan needs a normal UIA pass.
fn location_batch(steps:&[Value])->bool {
    let [focus,text,enter]=steps else{return false;};
    focus["action"]=="press" && focus["value"]=="ctrl+l"
        && text["action"]=="type" && text["value"].as_str().is_some_and(|v|
            v.starts_with("https://") && destination(&action("open_url",v)).is_ok() && !v.contains('@')
            && !private_text(v) && !session::blocked(v))
        && enter["action"]=="press" && enter["value"]=="enter"
        && steps.iter().all(|a|a.get("id").is_none() && a.get("highlight").is_none() && !brain::forbidden_input(a))
}
#[test]
fn location_only_cannot_authorize_another_action(){
    let mut plan=[action("press","ctrl+l"),action("type","https://example.org"),action("press","enter")];
    assert!(location_batch(&plan));
    assert!(!location_batch(&plan[1..]));
    plan[2]=action("press","space");
    assert!(!location_batch(&plan));
    plan[2]=action("press","enter");
    for value in ["literal", "javascript:void(0)", "https://user@example.org"]{
        plan[1]=action("type",value);
        assert!(!location_batch(&plan));
    }
}

fn typing_field(
    confirmed: Option<LiveControl>,
    read: impl FnOnce() -> ResultOf<Option<LiveControl>>,
) -> ResultOf<Option<LiveControl>> {
    if confirmed.is_some() { Ok(confirmed) } else { read() }
}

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
    let found = typing_field(Some(field.clone()), || panic!("unexpected second read"))
        .unwrap()
        .unwrap();
    assert_eq!(found.rect, field.rect);
    assert!(typing_field(None, || Err(STALE.into())).is_err());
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
struct DeliverySignal {
    dir: std::fs::File,
    folder: std::path::PathBuf,
    op: Box<std::cell::UnsafeCell<windows::Win32::System::IO::OVERLAPPED>>,
    data: Box<std::cell::UnsafeCell<[u32; 2048]>>,
    pending: bool,
}

impl DeliverySignal {
    fn handle(&self) -> windows::Win32::Foundation::HANDLE {
        use std::os::windows::io::AsRawHandle;
        windows::Win32::Foundation::HANDLE(self.dir.as_raw_handle())
    }
    fn watch(folder: &std::path::Path) -> Option<Self> {
        use std::os::windows::fs::OpenOptionsExt;
        use windows::Win32::Storage::FileSystem::*;
        let dir=std::fs::OpenOptions::new().access_mode(FILE_LIST_DIRECTORY.0)
            .custom_flags((FILE_FLAG_BACKUP_SEMANTICS|FILE_FLAG_OVERLAPPED|FILE_FLAG_OPEN_REPARSE_POINT).0)
            .open(folder).ok()?;
        let mut signal=Self {dir,folder:folder.into(),pending:false,
            op:Box::new(std::cell::UnsafeCell::new(Default::default())),
            data:Box::new(std::cell::UnsafeCell::new([0;2048]))};
        signal.arm().then_some(signal)
    }
    fn arm(&mut self) -> bool {
        use windows::Win32::Storage::FileSystem::*;
        // The boxes stay at fixed addresses until completion, including on early return.
        unsafe {
            *self.op.get()=Default::default();
            self.pending=ReadDirectoryChangesW(self.handle(),self.data.get().cast(),8192,false,
                FILE_NOTIFY_CHANGE_FILE_NAME,None,Some(self.op.get()),None).is_ok();
        }
        self.pending
    }
    fn changed(&self) -> bool {
        use windows::Win32::{Foundation::WAIT_OBJECT_0, System::Threading::WaitForSingleObject};
        self.pending && unsafe { WaitForSingleObject(self.handle(), 0) == WAIT_OBJECT_0 }
    }
    fn completed(&mut self, request:&str) -> Option<u64> {
        use windows::Win32::{System::IO::GetOverlappedResult,Storage::FileSystem::*};
        use std::os::windows::fs::{OpenOptionsExt,MetadataExt};
        let mut found=None;
        let mut count=0;
        while self.changed() {
            let mut bytes=0;
            self.pending=false;
            // The file handle is signalled and there is no other I/O on it.
            unsafe { GetOverlappedResult(self.handle(),self.op.get(),&mut bytes,true).ok()?; }
            if bytes==0 || count>=8 {return None}
            count+=1;
            let data=self.data.get_mut();
            let mut i=0;
            while i+3<=bytes as usize/4 {
                let next=data[i] as usize;
                let kind=FILE_ACTION(data[i+1]);
                let len=data[i+2] as usize;
                if i*4+12+len>bytes as usize || len%2!=0 {return None}
                if kind==FILE_ACTION_ADDED || kind==FILE_ACTION_RENAMED_NEW_NAME {
                    let name=String::from_utf16(&data[i+3..].iter().flat_map(|w| [*w as u16, (*w>>16) as u16])
                        .take(len/2).collect::<Vec<_>>()).ok()?;
                    if let Some((_,ext))=name.rsplit_once('.')
                        && !name.contains(['\\','/',':']) && !name.starts_with('.')
                        && !matches!(ext.to_ascii_lowercase().as_str(),"tmp"|"part"|"partial"|"crdownload"| "download")
                        && ext.len()>=2 && request.split(|c:char|!c.is_alphanumeric()).any(|w| w.eq_ignore_ascii_case(ext)) {
                        let path=self.folder.join(name);
                        if found.as_ref().is_some_and(|prev|prev!=&path){return None}
                        found=Some(path);
                    }
                }
                if next==0 {break}
                if next<12+len || next%4!=0 {return None}
                i+=next/4;
            }
            if !self.arm(){return None}
        }
        // Metadata only. Refuse active writers, links and empty placeholders.
        let f=std::fs::OpenOptions::new().access_mode(0).share_mode(FILE_SHARE_READ.0)
            .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(found?).ok()?;
        let m=f.metadata().ok()?;
        (m.is_file() && m.len()>0 && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0==0).then_some(m.len())
    }
}
impl Drop for DeliverySignal {
    fn drop(&mut self) {
        use windows::Win32::System::IO::{CancelIoEx, GetOverlappedResult};
        if self.pending {
            // Cancellation can race completion. Drain before dropping either box.
            unsafe {
                let _=CancelIoEx(self.handle(),Some(self.op.get()));
                let _=GetOverlappedResult(self.handle(),self.op.get(),&mut 0,true);
            }
        }
    }
}

#[test]
fn delivery_waits_for_rename_and_releases_handle() {
    use std::fs;
    let dir=std::env::temp_dir().join(format!("WinDive-notify-{}",std::process::id()));
    fs::create_dir(&dir).unwrap();
    let partial=dir.join("result.xml.crdownload");
    let final_path=dir.join("result.xml");
    let mut watch=DeliverySignal::watch(&dir).unwrap();
    let poll=|w:&mut DeliverySignal|{
        for _ in 0..100 {
            if w.changed(){return w.completed("download xml")}
            std::thread::sleep(Duration::from_millis(5));
        }
        panic!("missing directory notification");
    };
    fs::write(&partial,b"<doc/>").unwrap();
    assert_eq!(poll(&mut watch),None);
    fs::rename(&partial,&final_path).unwrap();
    assert_eq!(poll(&mut watch),Some(6));
    drop(watch);
    fs::remove_file(final_path).unwrap();
    fs::remove_dir(dir).unwrap();
}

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
fn in_page_delivery(request: &str) -> bool {
    ["экспорт", "export", "скача", "download", "сохрани", "save"]
        .iter().any(|s| request.contains(s))
        && !["папк", "проводник", "загрузк", "директори", "folder", "explorer", "directory", "downloads", ":\\"]
            .iter().any(|s| request.contains(s))
}

// A changed frame does not make a committed single click safe to replay.
fn replayed_commit(last: &Value, next: &Value) -> bool {
    last["finish"]==true && last["action"]=="click" && next["action"]=="click"
        && ["x","y"].iter().all(|&axis| last[axis].as_i64().zip(next[axis].as_i64())
            .is_some_and(|(a,b)| a.abs_diff(b)<=3))
}

fn replay_guard(
    last: &Value,
    next: &Value,
    completed_steps: usize,
    replay_redirect: &mut Option<usize>,
) -> Result<bool, String> {
    if !replayed_commit(last, next) {
        return Ok(false);
    }
    if *replay_redirect == Some(completed_steps) {
        return Err("Повторный клик остановлен. Проверьте результат первого нажатия.".into());
    }
    *replay_redirect = Some(completed_steps);
    Ok(true)
}

#[test]
fn committed_click_replay_stops_without_progress() {
    let last = json!({"action":"click","finish":true,"x":170,"y":90});
    let same = json!({"action":"click","x":169,"y":92});
    let changed = json!({"action":"click","x":210,"y":90});
    let mut redirect = None;

    assert_eq!(replay_guard(&last, &same, 1, &mut redirect), Ok(true));
    assert!(replay_guard(&last, &same, 1, &mut redirect).is_err());
    assert_eq!(replay_guard(&last, &changed, 1, &mut redirect), Ok(false));
    assert_eq!(replay_guard(&last, &same, 2, &mut redirect), Ok(true));
}

#[test]
fn committed_click_is_not_a_second_insert() {
    let previous=json!({"action":"click","finish":true,"x":170,"y":90});
    assert!(replayed_commit(&previous,&json!({"action":"click","x":169,"y":92})));
    assert!(!replayed_commit(&previous,&json!({"action":"click","x":181,"y":90})));
    assert!(!replayed_commit(&previous,&json!({"action":"press","value":"enter"})));
}

#[test]
fn web_delivery_scope() {
    for q in ["export as pdf", "скачай отчёт", "save a local copy"] {
        assert!(in_page_delivery(q));
    }
    for q in ["открой загрузки", "скачай и открой папку", "export then show in explorer", r"save to c:\temp"] {
        assert!(!in_page_delivery(q));
    }
}

fn browser(window: isize) -> bool {
    window::is_browser(window)
}
fn calculator(window:isize)->bool {
    crate::apps::is_calc_exe(&exe_of(window))
        || probe::image_path(probe::owner_of(probe::hwnd(window)).0)
            .is_some_and(|path|crate::apps::is_calc_exe(&path))
}
fn display_node(n:&LiveControl)->bool {
    if private_text(&n.name) || n.name.is_empty() {return false}
    let label=n.name.trim().to_lowercase();
    n.id.eq_ignore_ascii_case("CalculatorResults")
        || ["display is","на экране","выражение"].iter().any(|s|label.starts_with(s))
        || n.kind==crate::platform::uia::control::TEXT && label.chars().any(|c|c.is_ascii_digit())
            && label.chars().all(|c|c.is_ascii_digit() || " .,−-+".contains(c))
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
fn viewport_jump(a: &Value) -> bool {
    if a["action"] != "press" { return false; }
    let key = a["value"].as_str().unwrap_or("").to_ascii_lowercase()
        .replace("control", "ctrl").replace(' ', "");
    matches!(key.as_str(), "ctrl+home" | "ctrl+end" | "pagedown" | "pageup")
}
fn browser_shortcut(a:&Value)->bool {
    a["action"]=="press" && matches!(a["value"].as_str().unwrap_or("").to_ascii_lowercase()
        .replace("control","ctrl").replace(' ',"").as_str(),"ctrl+t"|"ctrl+l"|"ctrl+tab"|"alt+left"|"alt+right"|"ctrl+shift+tab")
}
#[test]
fn browser_moves_and_calculator_readout() {
    for v in ["Control + T","ctrl+l","Ctrl+Tab","Alt+Left"] {assert!(browser_shortcut(&action("press",v)))}
    assert!(!browser_shortcut(&action("type","ctrl+t")));
    assert!(viewport_jump(&action("press","Control + Home")));
    assert!(viewport_jump(&action("press","ctrl+end")));
    assert!(!viewport_jump(&action("type","ctrl+end")));
    assert!(!viewport_jump(&action("press","ctrl+l")));
    let mut n=LiveControl {kind:crate::platform::uia::control::TEXT,name:"408".into(),..Default::default()};
    assert!(display_node(&n));
    n.name="Password 123".into();
    assert!(!display_node(&n));
    n.name="На экране 408".into();
    let mut nodes=[LiveControl{focus:true,..Default::default()},n];
    Targets::rank(&mut nodes,"",true);
    assert!(display_node(&nodes[0]));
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
        let calc=calculator(guard.window);
        let deadline = Instant::now() + Duration::from_millis(if browser && opening {1100} else {900});
        let mut nodes = Vec::new();
        let watcher = nav.observer();
        let budgets=if browser { [480,310,260] } else { [350,230,230] };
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
                watcher.cached().filter(|f|browser && f.time>=deadline-Duration::from_millis(if opening {1100}else{900}))
            });
            if let Some(f) = read
                && f.window == guard.window
                && f.valid()
            {
                nodes = f.nodes;
                view.filter(&mut nodes);
                nodes.retain(|n| (n.actionable() || calc && display_node(n)) && n.rect[0] < n.rect[2] && n.rect[1] < n.rect[3]);
                if !nodes.is_empty() || !opening && !browser || browser && !opening && attempt>=1 {
                    break;
                }
            }
            if attempt < 2 && guard.valid() {
                thread::sleep(Duration::from_millis(25).min(deadline.saturating_duration_since(Instant::now())));
            }
        }
        Self::rank(&mut nodes,task,calc);
        // Keep all visible controls for sensitive hit tests. Only expose the ranked prefix.
        Self {
            window: guard.window,
            nodes,
            bounds: scene.image_bounds,
        }
    }
    fn rank(nodes:&mut [LiveControl], task:&str, calc:bool){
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
            (!(calc && display_node(n)), !n.focus, crate::platform::uia::role(n.kind) != "menuitem", std::cmp::Reverse(score), !primary, n.name.trim().is_empty())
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
                json!({"id":format!("@{}",i+1),"role":crate::platform::uia::role(n.kind),
                "name":if private_text(&n.name) {String::from("[private]")} else {n.name.chars().take(name_limit).collect::<String>()},"bounds":[x,y,x2,y2],"focus":n.focus})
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
    fn button(&self, a: &Value) -> Option<&LiveControl> {
        let is_button = |n: &LiveControl| n.kind == crate::platform::uia::control::BUTTON;
        match a["action"].as_str()? {
            "ax" if a["op"] == "activate" => self.get(&a["id"]).ok().filter(|n| is_button(n)),
            "click" => {
                let (x, y) = self.point(a, false).ok()?;
                self.nodes.iter().find(|n| {
                    let [l, t, r, b] = n.rect;
                    is_button(n) && (l..r).contains(&x) && (t..b).contains(&y)
                })
            }
            _ => None,
        }
    }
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
        crop: bool, planner: bool,
    ) -> ResultOf<(panorama::Scene, crate::platform::backend::Frame, panorama::View)> {
        let start = Instant::now();
        loop {
            self.active()?;
            let number=self.nav.screen.number()?;
            let image=if planner { panorama::Scene::planner(cap,number) }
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

    fn wait_display(&mut self, g:&scene::Guard, ax:&Targets)->ResultOf<()> {
        let t=Instant::now();
        let old=ax.nodes.iter().find(|n|display_node(n)).map(|n|n.name.as_str());
        let mut last=None;
        let mut changed=false;
        while t.elapsed().as_millis()<380 {
            self.active()?;
            if !g.valid(){return Err(STALE.into());}
            if let Ok(f)=self.nav.observer().read(125) && f.valid() && f.window==g.window
                && let Some(n)=f.nodes.iter().find(|n|display_node(n)) {
                changed=old!=Some(n.name.as_str());
                if changed && last.as_ref()==Some(&n.name) {break;}
                last=Some(n.name.clone());
            }
            self.wait(16)?;
        }
        if self.trace {println!("calc_poll wait_ms={} changed={changed} display={}",t.elapsed().as_millis(),last.is_some());}
        Ok(())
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
        jpeg: Vec<u8>, preview: Option<Vec<u8>>) -> brain::Observation {
        brain::Observation { task: task.to_owned(), history,
            session_memory: self.session_memory.snapshot(), ui, jpeg, preview, windows: Value::Null,
            artwork:false, encoded:Default::default() }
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
        let mut history = Vec::new();
        let mut working_memo = String::new();
        let mut recent_clicks: std::collections::VecDeque<(i64, i64)> = std::collections::VecDeque::new();
        let mut notes: Vec<Value>=Vec::new();
        let origin_window=crate::scene::window();
        let request = task.to_lowercase();
        let multi_step = request.matches(',').count() >= 2
            || [
                "затем", "потом", "после этого", "and then", "экспорт", "export",
                "скача", "download", "сохрани", "save", "->", "→",
            ]
            .iter()
            .any(|w| request.contains(w))
            || (browser(origin_window)
                && !browsing::site_search(&request)
                && !request.contains("поиск")
                && !request.contains("find")
                && (request.contains(" и ") || request.contains(" and ")));
        let switch_requested = ["переключи", "перейди в окно", "switch", "перенеси"]
            .iter().any(|s| request.contains(s));
        let named_tab = switch_requested.then(||browsing::requested_title(&request)).flatten();
        let mut switched_to=None;
        let mut readout=None;
        let transfer = requested_write(&request) && switch_requested;
        let selecting = !multi_step && selection_only(&request);
        let mut selection_redirected=false;
        let mut written_to = None;
        let mut delivered_to = None;
        let mut saved_in = None;
        let file_details = asks_file_size(&request);
        let mut recheck_size = false;
        let mut progress = Progress::default();
        let mut tab_cycle = browsing::SwitchCycle::new();
        let mut window_cycle = browsing::SwitchCycle::new();
        let mut views = feedback::Views::default();
        let mut replay = feedback::Replay::default();
        let mut canvas = feedback::Canvas::default();
        let mut pending = Vec::<feedback::Before>::new();
        let mut paint_deadline=None;
        let mut navigation = Navigation::default();
        let mut address_owner = None;
        let mut waited_after_submit = false;
        let mut read_rejections=0u8;
        let mut viewport=qa::Viewport::default();
        let mut card: Option<(isize,crate::discovery::Card)>=None;
        let mut sampled_action:Option<(isize,Value)>=None;
        let mut ink_check=None::<qa::Stroke>;
        let mut rolled_back=false;
        let mut need_repair=false;
        let mut toggle=None::<qa::ControlChange>;
        let mut receipts=Vec::<qa::ControlChange>::new();
        let mut reversal_blocked=false;
        let mut toggle_poll=0;
        let mut base=UiBase::default();
        let started = Instant::now();
        let mut retries = 0u32;
        let mut transient = 0;
        let mut address_recaptures = 0u8;
        #[cfg(feature="desktop-lab")]
        let mut fault_injected=false;
        let mut turns = 0;
        let mut stagnant_turns = 0u8;
        let mut veto_retries = 0u8;
        let mut malformed = false;
        let mut path_retry=false;
        let mut transition=None::<Transition>;
        let mut signal=None::<panorama::Signal>;
        let mut fallback=false;
        let mut last_button: Option<(isize, LiveControl)> = None;
        let mut cascade = brain::Cascade::new(cfg)?;
        // A requested artifact can be made with menus, vertices, text or gestures.
        // A browser editor is not a native freehand surface.
        let web_workflow = multi_step && browser(origin_window);
        let mut required_drags = if web_workflow { 0 } else { feedback::requested_strokes(task) };
        cascade.route(required_drags>0);
        let mut planner_requests = 0;
        cascade.preheat();
        let mut completed_steps = 0;
        let mut planned_at = None;
        let mut previous_slot = None;
        let history_key=(!super::guidance_only(task) && !guidance(task)).then(|| browsing::history_key(task)).flatten();
        let history_readback=history_key.is_some() && browsing::history_readback(task);
        let require_navigation = history_key.is_some()
            || browsing::requested(task) && !(web_workflow && !request.contains("://")
                && !browsing::current_tab(task) && (request.contains("->") || request.contains('→') || task.contains("\\")));
        let mut freehand = required_drags > 0 && ["наброс","эскиз","карандаш","от руки","скетч","штрих","freehand","sketch","pencil"]
            .iter().any(|s|request.contains(s));
        let mut verify_only = false;
        let guide_only = super::guidance_only(task) || guidance(task);
        let page_delivery = web_workflow && !guide_only && !switch_requested && !file_details && in_page_delivery(&request)
            && !["затем","потом","после этого","then ","->","→"].iter().any(|w|request.contains(w));
        let local_download = page_delivery && ["скачай", "скачать", "на компьютер", "download", "locally", "to my computer"]
            .iter().any(|w|request.contains(w));
        let mut delivery_signal = if local_download {
            let path=downloads_dir().ok().map(std::path::PathBuf::from);
            #[cfg(feature="desktop-lab")]
            let path=if crate::lab::bound_pid().is_some() {
                std::env::var_os("WINDIVE_BOUND_DOWNLOADS").map(std::path::PathBuf::from)
            } else { path };
            path.filter(|p| p.is_absolute() && !p.to_string_lossy().starts_with(r"\\"))
                .as_deref().and_then(DeliverySignal::watch)
        } else { None };
        let mut delivery_review=false;
        let mut inline_edit=None;
        let mut replay_redirect=None;
        let mut paper:Option<sketch::Tools>=None;
        let mut strokes = std::collections::VecDeque::<Value>::new();
        let mut paper_owner = None;
        let mut ink_layers=0usize;
        let mut ink_review_retry=false;
        let mut last_wheel = None;
        let mut refresh_if_same = None;
        let search_origin = (!guide_only && browser(origin_window) && browsing::site_search(&request))
            .then(|| browsing::caption(origin_window));
        let search = if search_origin.is_some() { self.fill_site_search(task, origin_window)? } else { None };
        let search_filled = search.is_some();
        let search_submitted = matches!(search, Some(browsing::PageSearch::Submitted));
        let mut search_landed = false;
        let mut search_result_title = None;
        if search_submitted {
            navigation.navigated = browsing::Landing::new(search_origin.clone().unwrap_or_default())
                .wait(self, origin_window)?;
            history.push(json!({"action":"site_search_submitted","effect":"The page search field received the exact query and Enter once. Inspect the search results. Do not press Enter again, retype the search, or select a person or category instead of an article."}));
        } else if search_filled {
            history.push(json!({"action":"site_search_filled","effect":"The intended page search field already contains the exact requested text. If article results are requested, prefer a full news headline over autocomplete entries for a person or category. Do not retype, use browser shortcuts or leave this site."}));
        }
        'observe: loop {
            self.active()?;
            if let (Some(t),Some(probe))=(transition.take(),signal) {
                capture(device)?;
                let mut changed=false;
                while t.started.elapsed().as_millis() < u128::from(t.limit) {
                    self.active()?;
                    let h=crate::scene::window();
                    if h!=t.window {changed=true; break;}
                    let Some(now)=probe.poll(device.as_mut().ok_or(STALE)?) else {break};
                    let elapsed=t.started.elapsed().as_millis() as u64;
                    if !t.pending(h,now,elapsed) {changed=t.hash!=now;break;}
                    self.wait((t.limit-elapsed).min(16))?;
                }
                if self.trace {println!("poll wait_ms={} limit_ms={} changed={changed}",t.started.elapsed().as_millis(),t.limit);}
            }
            let turn = Instant::now();
            turns += 1;
            if turns > if required_drags>0 {110} else {96} {
                return Err("Задача требует уточнения после серии наблюдений.".into());
            }
            if stagnant_turns >= if multi_step { 10 } else { 8 } {
                return Err("Нет видимого прогресса после серии попыток. Уточните шаг.".into());
            }
            if retries >= 6 {
                return Err("Экран не стабилизировался. Уточните задачу.".into());
            }
            retries += 1;
            let ready=if turns==1 {self.preview.as_ref().and_then(|p|p.take(self))} else {None};
            if self.trace && turns==1 {println!("prefetch_read_ms={} ready={}",turn.elapsed().as_millis(),ready.is_some());}
            let mut prepared=None;
            let (mut scene,frame,view)=if let Some(mut p)=ready {
                Targets::rank(&mut p.targets.nodes,task,calculator(p.scene.window));
                prepared=Some((p.targets,p.scaled));
                (p.scene,p.frame,p.view)
            } else {
                capture(device)?;
                match self.capture_view(device.as_mut().ok_or(STALE)?,false,!crate::lab::baseline()) {
                Ok(s) => s,
                Err(e) if transient_uia(&e) && transient<6 => {
                    transient+=1;
                    retries=retries.saturating_sub(1);
                    self.wait(35)?;
                    continue;
                }
                Err(_) if retries < 4 => {
                    self.wait(35)?;
                    continue;
                }
                Err(e) => return Err(e),
            }};
            self.active()?;
            if let Some(deadline)=paint_deadline {
                if Instant::now()<deadline && let Some(last)=pending.last()
                    && last.awaiting_change(&mut scene)? {
                    if self.trace {println!("paint_wait=pending");}
                    retries=retries.saturating_sub(1);
                    turns -= 1;
                    self.wait(24)?;
                    continue 'observe;
                }
                paint_deadline=None;
            }
            signal=scene.signal;
            let hash=match signal {Some(p)=>p.hash,None=>settings::digest(&frame.jpeg)?};
            // A new title or UIA display can precede DWM publishing the pixels.
            // Discard a stale capture once, before sending it to any planner.
            if refresh_if_same.take() == Some((scene.window, hash)) {
                if self.trace { println!("viewport_stale_frame"); }
                retries = retries.saturating_sub(1);
                continue 'observe;
            }
            let capture_ms=turn.elapsed().as_millis();
            let is_browser=browser(scene.window);
            let is_calc=calculator(scene.window);
            let window = scene.window;
            if transfer && window!=origin_window && history.iter().any(|a:&Value|matches!(a["action"].as_str(),Some("click"|"open"|"switch"|"ax"|"open_path"|"press"))) {
                switched_to=Some(window);
            }
            let guard = scene::Guard {
                window,
                view: Some(view),
                physical: self.physical,
                stop: self.stop.clone(),
                generation: self.generation.clone(),
                epoch: self.epoch,
            };
            let opening = history.last().is_some_and(|last: &Value| {
                matches!(
                    last["action"].as_str(),
                    Some("open" | "open_url" | "open_path" | "switch")
                ) || browser_shortcut(last)
            });
            let limit=if cascade.detailed() || web_workflow || multi_step {1440}else{1024};
            let original=crate::lab::baseline();
            let location_only=is_browser && turns==1 && require_navigation && !guide_only && !transfer && !original && browsing::current_tab(task);
            let observe=|nav:&mut navigator::Navigator| Targets::read(nav,&scene,&view,&guard,opening,task);
            let (ax,scaled,uia_ms,scale_ms)=match prepared {
                Some((_,scaled)) if is_browser=>{
                    let t=Instant::now();
                    (observe(&mut self.nav),scaled,t.elapsed().as_millis(),0)
                }
                Some((ax,scaled))=>(ax,scaled,0,0),
                None => {
                    let scale = if original || !strokes.is_empty() { None } else {
                        Some(scene.start_scale(limit, is_calc || required_drags > 0)?)
                    };
                    let t = Instant::now();
                    let ax = observe(&mut self.nav);
                    let uia = t.elapsed().as_millis();
                    let (jpeg, ms) = match scale {
                        Some(job) => job.finish(|| self.active())?,
                        None => (Vec::new(), 0),
                    };
                    (ax, jpeg, uia, ms)
                },
            };
            if self.trace {println!("profile capture_ms={capture_ms} uia_ms={uia_ms} scale_ms={scale_ms} pixels={limit}");}
            self.active()?;
            if !scene.current() {
                continue;
            }
            if window_cycle.observed(|| window)
                || tab_cycle.observed(|| browsing::TabState::read(window,&ax.nodes,hash)) {
                if self.trace {println!("selection_cycle_stopped");}
                return Err(crate::i18n::bi("Choose the tab or window by name.", "Укажите нужную вкладку или окно по имени.").into());
            }
            if search_filled && !search_landed && window == origin_window && let Some(before) = search_origin.as_ref()
                && (search_submitted || history.iter().skip(1).any(browsing::transition)) {
                let now = browsing::caption(window);
                search_landed = !now.is_empty() && &now != before;
                if search_landed {
                    search_result_title = Some(now);
                    if self.trace { println!("site_search_landing_confirmed"); }
                }
            }
            // No intervening action, no crossing owners. Check the gesture before
            // crediting it to Canvas or letting a queued gesture cover the damage.
            let control_verified=toggle.is_some();
            if let Some(proof)=toggle.as_ref() {
                if !proof.verified(&ax) {
                    if toggle_poll>=2 {
                        if self.trace {println!("qa_toggle=unconfirmed");}
                        return Err("Состояние элемента не изменилось или недоступно. Проверьте результат.".into());
                    }
                    toggle_poll+=1;
                    retries=retries.saturating_sub(1);
                    self.wait(95)?;
                    continue 'observe;
                }
                if self.trace {println!("qa_toggle=verified");}
                if let Some(proof)=toggle.take() && let Some(state)=proof.receipt() {
                    feedback::note(&mut notes,"control_state",&format!("Verified: last control is {state}. Do not toggle it again. Compare with the goal, then finish or continue with a different target."));
                    receipts.push(proof);
                }
                toggle_poll=0;
            }
            if let Some(ink)=ink_check.take() {
                if !guard.valid() || !ink.owns(&scene) {
                    if self.trace {println!("stroke_qa=focus_lost");}
                    return Err(STALE.into());
                }
                if ink.broken(&scene)? {
                    if self.trace {println!("stroke_qa=continuous_gap");}
                    if rolled_back || pending.len()!=1
                        || !paper.is_some_and(|p|p.native_palette() && p.current(&scene,&ax))
                        || !history.last().is_some_and(|a|a["action"]=="drag" && a["value"]=="pencil") {
                        return Err("Разрыв штриха. Безопасная отмена не подтверждена.".into());
                    }
                    self.active()?;
                    let cap=device.as_mut().ok_or(STALE)?;
                    let (mut latest,_,_)=self.capture_view(cap,false,true)?;
                    let undo=action("press","ctrl+z");
                    if !guard.valid() || !ink.owns(&latest) || !ink.broken(&latest)?
                        || !paper.is_some_and(|p|p.current(&latest,&ax)) {
                        return Err(STALE.into());
                    }
                    validate(&mut latest,cap,&ax,&undo)?;
                    self.check_activation(&undo,task)?;
                    if !guard.valid() || !ink.owns(&latest) || !ink.unobstructed() {
                        if self.trace {println!("stroke_qa=occlusion");}
                        return Err(STALE.into());
                    }
                    self.execute(&undo,ax.bounds)?;
                    let deadline=Instant::now()+Duration::from_millis(690);
                    loop {
                        self.wait(35)?;
                        let (after,_,_)=self.capture_view(cap,false,true)?;
                        if !guard.valid() || !ink.owns(&after) {return Err(STALE.into());}
                        if ink.restored(&after)? && paper.is_some_and(|p|p.current(&after,&ax)){break;}
                        if Instant::now()>=deadline {
                            if self.trace {println!("stroke_qa=undo_unverified");}
                            return Err("Отмена штриха не подтверждена. Повтор отключён.".into());
                        }
                    }
                    if self.trace {println!("stroke_qa=undo_verified");}
                    rolled_back=true;
                    need_repair=true;
                    ink_layers=ink_layers.saturating_sub(1);
                    history.pop();
                    pending.clear();
                    strokes.clear();
                    feedback::note(&mut notes,"stroke_undone","A broken stroke was undone and verified. Reinspect. Use shorter new paths for missing details only; preserve intact ink.");
                    continue 'observe;
                }
            }
            let sampled=pending.len()==1;
            let observed_input = !pending.is_empty();
            let mut no_delta = false;
            for (index,before) in pending.drain(..).enumerate() {
                no_delta |= !before.observe(&mut scene,&mut history,&mut canvas,self.trace,index)?;
            }
            if control_verified { no_delta=false; }
            if let Some((owner,step))=sampled_action.take() && owner==window && sampled
                && let Some((id,book))=card.as_mut() && *id==window {
                book.feedback(&step,!no_delta);
            }
            if no_delta {
                if let Some(last) = history.last() {
                    let action = last["action"].as_str().unwrap_or("input");
                    let msg = if action == "scroll" {
                        "scroll had no visible effect. Remember: NEGATIVE value scrolls DOWN (-12), POSITIVE scrolls UP (+12). If cursor is over a nested scrollable table/panel, move x,y to the page margin or press PageDown.".to_owned()
                    } else {
                        format!("{action} had no visible effect. A single-shot drawing/placement tool may have deactivated after the previous item, or focus is elsewhere. Re-select the toolbar tool icon first, check open menus/dialogs, or try a different visible control or shortcut.")
                    };
                    feedback::note(&mut notes, "no_delta", &msg);
                }
                stagnant_turns = stagnant_turns.saturating_add(1);
                if self.trace && history.last().is_some_and(|a| a["action"]=="drag") {println!("stroke_qa=no_delta");}
                cascade.unchanged();
            } else {
                if observed_input {
                    // A successful change supersedes failed attempts at the old control.
                    notes.retain(|n| !matches!(n["action"].as_str(),
                        Some("no_delta"|"page_focus"|"pending_focus"|"invalid_plan"|"click_no_effect"|"duplicate_blocked")));
                    stagnant_turns = 0;
                    progress.clicks.reset();
                }
                if history.last().is_some_and(|a| a["_ink_proved"]==true) {need_repair=false;}
                if sampled
                    && multi_step
                    && history.last().is_some_and(|a| {
                        a["finish"] == true
                            && matches!(a["action"].as_str(), Some("click" | "ax" | "press"))
                    })
                {
                    feedback::note(&mut notes, "finish_check", "Your previous step had finish=true and the screen changed. Inspect the current screen and memo: if all requested outputs (such as Save/Export/Download) are complete, return done immediately without repeating steps.");
                }
                if sampled
                    && !multi_step
                    && history.last().is_some_and(|a| {
                        a["finish"] == true
                            && matches!(a["action"].as_str(), Some("click" | "double_click" | "right_click" | "drag"))
                    })
                    && !transfer && !requested_write(&request) && !file_details && required_drags == 0
                    && !guide_only && !history_readback && !browsing::visible_read(task, false) && !browsing::needs_readback(&request)
                    && !require_navigation && guard.valid() && scene.current()
                {
                    let label = crate::i18n::bi("Done.", "Готово.");
                    self.result = Some(label.into());
                    emit(label.into());
                    return Ok(());
                }
            }
            let (slot, planner) = cascade
                .pick()
                .ok_or("Модели временно недоступны. Дождитесь восстановления связи.")?;
            let decision = if guide_only || required_drags > 0 || !strokes.is_empty() {
                None
            } else {
                cascade.decision(&history, !ax.nodes.is_empty())
            };
            let preview = if decision.is_some() { scene.scale(&frame,768).ok() } else { None };
            let ui=ax.map();
            let ui_count = ui.len();
            let marks=ui.len()>=10 && std::env::var("WINDIVE_SET_OF_MARK").as_deref()==Ok("1");
            let client_ui = ui.iter().filter(|n| n["bounds"][1].as_u64().is_some_and(|top| top >= 160)).count();
            let needs_grid = !original
                && required_drags == 0
                && (web_workflow
                    || multi_step
                    || client_ui < 25
                    || (no_delta
                        && history.last().is_some_and(|a| {
                            matches!(a["action"].as_str(), Some("click" | "double_click" | "right_click" | "drag"))
                        })));
            let jpeg=if !strokes.is_empty() { Vec::new() }else if marks && let Ok((copy,count))=scene.marked(&frame,limit,&ui){
                if self.trace{println!("marks={count}");}
                copy
            }else if needs_grid && let Ok(copy)=scene.gridded(limit){
                copy
            }else if original{frame.jpeg}else{scaled};
            let tools = if required_drags>0 && !guide_only {
                paper.filter(|p|p.current(&scene,&ax)).or_else(||sketch::Tools::detect(&scene,&ax))
            } else {None};
            let same_paper=paper_owner==Some((ax.window,ax.bounds)) && paper.is_some_and(|p|p.current(&scene,&ax));
            if !same_paper || no_delta {
                if self.trace && !strokes.is_empty(){println!("canvas_cancel stable={same_paper} empty={no_delta}");}
                strokes.clear();
            }
            // The pressed state and hover tooltip can temporarily hide a bevel.
            // Stop queued input immediately, but retain observed ink for the same
            // document. Only a verified toolbox can authorize another gesture.
            if paper_owner.is_some_and(|o| o != (ax.window,ax.bounds))
                || paper.is_some_and(|p|!p.native_palette()) && !title_matches(probe::hwnd(ax.window)," - Paint") {
                canvas=feedback::Canvas::default();
                paper=None;
                for item in &mut history { if let Some(o)=item.as_object_mut(){o.remove("paper");} }
            }
            paper_owner=Some((ax.window,ax.bounds));
            if tools.is_some() {paper=tools;}
            if jpeg.is_empty() && strokes.is_empty(){continue 'observe;}
            if let Some((owner, before)) = last_wheel.take()
                && owner == window
                && let Some(last) = history.last_mut().filter(|a| a["action"] == "scroll") {
                let changed = before != hash;
                if !multi_step && changed && last["finish"]==true && last.get("until").is_none()
                    && !require_navigation && !browsing::visible_read(task,false) && !transfer && !guide_only
                    && required_drags==0 && !requested_write(&request)
                    && guard.valid() && scene.current() {
                    if self.trace {println!("wheel_view_changed=true");}
                    self.result=Some(crate::i18n::bi("Scrolled.", "Страница прокручена.").into());
                    return Ok(());
                }
                if changed { stagnant_turns = 0; }
                last["effect"] = json!(if changed {
                    "Viewport changed. The entire wheel gesture was sent. For simple scrolling return done now. Continue only for another requested step or an unseen destination. Do not undo the scroll."
                } else {
                    "Wheel sent, no visible change. Possible page boundary. Do not repeat. Verify target or report that scrolling stopped."
                });
            }
            let mut context = Vec::new();
            if history.len() > 8 {
                let older = &history[..history.len() - 8];
                let mut counts = std::collections::BTreeMap::<&str, usize>::new();
                for item in older {
                    if let Some(act) = item["action"].as_str() {
                        *counts.entry(act).or_insert(0) += 1;
                    }
                }
                let summary = counts
                    .into_iter()
                    .map(|(k, v)| format!("{k}x{v}"))
                    .collect::<Vec<_>>()
                    .join(", ");
                context.push(json!({"action":"prior_steps","attempts":older.len(),"summary":summary}));
            }
            context.extend(history[history.len().saturating_sub(8)..].iter().cloned());
            let mut missing_parts=Vec::new();
            if strokes.is_empty() && let Some(t)=tools{
                for a in history.iter().filter(|v|v.get("paper").is_some()){
                    // Check geometric shapes on the final frame. Pencil paths have
                    // independent evidence from before the next stroke could obscure them.
                    let proved=a.get("_ink_proved").and_then(Value::as_bool);
                    if a.get("_ink_proved").is_some_and(Value::is_null)
                        || ((proved!=Some(true) || a["part"]=="spot") && !t.visible(&scene,&ax,a)){missing_parts.push(json!([a["part"],a["paper"]]));}
                }
                if !missing_parts.is_empty(){
                    if self.trace{println!("missing_parts={}",missing_parts.len());}
                    feedback::note(&mut context,"inspect",&format!("Contours not verified: {missing_parts:?}. Inspect image and repair only missing parts, never redraw all."));
                }
            }
            let need_size = file_details && exe_of(window)=="explorer.exe";
            if need_size {
                feedback::note(&mut context,"read_details","Use the current file list, not a tooltip. Once Details is visible, answer with the visible file name and numeric size including its unit on one line. Never guess or open the file.");
            }
            let saved_edit=saved_in==Some(window) && written_to==Some(window);
            let showing_results = search_result_title.as_ref().is_some_and(|title|
                window == origin_window && &browsing::caption(window) == title);
            if is_browser && showing_results {
                feedback::note(&mut context, "site_search_landed", "Site search results are open. If the top results are people, teams, or categories, use the results' News/Articles filter if available. Open a full news headline before answering. Do not repeat the query, use the browser address bar, or scroll when the results filter is visible.");
            } else if is_browser && browsing::site_search(&request) && !search_filled {
                feedback::note(&mut context, "site_search", "Activate the page search control identified by its accessible name. Once the page field appears, enter the exact requested query. Do not use Ctrl+L or Ctrl+F. After opening the result, verify the article.");
            }
            if is_browser && (!require_navigation || navigation.navigated) && web_workflow {
                feedback::note(&mut context,"page","Stay in the web app. Prefer visible menuitem or button IDs. For submenus hover with move and inspect the next image. Use the page, never browser toolbar, shortcuts for navigating or browser_read. If the address bar has focus, dismiss it with Esc.");
            } else if is_browser && !require_navigation {
                feedback::note(&mut context,"page","Use the actual page controls. Never substitute browser address bar or Find for an in-page field. Preserve literal words exactly. If opening a search field, activate the page search control alone, then reobserve.");
            }
            if saved_edit {
                feedback::note(&mut context,"saved_edit","Save was sent after typing. Inspect the document and title for the modified marker. If complete, finish. Do not retype or resave. Never claim to have checked the disk.");
            }
            if tools.is_some() {
                if self.trace {println!("paint_toolbar=detected");}
                let pencil=freehand && tools.is_some_and(|t|t.pencil_available(&scene));
                for item in &mut context {
                    if let Some(obj)=item.as_object_mut(){obj.remove("_ink_proved");}
                    if let Some(points)=item.get("paper").cloned() {
                        for (i,k) in ["x","y","x2","y2"].iter().enumerate(){item[*k]=points[i].clone();}
                    }
                }
                context.retain(|s|s["action"]!="click");
                feedback::note(&mut context,"drawing",
                    "Active canvas. Never reopen or switch editors. Inspect existing parts against the request. Return done if complete, else strokes only for missing parts.");
                if strokes.is_empty() && history.iter().any(|v|v.get("paper").is_some())
                    && let Some(review)=tools.and_then(|t|t.review(&scene,&history))
                    && let Some(h)=context.last_mut()
                {
                    if self.trace {println!("art_review width_pct={} height_pct={} dark_pct={} solid_pct={} loops={}",
                        review["width_pct"],review["height_pct"],review["dark_pct_of_ink"],
                        review["solid_dark_pct_of_ink"],review["possible_hollow_loops_start_end"].as_array().map_or(0,Vec::len));}
                    h["measured_review"]=review;
                }
                if pencil && let Some(h)=context.last_mut() {
                    h["pencil"]=json!(true);
                    h["layer"]=json!(ink_layers);
                    h["effect"]=json!(match ink_layers {
                        0=>"Compose the silhouette and principal features now. Return paths only.",
                        1=>"Check scale, joins and dark areas. Fill small focal accents with spot. Keep intentional negative space. Add precise shadows and hatching inside the existing outline.",
                        _=>"Read-only visual review. Confirm the actual result and mention gaps, thin contrast or unfilled requested details. No input."
                    });
                    if self.trace {println!("pencil_adapter=ready");}
                }
            } else if !is_browser && required_drags>0 && !canvas.witnessed(required_drags) {
                feedback::note(&mut context,"freehand","Use a drag on the paper if the brush or pen is already active. Do not open property menus (size, color, etc.) unless requested.");
            } else if canvas.witnessed(required_drags) {
                feedback::note(&mut context, "verify", "Pixels changed in the requested drag regions. Inspect the current image. If all shapes are visible, answer or done. Do not repeat existing strokes. Report only what you see.");
            } else if is_browser && navigation.submitted.is_some() {
                feedback::note(&mut context,"browser",if waited_after_submit {
                    "Already waited. Read now. Inspect the visible page or return error. Do not wait or resubmit."
                } else {
                    "URL submitted. Read now. Wait once ONLY for a visible loading indicator; if still missing inspect or error. Never resubmit."
                });
            } else if is_browser && navigation.typed.is_some() {
                feedback::note(&mut context,"browser","URL entered. Verify focus and press enter if requested. Do not retype.");
            } else if is_browser && let Some(key)=history_key {
                if navigation.navigated {
                    feedback::note(&mut context,"browser","Requested history transition verified by title change. Read page and finish now.");
                } else {
                    feedback::note(&mut context,"browser",&format!("Browser history. Use one press with value {key} only. Inspect the new page before answering."));
                }
            } else if is_browser && browsing::current_tab(task) && require_navigation && !navigation.navigated {
                feedback::note(&mut context, "browser", "Stay in this tab. Never use open_url or create a tab. Use one 3-step batch: press ctrl+l, type URL or search query, press enter. Inspect the next page before answering.");
            } else if is_browser && require_navigation && !navigation.navigated && task.contains("://") {
                feedback::note(&mut context,"browser","For URL navigation use ONE batch of three steps without @id: press ctrl+l, type the full requested URL, press enter. Focus is checked automatically.");
            } else if is_calc {
                feedback::note(&mut context,"calculator","Use press only, one per digit. Operator keys: multiply/add/divide/subtract. End with enter. Max SIX steps per batch. For longer expressions send only first operand and operator now, remaining digits and enter next turn. Never repeat entered digits. After enter read display, not keys.");
            }
            let tabs=is_browser && (request.contains("вкладк") || request.split_whitespace().any(|w|matches!(w,"tab"|"tabs")));
            if !is_browser && (request.contains("раздел") || request.contains("section")) {
                feedback::note(&mut context,"section","A section listed in a menu is not open. Follow the requested path. Read the active heading or breadcrumb after the final transition. Do not change any settings in a read-only task.");
            }
            let title_mismatch = is_browser && named_tab.is_some_and(|name|
                !String::from_utf16_lossy(&browsing::caption(window)).to_lowercase().contains(name));
            if title_mismatch {
                feedback::note(&mut context,"inactive_tab","The requested title is NOT active. A label on the tab strip is insufficient. Select its visible tab index using ctrl+1..8 before answering. Do not create a tab.");
            }
            if switch_requested && !tabs {
                if is_calc && let Some(d)=arithmetic::carry(task,&history,&ax) {readout=Some(d);}
                let info=if switched_to==Some(window) {
                    "Foreground change confirmed. Continue the remaining task here. Do not switch again or press alt+tab unless returning was requested."
                } else {
                    "Use focus_window with the exact hwnd from windows. Never guess with alt+tab."
                };
                feedback::note(&mut context,"window",info);
                if let Some(d)=&readout {
                    feedback::note(&mut context,"calculator_display",&format!("Observed result after equals: {d}. Use this value for the requested transfer."));
                }
            }
            let transfer_pending=transfer && ((switch_requested && switched_to!=Some(window)) || written_to!=Some(window));
            if transfer_pending && switched_to==Some(window) {
                feedback::note(&mut context,"pending_edit","The window is now active. No text was entered here yet. Use type for the requested text, not answer or another switch. Verify after entry.");
            } else if transfer && !transfer_pending {
                feedback::note(&mut context,"verify_edit","Text entry completed in the requested window. Read it on screen. If it matches the task, finish without retyping or switching.");
            }
            if tabs && !browsing::current_tab(task) {
                feedback::note(&mut context,"tabs","Create one tab per ctrl+t. Count successful ctrl+t in history. For switching use ctrl+tab, ctrl+shift+tab or ctrl+1..9. Browser find: ctrl+f, verify focus, then type. Never close tabs unless requested.");
                if switch_requested {
                    let moved=history.iter().any(browsing::tab_selection);
                    feedback::note(&mut context,"tab_selection",if moved {
                        "Already switched tabs. For one relative move, finish now even when blank tabs look identical. For a named tab read the tab strip, select its index via ctrl+1 to ctrl+8. Do not cycle or switch windows."
                    } else {
                        "Switching browser tabs is not switching windows. For a named tab select the visible index directly via ctrl+1 to ctrl+8. For a relative move send the requested shortcut once."
                    });
                }
            }
            let mut ui=ui;
            if showing_results {
                // The search results have a document of their own. Prioritize
                // visible links and filter controls below the browser chrome.
                // A plan still uses the same target validation and snapshot.
                let filtered = ui.iter().filter(|item| {
                    matches!(item["role"].as_str(), Some("link" | "tab" | "button" | "radio" | "checkbox"))
                        && item["name"].as_str().is_some_and(|name| !name.trim().is_empty())
                        && item["bounds"][1].as_i64().is_some_and(|top| (160..970).contains(&top))
                }).take(26).cloned().collect::<Vec<_>>();
                if !filtered.is_empty() {ui=filtered;}
            }
            let visible_ids=if is_browser && require_navigation && !guide_only && !marks && !original && !transfer {
                base.update(window,&mut ui,navigation.navigated)
            } else {None};
            if visible_ids.is_some() {
                if self.trace {println!("ui_delta rows={}",ui.len());}
                feedback::note(&mut context,"ui_delta","Full screenshot, UI lists changed controls and anchors. Use only listed IDs.");
            }
            let visible_read = is_browser && !title_mismatch && !guide_only && !transfer
                && !switch_requested && !requested_write(&request) && required_drags==0
                && (!require_navigation || navigation.submitted.is_some())
                && browsing::visible_read(task,navigation.submitted.is_some());
            let mut document_rows=None;
            let observe_only=visible_read || (!is_browser && !guide_only && !transfer && !switch_requested
                && required_drags==0 && !requested_write(&request) && browsing::visible_read(task,false));
            if observe_only {
                match viewport.check(self.nav.observer(),&scene,&view,task,is_browser,self.trace)? {
                    qa::Read::Retry(delay)=>{
                        retries=retries.saturating_sub(1);
                        self.wait(delay)?;
                        continue 'observe;
                    }
                    qa::Read::Pixels(rows)=>{
                        // Keep the screenshot authoritative. Visible non-sensitive text
                        // supplements small print without sending duplicate UI labels.
                        for text in rows {
                            if !ui.iter().any(|v|v["name"]==text) {
                                ui.push(json!({"role":"text","name":text}));
                            }
                        }
                    }
                    qa::Read::Text(rows)=>{
                        ui=rows.iter().map(|s|json!({"role":"text","name":s})).collect();
                        document_rows=Some(rows);
                    }
                }
                if !guard.valid() || !scene.current(){return Err(STALE.into());}
            }
            let visible_read=visible_read || document_rows.is_some();
            let read_caption=observe_only.then(||browsing::caption(window));
            if visible_read {
                context.push(json!({"action":"read_visible","submitted":navigation.submitted.is_some(),"uia_only":document_rows.is_some(),
                    "recheck":read_rejections>0,"scrolled":history.iter().any(|h|h["action"]=="scroll")}));
            }
            let discover=!is_browser && tools.is_none() && !transfer && !observe_only
                && !brain::veto_task(task);
            if discover && card.as_ref().is_none_or(|(h,_)|*h!=window) {
                card=crate::discovery::discover(window,&ui,Some(&planner.cfg),self.trace).map(|b|(window,b));
            }
            let detail=if discover && let Some((_,book))=&card {
                feedback::note(&mut context,"playbook",&book.hint());
                (!guide_only).then(||(planner.clone(),ui.clone()))
            }else{None};
            let registry=window::WindowRegistry::read();
            // Current refusal / focus evidence must survive the planner's bounded history.
            context.extend(notes.iter().rev().take(3).rev().cloned());
            let mut input = self.observation(task, context, ui, jpeg, preview);
            crate::diagnostic::progress(turns as usize, history.len(), notes.last().and_then(|n| n["action"].as_str()));
            input.windows=registry.context(&cfg.key);
            if multi_step && !guide_only && !observe_only && tools.is_none() {
                feedback::note(&mut input.history,"objective",
                    "Compare the latest screen to the entire task. Continue at the first unmet requirement. Inserting a new object is NOT idempotent: activate its tool once, then inspect the selection and edit it in place. Never double-click an insert control. A selection is intermediate when delivery is requested. One action per menu or dialog change.");
            }
            let submitted = window==origin_window && !observe_only && !verify_only && completed_steps>0
                && history.last().is_some_and(|a|matches!(a["action"].as_str(), Some("ax"|"click"|"press"|"wait"|"wait_for")));
            if let Some(watch)=delivery_signal.as_mut() && watch.changed() {
                let mut receipt=watch.completed(&request);
                if submitted {
                    for _ in 0..12 {
                        if receipt.is_some() {break}
                        self.wait(35)?;
                        receipt=watch.completed(&request);
                    }
                    if let Some(bytes)=receipt {
                        self.active()?;
                        if !guard.valid() || !scene.current(){return Err(STALE.into())}
                        if self.trace {println!("download_observed bytes={bytes}");}
                        let message=crate::i18n::bi("New file in Downloads. Contents unchecked.", "В загрузках появился файл. Содержимое не проверял.");
                        self.result=Some(message.to_owned());
                        emit(message.to_owned());
                        return Ok(());
                    }
                    verify_only=true;
                    feedback::note(&mut input.history,"verify",
                        "Read only. Downloads changed but no matching completed file was observed. Inspect the browser status. Do not claim file contents.");
                    if self.trace {println!("delivery_signal=review");}
                }
            }
            if page_delivery && verify_only {
                input.task=format!("Read-only verification. Original request for comparison only: {task}. Check visible output and browser download confirmation. Ignore unrelated unsaved source markers. Respond ONLY with one done if both are confirmed or error if uncertain. Never act.");
                input.ui.clear();
            }
            if inline_edit==Some(window) && !verify_only {
                // The editor may paint uncommitted text over a different document model.
                input.task=format!("Only commit the inline edit just entered. Original goal for context: {task}. Click ONCE on an empty neutral part of the page workspace next to the edited object to leave edit mode. No menus, controls, typing or shortcuts. Return error if there is no safe blank area.");
                input.ui.clear();
            } else if page_delivery && is_browser && !verify_only {
                feedback::note(&mut input.history,"delivery",
                    "Stay in this tab. Finish each dialog using its primary button. An options dialog can lead to a filename dialog. A modal hides the prior state. Keep the existing work and prefilled filename unless explicitly asked to rename. Do not cancel to inspect the underlying document. Closing a dialog is not proof of delivery. After submission check the browser download status. Never repeat a submission, inspect folders or switch apps to verify.");
            }
            if !visible_read && written_to==Some(window) && !multi_step {
                input.history.push(json!({"action":"verified_input","effect":"The editor confirmed the text. Do NOT repeat it. If no other work remains, return done."}));
            } else if selecting && !visible_read {
                input.history.push(json!({"action":"selection_only","effect":"Use select_text with value and finish=true for exact text in editor. Do not type or open Find. If ambiguous, return error."}));
            } else if !visible_read && !multi_step && ax.nodes.iter().any(|n| n.focus && n.enabled && matches!(n.kind,50004|50030)) {
                input.history.push(json!({"action":"focused_editor","effect":"Editor already focused. Use type_text directly. Do not click to re-focus."}));
            }
            input.artwork=tools.is_some() || required_drags>0;
            if !cfg.key.is_empty() && input.ui.iter().any(|v|v.to_string().contains(&cfg.key)) {return Err(BLOCKED.into())}
            if self.trace {
                println!(
                    "capture_ms={} ui={} preview={} total_ms={}",
                    turn.elapsed().as_millis(),
                    input.ui.len(),
                    input.preview.is_some(),
                    started.elapsed().as_millis()
                );
            }
            if previous_slot.replace(slot).is_some_and(|old| old!=slot) {
                if self.trace { println!("planner_switch slot={slot}"); }
            }
            crate::overlay::working(window,None);
            let cancel = Cancel(Arc::new(AtomicBool::new(false)));
            let stop = cancel.0.clone();
            let (tx, rx) = mpsc::sync_channel(1);
            // Only a PID-bound QA process may inject a mid-task failure.
            // No provider call, action or cost is fabricated in the meter.
            #[cfg(feature="desktop-lab")]
            if self.trace && !fault_injected && slot == 0
                && ((turns == 1 && crate::lab::HYBRID.get().is_some()
                     && std::env::var("WINDIVE_SIMULATE_HTTP").as_deref() == Ok("429"))
                    || (completed_steps > 0 && strokes.is_empty()
                        && crate::lab::ROUTED.get().is_some() && crate::lab::bound_pid().is_some()
                        && std::env::var("WINDIVE_SIMULATE_HTTP").as_deref() == Ok("429-after-action")))
            {
                fault_injected=true;
                println!("injected_http=429");
                if cascade.failed(slot, "HTTP 429 key") {continue 'observe;}
                return Err("HTTP 429 key".into());
            }
            let queued = strokes.front().cloned();
            // Carry a continuation across observations only after a successful drag.
            let mut continuation=strokes.iter().skip(1).cloned().collect::<std::collections::VecDeque<_>>();
            if queued.is_none() && cascade.go_only() && !input.artwork {
                // Only a witnessed navigation after confirmed page search
                // earns the two calls needed to open and read the result.
                if planner_requests >= if search_landed { 84 } else { 80 } {
                    return Err("Достигнут лимит запросов OpenCode Go для задачи. Проверьте результат и уточните следующий шаг.".into());
                }
                planner_requests += 1;
            }
            // Bound every retry path, including stale UIA targets and rejected batches.
            // Camera refreshes and queued gestures never spend this planning budget.
            if queued.is_none() && let Some((last, previous)) = planned_at && last == completed_steps {
                if stagnant_turns == previous {
                    stagnant_turns = stagnant_turns.saturating_add(1);
                }
                if stagnant_turns >= 2 {
                    feedback::note(&mut input.history, "retry",
                        "No new input was sent. Discard the old plan. Inspect the latest image and use one different visible control or return error. No action batch.");
                }
            }
            // The wire format keeps only the last twelve history entries. A modal
            // obscures the work below it, so the last observation must survive truncation.
            if !working_memo.is_empty() && !verify_only && inline_edit.is_none() {
                input.history.push(json!({"action":"memo","state":working_memo}));
            }
            if queued.is_none() { planned_at = Some((completed_steps, stagnant_turns)); }
            let hedge = cascade.hedge(slot);
            thread::spawn(move || {
                if let Some(stroke) = queued {
                    let _=tx.send((slot,Ok(vec![stroke]),vec!["canvas_continuation".to_string()]));
                    return;
                }
                let mut log = Vec::new();
                let (slot, plan) = brain::Cascade::plan(slot, planner, hedge, decision, input, &stop, &mut log);
                let _ = tx.send((slot, plan, log));
            });
            let (slot, result, log) = loop {
                self.active()?;
                if !scene.current() {
                    continue 'observe;
                }
                match rx.recv_timeout(Duration::from_millis(10)) {
                    Ok(reply) => break reply,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    _ => return Err("Прерван запрос к модели".into()),
                }
            };
            drop(cancel);
            if self.trace && !log.iter().any(|s|s=="canvas_continuation") { println!("planner slot={slot}"); }
            let reason=log.iter().find_map(|s|s.strip_prefix("invalid_plan:")).unwrap_or("invalid_json");
            for line in &log {
                if self.trace {
                    println!("{line}");
                }
            }
            self.active()?;
            if !scene.current() {
                continue;
            }
            let steps = match result {
                Err(e) if e == brain::VETO && veto_retries < 2 => {
                    veto_retries += 1;
                    stagnant_turns = stagnant_turns.saturating_add(1);
                    feedback::note(&mut notes, "forbidden_shortcut", "Shortcut (Win+R / shell launch) is blocked for safety and was NOT sent. Use app menus, shortcuts, or visible controls instead.");
                    continue;
                }
                Err(e) if matches!(e.as_str(), brain::INVALID_ACTION | brain::BAD_REPLY) => {
                    trace_step(&json!({"turn": turns, "t_ms": started.elapsed().as_millis(), "slot": slot, "invalid_plan": reason, "err": e}));
                    stagnant_turns = stagnant_turns.saturating_add(1);
                    if cascade.rejected(slot) && self.trace {println!("planner slot={} fallback",slot+1);}
                    if self.trace && !log.iter().any(|s|s.starts_with("invalid_plan:")) {println!("invalid_plan:{reason}");}
                    let hint = brain::invalid_hint(reason);
                    feedback::note(&mut notes,"invalid_plan",&format!("{reason}.{hint} Return exactly one valid JSON object matching schema."));
                    continue;
                }
                Err(e) if cascade.failed(slot, &e) => {
                    if self.trace {
                        println!("planner slot={} fallback", slot + 1);
                    }
                    continue;
                }
                result => result?,
            };
            // Attended folder test: do not send a second frame containing private filenames.
            let folder_only=self.trace && std::env::var_os("WINDIVE_FOLDER_ONLY").is_some();
            if folder_only && (steps.len()!=1 || steps[0]["action"]!="open_path" ||
                !steps[0]["value"].as_str().is_some_and(|s|s.eq_ignore_ascii_case("Downloads"))) {
                return Err("Ожидалось открытие папки без других действий".into());
            }
            let mut steps=steps;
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
                "last_note": notes.last().and_then(|n| n["action"].as_str()).unwrap_or("")
            }));
            // Check the whole batch before any action, including before shell dispatch.
            // An export can complete while the model is thinking. Drop that stale
            // action before it can touch the UI and review the new frame instead.
            if submitted && delivery_signal.as_ref().is_some_and(DeliverySignal::changed) {
                continue 'observe;
            }
            if delivery_signal.is_some() && !observe_only && !verify_only && steps.iter().any(browsing::final_reply) {
                if delivery_review {
                    return Err("Загрузка файла не подтверждена. Проверьте папку сохранения.".into());
                }
                delivery_review=true;
                feedback::note(&mut notes, "delivery_check",
                    "No local download observed. Inspect the current dialog for an unfinished step. Never restart the export. If there is no pending step and no delivery evidence, report error.");
                self.wait(350)?;
                continue 'observe;
            }
            if verify_only && !steps.iter().all(|a| browsing::final_reply(a) || a["action"]=="error") {
                return Err("Не удалось подтвердить результат без повторного ввода.".into());
            }
            if inline_edit==Some(window) && !verify_only && !steps.is_empty() && steps[0]["action"]!="error" {
                if steps[0]["action"]!="click" || steps[0].get("id").is_some() {
                    feedback::note(&mut notes,"invalid_plan","Only a blank workspace click or error is allowed during edit commitment.");
                    continue 'observe;
                }
                steps.truncate(1);
            }
            if page_delivery && is_browser && !verify_only
                && let (Some(last),Some(next))=(history.last(),steps.first())
                && replay_guard(last, next, completed_steps, &mut replay_redirect)?
            {
                feedback::note(&mut notes,"duplicate_blocked",
                    "Your last click was committed and changed the screen. A second click at the same position was suppressed. Use the existing selection, inspect newly opened dialogs, and continue without inserting another item.");
                continue 'observe;
            }
            if page_delivery && is_browser && steps.iter().any(|a| a["action"]=="open_path") {
                if history.is_empty() || steps.len()!=1 {
                    return Err("Папка не открыта. Уточните, куда сохранить файл.".into());
                }
                verify_only = true;
                feedback::note(&mut notes,"verify",
                    "No folder opened. Read only. Inspect this tab for a completed download or success message. If confirmed and all requirements met, return done. Otherwise return error. Do not claim disk verification.");
                if self.trace { println!("delivery_verify_only"); }
                continue 'observe;
            }
            retries = 0;
            let mut missing_fact = false;
            for step in &mut steps {
                if step["action"]=="type_text" {
                    if let Some(id)=step["fact"].as_u64() {
                        let Some(answer)=self.session_memory.fact(id as usize) else {
                            missing_fact = true;
                            break;
                        };
                        if guide_only || observe_only || verify_only || sensitive(answer) || private_text(answer) {
                            return Err(BLOCKED.into());
                        }
                        step["value"]=json!(answer);
                    }
                    step["action"]=json!("type");
                }
                if !cfg.key.is_empty() && step.to_string().contains(&cfg.key) {return Err(BLOCKED.into());}
            }
            if missing_fact {
                stagnant_turns = stagnant_turns.saturating_add(1);
                feedback::note(&mut notes, "invalid_plan", "No saved fact with that ID in session_memory. Use type_text with literal \"text\" instead of \"fact\".");
                continue 'observe;
            }
            if selecting && steps.iter().any(selection_would_edit) {
                if selection_redirected {
                    return Err(crate::i18n::bi("Selection not verified. No input sent.",
                        "Выделение не подтверждено. Ввод отменён.").into());
                }
                selection_redirected=true;
                feedback::note(&mut notes,"selection_only","Selection only. Do not type. For an exact literal use select_text with value and finish=true.");
                continue 'observe;
            }
            // An attended desktop test may further restrict the normal executor.
            // Reject ALL pointer, text and keyboard events in an inspection of real windows.
            #[cfg(feature="desktop-lab")]
            let window_probe=self.trace && crate::lab::bound_pid().is_some() &&
                std::env::var_os("WINDIVE_WINDOW_INSPECTION").is_some();
            #[cfg(feature="desktop-lab")]
            if window_probe && (steps.len()!=1 || !matches!(steps[0]["action"].as_str(),
                Some("list_windows"|"minimize_window"|"focus_window"|"maximize_window"|"restore_window"|"answer"|"error"))) {
                return Err(BLOCKED.into());
            }
            if steps.first().is_some_and(|v| v["action"] == "sketch") {
                if guide_only || observe_only || verify_only || steps.len() != 1
                    || !guard.valid() || !scene.current() {
                    return Err(BLOCKED.into());
                }
                // The model selects the adapter. No mouse event until the canvas,
                // toolbar, focus and the next plan have all been verified.
                if tools.is_some() || paper.is_some() {
                    return Err("Холст уже выбран. Новых штрихов нет.".into());
                }
                let Some(sheet) = sketch::Tools::detect(&scene, &ax) else {
                    stagnant_turns = stagnant_turns.saturating_add(1);
                    feedback::note(&mut notes, "invalid_plan", "sketch is only for native MS Paint. In browser or other editors, interact directly using click/drag coordinates (0..1000).");
                    continue 'observe;
                };
                freehand = sheet.pencil_available(&scene);
                paper = Some(sheet);
                required_drags = required_drags.max(1);
                cascade.route(true);
                history.push(json!({"action":"sketch","effect":"Canvas verified. No ink yet."}));
                continue 'observe;
            }
            if steps.iter().any(native_tool) {
                if guide_only || observe_only || verify_only || steps.len()!=1 {
                    return Err(BLOCKED.into())
                }
                let step=&steps[0];
                let action=step["action"].as_str().ok_or(BLOCKED)?;
                let is_win_tool = matches!(action, "list_windows"|"focus_window"|"minimize_window"|"maximize_window"|"restore_window"|"close_window");
                if !is_win_tool && (!guard.valid() || !scene.current()) {
                    continue 'observe;
                }
                let value=step["value"].as_str().unwrap_or("");
                let fingerprint=crate::settings::digest(step.to_string().as_bytes())?;
                if !multi_step && cascade.replay(slot,fingerprint) {
                    replay.blocked(&mut notes)?;
                    cascade.rejected(slot);
                    continue 'observe;
                }
                if action=="select_text" {
                    if sensitive(value) || private_text(value) {
                        return Err(BLOCKED.into());
                    }
                    if !task.contains(value) || requested_write(&request) || transfer || required_drags>0 {
                        stagnant_turns = stagnant_turns.saturating_add(1);
                        feedback::note(&mut notes, "invalid_plan", "select_text is only for read-only selection of an exact phrase from the user's request. To edit or replace text in an input or canvas shape, use click/double_click + press ctrl+a + type_text.");
                        continue 'observe;
                    }
                    let selected=crate::duplex::select_unique(window,value,|| guard.valid() && self.active().is_ok());
                    if selected.is_err() {
                        return Err(crate::i18n::bi("Selection may have changed. Check it before typing.",
                            "Выделение могло измениться. Проверьте его перед вводом.").into());
                    }
                    if selected != Ok(true) {
                        return Err(crate::i18n::bi("Could not verify a unique selection. Check the text.",
                            "Не удалось подтвердить однозначное выделение. Проверьте фрагмент.").into());
                    }
                    self.check(true)?;
                    crate::diagnostic::effect(crate::diagnostic::Effect::SelectionVerified);
                    let label=crate::i18n::bi("Text selected.","Текст выделен.");
                    self.result=Some(label.into());
                    emit(label.into());
                    return Ok(());
                }
                let result = match self.native_step(&registry, action, value, cfg, task) {
                    Ok(r) => r,
                    Err(e) if action == "browser_read" && e.starts_with("CDP:") => {
                        stagnant_turns = stagnant_turns.saturating_add(1);
                        feedback::note(&mut notes, "unavailable", "browser_read (CDP) is unavailable in this browser window. Read directly from the screenshot and UIA instead.");
                        continue 'observe;
                    }
                    Err(e) => return Err(e),
                };
                if matches!(action,"focus_window"|"restore_window") {window_cycle.dispatched(window);}
                if matches!(action,"browser_read"|"objects") {window_cycle.reset();tab_cycle.reset();}
                let terminal=!multi_step && step["finish"]==true && matches!(action,"maximize_window"|"minimize_window"|"restore_window")
                    && !transfer && !requested_write(&request) && !file_details && required_drags==0
                    && !history_readback && !tabs && !browsing::needs_readback(&request)
                    && (!require_navigation || action=="restore_window" && !request.contains("://"));
                if matches!(action,"focus_window"|"restore_window") {
                    switched_to=Some(crate::scene::window());
                    feedback::note(&mut notes,"window_active","Focus verified only. Inspect the new screen. Finish if the entire request is satisfied, otherwise perform the remaining work here. Never repeat the switch.");
                }
                if matches!(action,"browser_read"|"focus_window"|"maximize_window"|"minimize_window"|"restore_window") {navigation.navigated=true;}
                history.push(json!({"action":action,"value":value,"effect":result}));
                stagnant_turns = 0;
                cascade.commit(slot,fingerprint);
                completed_steps+=1;
                if terminal {
                    self.check(true)?;
                    let label=match action {
                        "minimize_window"=>crate::i18n::bi("Window minimized.", "Окно свёрнуто."),
                        "maximize_window"=>crate::i18n::bi("Window maximized.", "Окно развёрнуто."),
                        "restore_window"=>crate::i18n::bi("Window restored.", "Окно восстановлено."),
                        _=>crate::i18n::bi("Window active.", "Окно активно."),
                    };
                    self.result=Some(label.into());
                    emit(label.into());
                    return Ok(());
                }
                continue 'observe;
            }
            if tools.is_some() && required_drags>0 && !guide_only && canvas_relaunch(&steps) {
                if self.trace {println!("canvas_relaunch_blocked");}
                feedback::note(&mut notes,"duplicate_blocked","The editor and canvas are already open. Stay here. Inspect existing strokes; repair missing parts only, or finish.");
                cascade.rejected(slot);
                continue 'observe;
            }
            // Enforce the user's scope before any step, including fallback
            // plans. A launcher is not a way to navigate inside the current tab.
            if is_browser && !guide_only && browsing::current_tab(task) && steps.iter().any(leaves_view) {
                feedback::note(&mut notes,"invalid_plan","Stay in the same tab. Do not launch or switch programs. Use Ctrl+L, type the requested address, Enter. If already there, inspect the page.");
                if self.trace {println!("invalid_plan:current_tab");}
                cascade.rejected(slot);
                continue 'observe;
            }
            if location_only && !location_batch(&steps) {
                if self.trace {println!("location_full_observation");}
                continue 'observe;
            }
            if need_size && !guide_only && !recheck_size && steps.len()==1
                && browsing::final_reply(&steps[0]) && !reports_size(&steps[0]) {
                recheck_size = true;
                feedback::note(&mut notes,"missing_detail","The reply omitted a numeric file size with units. Verify the actual visible row and answer, or report that the size is unavailable.");
                if self.trace {println!("missing_detail=size");}
                continue 'observe;
            }
            if !verify_only && !guide_only && (saved_edit || canvas.witnessed(required_drags) || (transfer && !transfer_pending))
                && steps.len()==1 && steps[0]["action"]=="error" {
                verify_only = true;
                feedback::note(&mut notes,"verify","Recheck the fresh frame once. Read-only: answer if verified, otherwise return error.");
                if self.trace { println!("{}", if saved_edit {"edit_verify_only"} else if transfer && !transfer_pending {"transfer_verify_only"} else {"canvas_verify_only"}); }
                continue 'observe;
            }
            if freehand && strokes.is_empty() && tools.is_some() {
                let paths=!steps.is_empty() && steps.iter().all(|a|a["action"]=="drag" && a["value"]=="pencil" && a.get("knots").is_some());
                let review=steps.len()==1 && matches!(steps[0]["action"].as_str(),Some("done"|"answer"|"say"|"error"));
                if paths && ink_layers<2 && steps.len()<=21 {
                    ink_layers+=1;
                    if self.trace {println!("pencil_layer={ink_layers} count={}",steps.len());}
                } else if !review {
                    if ink_review_retry {return Err("Не удалось проверить рисунок. Лишние штрихи остановлены.".into());}
                    ink_review_retry=true;
                    feedback::note(&mut notes,"invalid_plan","At most 18 paths per layer. After two layers inspect only. Do not start another drawing.");
                    continue 'observe;
                }
            }
            let mut steps=steps;
            if tools.is_some() && steps.len()>1 && steps.iter().all(|s|s["action"]=="drag") {
                if !continuation.is_empty() {return Err(STALE.into());}
                strokes=steps.iter().cloned().collect();
                continuation.extend(steps.drain(1..));
            }
            let paper_drag=steps.iter().any(|s|s["action"]=="drag" && matches!(s["value"].as_str(),
                Some("line"|"rectangle"|"square"|"ellipse"|"circle"|"pencil")));
            if paper_drag || tools.is_some() && steps.iter().any(|s|s["action"]=="drag") {
                let Some(expanded)=tools.as_ref().and_then(|t|t.expand(&ax,&steps)) else {
                    if self.trace {println!("stroke_qa=bounds");}
                    feedback::note(&mut notes,"invalid_plan","Only one drag with a known tool per observation. If no toolbox is detected, use plain screen drag with no value.");
                    cascade.rejected(slot);
                    continue 'observe;
                };
                steps=expanded;
                if steps.last().is_some_and(|a|a["value"]=="pencil"){
                    if !freehand || !tools.is_some_and(|t|t.pencil_available(&scene)){
                        if self.trace {println!("stroke_qa=tool_unavailable");}
                        return Err(STALE.into());
                    }
                    if let Some(last)=history.last().filter(|a|a["value"]=="pencil" && a.get("paper").is_some()) {
                        steps.remove(0);
                        if last["ink"]==steps.last().ok_or(STALE)?["ink"] {steps.remove(0);}
                    }
                }
                // Adjacent segments use the same active tool. Never hammer its
                // button or discard the click guard to draw a connected path.
                if steps.len()==2 && steps[1]["value"]!="pencil" && history.last().is_some_and(|s|s["action"]=="drag" && s["value"]==steps[1]["value"] && s.get("paper").is_some()) {
                    steps.remove(0);
                }
            }
            if is_calc {
                for step in &mut steps {
                    if step["action"]=="press" && step["value"]=="=" {step["value"]=json!("enter");}
                }
            }
            if is_calc && let Some(reason) = arithmetic::mismatch(task, &history, &steps, &ax) {
                feedback::note(&mut notes, "invalid_plan", reason);
                if self.trace { println!("invalid_plan:calculator_mismatch"); }
                cascade.rejected(slot);
                continue 'observe;
            }
            let mut steps = if guide_only {
                match guide_steps(steps) {
                    Ok(steps) => steps,
                    Err(_) if !malformed => {
                        malformed = true;
                        history.push(json!({"action":"unavailable","effect":"Guidance only. Return a highlight with current @id or x,y, or answer in words. No input."}));
                        continue;
                    }
                    Err(e) => return Err(e),
                }
            } else { steps };
            malformed = false;
            // A crop may refine a proposed pixel, never request a new operation.
            if steps.len()==1 && matches!(steps[0]["action"].as_str(),Some("click"|"double_click"))
                && steps[0]["id"].is_null() && steps[0]["value"].is_null()
                && let Some((detail_planner,nodes))=detail && let Some((_,book))=card.as_ref()
                && let Some(bounds)=book.zoom(&steps[0],&nodes) {
                let jpeg=scene.detail(bounds)?;
                let zoom=self.observation(task,vec![json!({"action":"zoom","effect":"1:1 crop. Locate the intended control here. Return just one click x,y in 0..1000 relative to this crop or error. Do not change target."})],vec![],jpeg,None);
                let cancel=Cancel(Arc::new(AtomicBool::new(false)));
                let stop=cancel.0.clone();
                let (tx,rx)=mpsc::sync_channel(1);
                thread::spawn(move ||{let _=tx.send(brain::plan_steps(&detail_planner,None,zoom,&stop,&mut |_|{}));});
                let response=loop{
                    self.active()?;
                    if !scene.current() || !guard.valid(){return Err(STALE.into())}
                    match rx.recv_timeout(Duration::from_millis(10)){
                        Ok(plan)=>break plan?,
                        Err(mpsc::RecvTimeoutError::Timeout)=>continue,
                        Err(_)=>return Err(STALE.into())
                    }
                };
                if !crate::discovery::refine(&mut steps[0],bounds,&response) {
                    cascade.rejected(slot);
                    feedback::note(&mut history,"crop_unconfirmed","Target uncertain. Prefer a visible command or UIA control.");
                    continue 'observe;
                }
                if self.trace{println!("crop_1to1=confirmed");}
            }
            if let Some(before)=read_caption.as_ref() {
                if !guard.valid(){return Err(STALE.into());}
                if *before!=browsing::caption(window){
                    if self.trace {println!("qa_viewport=owner_changed");}
                    // The document completed navigation during the request.
                    // Discard the stale answer; never resubmit the address.
                    if read_rejections==0 && (visible_read || !require_navigation) {
                        read_rejections+=1;
                        continue 'observe;
                    }
                    return Err(STALE.into());
                }
            }
            if let Some(rows)=document_rows.as_deref() {
                if steps.len()!=1 || steps[0]["action"]!="answer" ||
                    !qa::confirm_text(rows,steps[0]["value"].as_str().unwrap_or(""),self.nav.observer(),&view,&guard,task) {
                    if self.trace {println!("qa_viewport=uia_unconfirmed");}
                    return Err(qa::BLANK.into());
                }
                if self.trace {println!("qa_viewport=uia_confirmed");}
            }
            if need_repair && steps.iter().any(browsing::final_reply) {
                return Err("Штрих отменён, восстановление рисунка не подтверждено.".into());
            }
            if visible_read && (steps.len()!=1 || !matches!(steps[0]["action"].as_str(),Some("answer"|"error"))
                && !(steps[0]["action"]=="scroll" && !history.iter().any(|h|h["action"]=="scroll"))) {
                // A planner's suggestion to wait is not evidence of a
                // transition. Reobserve once; never dispatch clicks/keys.
                read_rejections+=1;
                feedback::note(&mut notes,"read_result","Return ONE answer with the requested visible facts or error. No batch, done, wait or interaction.");
                if self.trace {println!("invalid_plan:read_only");}
                if read_rejections>=3 {return Err("Не удалось подтвердить ответ по текущей странице.".into());}
                if read_rejections>1 {cascade.rejected(slot);}
                self.wait(120)?;
                continue 'observe;
            }
            if history_readback && navigation.navigated && !guide_only
                && steps.iter().any(|step| !browsing::readback_step(step)) {
                feedback::note(&mut notes,"duplicate_blocked","History move confirmed. Read only. Report the current page title without any further input.");
                if self.trace { println!("history_extra_input_blocked"); }
                cascade.rejected(slot);
                continue 'observe;
            }
            if is_browser && !guide_only && browsing::needs_readback(&request)
                && steps.iter().any(browsing::empty_reply) {
                feedback::note(&mut notes,"readback_required","Read the requested text from the current page. Return answer with the actual fact or title; never empty done. If not visible, inspect or report error.");
                if self.trace {println!("invalid_plan:empty_readback");}
                cascade.rejected(slot);
                continue 'observe;
            }
            if !guide_only && transfer_pending && steps.first().is_some_and(browsing::final_reply) {
                feedback::note(&mut notes,"missing_edit","No successful text entry in the destination. Verify the requested window, enter the requested text there first. Do not report success.");
                if self.trace {println!("invalid_plan:missing_edit");}
                cascade.rejected(slot);
                continue 'observe;
            }
            if !missing_parts.is_empty() && steps.iter().any(browsing::final_reply){
                return Err("Не удалось подтвердить все контуры на холсте.".into());
            }
            if !guide_only && canvas.missing(required_drags) && steps.iter().any(browsing::final_reply) {
                feedback::note(&mut notes, "incomplete_drawing",
                    "No verified stroke for each requested shape yet. Clicking a tool is not drawing. Inspect the canvas, draw only missing shapes using drag with integer x,y,x2,y2.");
                if self.trace { println!("invalid_plan:missing_stroke"); }
                cascade.rejected(slot);
                continue 'observe;
            }
            if !guide_only && require_navigation && !navigation.navigated
                && steps.iter().any(browsing::final_reply)
            {
                stagnant_turns = stagnant_turns.saturating_add(1);
                feedback::note(&mut notes, "navigation_required",
                    "Navigation required before answering. Open the requested destination first. Verify it on screen.");
                if self.trace { println!("navigation_required"); }
                cascade.rejected(slot);
                continue 'observe;
            }
            if showing_results && search_submitted && browsing::open_article(&request)
                && steps.iter().any(browsing::final_reply) {
                feedback::note(&mut notes, "article_required", "The results are still open. Open a matching article and read it before answering.");
                cascade.rejected(slot);
                continue 'observe;
            }
            if tabs && switch_requested && history.iter().any(browsing::tab_selection)
                && steps.iter().any(browsing::tab_selection)
                && browsing::one_relative_move(&request) {
                if self.trace {println!("relative_tab_repeat_blocked");}
                feedback::note(&mut notes,"duplicate_blocked","One relative tab change was already sent. Identical titles are possible. Verify, answer, or report uncertainty. Do not send another key.");
                cascade.rejected(slot);
                continue 'observe;
            }
            if is_browser && browsing::repeated_jump(&history, &steps) {
                feedback::note(&mut notes,"duplicate_blocked",
                    "Viewport shortcut already executed. Read the current screen and answer. Do not repeat the shortcut.");
                if self.trace { println!("viewport_duplicate_blocked"); }
                cascade.rejected(slot);
                continue 'observe;
            }
            let address_batch=is_browser && location_batch(&steps);
            // Resume the unexecuted suffix only. Never replay Ctrl+L, type or Enter.
            let resume_address=address_batch && navigation.pending_focus(&history);
            if resume_address && address_owner!=Some(window) {return Err(STALE.into());}
            if progress.observe(
                hash,
                &Value::Array(steps[usize::from(resume_address)..].to_vec()).to_string(),
                steps.iter().all(|a| a["action"] == "wait"),
            ).is_err() {
                stagnant_turns = stagnant_turns.saturating_add(1);
                feedback::note(&mut notes, "duplicate_blocked", "That exact action on this unchanged screen was already attempted. Choose a different control, coordinates, or finish.");
                continue 'observe;
            }
            for a in &steps {
                if ["id", "from_id", "to_id"]
                    .iter()
                    .any(|k| a.get(*k).is_some_and(|id| ax.get(id).is_err()
                        || visible_ids.as_ref().is_some_and(|ids|!ids.contains(id.as_str().unwrap_or("")))))
                {
                    if cascade.rejected(slot) && self.trace {println!("planner slot={} fallback",slot+1);}
                    feedback::note(&mut notes,"invalid_plan","missing_target. Use integer x,y (0..1000) if no visible @id matches. Return exactly one valid JSON object matching schema.");
                    if self.trace {println!("invalid_plan:missing_target");}
                    self.wait(80)?;
                    continue 'observe;
                }
                if a["action"]=="open_path" && !path_retry && let Err(e)=destination(a) {
                    if e==BLOCKED {return Err(e);}
                    path_retry=true;
                    feedback::note(&mut notes,"invalid_path",r"Use Downloads or an exact existing local path C:\Users\...\Folder. In JSON use forward slashes C:/Users/.../Folder. Do not guess a directory.");
                    continue 'observe;
                }
                if let Err(e)=ax.check_request(a,task) {
                    if e=="Нет такого элемента на текущем экране" || e=="Ввод доступен только для поля" {
                        feedback::note(&mut notes,"invalid_plan","No step sent. Invalid target. Check the new @id and role. To type into an already focused edit, use type without id.");
                        cascade.rejected(slot);
                        continue 'observe;
                    }
                    if e=="Элемент не поддерживает ax" || e=="Элемент не поддерживает переключение" {
                        feedback::note(&mut notes,"invalid_plan","This @id does not support ax/toggle. Use coordinate click(x,y) or drag(x,y,x2,y2) at its bounds instead.");
                        cascade.rejected(slot);
                        continue 'observe;
                    }
                    if e=="Неизвестное сочетание клавиш" {
                        feedback::note(&mut notes,"invalid_plan","Unknown key name in press. Use single keys or modifier+key like ctrl+f, enter, escape, up/down/left/right. To enter text use type_text.");
                        cascade.rejected(slot);
                        continue 'observe;
                    }
                    return Err(e);
                }
            }
            // An asynchronous Invoke can return before the compositor presents
            // the result. Re-observe once before permitting an intentional second
            // press in another batch. Never inject that speculative repeat.
            if let Some((owner, button)) = last_button.as_ref()
                && *owner == window
                && steps.first().and_then(|a| ax.button(a)).is_some_and(|n| n.same(button))
                && let Some(last) = history.last_mut()
                && last.get("button_recheck").is_none()
            {
                last["button_recheck"]=json!(true);
                last["effect"] =
                    json!("Button already pressed. Inspect the new screen. Do not repeat unless requested.");
                transition=Some(Transition::new(window,hash,180));
                if self.trace {
                    println!("button_recheck");
                }
                cascade.rejected(slot);
                continue 'observe;
            }
            let mut confirmed = None;
            let mut witnessed = None;
            let mut steps = steps.into_iter().peekable();
            if resume_address {
                steps.next();
                if self.trace {println!("omnibox_resume_focus");}
            }
            while let Some(mut a) = steps.next() {
                self.active()?;
                let edit=a["action"]=="type" || a["action"]=="ax" && a["value"].as_str().is_some_and(|v|!v.is_empty());
                if edit && transfer && switch_requested && switched_to!=Some(window){
                    feedback::note(&mut notes,"pending_transfer","Switch to the requested target first. No text sent.");
                    continue 'observe;
                }
                if edit && transfer && delivered_to==Some(window){return Err("Повторный перенос остановлен.".into())}
                if transfer && delivered_to == Some(window) && writes_result(&a, readout.as_deref()) {
                    if self.trace { println!("transfer_duplicate_blocked"); }
                    feedback::note(&mut notes,"duplicate_blocked","This result was already written here. Read the existing text, do not type again. Answer only if verified.");
                    cascade.rejected(slot);
                    continue 'observe;
                }
                if a["action"] == "wait_for" {
                    let tick = Instant::now();
                    let ready = self.wait_for(&a, &ax, &guard)?;
                    if self.trace { println!("wait_for={} ready={} ms={}",a["value"],ready.is_some(),tick.elapsed().as_millis()); }
                    let Some(field) = ready else {
                        if let Some(item) = history.last_mut() {
                            item["effect"] = json!("Condition not observed. No further input. Inspect fresh UI.");
                        }
                        continue 'observe;
                    };
                    if field.is_none(){self.wait(55)?;}
                    confirmed = field.clone();
                    witnessed = field;
                    continue;
                }
                if a["action"]=="press" && let Some(expected)=witnessed.as_ref() {
                    if let Err(e)=self.confirm_edit(&guard,expected,task,350) {
                        if transient_uia(&e) && transient<6 {
                            retries=retries.saturating_sub(1);
                            transient+=1;
                            continue 'observe;
                        }
                        return Err(e);
                    }
                }
                // A focus witness belongs only to the immediately following step.
                if title_mismatch && !guide_only && browsing::final_reply(&a) {
                    if self.trace {println!("invalid_plan:inactive_tab");}
                    feedback::note(&mut notes,"inactive_tab","Active title not confirmed. Check the tab strip and activate the requested tab first.");
                    cascade.rejected(slot);
                    continue 'observe;
                }
                if !guide_only && transfer && browsing::final_reply(&a)
                    && ((switch_requested && switched_to!=Some(window)) || written_to!=Some(window)) {
                    feedback::note(&mut notes,"pending_transfer","Entry not yet confirmed in the requested destination.");
                    continue 'observe;
                }
                let mut previous = confirmed.take();
                // Chromium can replace a focused control and transiently detach
                // the tree on SetFocus. Never send text to a replacement window.
                if is_browser && a["action"]=="type" && (previous.is_some()
                    || history.last().is_some_and(|s| s["action"]=="press" && s["value"]=="ctrl+l")) {
                    self.wait(35)?;
                    self.active()?;
                    if !guard.valid() {return Err(STALE.into());}
                }
                if a["action"]=="type" && let Some(expected)=previous.as_ref() {
                    // A successful SetFocus does not imply the Chromium edit is ready.
                    // Re-acquire the intended field before taking a write lease.
                    match self.confirm_edit(&guard,expected,task,450) {
                        Ok(edit)=>previous=Some(edit),
                        Err(e) if transient_uia(&e) && transient < 4 => {
                            self.active()?;
                            transient+=1;
                            feedback::note(&mut notes,"pending_focus","No input sent. Verify the current field before typing. Do not select an unrelated control.");
                            continue 'observe;
                        }
                        Err(e)=>return Err(e),
                    }
                }
                let field = if a["action"] == "type" {
                    match typing_field(previous, || {
                        let start=Instant::now();
                        let mut recovered=false;
                        let url=a["value"].as_str().unwrap_or("");
                        let browser=address_batch.then(||exe_of(window)).unwrap_or_default();
                        let top=ax.bounds[1] as i32;
                        loop {
                            if let Some(n)=crate::duplex::focused_edit(window)
                                && guard.valid() && view.contains(n.center()) && feedback::focused(&n,&n,task)
                                && (!address_batch || address_field(&n,task,url,&browser,top)) {
                                return Ok(Some(n));
                            }
                            // Loading the whole document during Ctrl+L can occupy
                            // Chromium's provider and delay the edit beyond its lease.
                            // Rebind once if Chromium replaced the UIA root. Only a unique,
                            // verified browser edit may receive SetFocus. Never click or type
                            // on the strength of an unfocused snapshot.
                            if address_batch && !recovered && start.elapsed()>=Duration::from_millis(120) {
                                recovered=true;
                                self.active()?;
                                if !guard.valid() {return Err(STALE.into());}
                                crate::duplex::clear_focus_cache();
                                if let Ok(now)=self.nav.observer().read(360)
                                    && now.valid() && now.window==window && guard.valid() {
                                    let mut candidates=now.nodes.into_iter().filter(|n|
                                        view.contains(n.center()) && address_candidate(n,task,url,&browser,top));
                                    if let Some(n)=candidates.next() && candidates.next().is_none() {
                                        if address_field(&n,task,url,&browser,top) {return Ok(Some(n));}
                                        if n.actionable() {
                                            self.active()?;
                                            if !guard.valid() {return Err(STALE.into());}
                                            if self.trace {println!("omnibox_refocus");}
                                            self.nav.observer().act(n,true,guard.clone())?;
                                        }
                                    }
                                }
                            }
                            if location_only || address_batch {
                                if !guard.valid() || start.elapsed()>=Duration::from_millis(1100) {
                                    return Err(STALE.into());
                                }
                                self.wait(25)?;
                                continue;
                            }
                            let read=self.nav.observer().read(360);
                            if !guard.valid() {return Err(STALE.into());}
                            match read {
                                Ok(now) if now.valid() && now.window==window => {
                                    let node=now.nodes.into_iter().find(|n|n.focus);
                                    if !address_batch || node.as_ref().is_some_and(|n|n.kind==crate::platform::uia::control::EDIT) {
                                        return Ok(node);
                                    }
                                }
                                Err(e) if !is_browser || (e!=scene::BUSY && !e.starts_with("uia: live tree:")
                                    && e!="Окно сменилось") =>return Err(e),
                                Err(_)=>(),
                                _=>return Err(STALE.into()),
                            }
                            if start.elapsed()>=Duration::from_millis(if is_browser{850}else{310}) {return Err(STALE.into());}
                            self.wait(20)?;
                        }
                    }) {
                        Ok(field) => field,
                        Err(e) if transient_uia(&e) => {
                            if is_browser {
                                if self.trace { println!("omnibox_focus_timeout"); }
                                if !guard.valid() {return Err(STALE.into());}
                                cascade.rejected(slot);
                                feedback::note(&mut notes, "unavailable", "Edit focus was not confirmed. No text typed. If searching a public site, use its search URL in the address bar via ctrl+l, type, enter instead of retrying the same field. Never include sensitive text.");
                            }
                            if transient<6 {transient+=1; retries=retries.saturating_sub(1);}
                            self.wait(85)?;
                            continue 'observe;
                        }
                        Err(e) => return Err(e),
                    }
                } else {
                    None
                };
                if (location_only || address_batch) && a["action"]=="type" && !field.as_ref().is_some_and(|n|
                    address_field(n,task,a["value"].as_str().unwrap_or(""),&exe_of(window),ax.bounds[1] as i32)) {
                    feedback::note(&mut notes,"pending_focus","Address field not confirmed. No text sent.");
                    continue 'observe;
                }
                if is_browser && navigation.navigated && history_key.is_some() &&
                    a["action"]=="press" && matches!(a["value"].as_str(),Some("alt+left"|"alt+right")) {
                    feedback::note(&mut notes,"duplicate_blocked","History transition already confirmed. Read this page. Do not go back or forward again.");
                    cascade.rejected(slot);
                    continue 'observe;
                }
                if tabs && switch_requested && browsing::tab_selection(&a)
                    && history.iter().any(browsing::tab_selection)
                    && browsing::one_relative_move(&request) {continue 'observe;}
                let new_view = new_view_key(&a);
                let repeated_view=new_view.is_some_and(|k|views.repeat(k,task));
                if repeated_view || navigation.duplicate(&a)? {
                    if self.trace { println!("{}",if repeated_view {"new_view_repeat_blocked"} else {"open_url_repeat_blocked"}); }
                    feedback::note(&mut notes,"duplicate_blocked","Navigation already requested. Inspect the existing tab or window, verify or finish.");
                    let switched=cascade.rejected(slot);
                    if switched || retries >= 2 {
                        if switched {
                            if self.trace { println!("planner slot={} fallback", slot + 1); }
                            continue 'observe;
                        }
                        return Err(crate::i18n::bi("Navigation already requested. Repeat stopped.",
                            "Команда открытия уже выполнена. Повтор остановлен.").into());
                    }
                    continue 'observe;
                }
                // A fallback can repeat Ctrl+L after the first planner already
                // focused the address bar. Skip only this non-editing step and
                // still require the normal focused-field and URL checks.
                if is_browser && a["action"]=="press" && matches!(a["value"].as_str(),Some("ctrl+l"|"alt+d"|"f6"))
                    && (!address_batch || web_workflow && !require_navigation) && (!require_navigation || browsing::site_search(&request)) && !task.contains("://")
                    && !request.contains("адресн") && !request.contains("address bar") && !request.contains("omnibox")
                    && !request.contains(a["value"].as_str().unwrap_or("")) {
                    stagnant_turns = stagnant_turns.saturating_add(1);
                    feedback::note(&mut notes, "page_focus", "Use a page field, not the browser toolbar.");
                    cascade.rejected(slot);
                    continue 'observe;
                }
                if is_browser && a["action"]=="press" && a["value"]=="ctrl+l"
                    && history.iter().rev().find(|v| v["action"]!="unavailable")
                        .is_some_and(|prev|prev["action"]=="press" && prev["value"]=="ctrl+l")
                    && steps.peek().is_some_and(|next| next["action"]=="type" &&
                        next["value"].as_str().is_some_and(|s|s.starts_with("https://")||s.starts_with("http://")))
                    && let Some(n)=crate::duplex::focused_edit(window)
                    && let Some(next)=steps.peek()
                    && feedback::focused(&n,&n,task) && guard.valid() && view.contains(n.center())
                    && matches!(n.name.trim().to_lowercase().as_str(), "address and search bar"|"адресная строка"|"адресная строка и строка поиска"|"адресная и поисковая строка")
                    && address_field(&n,task,next["value"].as_str().unwrap_or(""),&exe_of(window),ax.bounds[1] as i32) {
                    confirmed=Some(n);
                    if self.trace {println!("omnibox_already_focused");}
                    continue;
                }
                let fingerprint = ax.signature(&a, field.as_ref())?;
                // An explicitly requested second/third tab is not a replay.
                // Views::repeat already enforced the task's exact upper bound.
                if edit && !multi_step && cascade.already_executed(fingerprint) {
                    feedback::note(&mut notes,"duplicate_blocked","This input was already attempted here. Do not repeat it; continue with the next requested step (e.g. click/menu/export) or verify.");
                    if transfer { verify_only = true; }
                    continue 'observe;
                }
                if !multi_step && !(paper_drag && a["action"]=="click") && new_view.is_none() && cascade.replay(slot, fingerprint) {
                    if cascade.rejected(slot) {replay.0=false;}
                    replay.blocked(&mut notes)?;
                    if self.trace {println!("cascade_replay_blocked");}
                    continue 'observe;
                }
                if !scene.current() {
                    continue 'observe;
                }
                let kind = a["action"].as_str().unwrap_or_default().to_owned();
                let v = a["value"].as_str().unwrap_or_default();
                let next_change=if !paper_drag && (kind!="drag" || required_drags==0 && tools.is_none()) {
                    qa::ControlChange::arm(&ax,&a)
                } else {None};
                if let Some(next)=&next_change && receipts.iter().any(|p|p.would_reverse(next)) {
                    if reversal_blocked {
                        return Err(crate::i18n::bi("Kept the changed control. Check the result.",
                            "Повторное переключение остановлено. Проверьте результат.").into());
                    }
                    reversal_blocked=true;
                    feedback::note(&mut notes,"duplicate_blocked","This would undo a verified change. No input was sent. Inspect the current state. Answer if complete, otherwise choose a different target or error.");
                    continue 'observe;
                }
                let selects_tab = is_browser && browsing::selects_tab(&a,&ax);
                let tick = Instant::now();
                capture(device)?;
                if validate(&mut scene, device.as_mut().ok_or(STALE)?, &ax, &a).is_err() {
                    if self.trace && paper_drag {println!("canvas_retry={kind} stroke_qa=occlusion");}
                    self.wait(85)?;
                    if let Some(t)=tools.filter(|t|paper_drag && t.native_palette()){
                        // The palette and the active outline repaint after each tool change.
                        // Re-identify the entire adapter, validate this point on the fresh
                        // surface and never replay earlier clicks to settle the ribbon.
                        let cap=device.as_mut().ok_or(STALE)?;
                        let (mut fresh,_,_)=self.capture_view(cap,false,true)?;
                        if !guard.valid() || fresh.window!=window || !t.current(&fresh,&ax){return Err(STALE.into())}
                        validate(&mut fresh,cap,&ax,&a)?;
                        scene=fresh;
                    } else {continue 'observe;}
                }
                self.active()?;
                let subject = a.get("highlight").unwrap_or(&a);
                if matches!(subject["action"].as_str(), Some("ax" | "highlight"))
                    && let Some(id) = subject.get("id")
                {
                    let target = ax.get(id)?;
                    if let Err(e)=self.nav.observer().verify(target, &guard) {
                        if transient_uia(&e) && transient<6 {transient+=1; retries=retries.saturating_sub(1);}
                        self.active()?;
                        let hint=if is_browser && require_navigation && !navigation.navigated && task.contains("://") {"Target changed. No input. For URL navigation use press ctrl+l then type full https URL then press enter, no ax."} else {"Target changed. No input. Use fresh controls."};
                        feedback::note(&mut notes,"unavailable",hint);
                        self.wait(120)?;
                        if self.trace {
                            println!("ax unavailable: recapture");
                        }
                        continue 'observe;
                    }
                }
                if self.trace {
                    println!("begin={kind} t_ms={}", started.elapsed().as_millis());
                }
                let try_alternative=|history:&mut Vec<Value>|{
                    history.push(json!({"action":"unavailable","effect":"Target unavailable. Try another menu, Windows search, window or browser within task scope. Never bypass a refusal."}));
                };
                let history_move=is_browser && kind=="press" && matches!(v,"alt+left"|"alt+right");
                let requested_history_move=history_move && history_key==Some(v);
                let landing = (is_browser && (history_move || kind == "open_url"
                    || browsing::enter(&a) && (navigation.typed.is_some() || search_filled && !search_landed)))
                    .then(|| browsing::Landing::new(browsing::caption(window)));
                let path=if paper_drag && kind=="drag" && a["value"]=="pencil" {
                    Some(tools.and_then(|t|t.trajectory(&a)).ok_or(STALE)?)
                } else {None};
                let stroke=path.as_deref().map(|p|qa::Stroke::begin(&scene,p)).transpose()?;
                let sample=if let Some(p)=&path {feedback::Before::sample_ink(&mut scene,p)?}
                    else if paper_drag && kind=="click" {None}else{feedback::Before::sample(&mut scene,&ax,&a)?};
                match kind.as_str() {
                    "error" if !fallback && !guide_only && !sensitive(v) && !private_text(v) &&
                      ["not found","cannot find","not visible","не найден","не наш","не вижу","найти"].iter().any(|m|v.to_lowercase().contains(m))=>{
                        fallback=true;try_alternative(&mut notes);continue 'observe;
                    }
                    "error" => return Err(v.to_owned()),
                    "highlight" if !guide_only => {
                        stagnant_turns = stagnant_turns.saturating_add(1);
                        feedback::note(&mut notes, "invalid_plan", "Execution task: do not use highlight. Perform the required click, drag, press, or menu export instead.");
                        continue 'observe;
                    }
                    "done" | "say" | "answer" | "highlight" => {
                        if no_delta && sampled && !observe_only && !guide_only && !verify_only
                            && kind!="highlight" && history.last().is_some_and(|h| matches!(
                                h["action"].as_str(), Some("click"|"double_click"|"ax"|"drag")))
                            && !self.verified_note && delivery_signal.is_none() {
                            return Err(crate::i18n::bi("No visible change. Check the target.",
                                "Не вижу изменения. Проверьте результат.").into());
                        }
                        if kind!="highlight" && !web_workflow && (tools.is_some() || required_drags > 0) && canvas.retry(&mut notes)? {
                            if self.trace {println!("canvas_recheck");}
                            self.wait(100)?;
                            continue 'observe;
                        }
                        let hint = a.get("highlight").or_else(|| (kind == "highlight").then_some(&a));
                        let mark = hint.filter(|_|guide_only).map(|h| ax.annotation(h)).transpose()?;
                        if !guard.valid() || !scene.current() {
                            continue 'observe;
                        }
                        let answer = if !v.is_empty() {
                            v
                        } else if mark.is_some() {
                            crate::i18n::hint(crate::i18n::Key::Here)
                        } else {
                            crate::i18n::hint(crate::i18n::Key::Done)
                        };
                        if self.origin.is_none() || mark.is_some() {
                            self.caption = Some((window, answer.to_owned(), mark));
                        }
                        if self.origin.is_some()
                            && answer.chars().count() <= 180
                            && !answer.chars().any(|c| c.is_ascii_alphabetic())
                        {
                            self.nav.respond(answer);
                        }
                        let text = format!("Ответ · {answer}");
                        self.result = Some(text.clone());
                        if self.origin.is_none() {
                            emit(text);
                        }
                        if self.trace {
                            println!(
                                "action={kind} ms={} total_ms={}",
                                tick.elapsed().as_millis(),
                                started.elapsed().as_millis()
                            );
                        }
                        return Ok(());
                    }
                    _ => match {
                        if progress.clicks.before(&mut scene,&ax,&a).is_err() {
                            stagnant_turns = stagnant_turns.saturating_add(1);
                            progress.clicks.reset();
                            feedback::note(&mut notes,"click_no_effect","Repeated clicks near the same spot produced no visible change. Do NOT click the same spot again; inspect the 0..1000 ruler and try a different control, menu, or coordinates.");
                            continue 'observe;
                        }
                        if edit {self.verified_note=false;}
                        if let Some(p)=&path {
                            self.active()?;
                            self.check_activation(&a,task)?;
                            if !guard.valid() || !scene.current(){return Err(STALE.into());}
                            if self.trace {println!("pencil_points={}",p.len());}
                            navigator::pencil(&mut self.input,&guard,p).inspect_err(|e| {
                                if self.trace {println!("stroke_qa={}",qa::input_failure(e,guard.valid()));}
                            })
                        } else {self.apply_focused(&a,&ax,&guard,task,field.as_ref())}
                    } {
                        Err(e) if matches!(kind.as_str(),"type"|"ax")
                            && (e.contains("безопасное поле ввода") || (!transfer && e.contains("Ввод прерван. Проверьте поле")))
                            && guard.valid() => {
                            stagnant_turns = stagnant_turns.saturating_add(1);
                            feedback::note(&mut notes,"pending_focus","Focus changed or no editable field was active before typing. Inspect the latest screenshot, click/double-click the exact target using the 200/400/600/800 ruler, then type.");
                            continue 'observe;
                        }
                        Err(e) if matches!(kind.as_str(),"type"|"ax")
                            && e == crate::duplex::TextWitness::ADDRESS_BUSY && guard.valid()
                            && address_recaptures < 2 => {
                            self.active()?;
                            address_recaptures += 1;
                            if self.trace {println!("omnibox_unconfirmed");}
                            feedback::note(&mut notes,"pending_focus","No text entered. Address bar could not be verified. Re-focus with Ctrl+L before typing the requested URL. Do not use another field.");
                            continue 'observe;
                        }
                        Err(e) if kind=="switch" && matches!(e.as_str(),"fixture_switch_missing"|"fixture_switch_ambiguous"|"fixture_switch_wrong_peer"|"focus change refused")=>{
                            feedback::note(&mut notes,"unavailable","No unique matching window. Inspect current foreground. Use only the exact document title fragment given by user. Never open a new window.");
                            cascade.rejected(slot);
                            continue 'observe;
                        }
                        Err(e) if !fallback && matches!(kind.as_str(),"open"|"switch") && e.starts_with("open_not_found:")=>{
                            fallback=true;try_alternative(&mut notes);continue 'observe;
                        }
                        result=>result?,
                    },
                }
                if kind=="press" {
                    let key=v.to_ascii_lowercase().replace("control+","ctrl+");
                    // Do not let retries or fallback undo earlier user work.
                    if !multi_step && matches!(key.as_str(),"ctrl+z"|"ctrl+y"|"ctrl+shift+z"|"alt+backspace") {
                        if steps.peek().is_none() {
                            self.wait(65)?;
                            if guard.valid() {
                                let label=crate::i18n::bi("Done.","Готово.");
                                self.result=Some(label.into());
                                emit(label.into());
                                return Ok(());
                            }
                        }
                        return Err(crate::i18n::bi("Shortcut sent once. Check the document.", "Сочетание нажато один раз. Проверьте документ.").into());
                    }
                    if kind == "press" && v.eq_ignore_ascii_case("f2")
                        && steps.peek().is_some_and(|next| next["action"] == "type")
                        && guard.valid()
                    {
                        self.wait(70)?;
                    }
                    if !multi_step && a["finish"]==true && !transfer && !requested_write(&request) && !file_details
                        && steps.peek().is_none() && matches!(key.as_str(),"ctrl+home"|"ctrl+end"|"ctrl+a") {
                        self.wait(65)?;
                        if guard.valid() && crate::duplex::editor_boundary(window,&key) && guard.valid(){return Ok(());}
                    }
                }
                if kind=="switch" {
                    if self.trace && crate::lab::MEASURE.get().is_some() {
                        live::confirm_switch(window)?;
                    }
                    let now=crate::scene::window();
                    if now!=0 && now!=window {switched_to=Some(now);}
                }
                if selects_tab {
                    tab_cycle.dispatched(browsing::TabState::read(window, &ax.nodes, hash));
                } else if browsing::switches_window(&a) {
                    window_cycle.dispatched(window);
                } else if matches!(kind.as_str(), "type" | "open_url" | "open_path") || kind=="ax" && !v.is_empty() {
                    tab_cycle.reset();window_cycle.reset();
                }
                if folder_only {
                    let target=destination(&a)?;
                    let name=std::path::Path::new(&target).file_name().and_then(|n|n.to_str()).ok_or(STALE)?;
                    let h=crate::scene::window();
                    if exe_of(h)!="explorer.exe" || !title_matches(probe::hwnd(h),name) {return Err(STALE.into());}
                    println!("folder_confirmed=true");
                    return Ok(());
                }
                retries = 0;
                transient = 0;
                if self.trace && is_browser && browsing::enter(&a) && navigation.typed.is_some() {
                    println!("url_submit=enter");
                }
                if is_browser && kind=="press" && v=="ctrl+l" {address_owner=Some(window);}
                if is_browser && browsing::enter(&a) && navigation.typed.is_some() {
                    waited_after_submit=false;
                } else if navigation.submitted.is_some() && matches!(kind.as_str(),"wait"|"wait_for") {
                    waited_after_submit=true;
                }
                navigation.committed(&a)?;
                sampled_action=(!paper_drag && matches!(kind.as_str(),"ax"|"click"|"double_click"|"press"|"drag")).then(||(window,a.clone()));
                toggle=next_change;
                if kind != "wait" {
                    if let Some(key)=new_view {views.commit(key);}
                    if kind!="move" {replay.0=false;}
                    if multi_step && kind=="click"
                        && let (Some(cx), Some(cy)) = (a["x"].as_i64(), a["y"].as_i64())
                    {
                        let hits = recent_clicks.iter().filter(|(px, py)| (px - cx).abs() <= 16 && (py - cy).abs() <= 16).count();
                        if hits >= 3 {
                            feedback::note(&mut notes, "repeat_hint", &format!(
                                "You clicked near ({cx},{cy}) {} times recently. If this is toggling a panel/list item or failing to edit a value, STOP clicking it — inspect top toolbar icons, try double_click/Backspace, or pick a different visible control.",
                                hits + 1
                            ));
                        }
                        if recent_clicks.len() >= 12 { recent_clicks.pop_front(); }
                        recent_clicks.push_back((cx, cy));
                    }
                    if self.trace && completed_steps==0 {println!("first_action_ms={}",started.elapsed().as_millis());}
                    completed_steps += 1;
                    if tools.is_some() && paper_drag {
                        cascade.commit_layer(slot,fingerprint);
                    } else {
                        cascade.commit(slot,fingerprint);
                    }
                    if kind=="drag" {
                        strokes=std::mem::take(&mut continuation);
                        // Finish a native floating shape before a second gesture can move it.
                        if paper_drag && path.is_none() && let Some(t)=tools && t.native_palette() {
                            self.wait(35)?;
                            if !guard.valid() || !scene.current() {return Err(STALE.into());}
                            let settle=t.settle(&ax,&a).ok_or(STALE)?;
                            ax.check_request(&settle,task)?;
                            let cap=device.as_mut().ok_or(STALE)?;
                            let (mut current,_,_)=self.capture_view(cap,false,true)?;
                            if !guard.valid() || current.window!=window || !t.current(&current,&ax){return Err(STALE.into())}
                            validate(&mut current,cap,&ax,&settle)?;
                            self.apply_focused(&settle,&ax,&guard,task,None)?;
                            self.wait(55)?;
                        }
                    }
                    last_button = ax.button(&a).map(|n| (window, n.clone()));
                    if kind == "ax" && (a["op"] == "focus" || !v.is_empty()) {
                        // apply also confirms the focused field after ax+value.
                        confirmed = Some(ax.get(&a["id"])?.clone());
                        if !v.is_empty() {witnessed=confirmed.clone();}
                    }
                }
                let equals=kind=="press" && matches!(v.to_ascii_lowercase().as_str(),"enter"|"return"|"=")
                    || kind=="ax" && ax.button(&a).is_some_and(|b| matches!(b.name.to_lowercase().as_str(),"equals"|"равно"|"="));
                if equals && is_calc {self.wait_display(&guard,&ax)?;}
                if landing.is_none() && kind=="press" && v.eq_ignore_ascii_case("enter") && steps.peek().is_none(){
                    transition=Some(Transition::new(window,hash,55));
                }
                let jump = viewport_jump(&a) && is_browser;
                let target=if let Some(id)=a.get("id") {Some(ax.get(id)?)} else {field.as_ref()};
                let commit_inline=local_download && is_browser && window==origin_window && edit && !address_batch
                    && !v.trim().is_empty() && request.contains(&v.trim().to_lowercase());
                if kind=="type" || kind=="ax" && !v.is_empty() {
                    saved_in=None;
                    if self.sent_text && !self.verified_note {
                        if self.text_proof == Some(false) {
                            return Err(crate::i18n::bi("The field did not match. Check the text.", "Текст не совпал. Проверьте поле.").into());
                        }
                        if transfer {
                            return Err(crate::i18n::bi("Input sent but not confirmed. Check the field.", "Ввод отправлен, но не подтверждён. Проверьте поле.").into());
                        }
                        // Canvas/SVG/WebGL/Electron editors may clear hidden textareas or lack UIA readback.
                        // Brief settle so the rendered frame reflects the typed characters before re-observing.
                        if multi_step { let _ = self.wait(180); }
                        a["effect"] = json!("Text sent (no UIA readback). Inspect the next screenshot to verify it appeared; do not retype unless missing.");
                    }
                    if transfer && self.verified_note && (!switch_requested || switched_to==Some(window)) {
                        delivered_to=Some(window);
                    }
                    if self.verified_note {written_to=Some(window);}
                    paint_deadline=Some(Instant::now()+Duration::from_millis(240));
                } else if kind=="press" && v.eq_ignore_ascii_case("ctrl+s") && written_to==Some(window) {
                    saved_in=Some(window);
                    refresh_if_same=Some((window,hash));
                }
                feedback::sanitize(&mut a,target,task);
                if edit { a["delivery"]=self.text_result(); }
                if edit && self.verified_note && a["value"]!="[private]" {
                    self.session_memory.remember("Entered text",&cfg.key,a["value"].as_str().unwrap_or_default());
                }
                if let Some(before)=sample {
                    a["_pending"]=json!(pending.len());
                    pending.push(before);
                }
                if history.len() >= if tools.is_some(){128}else{96} {
                    history.remove(0);
                }
                if !multi_step && edit && a["finish"]==true && self.verified_note && !address_batch && steps.peek().is_none() && required_drags==0 {
                    self.result=Some(self.text_result().to_string());
                    return Ok(());
                }
                if kind=="scroll" {
                    last_wheel = Some((window, hash));
                    if browsing::viewport_task(task) { navigation.navigated = true; }
                    history.push(a);
                    transition=Some(Transition::new(window,hash,170));
                    continue 'observe;
                }
                if commit_inline {
                    inline_edit=Some(window);
                    history.push(a);
                    transition=Some(Transition::new(window,hash,140));
                    continue 'observe;
                }
                if inline_edit==Some(window) && kind=="click" { inline_edit=None; }
                history.push(a);
                if toggle.is_some() && kind!="drag" {
                    transition=Some(Transition::new(window,hash,110));
                    continue 'observe;
                }
                if let Some(landing) = landing {
                    let ready = landing.wait(self,window)?;
                    if ready {
                        refresh_if_same = Some((window,hash));
                        if requested_history_move {navigation.navigated=true;}
                    }
                    if let Some(last) = history.last_mut() {
                        last["effect"] = if ready {
                            json!("New page title confirmed. Inspect the page before answering. Do not navigate again.")
                        } else {
                            json!("Address submitted. Page title not yet confirmed. Verify the screen or wait.")
                        };
                    }
                    continue 'observe;
                }
                if jump {
                    if let Some(last) = history.last_mut() {
                        last["effect"] = json!("Viewport shortcut sent. Read the new screen now. Do not repeat.");
                    }
                    if browsing::viewport_task(task) { navigation.navigated = true; }
                    // A browser may present the old document for the first frame.
                    // Never apply old coordinates to the newly scrolled page.
                    transition=Some(Transition::new(window,hash,360));
                    continue 'observe;
                }
                if equals && is_calc {refresh_if_same=Some((window,hash));transition=None;continue 'observe;}
                if kind=="drag" {
                    ink_check=stroke;
                    // Tool-button repaint can precede canvas commit. Do not treat its
                    // changed title bar as evidence that the stroke has settled.
                    paint_deadline=Some(Instant::now()+Duration::from_millis(if path.is_some(){700}else{420}));
                    transition=Some(Transition::new(window,hash,95));
                    continue 'observe;
                }
                if selects_tab || history.last().is_some_and(browsing::switches_window) {
                    // Tab UI can change while the rendered page still shows the old tab.
                    transition=Some(Transition::new(window,hash,240));
                    continue 'observe;
                }
                if new_view.is_some() {
                    transition=Some(Transition::new(window,hash,600));
                    if let Some(last) = history.last_mut() {
                        last["effect"] = if crate::scene::window() != window {
                            json!("New foreground window confirmed. Do not open another. Inspect it or finish.")
                        } else {
                            json!("Shortcut sent once. Inspect the new tab or document. Do not repeat.")
                        };
                    }
                    continue 'observe;
                }
                if matches!(kind.as_str(),"open"|"open_path"|"open_url"|"switch"|"click"|"double_click")
                    || (kind=="ax" && last_button.is_some()) {
                    // A click may select a tool for a coordinate drag. Keep only
                    // the immediately following drag. Its own validation checks
                    // both endpoints against the original frame before input.
                    if kind == "click" && steps.peek().is_some_and(|next| browsing::point_drag(next) || (paper_drag && next["action"]=="click" && tools.is_some_and(|p|p.native_palette())))
                        && scene.current() && guard.valid()
                    {
                        self.wait(35)?;
                        continue;
                    }
                    if matches!(kind.as_str(), "click" | "double_click")
                        && steps.peek().is_some_and(|next| {
                            next["action"] == "type"
                                || (next["action"] == "press"
                                    && next["value"].as_str().is_some_and(|k| k.eq_ignore_ascii_case("ctrl+a")))
                        })
                        && scene.current() && guard.valid()
                    {
                        self.wait(if kind == "double_click" { 90 } else { 65 })?;
                        continue;
                    }
                    if steps.peek().is_some_and(|next| next["action"]=="wait_for") {
                        continue;
                    }
                    // Never carry coordinates through a transition. Wait in abortable slices.
                    transition=Some(Transition::new(window,hash,if kind.starts_with("open") {180} else {85}));
                    continue 'observe;
                }
                if self.trace {
                    println!(
                        "action={kind} ms={} total_ms={}",
                        tick.elapsed().as_millis(),
                        started.elapsed().as_millis()
                    );
                }
                if !scene.current() {
                    continue 'observe;
                }
            }
            // capture_bound discards pending frames. A UIA witness already
            // confirmed transitions that can safely continue without capture.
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
