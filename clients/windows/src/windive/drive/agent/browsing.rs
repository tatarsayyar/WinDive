//! One task's navigation evidence. Never store a URL or a window caption in diagnostics.
use super::*;

pub(super) fn site_search(request: &str) -> bool {
    ["на сайте", "по сайту", "поиск сайта", "on the site", "site search", "website search"]
        .iter().any(|s| request.contains(s))
        && ["поиск", "найди", "search"].iter().any(|s| request.contains(s))
        && !request.contains("ctrl+f")
}

fn literal_query(task:&str) -> Option<&str> {
    let (_,tail) = task.split_once('«').or_else(||task.split_once('"'))?;
    let query = tail.split(['»','"']).next()?;
    (task.contains('»') || task.matches('"').count()==2)
        .then_some(query).filter(|q| !q.is_empty() && q.chars().count()<=120
            && !q.chars().any(char::is_control) && !private_text(q))
}

pub(super) enum PageSearch { Filled, Submitted }

fn requests_results(task: &str) -> bool {
    ["в результатах", "результаты поиска", "покажи результаты", "search results", "in the results"]
        .iter().any(|phrase| task.contains(phrase))
        && !["не отправ", "не нажим", "не запуска", "без отправ", "do not", "don't", "without submitting"]
            .iter().any(|phrase| task.contains(phrase))
}

pub(super) fn open_article(task: &str) -> bool {
    ["открой статью", "открой саму статью", "открой новость", "open the article", "open the news article"]
        .iter().any(|phrase| task.contains(phrase))
}

impl Drive {
    pub(super) fn fill_site_search(&mut self, task:&str, owner:isize) -> ResultOf<Option<PageSearch>> {
        let lower = task.to_lowercase();
        if !site_search(&lower)
            || !["открой поиск","open search"].iter().any(|x|lower.contains(x))
            || !["введи","type","enter"].iter().any(|x|lower.contains(x)) {
            return Ok(None);
        }
        let Some(query) = literal_query(task) else {return Ok(None);};
        let physical = self.physical;
        let stop = self.stop.clone();
        let valid = || !stop.load(SeqCst) && physical!=u64::MAX
            && crate::platform::win::monitor::user_input_count()==physical && crate::scene::window()==owner;
        if !crate::duplex::invoke_page_search(owner,valid)? {return Ok(None);}
        let start=Instant::now();
        let field=loop {
            if !valid() {return Err("Окно или ввод изменились.".into());}
            if let Some(field)=crate::duplex::PageSearchEdit::bind(owner) {break field;}
            if start.elapsed()>Duration::from_millis(600) {return Err("Поле поиска сайта не подтвердило фокус.".into());}
            thread::sleep(Duration::from_millis(16));
        };
        self.input.type_dictation(query,true,||valid() && field.current(owner))?;
        let start=Instant::now();
        while valid() && field.current(owner) && start.elapsed()<Duration::from_millis(420) {
            if field.equals(query) {
                if requests_results(&lower) && valid() && field.current(owner) {
                    let enter = action("press", "enter");
                    self.check_activation(&enter, task)?;
                    if !valid() || !field.current(owner) {return Err("Поле поиска изменилось.".into());}
                    self.execute(&enter, [0.; 4])?;
                    return Ok(Some(PageSearch::Submitted));
                }
                return Ok(Some(PageSearch::Filled));
            }
            thread::sleep(Duration::from_millis(16));
        }
        Err("Не удалось подтвердить ввод в поиск сайта. Проверьте поле.".into())
    }
}

#[test]
fn search_submission_requires_requested_results() {
    assert!(requests_results("найди в результатах следующую статью"));
    assert!(!requests_results("открой поиск на сайте и введи запрос"));
    assert!(!requests_results("покажи результаты поиска, но не отправляй форму"));
}

pub(super) fn one_relative_move(s:&str)->bool {
    relative_tab_key(s).is_some() || ["предыдущую вкладку","следующую вкладку","previous tab","next tab"].iter().any(|x|s.contains(x)) &&
        !["дважды","два раза","ещё","еще","затем","twice","again","then"].iter().any(|x|s.contains(x))
}

