//! Bounded, loopback-only background managed Chromium CDP (`windive_browser`).
//! Zero OS focus or physical mouse steals; rejects non-HTTPS, private/password pages.
use crate::runtime_tmp::{self, Run};
use serde_json::{Value, json};
use std::{
    net::{SocketAddr, TcpStream},
    os::windows::{io::AsRawHandle, process::CommandExt},
    path::Path,
    process::{Child, Command, Stdio},
    thread::sleep,
    time::{Duration, Instant},
};
use tungstenite::{Message, WebSocket, client::client_with_config, protocol::WebSocketConfig};
use windows::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0},
    System::{JobObjects::*, Threading::{CREATE_NO_WINDOW, WaitForSingleObject}},
};

type Result<T> = std::result::Result<T, String>;
type Check<'a> = dyn FnMut() -> Result<()> + 'a;
const BAD: &str = "CDP: некорректный ответ локального браузера.";
const TIMEOUT: &str = "CDP: истекло время ожидания.";
const DENIED: &str = "CDP: действие запрещено или документ не подтверждён.";
const MAX: usize = 4 * 1024 * 1024;

pub(crate) struct OwnedBrowser {
    child: Child,
    job: Option<std::os::windows::io::OwnedHandle>,
    _run: Option<Run>,
}

impl OwnedBrowser {
    fn new(child: Child, run: Run) -> Result<Self> {
        use std::os::windows::io::FromRawHandle;
        let mut owned = Self { child, job: None, _run: Some(run) };
        unsafe {
            let job = CreateJobObjectW(None, None).map_err(|_| BAD)?;
            owned.job = Some(std::os::windows::io::OwnedHandle::from_raw_handle(job.0));
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(), std::mem::size_of_val(&info) as u32).map_err(|_| BAD)?;
            AssignProcessToJobObject(job, HANDLE(owned.child.as_raw_handle())).map_err(|_| BAD)?;
        }
        Ok(owned)
    }

    pub(crate) fn exited(&self) -> bool {
        unsafe { WaitForSingleObject(HANDLE(self.child.as_raw_handle()), 0) == WAIT_OBJECT_0 }
    }
}

impl Drop for OwnedBrowser {
    fn drop(&mut self) {
        self.job.take();
        if !self.exited() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
    }
}

pub(crate) fn browser_path() -> Option<&'static Path> {
    find_browser(Path::is_file)
}

fn find_browser(available: impl Fn(&Path) -> bool) -> Option<&'static Path> {
    [
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    ]
    .into_iter()
    .map(Path::new)
    .find(|p| available(p))
}

fn spawn() -> Result<OwnedBrowser> {
    let run = Run::new()?;
    runtime_tmp::check_space(run.path(), 100 * 1024 * 1024)?;
    let exe = browser_path().ok_or("Установите Chrome или Edge.")?;
    let profile = run.path().join("profile");
    std::fs::create_dir(&profile).map_err(|_| BAD)?;
    let child = Command::new(exe)
        .arg(format!("--user-data-dir={}", profile.display()))
        .args(["--headless=new", "--window-size=1280,850", "--no-first-run", "--no-default-browser-check", "--disable-background-mode", "--disable-background-networking", "--disable-backgrounding-occluded-windows", "--disable-renderer-backgrounding", "--remote-debugging-address=127.0.0.1", "--remote-debugging-port=0", "about:blank"])
        .env("TEMP", run.path()).env("TMP", run.path()).current_dir(run.path())
        .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0).spawn().map_err(|_| BAD)?;
    OwnedBrowser::new(child, run)
}

fn tcp(port: u16) -> Result<TcpStream> {
    let s = TcpStream::connect_timeout(&SocketAddr::from(([127, 0, 0, 1], port)), Duration::from_millis(700))
        .map_err(|_| "CDP: порт браузера недоступен.")?;
    s.set_read_timeout(Some(Duration::from_millis(700))).map_err(|_| BAD)?;
    s.set_write_timeout(Some(Duration::from_millis(700))).map_err(|_| BAD)?;
    Ok(s)
}

fn endpoint(port: u16, path: &str) -> Result<String> {
    let id = path.strip_prefix("/devtools/browser/").ok_or(BAD)?;
    if port == 0 || !(8..=80).contains(&id.len()) || !id.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-') {
        return Err(BAD.into());
    }
    Ok(format!("ws://127.0.0.1:{port}{path}"))
}

