use super::*;

pub(in crate::drive) struct Request<'a> {
    url: Option<&'a str>,
}

pub(in crate::drive) fn read_request(value:&str)->Result<Request<'_>>{
    let url=(!value.is_empty()).then_some(value);
    if url.is_some_and(|s|!web_url(s)){return Err(DENIED.into())}
    Ok(Request { url })
}

#[derive(Default)]
pub(in crate::drive) struct Browser(Option<Tab>, usize);
impl Browser {
    pub(in crate::drive) fn confirmed(&self) -> usize {
        self.1
    }
    fn record_confirmed(&mut self) {
        self.1 = self.1.saturating_add(1).min(8);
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
        let doc = if let Some(url) = request.url {
            tab.load(url, false, &mut check)?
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
        let reply = respond(doc, "text", cfg, stop, &mut check, tab)?;
        check()?;
        self.record_confirmed();
        Ok(reply)
    }
}

#[test]
fn confirmed_count_is_capped_without_retaining_answers() {
    let mut browser = Browser::default();
    for _ in 0..12 { browser.record_confirmed(); }
    assert_eq!(browser.confirmed(), 8);
    browser = Browser::default();
    assert_eq!(browser.confirmed(), 0);
}