fn relative_tab_key(task: &str) -> Option<&'static str> {
    let request = task.trim().trim_end_matches(['.', '!', '?']).to_lowercase();
    let words = request.split_whitespace().collect::<Vec<_>>().join(" ");
    match words.as_str() {
        "перейти" | "перейди" | "переключи" | "переключись" | "переключить"
        | "переключи вкладку" | "переключить вкладку" | "другая вкладка" | "другую вкладку"
        | "на другую вкладку" | "перейди на другую вкладку" | "перейти на другую вкладку"
        | "переключись на другую вкладку" | "переключись на следующую вкладку"
        | "перейди на следующую вкладку" | "следующая вкладка" | "следующую вкладку"
        | "switch" | "switch tab" | "switch tabs" | "switch to another tab" | "next tab" => Some("ctrl+tab"),
        "предыдущая вкладка" | "предыдущую вкладку" | "перейди на предыдущую вкладку"
        | "переключись на предыдущую вкладку" | "previous tab" | "switch to the previous tab" => Some("ctrl+shift+tab"),
        _ => None,
    }
}

pub(in crate::drive) fn local_relative_tab(task:&str) -> bool {
    relative_tab_key(task).is_some() && browser(scene::window())
}

fn strip_bounds(owner:isize) -> Option<[i32; 4]> {
    use windows::Win32::{Foundation::RECT, UI::{HiDpi::GetDpiForWindow, WindowsAndMessaging::GetWindowRect}};
    let h=probe::hwnd(owner);
    let mut rect=RECT::default();
    unsafe {GetWindowRect(h,&mut rect)}.ok()?;
    let dpi=unsafe {GetDpiForWindow(h)}.max(96) as i32;
    Some([rect.left,rect.top,rect.right,rect.top+56*dpi/96])
}

fn browser_tabs(nodes: &[LiveControl], owner:isize) -> impl Iterator<Item = &LiveControl> {
    let strip=strip_bounds(owner);
    let tabs = nodes.iter().filter(|n| n.kind == crate::platform::uia::control::TAB_ITEM
        && n.enabled && n.rect[2] > n.rect[0] && n.rect[3] > n.rect[1]);
    // The native strip is the first row. In-page ARIA tabs can also be
    // exposed as TabItem, but they must not authorize a browser shortcut.
    let top = tabs.clone().map(|n| n.rect[1]).min();
    tabs.filter(move |n| top.is_some_and(|y| n.rect[1].abs_diff(y) <= 12)
        && strip.is_some_and(|[_, y, _, bottom]| (y..bottom).contains(&n.rect[1])))
}

fn selected_browser_tab(nodes: &[LiveControl],owner:isize) -> Option<&[i32]> {
    let mut selected = browser_tabs(nodes,owner).filter(|n| n.selected == Some(true));
    let first = selected.next()?;
    (!first.runtime_id.is_empty() && selected.next().is_none()).then_some(first.runtime_id.as_slice())
}

#[derive(PartialEq, Eq)]
enum TabIdentity { Runtime(Vec<i32>), Caption(Vec<u16>), Image([u8; 32]) }

#[derive(PartialEq, Eq)]
pub(super) struct TabState(isize, TabIdentity);

impl TabState {
    pub(super) fn read(owner: isize, nodes: &[LiveControl], hash: [u8;32]) -> Self {
        let identity = if let Some(tab) = selected_browser_tab(nodes,owner) {
            TabIdentity::Runtime(tab.to_vec())
        } else {
            let title = caption(owner);
            if title.is_empty() {TabIdentity::Image(hash)} else {TabIdentity::Caption(title)}
        };
        Self(owner, identity)
    }
}