fn started(child: &OwnedBrowser, check: &mut Check) -> Result<(u16, String)> {
    let path = child._run.as_ref().ok_or(BAD)?.path().join("profile/DevToolsActivePort");
    let limit = Instant::now() + Duration::from_secs(12);
    while !child.exited() && Instant::now() < limit {
        check()?;
        if let Ok(data) = std::fs::read_to_string(&path) {
            let mut lines = data.lines();
            if let (Some(port), Some(ws)) = (lines.next().and_then(|p| p.parse().ok()), lines.next())
                && let Ok(url) = endpoint(port, ws)
            {
                return Ok((port, url));
            }
        }
        sleep(Duration::from_millis(20));
    }
    Err("CDP: браузер не открыл локальный порт.".into())
}

struct Tab {
    ws: WebSocket<TcpStream>,
    session: Option<String>,
    serial: u64,
    context: Option<String>,
    owned: OwnedBrowser,
    others: Vec<String>,
}

impl Drop for Tab {
    fn drop(&mut self) {
        if let Some(id) = self.context.take() {
            let _ = self.ws.send(Message::Text(
                json!({"id":self.serial+1,"method":"Target.disposeBrowserContext","params":{"browserContextId":id}})
                    .to_string()
                    .into(),
            ));
        }
        let _ = self.ws.send(Message::Text(json!({"id":self.serial+2,"method":"Browser.close"}).to_string().into()));
        let _ = self.ws.close(None);
        for _ in 0..30 {
            if self.owned.exited() { break; }
            sleep(Duration::from_millis(20));
        }
    }
}

impl Tab {
    fn launch(check: &mut Check) -> Result<Self> {
        let child = spawn()?;
        let (port, url) = started(&child, check)?;
        let s = tcp(port)?;
        let config = WebSocketConfig::default().max_message_size(Some(MAX)).max_frame_size(Some(MAX));
        let (ws, _) = client_with_config(url.as_str(), s, Some(config)).map_err(|_| BAD)?;
        ws.get_ref().set_read_timeout(Some(Duration::from_millis(65))).map_err(|_| BAD)?;
        let mut t = Self { ws, session: None, serial: 0, context: None, owned: child, others: Vec::new() };
        let id = t.call("Target.createBrowserContext", json!({"disposeOnDetach":true}), check)?["browserContextId"]
            .as_str()
            .ok_or(BAD)?
            .to_owned();
        t.context = Some(id);
        t.call("Browser.setDownloadBehavior", json!({"behavior":"deny","browserContextId":t.context}), check)?;
        t.add(check)?;
        Ok(t)
    }

    fn add(&mut self, check: &mut Check) -> Result<()> {
        if self.others.len() >= 7 { return Err("Закройте лишние вкладки сеанса.".into()); }
        if let Some(s) = self.session.take() { self.others.push(s); }
        let params = json!({"url":"about:blank","browserContextId":self.context});
        let target = self.call("Target.createTarget", params, check)?;
        let id = target["targetId"].as_str().ok_or(BAD)?;
        let link = self.call("Target.attachToTarget", json!({"targetId":id,"flatten":true}), check)?;
        self.session = Some(link["sessionId"].as_str().ok_or(BAD)?.to_owned());
        self.call("Page.enable", json!({}), check)?;
        Ok(())
    }

