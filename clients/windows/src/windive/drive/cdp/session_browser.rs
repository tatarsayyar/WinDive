use super::*;

pub(in crate::drive) struct Request<'a> {
    url: Option<&'a str>,
    read: &'a str,
    another: bool,
    previous: bool,
}

// Only an explicit public navigation or a follow-up on our own tab.
// Editing, canvas and browser-specific UI operations stay on the desktop route.
pub(in crate::drive) fn natural(task: &str, active: bool) -> Option<Request<'_>> {
    let task = task.trim();
    let lower = task.to_lowercase();
    let words: Vec<_> = lower.split(|c: char| !c.is_alphanumeric()).collect();
    if task.len() > 1800
        || task.chars().any(char::is_control)
        || task.matches("://").count() > 1
        || words.iter().any(|v| {
            matches!(*v, "firefox" | "opera" | "safari" | "edge" | "текущей" | "current")
                || matches!(
                    *v,
                    "не" | "not"
                        | "never"
                        | "canvas"
                        | "paint"
                        | "нарисуй"
                        | "draw"
                        | "запиши"
                        | "перенеси"
                        | "скопируй"
                        | "вставь"
                        | "нажми"
                        | "click"
                        | "copy"
                        | "write"
                        | "insert"
                        | "type"
                        | "сохрани"
                        | "save"
                        | "покажи"
                        | "highlight"
                )
        })
    {
        return None;
    }
    let mut rest = task;
    let mut url = None;
    let mut another = false;
    if let Some((head, _)) = task.split_once("https://") {
        if !matches!(
            lower.split_whitespace().next()?,
            "открой" | "перейди" | "зайди" | "open" | "navigate" | "go" | "visit" | "прочитай" | "read"
        ) {
            return None;
        }
        let (raw, tail) = task[head.len()..]
            .split_once(char::is_whitespace)
            .unwrap_or((&task[head.len()..], ""));
        let raw = raw.trim_end_matches([',', ';', '.']);
        if !web_url(raw) || raw.contains("jspaint.") || raw.contains("excalidraw.") || raw.contains("kleki.") {
            return None;
        }
        another = lower.contains("новой вклад") || lower.contains("new tab");
        url = Some(raw);
        rest = tail.trim();
    } else if !active {
        return None;
    }
    let previous = matches!(
        lower.as_str(),
        "предыдущая вкладка" | "переключись на предыдущую вкладку" | "previous tab"
    );
    let r = rest.to_lowercase();
    if url.is_none()
        && !previous
        && ![
            "обнови страницу",
            "reload page",
            "прочитай страницу",
            "read the page",
            "назови заголовок",
            "прочитай заголовок",
        ]
        .contains(&r.as_str())
        && ![
            "назови ",
            "скажи ",
            "прочитай ",
            "сколько ",
            "кто ",
            "какой ",
            "какая ",
            "в каком ",
            "для каких ",
            "для чего ",
            "для какой ",
            "когда ",
            "что ",
            "как ",
            "what ",
            "when ",
            "which ",
            "how many ",
            "who ",
        ]
        .iter()
        .any(|v| r.starts_with(v))
    {
        return None;
    }
    let read = if previous
        || rest.is_empty()
        || r.contains("заголовок")
        || r.contains("название страницы")
        || r.contains("page title")
        || r.ends_with("title")
    {
        "title"
    } else if matches!(r.as_str(), "обнови страницу" | "reload page") {
        "reload"
    } else if matches!(r.as_str(), "прочитай страницу" | "read the page") {
        "text"
    } else if r.ends_with('?')
        || [
            "назови ",
            "скажи ",
            "прочитай ",
            "и прочитай ",
            "и назови ",
            "какой ",
            "сколько ",
            "кто ",
            "what ",
            "when ",
            "which ",
            "how many ",
            "tell ",
        ]
        .iter()
        .any(|s| r.starts_with(s))
    {
        rest
    } else {
        return None;
    };
    Some(Request {
        url,
        read,
        another,
        previous,
    })
}

#[derive(Default)]
pub(in crate::drive) struct Browser(Option<Tab>, std::collections::VecDeque<String>);
impl Browser {
    pub(in crate::drive) fn confirmed(&self) -> usize {
        self.1.len()
    }
    pub(in crate::drive) fn previous_answer(&self) -> Option<&str> {
        self.1.back().map(String::as_str)
    }
    pub(in crate::drive) fn active(&self) -> bool {
        self.0
            .as_ref()
            .is_some_and(|t| t.owned.as_ref().is_some_and(|b| !b.exited()))
    }
    pub(in crate::drive) fn run(
        &mut self,
        request: Request<'_>,
        cfg: &Settings,
        stop: &AtomicBool,
        mut check: impl FnMut() -> Result<()>,
        trace: bool,
    ) -> Result<String> {
        let reuse = self.active();
        if !reuse {
            self.0 = None;
            if request.url.is_none() {
                return Err(BAD.into());
            }
            self.0 = Some(Tab::launch(None, true, &mut check)?);
        }
        let tab = self.0.as_mut().ok_or(BAD)?;
        if trace {
            println!("browser_route=cdp reused={reuse}")
        }
        if request.another && reuse {
            tab.add(&mut check)?;
        }
        if request.previous {
            let other = tab.others.pop().ok_or("Нет предыдущей управляемой вкладки.")?;
            tab.others.push(tab.session.replace(other).ok_or(BAD)?);
            tab.call("Page.bringToFront", json!({}), &mut check)?;
        }
        let doc = if let Some(url) = request.url {
            tab.load(url, false, &mut check)?
        } else if request.read == "reload" {
            tab.load("", true, &mut check)?
        } else {
            let frames = tab.call("Page.getFrameTree", json!({}), &mut check)?;
            let frame = &frames["frameTree"]["frame"];
            if !frame["url"].as_str().is_some_and(web_url) || frame.get("unreachableUrl").is_some() {
                return Err(DENIED.into());
            }
            let data = tab.eval(READ, &mut check)?;
            if data["ready"] != true || data["protected"] == true || data["visible"] != true {
                return Err(DENIED.into());
            }
            data
        };
        let op = match request.read {
            "title" | "text" | "reload" => request.read.to_owned(),
            q => format!("ask {q}"),
        };
        let reply = respond(doc, &op, cfg, stop, &mut check, tab)?;
        check()?;
        // Terminal display data only. Never turn a page answer into instructions.
        if self.1.len() == 8 {
            self.1.pop_front();
        }
        self.1.push_back(reply.clone());
        Ok(reply)
    }
}
#[test]
fn normal_tasks_and_followups() {
    assert!(natural("Открой в Chrome https://example.org и прочитай заголовок", false).is_some());
    assert!(natural("Какая дата?", true).is_some());
    assert!(natural("Для каких примеров предназначен этот домен?", true).is_some());
    for s in [
        "Открой https://jspaint.app и нарисуй дом",
        "Открой в Firefox https://example.org",
        "Не открывай https://example.org",
        "Нажми кнопку",
        "Какая дата?",
    ] {
        assert!(natural(s, false).is_none())
    }
}