pub(super) struct SwitchCycle<T> { visited: Vec<T>, pending: bool }
impl<T: Eq> SwitchCycle<T> {
    pub(super) fn new() -> Self {Self {visited: Vec::new(), pending:false}}
    pub(super) fn dispatched(&mut self, before: T) {
        if self.visited.last() != Some(&before) {self.visited.push(before);}
        self.pending = true;
    }
    pub(super) fn observed(&mut self, after: impl FnOnce() -> T) -> bool {
        if !std::mem::take(&mut self.pending) {return false;}
        let after=after();
        // Selecting the current tab is not a traversal. The existing
        // identical-action guard handles repeated no-op selections.
        if self.visited.last()==Some(&after) {return false;}
        if self.visited.contains(&after) {return true;}
        self.visited.push(after);
        false
    }
    pub(super) fn reset(&mut self) {self.visited.clear();self.pending=false;}
}

pub(super) fn selects_tab(step:&Value, ax:&Targets) -> bool {
    tab_selection(step) || (matches!(step["action"].as_str(), Some("click"|"double_click"))
        || step["action"]=="ax" && step["op"]=="activate") && {
        if step.get("id").is_some() {
            ax.get(&step["id"]).is_ok_and(|target| browser_tabs(&ax.nodes,ax.window).any(|tab| tab.same(target)))
        } else if let Ok((x,y))=ax.point(step,false) {
            browser_tabs(&ax.nodes,ax.window).any(|n| {
                let [l,t,r,b]=n.rect; (l..r).contains(&x) && (t..b).contains(&y)
            }) || strip_bounds(ax.window).is_some_and(|[l,t,r,b]|
                (l+36..r-150).contains(&x) && (t+5..t+(b-t)*3/4).contains(&y))
        } else { false }
    }
}

pub(super) fn switches_window(step:&Value) -> bool {
    step["action"] == "switch" || step["action"] == "press" && step["value"].as_str().is_some_and(|value|
        matches!(value.to_ascii_lowercase().replace(' ', "").as_str(), "alt+tab" | "alt+shift+tab" | "shift+alt+tab"))
}

pub(in crate::drive) fn relative_tab_task(drive: &mut Drive, task: &str) -> ResultOf<Option<&'static str>> {
    let owner = scene::window();
    let Some(key) = relative_tab_key(task).filter(|_| browser(owner)) else {return Ok(None)};
    let _motion = crate::platform::win::monitor::watch_motion();
    let check = |physical| scene::window() == owner && physical != u64::MAX
        && crate::platform::win::monitor::user_input_count() == physical;
    let frame = drive.nav.observer().read(640)?;
    if frame.window != owner || !frame.valid() || !check(drive.physical) {return Err(STALE.into());}
    if browser_tabs(&frame.nodes,owner).count() < 2 {
        return Err(crate::i18n::bi("Two browser tabs could not be confirmed.", "Не удалось подтвердить две вкладки браузера.").into());
    }
    let initial_title = caption(owner);
    let selected = selected_browser_tab(&frame.nodes,owner).map(<[i32]>::to_vec);
    drive.check(true)?;
    if !check(drive.physical) {return Err(STALE.into());}
    drive.execute(&action("press", key), [0.; 4])?;
    let until = Instant::now() + Duration::from_millis(650);
    loop {
        drive.check(true)?;
        if !check(drive.physical) {return Err(STALE.into());}
        let current = caption(owner);
        if !current.is_empty() && current != initial_title {break;}
        if let Some(old) = selected.as_deref()
            && let Ok(current) = drive.nav.observer().read(140)
            && current.window == owner && current.valid()
            && selected_browser_tab(&current.nodes,owner).is_some_and(|new| new != old) {break;}
        if Instant::now() >= until {
            return Err(crate::i18n::bi("Tab change could not be confirmed.", "Смена вкладки не подтверждена.").into());
        }
        thread::sleep(Duration::from_millis(15));
    }
    if drive.trace { println!("relative_tab moves=1 confirmed=true held={}", drive.held_count()); }
    Ok(Some(crate::i18n::bi("Tab switched.", "Вкладка переключена.")))
}