    fn call(&mut self, method: &'static str, params: Value, check: &mut Check) -> Result<Value> {
        check()?;
        self.serial += 1;
        let mut cmd = json!({"id":self.serial,"method":method,"params":params});
        if let Some(sid) = &self.session { cmd["sessionId"] = json!(sid); }
        self.ws.send(Message::Text(cmd.to_string().into())).map_err(|_| BAD)?;
        let until = Instant::now() + Duration::from_secs(9);
        while Instant::now() < until {
            check()?;
            match self.ws.read() {
                Ok(Message::Text(m)) => {
                    let mut v: Value = serde_json::from_str(&m).map_err(|_| BAD)?;
                    if v["id"].as_u64() != Some(self.serial) { continue; }
                    if v.get("error").is_some()
                        || v["sessionId"].as_str() != self.session.as_deref()
                        || !v["result"].is_object()
                    {
                        return Err(BAD.into());
                    }
                    return Ok(v["result"].take());
                }
                Ok(Message::Ping(_) | Message::Pong(_)) => continue,
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) => continue,
                _ => return Err(BAD.into()),
            }
        }
        Err(TIMEOUT.into())
    }

    fn eval(&mut self, expr: &'static str, check: &mut Check) -> Result<Value> {
        let mut v = self.call("Runtime.evaluate", json!({"expression":expr,"returnByValue":true,"timeout":1300}), check)?;
        if v.get("exceptionDetails").is_some() { return Err(BAD.into()); }
        Ok(v["result"]["value"].take())
    }

    fn load(&mut self, url: &str, check: &mut Check) -> Result<()> {
        let prev = self.call("Page.getFrameTree", json!({}), check)?["frameTree"]["frame"]["loaderId"].take();
        let nav = self.call("Page.navigate", json!({"url":url}), check)?;
        if nav.get("errorText").is_some() || nav["isDownload"] == true { return Err(DENIED.into()); }
        let until = Instant::now() + Duration::from_secs(15);
        while Instant::now() < until {
            let frames = self.call("Page.getFrameTree", json!({}), check)?;
            let f = &frames["frameTree"]["frame"];
            if f["loaderId"].is_string() && f["loaderId"] != prev
                && f["url"].as_str().is_some_and(web_url)
                && f.get("unreachableUrl").is_none()
            {
                match self.eval(READY_JS, check) {
                    Ok(v) if v["protected"] == true => return Err(DENIED.into()),
                    Ok(v) if v["ready"] == true => return Ok(()),
                    Err(e) if e != BAD => return Err(e),
                    _ => (),
                }
            }
            sleep(Duration::from_millis(65));
        }
        Err(TIMEOUT.into())
    }
}

const READY_JS: &str = "(()=>{if(document.querySelector('input[type=password],input[autocomplete^=cc-],input[autocomplete=one-time-code]'))return{protected:true};return{ready:document.readyState!=='loading'&&!!document.body}})()";

const BG_DOM_JS: &str = r#"(() => {
  const els = [];
  const q = document.querySelectorAll('a,button,input:not([type=password]),textarea,select,[role=button],[role=link],[role=tab],[role=textbox]');
  let n = 0;
  for (const el of q) {
    if (n >= 60) break;
    const r = el.getBoundingClientRect();
    if (r.width < 4 || r.height < 4) continue;
    const role = el.getAttribute('role') || el.tagName.toLowerCase();
    const label = (el.innerText || el.getAttribute('aria-label') || el.getAttribute('placeholder') || el.getAttribute('name') || '').trim().replace(/\s+/g,' ').slice(0,80);
    els.push({id: '@b' + (++n), role, name: label, rect: [Math.round(r.left), Math.round(r.top), Math.round(r.width), Math.round(r.height)]});
  }
  const root = document.querySelector('main,article,#mw-content-text,[role=main]') || document.body;
  const raw = (root && root.innerText ? root.innerText : (document.body && document.body.innerText ? document.body.innerText : ''));
  const text = raw.split(/\r?\n+/).map(l => l.replace(/\s+/g,' ').trim()).filter(Boolean).join('\n').slice(0, 3200);
  return {url: location.href, title: document.title || '', text, elements: els};
})()"#;

fn percent_encode_url(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 24);
    for b in s.as_bytes() {
        if *b >= 0x80 {
            out.push_str(&format!("%{:02X}", b));
        } else {
            out.push(*b as char);
        }
    }
    out
}

