use super::*;

pub(in crate::drive) struct Request<'a> {
    url: Option<&'a str>,
    read: &'a str,
    another: bool,
    previous: bool,
}

pub(in crate::drive) fn read_request(value:&str)->Result<Request<'_>>{
    let url=(!value.is_empty()).then_some(value);
    if url.is_some_and(|s|!web_url(s)){return Err(DENIED.into())}
    Ok(Request{url,read:"text",another:false,previous:false})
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