// Compare a user-specified title against the active top-level caption. A
// tab title in the accessibility tree alone is not evidence of activation.
pub(super) fn requested_title(request:&str)->Option<&str> {
    let tail=["вкладку с заголовком ","вкладку с названием ","tab titled ","tab named "]
        .iter().find_map(|p|request.split_once(p).map(|(_,s)|s.trim()))?;
    let title=match tail.chars().next()? {
        '«'=>tail.trim_start_matches('«').split_once('»')?.0,
        '"'=>tail.strip_prefix('"')?.split_once('"')?.0,
        _=>tail.split([',',';','?','!','\n']).next()?.split(". ").next()?
            .split(" по ").next()?.split(" in the ").next()?.trim_end_matches('.'),
    }.trim();
    (title.len()>=2 && title.len()<=160 && !title.contains(['\n','\r'])).then_some(title)
}

#[test]
fn active_title_is_not_a_label_from_an_inactive_tab() {
    assert_eq!(requested_title("переключись на вкладку с заголовком план работ по видимому порядку вкладок."),Some("план работ"));
    assert_eq!(requested_title("switch to tab named \"example.org\" and read"),Some("example.org"));
    assert_eq!(requested_title("open the next tab"),None);
}

pub(super) fn tab_selection(step:&Value)->bool {
    if step["action"]!="press" {return false;}
    let key=step["value"].as_str().unwrap_or_default().to_ascii_lowercase()
        .replace("control","ctrl").replace(' ',"");
    matches!(key.as_str(),"ctrl+tab"|"ctrl+shift+tab") ||
        matches!(key.as_bytes(), [b'c',b't',b'r',b'l',b'+',b'1'..=b'9'])
}

#[test]
fn selection_is_not_tab_creation_or_document_switch() {
    assert!(one_relative_move("переключись на предыдущую вкладку"));
    assert!(!one_relative_move("next tab twice"));
    assert!(!one_relative_move("переключись на вкладку с заголовком"));
    for key in ["Ctrl + Shift + Tab","ctrl+1","control+9","ctrl+tab"] {
        assert!(tab_selection(&json!({"action":"press","value":key})));
    }
    for key in ["ctrl+t","alt+tab","ctrl+10","ctrl+0","ctrl+w"] {
        assert!(!tab_selection(&json!({"action":"press","value":key})));
    }
}

#[test]
fn short_tab_switch_is_one_move_and_a_b_a_is_blocked() {
    for task in ["Перейти", "Переключись!", "переключи вкладку", "другую вкладку"] {
        assert_eq!(relative_tab_key(task),Some("ctrl+tab"));
        assert!(one_relative_move(&task.to_lowercase()));
    }
    for task in ["перейти в настройки", "переключи вкладку GitHub", "не переключай", "next tab twice"] {
        assert_eq!(relative_tab_key(task),None);
    }
    let mut cycle = SwitchCycle::new();
    let mut sent = 0;
    for _ in std::iter::once(relative_tab_key("Перейти").unwrap()) {
        cycle.dispatched("A"); sent+=1;
    }
    assert_eq!(sent,1);
    assert!(!cycle.observed(||"B"));
    cycle.dispatched("B");
    assert!(cycle.observed(||"A"));
    cycle.reset();
    cycle.dispatched("A");
    assert!(!cycle.observed(||"A"));
}

pub(super) fn history_key(task:&str)->Option<&'static str> {
    let s=task.to_lowercase().replace('ё',"е");
    if !["истори","вкладк","браузер","страниц","history","tab","page"].iter().any(|w|s.contains(w))
        || ["не возвращ","не переход","don't","do not"].iter().any(|w|s.contains(w)){return None;}
    // A separate instruction to stop clicking after navigation is not
    // a veto on the transition. Preserve negations in the command itself.
    if s.contains("не нажим") && !s.split_once(". после ").is_some_and(|(first,last)|
        !first.contains("не нажим") && last.contains("не нажим") &&
        !last.contains("назад") && !last.contains("вперед")) {return None;}
    let back=s.contains("назад")||s.contains("go back");
    let forward=s.contains("вперед")||s.contains("go forward");
    match (back,forward){(true,false)=>Some("alt+left"),(false,true)=>Some("alt+right"),_=>None}
}