fn web_url(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("https://") else { return false; };
    let host = rest.split(['/', '?', '#']).next().unwrap_or_default();
    let mut bytes = s.as_bytes().iter();
    while let Some(&b) = bytes.next() {
        if b == b'%' {
            let (Some(&h1), Some(&h2)) = (bytes.next(), bytes.next()) else { return false; };
            if !h1.is_ascii_hexdigit() || !h2.is_ascii_hexdigit() { return false; }
        }
    }
    s.len() <= 1500
        && !s.contains(['\\', '@', '"'])
        && !s.chars().any(|c| c.is_control() || c.is_whitespace())
        && host.contains('.')
        && host.split('.').all(|p| !p.is_empty() && !p.starts_with('-') && !p.ends_with('-') && p.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-'))
        && host.rsplit('.').next().is_some_and(|v| v.len() >= 2 && v.bytes().all(|b| b.is_ascii_alphabetic()) && !matches!(v.to_ascii_lowercase().as_str(), "local" | "localhost" | "internal"))
        && !super::private_text(s)
        && !super::session::blocked(s)
}

fn plain(v: &str, max: usize) -> String {
    v.lines()
        .filter(|s| !super::private_text(s) && !super::sensitive(s) && !super::session::denied(s, ""))
        .flat_map(|s| s.split_whitespace())
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .filter(|c| !c.is_control())
        .take(max)
        .collect()
}

struct BgSlot { tab: Tab, els: Vec<Value>, touched: Instant }
static BG_SESSIONS: std::sync::Mutex<Option<std::collections::HashMap<String, BgSlot>>> = std::sync::Mutex::new(None);

fn session_key(a: &Value) -> String {
    a["session"].as_str().or_else(|| a["tab_id"].as_str())
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 48 && s.chars().all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_')))
        .unwrap_or("default")
        .to_owned()
}

pub(crate) fn bg_invoke(a: &Value) -> Result<Value> {
    let op = a["op"].as_str().ok_or("browser op")?;
    let sid = session_key(a);
    let mut guard = BG_SESSIONS.lock().map_err(|_| "browser busy")?;
    let map = guard.get_or_insert_with(std::collections::HashMap::new);
    map.retain(|_, s| s.tab.ws.can_write() && s.tab.ws.can_read() && !s.tab.owned.exited());
    if op == "close" {
        map.remove(&sid);
        return Ok(json!({"ok": true, "background": true, "session": sid, "closed": true}));
    }
    let mut noop = || Ok(());
    fn ensure_slot<'a>(map: &'a mut std::collections::HashMap<String, BgSlot>, sid: &str, noop: &mut impl FnMut() -> Result<()>) -> Result<&'a mut BgSlot> {
        if !map.contains_key(sid) {
            if map.len() >= 4
                && let Some(oldest) = map.iter().min_by_key(|(_, s)| s.touched).map(|(k, _)| k.clone())
            {
                map.remove(&oldest);
            }
            map.insert(sid.to_owned(), BgSlot { tab: Tab::launch(noop)?, els: Vec::new(), touched: Instant::now() });
        }
        let slot = map.get_mut(sid).ok_or_else(|| BAD.to_string())?;
        slot.touched = Instant::now();
        Ok(slot)
    }
    match op {
        "nav" => {
            let raw = a["url"].as_str().filter(|u| web_url(u)).ok_or(DENIED)?;
            let url = percent_encode_url(raw);
            let slot = ensure_slot(map, &sid, &mut noop)?;
            slot.tab.load(&url, &mut noop)?;
            let snap = slot.tab.eval(BG_DOM_JS, &mut noop)?;
            let els = snap["elements"].as_array().cloned().unwrap_or_default();
            slot.els = els.clone();
            Ok(json!({"ok": true, "background": true, "session": sid, "url": snap["url"], "title": snap["title"], "elements": els, "text": plain(snap["text"].as_str().unwrap_or(""), 1600)}))
        }
        "read" => {
            let slot = map.get_mut(&sid).ok_or("No active background browser tab; call op=nav first.")?;
            slot.touched = Instant::now();
            let snap = slot.tab.eval(BG_DOM_JS, &mut noop)?;
            let els = snap["elements"].as_array().cloned().unwrap_or_default();
            slot.els = els.clone();
            Ok(json!({"ok": true, "background": true, "session": sid, "url": snap["url"], "title": snap["title"], "elements": els, "text": plain(snap["text"].as_str().unwrap_or(""), 2000)}))
        }
        "tab" => {
            let slot = ensure_slot(map, &sid, &mut noop)?;
            match a["action"].as_str().unwrap_or("new") {
                "new" => {
                    slot.tab.add(&mut noop)?;
                    if let Some(raw) = a["url"].as_str().filter(|u| web_url(u)) {
                        let url = percent_encode_url(raw);
                        slot.tab.load(&url, &mut noop)?;
                    }
                    Ok(json!({"ok": true, "background": true, "session": sid, "tabs": slot.tab.others.len() + 1}))
                }
                "prev" => {
                    let other = slot.tab.others.pop().ok_or("No previous background tab")?;
                    slot.tab.others.push(slot.tab.session.replace(other).ok_or(BAD)?);
                    Ok(json!({"ok": true, "background": true, "session": sid, "tabs": slot.tab.others.len() + 1}))
                }
                _ => Err("Unknown tab action".into()),
            }
        }
        "act" => {
            let target = a["target"].as_str().ok_or("target @bN required")?;
            let slot = map.get_mut(&sid).ok_or("No active background browser tab")?;
            slot.touched = Instant::now();
            let el = slot.els.iter().find(|e| e["id"].as_str() == Some(target)).cloned()
                .ok_or("Unknown @bN target; call op=read first")?;
            let r: [i32; 4] = serde_json::from_value(el["rect"].clone()).map_err(|_| BAD)?;
            let (cx, cy) = (f64::from(r[0] + r[2] / 2), f64::from(r[1] + r[3] / 2));
            for kind in ["mouseMoved", "mousePressed", "mouseReleased"] {
                let mut params = json!({"type": kind, "x": cx, "y": cy, "button": "left"});
                if kind != "mouseMoved" { params["clickCount"] = json!(1); }
                slot.tab.call("Input.dispatchMouseEvent", params, &mut noop)?;
            }
            if let Some(text) = a["text"].as_str() {
                if text.len() > 2048 || crate::drive::private_text(text) { return Err(DENIED.into()); }
                slot.tab.call("Input.insertText", json!({"text": text}), &mut noop)?;
                if a["enter"] == true {
                    for kind in ["keyDown", "keyUp"] {
                        slot.tab.call("Input.dispatchKeyEvent", json!({"type": kind, "key": "Enter", "code": "Enter", "windowsVirtualKeyCode": 13}), &mut noop)?;
                    }
                }
            }
            sleep(Duration::from_millis(120));
            let snap = slot.tab.eval(BG_DOM_JS, &mut noop)?;
            let els = snap["elements"].as_array().cloned().unwrap_or_default();
            slot.els = els.clone();
            Ok(json!({"ok": true, "background": true, "session": sid, "url": snap["url"], "title": snap["title"], "elements": els}))
        }
        "scroll" => {
            let slot = map.get_mut(&sid).ok_or("No active background browser tab")?;
            slot.touched = Instant::now();
            let dy = a["dy"].as_i64().unwrap_or(480).clamp(-4000, 4000);
            slot.tab.call("Input.dispatchMouseEvent", json!({"type": "mouseWheel", "x": 640, "y": 360, "deltaX": 0, "deltaY": dy}), &mut noop)?;
            sleep(Duration::from_millis(80));
            let snap = slot.tab.eval(BG_DOM_JS, &mut noop)?;
            let els = snap["elements"].as_array().cloned().unwrap_or_default();
            slot.els = els.clone();
            Ok(json!({"ok": true, "background": true, "session": sid, "dy": dy, "url": snap["url"], "title": snap["title"], "elements": els}))
        }
        _ => Err("Unknown browser op".into()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn browser_fallback_and_endpoint_validation() {
        assert!(find_browser(|_| true).unwrap().ends_with("chrome.exe"));
        assert!(find_browser(|p| p.ends_with("msedge.exe")).unwrap().ends_with("msedge.exe"));
        assert!(find_browser(|_| false).is_none());
        assert!(endpoint(12000, "/devtools/browser/abce1234-9876").is_ok());
        for bad in ["ws://outside.invalid", "/devtools/page/abcd1234", "/devtools/browser/../../evil"] {
            assert!(endpoint(1234, bad).is_err());
        }
        assert!(web_url("https://example.org/docs"));
        assert!(web_url("https://ru.wikipedia.org/wiki/Облепиха"));
        assert!(web_url("https://ru.wikipedia.org/wiki/%D0%9E%D0%B1%D0%BB%D0%B5%D0%BF%D0%B8%D1%85%D0%B0?old=1#top"));
        assert_eq!(percent_encode_url("https://ru.wikipedia.org/wiki/Облепиха"), "https://ru.wikipedia.org/wiki/%D0%9E%D0%B1%D0%BB%D0%B5%D0%BF%D0%B8%D1%85%D0%B0");
        assert_eq!(session_key(&json!({"session":"child_1"})), "child_1");
        assert_eq!(session_key(&json!({})), "default");
        for bad in ["http://example.org", "file:///C:/", "https://127.0.0.1/a", "https://a@b.org", "https://example.org/%ZZ"] {
            assert!(!web_url(bad), "{bad}");
        }
        assert!(READY_JS.contains("input[type=password]") && !BG_DOM_JS.contains(".value"));
        assert_eq!(plain("Hello\npassword: redacted\nworld", 40), "Hello world");
        assert_eq!(plain("Войти\nБайкал — глубочайшее озеро", 60), "Байкал — глубочайшее озеро");
    }
}