#[test]
fn history_is_not_address_navigation(){
    assert_eq!(history_key("В этой вкладке вернись назад по истории."),Some("alt+left"));
    assert_eq!(history_key("Перейди вперёд по истории"),Some("alt+right"));
    assert_eq!(history_key("Не переходи назад по истории"),None);
    assert_eq!(history_key("Пройди вперёд по истории. После загрузки ничего не нажимай."),Some("alt+right"));
    assert_eq!(history_key("Не нажимай вперёд в браузере."),None);
    assert_eq!(history_key("Что случилось год назад?"),None);
}

// A browser button and its shortcut perform the same history move. Once
// the title changed, switching input mechanisms must not spend another
// move for a single-step readback request.
pub(super) fn history_readback(task: &str) -> bool {
    let s = task.to_lowercase();
    ["один раз", "на одну страницу", "ничего больше не нажим", "once", "one page"]
        .iter().any(|m| s.contains(m))
        && ["назови", "прочитай", "заголов", "процитируй", "read", "title", "report"]
            .iter().any(|m| s.contains(m))
        && !["затем наж", "затем откр", "потом наж", "then click", "then open"]
            .iter().any(|m| s.contains(m))
}

pub(super) fn readback_step(step: &Value) -> bool {
    final_reply(step) || matches!(step["action"].as_str(), Some("wait" | "wait_for" | "error" | "highlight"))
}

#[test]
fn single_history_readback_excludes_other_input_methods() {
    assert!(history_readback("Вернись назад по истории один раз. Назови заголовок."));
    assert!(history_readback("Go forward one page and read the title."));
    assert!(!history_readback("Go back once then click the title."));
    for action in ["ax", "click", "press", "type", "open_url"] {
        assert!(!readback_step(&json!({"action":action,"op":"activate"})));
    }
    for action in ["answer", "done", "wait", "error"] {
        assert!(readback_step(&json!({"action":action})));
    }
}

pub(super) fn requested(task: &str) -> bool {
    let lower = task.to_lowercase();
    let mut previous = "";
    for word in lower.split(|c: char| !c.is_alphanumeric() && !matches!(c, '\'' | '’')).filter(|s| !s.is_empty()) {
        if matches!(word, "открой" | "откройте" | "перейди" | "перейдите" | "откройся" | "зайди" | "open" | "navigate" | "visit")
            && !matches!(previous, "не" | "как" | "not" | "don't" | "don’t" | "never" | "already" | "is")
        {
            return true;
        }
        previous = word;
    }
    false
}

pub(super) fn viewport_task(task: &str) -> bool {
    let lower = task.to_lowercase();
    ["ctrl+home", "ctrl+end", "в начало", "в самое начало", "в конец", "к началу", "to the top", "to the bottom"]
        .iter().any(|marker| lower.contains(marker))
}

pub(super) fn current_tab(task: &str) -> bool {
    let lower = task.to_lowercase();
    let words: Vec<_> = lower.split(|c:char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    // Permit an intervening adjective ("current blank tab") and honour
    // explicit negative instructions even without the word "current".
    words.iter().enumerate().any(|(i, w)| {
        let rest = &words[i+1..];
        match *w {
            "текущей" | "этой" | "той" => rest.iter().take(2).any(|v| *v == "вкладке"),
            "current" | "same" | "this" => rest.iter().take(2).any(|v| *v == "tab"),
            "не" if matches!(rest.first(), Some(&"открывай" | &"открывайте" | &"открывать")) =>
                rest.iter().take(5).any(|v| v.starts_with("вклад")),
            "no" | "without" | "not" => rest.iter().take(5).any(|v| matches!(*v,"tabs" | "tab"))
                && rest.iter().take(4).any(|v| matches!(*v,"other" | "new" | "another" | "extra")),
            _ => false,
        }
    })
}

// Compile only a positively stated, unambiguous current-tab request.
// All data comes from the user's command. No URLs from UIA, memory,
// model replies or the page are eligible. Opaque/conditional instructions
// go through normal planning, not local execution.
pub(super) fn direct_navigation(task: &str) -> Option<Vec<Value>> {
    if task.len() > 1024 || task.chars().any(char::is_control)
        || task.matches("://").count() != 1 || !current_tab(task)
        || !requested(task) || brain::veto_task(task) || session::blocked(task)
    {
        return None;
    }
    let (before, rest) = task.split_once("https://")?;
    let head = before.trim().to_lowercase();
    let mut verbs = 0;
    for word in head.split_whitespace() {
        if requested(word) {
            verbs += 1;
        } else if !matches!(word, "в"|"на"|"этой"|"текущей"|"вкладке"|"сайт"|"адрес"|"страницу"|
            "in"|"this"|"the"|"current"|"same"|"tab"|"to"|"page"|"url"|"address") {
            return None;
        }
    }
    if verbs != 1 || !before.ends_with(char::is_whitespace) { return None; }
    let (literal, tail) = rest.split_once(char::is_whitespace).unwrap_or((rest,""));
    let tail=tail.trim().to_lowercase();
    if !tail.is_empty() {
        let mut words=tail.split_whitespace();
        if !matches!(words.next(),Some("и"|"and"))
            || !matches!(words.next(),Some("прочитай"|"назови"|"сообщи"|"read"|"tell"|"report"))
            || words.next().is_none()
            || tail.split(|c:char|!c.is_alphanumeric()).any(|s|
                matches!(s,"не"|"если"|"до"|"нет"|"кроме"|"без"|"перед"|"только"|
                    "if"|"unless"|"not"|"before"|"except"|"without"|"only"|"never")) {
            return None;
        }
    }
    let host=literal.split('/').next()?;
    let tld=host.rsplit_once('.')?.1;
    if host.len()>253 || !(2..=63).contains(&tld.len()) || !tld.bytes().all(|b|b.is_ascii_alphabetic())
        || matches!(tld.to_ascii_lowercase().as_str(),"localhost"|"local"|"internal"|"lan"|"home"|"arpa"|"onion")
        || host.split('.').any(|label|label.is_empty() || label.len()>63
            || label.starts_with('-') || label.ends_with('-')
            || !label.bytes().all(|b|b.is_ascii_alphanumeric() || b==b'-'))
        || !literal.bytes().all(|b|b.is_ascii_alphanumeric() || b"-._~/".contains(&b))
        || literal.contains("..") || literal.ends_with('.') || literal.contains("//")
    {
        return None;
    }
    let url=format!("https://{literal}");
    let plan=vec![action("press","ctrl+l"),action("type",&url),action("press","enter")];
    location_batch(&plan).then_some(plan)
}

#[test]
fn navigation_macro_requires_an_explicit_public_address_and_scope() {
    let go=direct_navigation("В этой вкладке открой https://example.org/A-B и прочитай название страницы.").unwrap();
    assert!(location_batch(&go));
    assert_eq!(go[1]["value"],"https://example.org/A-B");
    assert!(direct_navigation("Open in this tab https://www.example.org").is_some());
    for task in [
        "Open https://example.org", "Don't open in this tab https://example.org",
        "If approved open in this tab https://example.org",
        "В этой вкладке открой https://example.org только если разрешено",
        "Open in this tab https://user@example.org", "Open in this tab https://127.0.0.1",
        "Open in this tab https://example.org/#private", "Open in this tab https://example.org/?q=x",
        "Open in this tab https://example.org and read https://example.com",
        "Open in this tab https://example.org and pay", "Open in this tab https://example.org/a/../b",
    ] {
        assert!(direct_navigation(task).is_none());
    }
}

pub(super) fn point_drag(a: &Value) -> bool {
    a["action"] == "drag" && a.get("from_id").is_none() && a.get("to_id").is_none()
        && ["x","y","x2","y2"].iter().all(|k| a[*k].as_u64().is_some_and(|n| n <= 1000))
}

pub(super) fn final_reply(a: &Value) -> bool {
    matches!(a["action"].as_str(), Some("answer" | "say" | "done"))
}

pub(super) fn enter(a: &Value) -> bool {
    a["action"] == "press"
        && a["value"].as_str().is_some_and(|k| k.eq_ignore_ascii_case("enter") || k.eq_ignore_ascii_case("return"))
}

pub(super) fn transition(a: &Value) -> bool {
    matches!(a["action"].as_str(), Some("open" | "open_url" | "open_path" | "switch" | "click" | "double_click"))
        || a["action"] == "ax" && a["op"] == "activate" && a["value"].as_str().is_none_or(str::is_empty)
        || enter(a)
}

pub(super) fn jump_key(a: &Value) -> Option<&'static str> {
    if a["action"] != "press" { return None; }
    match a["value"].as_str()?.to_ascii_lowercase().replace("control", "ctrl").replace(' ', "").as_str() {
        "ctrl+home" => Some("ctrl+home"),
        "ctrl+end" => Some("ctrl+end"),
        _ => None,
    }
}

pub(super) fn repeated_jump(history: &[Value], steps: &[Value]) -> bool {
    let Some(key) = steps.first().and_then(jump_key) else { return false; };
    history.iter().rev().find(|a| !matches!(a["action"].as_str(),
        Some("duplicate_blocked" | "invalid_plan" | "wait" | "move"))).and_then(jump_key) == Some(key)
}

// The address bar, spinner and suggestions can all change while the old
// canvas is still visible. Wait for a *different*, settled document title.
// Same-title destinations are allowed to time out to visual inspection.
pub(super) fn caption(window: isize) -> Vec<u16> {
    let mut title = vec![0; 512];
    // SAFETY: a bounded caller-owned UTF-16 buffer, used for comparison only.
    let n = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(probe::hwnd(window), &mut title) };
    title.truncate(n.max(0) as usize);
    title
}

pub(super) struct Landing {
    initial: Vec<u16>,
    candidate: Vec<u16>,
    since: u64,
}
impl Landing {
    pub(super) fn new(initial: Vec<u16>) -> Self {
        Self { initial, candidate: Vec::new(), since: 0 }
    }

    fn ready(&mut self, now: Vec<u16>, ms: u64) -> bool {
        if self.candidate != now {
            self.candidate = now;
            self.since = ms;
        }
        !self.candidate.is_empty() && self.candidate != self.initial && ms.saturating_sub(self.since) >= 240
    }

    pub(super) fn wait(mut self, drive: &mut Drive, window: isize) -> ResultOf<bool> {
        let start = Instant::now();
        let mut ready = false;
        while start.elapsed() < Duration::from_millis(3800) {
            drive.active()?;
            if scene::window() != window { break; }
            if self.ready(caption(window), start.elapsed().as_millis() as u64) {
                ready = true;
                break;
            }
            drive.wait(25)?;
        }
        if drive.trace {
            println!("navigation_wait_ms={} title_changed={ready}", start.elapsed().as_millis());
        }
        Ok(ready)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn empty_tab_constraint_survives_adjectives_and_negation() {
        for q in ["В текущей пустой вкладке открой статью", "Не открывай другие вкладки.",
            "in the current blank tab", "without opening a new tab", "в той же вкладке"] {
            assert!(current_tab(q));
        }
        assert!(!current_tab("Открой статью в новой вкладке"));
        assert!(!current_tab("Open a new tab"));
    }

    #[test]
    fn answer_requires_executed_navigation() {
        for q in ["Найди и открой статью", "OPEN a page", "Перейди по адресу"] {
            assert!(requested(q));
        }
        for q in ["не открой окно", "how is open spelled", "OpenAI", "Don't open a tab"] {
            assert!(!requested(q));
        }
        let mut n = Navigation::default();
        for a in [action("press", "ctrl+l"), action("type", "https://example.org"), json!({"action":"ax","op":"focus"})] {
            n.committed(&a).unwrap();
            assert!(!n.navigated);
        }
        for k in ["answer","done","say"] { assert!(final_reply(&action(k, "answer"))); }
        n.committed(&action("press", "enter")).unwrap();
        assert!(n.navigated);
        assert!(transition(&json!({"action":"ax","op":"activate"})));
        assert!(transition(&action("click","")));
        assert!(transition(&action("open_url","https://example.org")));
    }

    #[test]
    fn canvas_navigation_ignores_initial_omnibox_change_and_redirect() {
        let title = |s: &str| s.encode_utf16().collect::<Vec<_>>();
        let mut landing = Landing::new(title("Paint"));
        assert!(!landing.ready(title("Paint"), 55));
        assert!(!landing.ready(title("Paint"), 610));
        assert!(!landing.ready(title("Loading"), 680));
        assert!(!landing.ready(title("Release"), 880));
        assert!(!landing.ready(title("Release"), 930));
        assert!(landing.ready(title("Release"), 1140));
    }

    #[test]
    fn tool_click_cannot_carry_stale_control_ids() {
        assert!(point_drag(&json!({"action":"drag","x":10,"y":20,"x2":55,"y2":35})));
        assert!(!point_drag(&json!({"action":"drag","from_id":"@4","to_id":"@7"})));
        assert!(!point_drag(&json!({"action":"drag","x":10,"y":20,"x2":55,"y2":1100})));
    }

    #[test]
    fn only_an_immediate_absolute_jump_is_duplicate() {
        let mut h = press("Control + Home");
        assert!(repeated_jump(&h, &press("ctrl+home")));
        assert!(!repeated_jump(&h, &press("ctrl+end")));
        h.push(action("scroll","3"));
        assert!(!repeated_jump(&h, &press("ctrl+home")));
    }
}

pub(super) fn needs_readback(task:&str)->bool{
    task.contains('?') || ["назови","прочитай","заголовок","сообщи","какой год","сколько","read ","tell me","report ","title","what is","which "].iter().any(|cue|task.contains(cue))
}

// Once a direct transition is complete the remaining goal is observation.
// Keep this conservative: mixed instructions still go through the planner.
pub(super) fn visible_read(task:&str,submitted:bool)->bool {
    let q=task.trim().to_lowercase();
    if !needs_readback(&q) || q.contains(';') || q.contains('\n') {return false;}
    if submitted {return direct_navigation(task).is_some();}
    if requested(task) || q.contains("://") {return false;}
    let mut words=q.split(|c:char| !c.is_alphanumeric()).filter(|w| !w.is_empty());
    let first=words.next().unwrap_or("");
    let question=q.contains('?') || matches!(first,"read"|"tell"|"report"|"прочитай"|"назови"|"сообщи");
    question && !words.any(|w|matches!(w,"затем"|"потом"|"нажми"|"запиши"|"найди"|"введи"|"покажи"|"отправь"|"сохрани"|"переключи"|"then"|"click"|"write"|"enter"|"send"|"save"|"find"|"switch"|"show"|"highlight"))
}
#[test]
fn passive_read_is_not_an_instruction_to_change_the_page(){
    assert!(visible_read("Каков заголовок документа?",false));
    assert!(visible_read("В этой вкладке открой https://example.org и назови заголовок",true));
    assert!(!visible_read("Открой сайт и назови заголовок",false));
    assert!(!visible_read("Read the header then click next",false));
    assert!(!visible_read("В каком году? Затем сохрани в файл",false));
}
pub(super) fn empty_reply(step:&Value)->bool{
    matches!(step["action"].as_str(),Some("done"|"say"|"answer"))
        && matches!(step["value"].as_str().unwrap_or_default().trim().trim_end_matches(['.','!']).to_lowercase().as_str(),
            ""|"ok"|"done"|"готово"|"открыто"|"выполнено"|"completed"|"success")
}

#[test]
fn a_read_request_must_return_actual_content(){
    assert!(needs_readback("назови заголовок страницы"));
    assert!(empty_reply(&serde_json::json!({"action":"done","value":"Готово!"})));
    assert!(!empty_reply(&serde_json::json!({"action":"answer","value":"HTTP Semantics"})));
    assert!(!needs_readback("открой страницу"));
}
