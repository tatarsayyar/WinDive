//! Bounded, loopback-only CDP. No generic protocol/JS entry point.
//! Even explicit attach creates an isolated context; never enumerate existing tabs.
use crate::{
    Settings, brain,
    runtime_tmp::{self, Run},
};
use serde_json::{Value, json};
use std::{
    borrow::BorrowMut,
    io::{ErrorKind, Read, Write},
    net::{SocketAddr, TcpStream},
    os::windows::{
        io::{AsRawHandle, FromRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc::{self, Receiver, RecvTimeoutError},
    },
    thread::sleep,
    time::{Duration, Instant},
};
use tungstenite::{Message, WebSocket, client::client_with_config, protocol::WebSocketConfig};
use windows::Win32::{
    Foundation::{HANDLE, WAIT_OBJECT_0},
    System::{
        JobObjects::*,
        Threading::{CREATE_NO_WINDOW, WaitForSingleObject},
    },
};
type Result<T> = std::result::Result<T, String>;
type Check<'a> = dyn FnMut() -> Result<()> + 'a;
const BAD: &str = "CDP: некорректный ответ локального браузера.";
const TIMEOUT: &str = "CDP: истекло время ожидания.";
const DENIED: &str = "CDP: действие запрещено или документ не подтверждён.";
const USAGE: &str = "/cdp [@порт] https://адрес [title | text | pre | reload | screenshot | search текст | ask вопрос]";
const MAX: usize = 4 * 1024 * 1024;

pub(crate) struct OwnedBrowser {
    child: Child,
    job: Option<OwnedHandle>,
    _run: Run,
}
impl OwnedBrowser {
    pub(crate) fn new(child: Child, run: Run) -> Result<Self> {
        let mut owned = Self {
            child,
            job: None,
            _run: run,
        };
        // SAFETY: only the child spawned with our own fresh profile is assigned.
        // The job is non-inheritable and the last handle also closes on abnormal exit.
        unsafe {
            let job = CreateJobObjectW(None, None).map_err(|_| BAD)?;
            owned.job = Some(OwnedHandle::from_raw_handle(job.0));
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&raw const info).cast(),
                std::mem::size_of_val(&info) as u32,
            )
            .map_err(|_| BAD)?;
            AssignProcessToJobObject(job, HANDLE(owned.child.as_raw_handle())).map_err(|_| BAD)?;
        }
        Ok(owned)
    }
    #[cfg(feature = "desktop-lab")]
    pub(crate) fn id(&self) -> u32 {
        self.child.id()
    }
    pub(crate) fn exited(&self) -> bool {
        unsafe { WaitForSingleObject(HANDLE(self.child.as_raw_handle()), 0) == WAIT_OBJECT_0 }
    }
}
impl Drop for OwnedBrowser {
    fn drop(&mut self) {
        if let Some(job) = &self.job {
            let _ = unsafe { TerminateJobObject(HANDLE(job.as_raw_handle()), 1) };
        }
        if !self.exited() {
            let _ = self.child.kill();
        }
        let _ = self.child.wait();
        // Reap workers as well as the browser before Run drops the profile.
        if let Some(job) = self.job.take() {
            let until = Instant::now() + Duration::from_millis(700);
            while Instant::now() < until && job_active(&job).is_some_and(|n| n != 0) {
                sleep(Duration::from_millis(10));
            }
        }
    }
}
fn job_active(job: &OwnedHandle) -> Option<u32> {
    let mut info = JOBOBJECT_BASIC_ACCOUNTING_INFORMATION::default();
    unsafe {
        QueryInformationJobObject(
            Some(HANDLE(job.as_raw_handle())),
            JobObjectBasicAccountingInformation,
            (&raw mut info).cast(),
            std::mem::size_of_val(&info) as u32,
            None,
        )
        .ok()?;
    }
    Some(info.ActiveProcesses)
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

#[test]
fn browser_fallback() {
    assert!(find_browser(|_| true).unwrap().ends_with("chrome.exe"));
    assert!(
        find_browser(|p| p.ends_with("msedge.exe"))
            .unwrap()
            .ends_with("msedge.exe")
    );
    assert!(find_browser(|_| false).is_none());
}

fn spawn(visible: bool) -> Result<OwnedBrowser> {
    spawn_at(browser_path().ok_or("Установите Chrome или Edge.")?, visible, &[])
}

fn spawn_at(exe: &Path, visible: bool, flags: &[&str]) -> Result<OwnedBrowser> {
    let run = Run::new()?;
    runtime_tmp::check_space(run.path(), 100 * 1024 * 1024)?;
    let profile = run.path().join("profile");
    std::fs::create_dir(&profile).map_err(|_| BAD)?;
    let mode = if visible {
        "--no-startup-window"
    } else {
        "--headless=new"
    };
    let child = Command::new(exe)
        .args(flags)
        .arg(format!("--user-data-dir={}", profile.display()))
        .args([
            mode,
            "--window-size=1280,850",
            "--no-first-run",
            "--no-default-browser-check",
            "--disable-background-mode",
            "--disable-background-networking",
            "--remote-debugging-address=127.0.0.1",
            "--remote-debugging-port=0",
            "about:blank",
        ])
        .env("TEMP", run.path())
        .env("TMP", run.path())
        .current_dir(run.path())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .creation_flags(CREATE_NO_WINDOW.0)
        .spawn()
        .map_err(|_| BAD)?;
    OwnedBrowser::new(child, run)
}
fn localhost(port: u16) -> SocketAddr {
    SocketAddr::from(([127, 0, 0, 1], port))
}
fn tcp(port: u16) -> Result<TcpStream> {
    let timeout = Duration::from_millis(700);
    let s = TcpStream::connect_timeout(&localhost(port), timeout).map_err(|_| "CDP: порт браузера недоступен.")?;
    s.set_nodelay(true).map_err(|_| BAD)?;
    s.set_read_timeout(Some(timeout)).map_err(|_| BAD)?;
    s.set_write_timeout(Some(timeout)).map_err(|_| BAD)?;
    Ok(s)
}
fn endpoint(port: u16, path: &str) -> Result<String> {
    let id = path.strip_prefix("/devtools/browser/").ok_or(BAD)?;
    if port == 0 || !(8..=80).contains(&id.len()) || !id.bytes().all(|c| c.is_ascii_hexdigit() || c == b'-') {
        return Err(BAD.into());
    }
    Ok(format!("ws://{}{path}", localhost(port)))
}
fn explicit(port: u16) -> Result<String> {
    let mut s = tcp(port)?;
    let host = localhost(port);
    write!(
        s,
        "GET /json/version HTTP/1.1\r\nHost: {host}\r\nConnection: close\r\n\r\n"
    )
    .map_err(|_| BAD)?;
    let mut buf = Vec::new();
    let authority = format!("ws://{host}");
    let until = Instant::now() + Duration::from_secs(2);
    while buf.len() < 16384 && Instant::now() < until {
        let mut add = [0; 4096];
        let n = s.read(&mut add).map_err(|_| BAD)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&add[..n]);
        let Some(i) = buf.windows(4).position(|b| b == b"\r\n\r\n") else {
            continue;
        };
        if !buf.starts_with(b"HTTP/1.1 200 ") {
            return Err(BAD.into());
        }
        if let Ok(v) = serde_json::from_slice::<Value>(&buf[i + 4..]) {
            let url = v["webSocketDebuggerUrl"].as_str().ok_or(BAD)?;
            return endpoint(port, url.strip_prefix(&authority).ok_or(BAD)?);
        }
    }
    Err(BAD.into())
}
fn started(child: &OwnedBrowser, check: &mut Check) -> Result<(u16, String)> {
    let path = child._run.path().join("profile/DevToolsActivePort");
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
fn command(id: u64, method: &str, params: Option<Value>, session: Option<&str>) -> Message {
    let mut fields = serde_json::Map::from_iter([("id".into(), json!(id)), ("method".into(), json!(method))]);
    fields.extend(params.map(|value| ("params".into(), value)));
    fields.extend(session.map(|id| ("sessionId".into(), json!(id))));
    Message::Text(Value::Object(fields).to_string().into())
}

struct Tab {
    ws: WebSocket<TcpStream>,
    session: Option<String>,
    serial: u64,
    context: Option<String>,
    owned: Option<OwnedBrowser>,
}
impl Drop for Tab {
    fn drop(&mut self) {
        // Disposing this one browser context also closes its target. An attached
        // browser is never shut down. disposeOnDetach covers reset and disconnect.
        if let Some(id) = self.context.take() {
            let params = json!({"browserContextId":id});
            let dispose = command(self.serial + 1, "Target.disposeBrowserContext", Some(params), None);
            let _ = self.ws.send(dispose);
        }
        if self.owned.is_some() {
            let _ = self.ws.send(command(self.serial + 2, "Browser.close", None, None));
        }
        let _ = self.ws.close(None);
        if let Some(browser) = &self.owned {
            for _ in (0..30).take_while(|_| !browser.exited()) {
                sleep(Duration::from_millis(20));
            }
        }
    }
}
impl Tab {
    fn open(port: Option<u16>, check: &mut Check) -> Result<Self> {
        check()?;
        Self::launch(port, false, check)
    }
    fn launch(port: Option<u16>, visible: bool, check: &mut Check) -> Result<Self> {
        if let Some(port) = port {
            return Self::connect(port, &explicit(port)?, None, check);
        }
        let child = spawn(visible)?;
        let (port, url) = started(&child, check)?;
        Self::connect(port, &url, Some(child), check)
    }
    fn socket(port: u16, url: &str, owned: Option<OwnedBrowser>) -> Result<Self> {
        let s = tcp(port)?;
        let config = WebSocketConfig::default()
            .max_message_size(Some(MAX))
            .max_frame_size(Some(MAX));
        let (ws, _) = client_with_config(url, s, Some(config)).map_err(|_| BAD)?;
        ws.get_ref()
            .set_read_timeout(Some(Duration::from_millis(65)))
            .map_err(|_| BAD)?;
        Ok(Self {
            ws,
            session: None,
            serial: 0,
            context: None,
            owned,
        })
    }
    fn connect(port: u16, url: &str, owned: Option<OwnedBrowser>, check: &mut Check) -> Result<Self> {
        let mut t = Self::socket(port, url, owned)?;
        let context = t.browser_call("Target.createBrowserContext", json!({"disposeOnDetach":true}), check)?;
        t.context = Some(context["browserContextId"].as_str().ok_or(BAD)?.to_owned());
        let deny_downloads = json!({"behavior":"deny","browserContextId":t.context});
        t.browser_call("Browser.setDownloadBehavior", deny_downloads, check)?;
        t.add(check)?;
        Ok(t)
    }
    fn add(&mut self, check: &mut Check) -> Result<()> {
        let params = json!({"url":"about:blank","browserContextId":self.context});
        let target = self.browser_call("Target.createTarget", params, check)?;
        let id = target["targetId"].as_str().ok_or(BAD)?;
        let link = self.browser_call("Target.attachToTarget", json!({"targetId":id,"flatten":true}), check)?;
        self.session = Some(link["sessionId"].as_str().ok_or(BAD)?.to_owned());
        self.call("Page.enable", json!({}), check).map(|_| ())
    }
    fn browser_call(&mut self, method: &'static str, params: Value, check: &mut Check) -> Result<Value> {
        self.exchange(method, params, check, true)
    }
    fn call(&mut self, method: &'static str, params: Value, check: &mut Check) -> Result<Value> {
        self.exchange(method, params, check, false)
    }
    fn exchange(&mut self, method: &'static str, params: Value, check: &mut Check, browser: bool) -> Result<Value> {
        check()?;
        let session = (!browser).then(|| self.session.as_deref().ok_or(BAD)).transpose()?;
        self.serial += 1;
        let request = command(self.serial, method, Some(params), session);
        self.ws.send(request).map_err(|_| BAD)?;
        let until = Instant::now() + Duration::from_secs(9);
        while Instant::now() < until {
            check()?;
            let mut reply: Value = match self.ws.read() {
                Ok(Message::Text(m)) => serde_json::from_str(&m).map_err(|_| BAD)?,
                Ok(Message::Ping(_) | Message::Pong(_)) => continue,
                Err(tungstenite::Error::Io(e)) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut) => {
                    continue;
                }
                _ => return Err(BAD.into()),
            };
            if reply["id"].as_u64() != Some(self.serial) {
                continue;
            }
            if reply.get("error").is_some() || reply["sessionId"].as_str() != session || !reply["result"].is_object() {
                return Err(BAD.into());
            }
            return Ok(reply["result"].take());
        }
        Err(TIMEOUT.into())
    }

    fn eval(&mut self, expr: &str, check: &mut Check) -> Result<Value> {
        let mut v = self.call(
            "Runtime.evaluate",
            json!({"expression":expr,"returnByValue":true,"timeout":1300}),
            check,
        )?;
        if v.get("exceptionDetails").is_some() {
            return Err(BAD.into());
        }
        Ok(v["result"]["value"].take())
    }
    fn main_frame(&mut self, check: &mut Check) -> Result<Value> {
        let mut frames = self.call("Page.getFrameTree", json!({}), check)?;
        Ok(frames.pointer_mut("/frameTree/frame").map_or(Value::Null, Value::take))
    }
    fn load(&mut self, url: &str, reload: bool, check: &mut Check) -> Result<Value> {
        let before = self.main_frame(check)?;
        let (method, params) = if reload {
            ("Page.reload", json!({"ignoreCache":false}))
        } else {
            ("Page.navigate", json!({"url":url}))
        };
        let nav = self.call(method, params, check)?;
        if !reload && (nav.get("errorText").is_some() || nav["isDownload"] == true) {
            return Err(DENIED.into());
        }
        let until = Instant::now() + Duration::from_secs(15);
        while Instant::now() < until {
            let f = self.main_frame(check)?;
            if f["loaderId"].is_string()
                && f["loaderId"] != before["loaderId"]
                && f["url"].as_str().is_some_and(web_url)
                && f.get("unreachableUrl").is_none()
            {
                match self.eval(READ, check) {
                    Ok(v) if v["protected"] == true => return Err(DENIED.into()),
                    Ok(v) if v["ready"] == true && v["body"].as_str().is_some_and(|s| !s.trim().is_empty()) => {
                        return Ok(v);
                    }
                    Err(e) if e != BAD => return Err(e),
                    _ => (),
                }
            }
            sleep(Duration::from_millis(65))
        }
        Err(TIMEOUT.into())
    }
    fn screenshot(&mut self, check: &mut Check) -> Result<Vec<u8>> {
        let v = self.eval(SAFE_SCREEN, check)?;
        if v != true {
            return Err(DENIED.into());
        }
        let result = self.call(
            "Page.captureScreenshot",
            json!({"format":"jpeg","quality":66,"fromSurface":true,"captureBeyondViewport":false}),
            check,
        )?;
        let jpeg = data_encoding::BASE64
            .decode(result["data"].as_str().ok_or(BAD)?.as_bytes())
            .map_err(|_| BAD)?;
        if !jpeg.starts_with(&[255, 216, 255]) || !jpeg.ends_with(&[255, 217]) || jpeg.len() < 300 {
            return Err(BAD.into());
        }
        Ok(jpeg)
    }
    fn search(&mut self, text: &str, check: &mut Check) -> Result<String> {
        if text.is_empty() || text.len() > 180 || text.chars().any(char::is_control) || !public_text(text) {
            return Err(DENIED.into());
        }
        // The only dynamic part is a JSON string literal. Check, focus,
        // recheck, and fill the same element in one renderer task. A later
        // overlay or focus change cannot redirect keyboard input to another field.
        if self.eval(&format!("({SEARCH})({})", json!(text)), check)? != true {
            return Err("CDP: ввод в единственное доступное поле поиска не подтверждён.".into());
        }
        Ok("Ввод в поле поиска подтверждён. Команда отправки формы не выполнялась.".into())
    }
}
// These scripts are fixed at compile time. Screenshots exclude more controls
// than excerpts and search, but all three share the protected-form policy.
macro_rules! protected_forms {
    () => {
        "input[type=password],input[autocomplete*=password],input[autocomplete^=cc-],input[autocomplete=one-time-code]"
    };
}

// The caller cannot pass script, selector, target ID, frame, mouse coordinates,
// arbitrary headers or a CDP method. Refuse protected forms, even read-only.
const READ: &str = concat!(
    r#"(()=>{
 if(!document.body||document.readyState!=='complete')return {};
 if(document.querySelector('"#,
    protected_forms!(),
    r#"'))return {protected:true};
 const visible=e=>e.getClientRects().length>0&&getComputedStyle(e).visibility==='visible';
 const pre=[...document.querySelectorAll('pre')].find(visible);
 const clip=(s,n)=>{
   let v=s.slice(0,n);
   if(/[\uD800-\uDBFF]$/.test(v)&&/[\uDC00-\uDFFF]/.test(s.charAt(n)))v=v.slice(0,-1);
   return v.replace(/[\uD800-\uDFFF]/gu,'\uFFFD');
 };
 const text=(root)=>{
   if(!root)return '';
   let a=[],n=0,i=0,w=document.createTreeWalker(root,NodeFilter.SHOW_TEXT);
   while(w.nextNode()&&++i<5000&&n<6500){
     let e=w.currentNode.parentElement;
     if(!e||e.closest('script,style,noscript,template,input,select,textarea,form,[contenteditable],[hidden],[aria-hidden=true]')||!visible(e))continue;
     let separator=Number(a.length>0),s=clip(w.currentNode.textContent,6500-n-separator).trim();
     if(s){a.push(s);n+=s.length+separator}
   }
   return a.join('\n');
 };
 const heading=[...document.querySelectorAll('h1,[role=heading][aria-level="1"],pre .h1')].find(visible);
 const title=document.title.trim()||text(heading);
 const dates=[...document.querySelectorAll('time[itemprop="datePublished"]')].filter(visible);
 const date=dates.length===1?text(dates[0]):'';
 return {ready:true,visible:document.visibilityState==='visible',date,title:clip(title,240),body:text(document.body),pre:text(pre)};
})()"#
);
const SAFE_SCREEN: &str = concat!(
    "!document.querySelector('textarea,[contenteditable],iframe,object,",
    protected_forms!(),
    "')"
);
const SEARCH: &str = concat!(
    r#"(text)=>{
 const selector='input[type=search],input[role=searchbox],form[role=search] input[type=text]';
 const protectedForm='"#,
    protected_forms!(),
    r#"';
 const modal='dialog[open], [role=dialog][aria-modal=true]';
 const visible=e=>e.getClientRects().length>0&&getComputedStyle(e).visibility==='visible';
 const candidates=()=>{
   if(document.querySelector(protectedForm))return [];
   const dialogs=[...document.querySelectorAll(modal)].filter(visible);
   return [...document.querySelectorAll(selector)].filter(e=>{
     if(!visible(e)||e.value||e.matches(':disabled')||e.readOnly||!['search','text'].includes(e.type)||dialogs.some(d=>!d.contains(e)))return false;
     if(e.maxLength>=0&&text.length>e.maxLength)return false;
     const b=e.getBoundingClientRect();
     return [.5,.25,.75].some(f=>document.elementFromPoint(b.x+b.width*f,b.y+b.height/2)===e);
   });
 };
 const [field,other]=candidates();
 if(!field||other)return false;
 field.focus({preventScroll:true});
 const [focused,extra]=candidates();
 if(focused!==field||extra||document.activeElement!==field)return false;
 Object.getOwnPropertyDescriptor(HTMLInputElement.prototype,'value').set.call(field,text);
 if(field.value!==text)return false;
 field.dispatchEvent(new InputEvent('input',{bubbles:true,composed:true,inputType:'insertText',data:text}));
 return field.isConnected&&field.value===text;
}"#
);

fn web_url(s: &str) -> bool {
    let Some(host) = s.strip_prefix("https://").and_then(|rest| rest.split('/').next()) else {
        return false;
    };
    let Some((_, tld)) = host.rsplit_once('.') else {
        return false;
    };
    s.len() <= 1500
        && !s.contains(['\\', '@', '?', '#', '"', '%'])
        && !s.chars().any(|c| c.is_control() || c.is_whitespace())
        && host.split('.').all(|p| {
            !p.is_empty()
                && !p.starts_with('-')
                && !p.ends_with('-')
                && p.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
        && tld.len() >= 2
        && tld.bytes().all(|b| b.is_ascii_alphabetic())
        && !matches!(tld.to_ascii_lowercase().as_str(), "local" | "localhost" | "internal")
        && !super::private_text(s)
        && !super::session::blocked(s)
}
fn parse(request: &str) -> Result<(Option<u16>, &str, &str)> {
    let r = request.trim();
    let (port, r) = if let Some(p) = r.strip_prefix('@') {
        let (s, t) = p.split_once(' ').ok_or(USAGE)?;
        let n = s.parse::<u16>().map_err(|_| USAGE)?;
        if n == 0 || n.to_string() != s {
            return Err(USAGE.into());
        }
        (Some(n), t.trim())
    } else {
        (None, r)
    };
    let (url, op) = r.split_once(' ').unwrap_or((r, "title"));
    if !web_url(url) {
        return Err(DENIED.into());
    }
    let op = op.trim();
    if !matches!(op, "title" | "text" | "pre" | "reload" | "screenshot")
        && !op.starts_with("search ")
        && !op.starts_with("ask ")
    {
        return Err(USAGE.into());
    }
    Ok((port, url, op))
}
fn public_text(s: &str) -> bool {
    !super::sensitive(s) && !super::private_text(s)
}

fn join_words<'a>(words: impl Iterator<Item = &'a str>) -> String {
    words.collect::<Vec<_>>().join(" ")
}

fn plain(v: &str, max: usize) -> String {
    let lines = v.lines().filter(|s| public_text(s) && !super::session::denied(s, ""));
    join_words(lines.flat_map(str::split_whitespace))
        .chars()
        .filter(|c| !c.is_control())
        .take(max)
        .collect()
}
mod session_browser;
pub(super) use session_browser::{Browser, read_request};
fn publication(date: &str, q: &str) -> Option<String> {
    const MONTHS: &str = "january february march april may june july august september october november december";
    let month = q.contains("месяц") || q.contains("month");
    if !month && !q.contains("год") && !q.contains("year") {
        return None;
    }
    let mut parts = date.split(|c: char| !c.is_alphanumeric()).filter(|t| {
        if month {
            MONTHS.split_ascii_whitespace().any(|m| m.eq_ignore_ascii_case(t))
        } else {
            t.len() == 4 && t.parse::<i32>().is_ok_and(|n| (1500..=2200).contains(&n))
        }
    });
    let value = parts.next()?;
    parts.next().is_none().then(|| value.to_owned())
}
fn public_heading(raw: &str) -> String {
    let title = join_words(raw.split_whitespace());
    // A transfer *amount* matters, a document number or protocol version
    // does not. Always check the intact title for credentials and cards first.
    let mut after_standard = false;
    let screened = join_words(title.split_whitespace().filter(|word| {
        let id = word.trim_matches(['(', ')', '[', ']', ',', ':']);
        let reference = after_standard && id.bytes().all(|b| b.is_ascii_digit());
        after_standard = matches!(id.to_ascii_lowercase().as_str(), "rfc" | "iso" | "iec");
        let version = id.split_once('/').is_some_and(|(name, ver)| {
            !name.is_empty()
                && name.bytes().all(|b| b.is_ascii_alphabetic())
                && ver.contains('.')
                && ver.bytes().all(|b| b.is_ascii_digit() || b == b'.')
        });
        !reference && !version
    }));
    if super::private_display(&title) || super::session::denied(&screened, "") || title.chars().any(char::is_control) {
        return String::new();
    }
    title.chars().take(180).collect()
}
pub(super) fn run(
    request: &str,
    cfg: &Settings,
    stop: &AtomicBool,
    mut check: impl FnMut() -> Result<()>,
) -> Result<String> {
    let (port, url, op) = parse(request)?;
    let mut tab = Tab::open(port, &mut check)?;
    let mut document = tab.load(url, false, &mut check)?;
    if op == "reload" {
        document = tab.load(url, true, &mut check)?;
    }
    respond(document, op, cfg, stop, check, tab)
}
fn respond(
    document: Value,
    op: &str,
    cfg: &Settings,
    stop: &AtomicBool,
    mut check: impl FnMut() -> Result<()>,
    mut tab: impl BorrowMut<Tab>,
) -> Result<String> {
    if let Some(input) = op.strip_prefix("search ") {
        return tab.borrow_mut().search(input, &mut check);
    }
    let text = |key: &str, len| plain(document[key].as_str().unwrap_or_default(), len);
    let contains_key = |text: &str| !cfg.key.is_empty() && text.contains(&cfg.key);
    let title = public_heading(document["title"].as_str().unwrap_or_default());
    let reply = match op {
        "title" | "reload" => title,
        "pre" => text("pre", 1000),
        "text" => text("body", 1000),
        "screenshot" => {
            let jpeg = tab.borrow_mut().screenshot(&mut check)?;
            format!("JPEG · {} байт · {}", jpeg.len(), title)
        }
        _ => {
            let question = op.strip_prefix("ask ").ok_or(USAGE)?;
            if question.is_empty() || question.len() > 650 || !public_text(question) {
                return Err(DENIED.into());
            }
            let q = question.to_lowercase();
            let asks_date = ["публикац", "опублик", "выпуска", "published"]
                .iter()
                .any(|term| q.contains(term));
            if asks_date && let Some(value) = publication(&text("date", 60), &q) {
                check()?;
                value
            } else {
                let body = text("body", 3800);
                if body.is_empty() || contains_key(&title) || contains_key(&body) {
                    return Err(DENIED.into());
                }
                drop(tab);
                quote(question, [title, body], cfg, &mut check)?
            }
        }
    };
    if reply.trim().is_empty() || stop.load(Ordering::SeqCst) || contains_key(&reply) {
        return Err(DENIED.into());
    }
    Ok(reply)
}

fn quote(question: &str, rows: [String; 2], cfg: &Settings, check: &mut Check) -> Result<String> {
    check()?;
    let (_, planner) = brain::Cascade::new(cfg)?.pick().ok_or("Нет модели для чтения.")?;
    let mut input = json!({"question":question,"document":{"title":rows[0],"body":rows[1]}});
    let halt = Arc::new(AtomicBool::new(false));
    let cancel = Arc::clone(&halt);
    let (tx, rx) = mpsc::sync_channel(1);
    std::thread::Builder::new()
        .name("cdp-quote".into())
        .spawn(move || {
            let read = |input: &Value| {
                let answer = plain(&brain::quote_document(&planner, input, &cancel)?, 300);
                Ok(super::agent::qa::proves(&rows, &answer).then_some(answer))
            };
            let result = match read(&input) {
                Ok(None) if !cancel.load(Ordering::Acquire) => {
                    // Retry only a non-matching quotation, never a rejected action or HTTP failure.
                    input["format"] = json!(
                        "Use exactly one literal substring of the visible document, including original spelling."
                    );
                    read(&input)
                }
                result => result,
            };
            let _ = tx.send(result.and_then(|answer| answer.ok_or_else(|| DENIED.into())));
        })
        .map_err(|_| BAD)?;
    receive_quote(&rx, &halt, check)
}

fn receive_quote(rx: &Receiver<Result<String>>, halt: &AtomicBool, check: &mut Check) -> Result<String> {
    let mut check = || check().inspect_err(|_| halt.store(true, Ordering::SeqCst));
    loop {
        check()?;
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(answer) => return answer.and_then(|answer| check().map(|()| answer)),
            Err(RecvTimeoutError::Timeout) => (),
            Err(RecvTimeoutError::Disconnected) => return Err(BAD.into()),
        }
    }
}
#[cfg(all(test, feature = "desktop-lab"))]
mod web_lab;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn quote_takeover_recheck_only_overrides_success() {
        for reply in [Ok("answer".into()), Err("worker error".into())] {
            let success = reply.is_ok();
            let (tx, rx) = mpsc::sync_channel(1);
            tx.send(reply).unwrap();
            let halt = AtomicBool::new(false);
            let mut checks = [Ok(()), Err("takeover".into())].into_iter();
            let result = receive_quote(&rx, &halt, &mut || checks.next().unwrap());
            assert_eq!(result.unwrap_err(), if success { "takeover" } else { "worker error" });
            assert_eq!(halt.load(Ordering::SeqCst), success);
        }
    }

    // Opt-in only: launches a real headless browser. The Escape event goes
    // through WinDive's own monitor, never through global SendInput.
    #[test]
    #[ignore = "local integration: requires a desktop and Chromium"]
    fn browser_escape_releases_its_profile() {
        let mut drive = crate::drive::Drive::new(Default::default()).unwrap();
        let mut tab = Tab::open(None, &mut || drive.check(true)).unwrap();
        let path = tab.owned.as_ref().unwrap()._run.path().to_owned();
        assert!(path.join("profile/DevToolsActivePort").exists());
        let before = crate::platform::win::monitor::user_input_count();
        crate::platform::win::monitor::exercise_escape();
        assert_eq!(crate::platform::win::monitor::user_input_count(), before + 1);
        let err = tab.call("Page.getFrameTree", json!({}), &mut || drive.check(true));
        assert!(err.is_err());
        assert_eq!(drive.release_for_lab().unwrap(), 0);
        drop(tab);
        assert!(!path.exists());
    }
    #[test]
    #[ignore = "local integration: requires Chromium"]
    fn explicit_port_never_closes_existing_browser() {
        let browser = spawn(false).unwrap();
        let profile = browser._run.path().to_owned();
        let (port, _) = started(&browser, &mut || Ok(())).unwrap();
        let mut tab = Tab::open(Some(port), &mut || Ok(())).unwrap();
        assert!(tab.owned.is_none());
        assert!(tab.call("Page.getFrameTree", json!({}), &mut || Ok(())).is_ok());
        drop(tab);
        assert!(!browser.exited());
        assert!(explicit(port).is_ok());
        drop(browser);
        assert!(!profile.exists());
    }
    #[test]
    fn read_only_terms_do_not_authorize_secrets() {
        for s in [
            "JSON Web Token (JWT)",
            "Hypertext Transfer Protocol -- HTTP/1.1",
            "RFC 7230: Document Transfer Protocol",
            "RFC 7519: Identity Token (JWT)",
            "RFC 2616: Hypertext Transfer Protocol -- HTTP/1.1",
        ] {
            assert_eq!(public_heading(s), s)
        }
        for s in [
            "JSON Web Token: private",
            "JSON Web Token (JWT) password: private",
            "Hypertext Transfer Protocol -- HTTP/1.1 4111 1111 1111 1111",
            "Transfer 1000",
            "Token = private",
            "Identity Token : private",
            "RFC 7519 key = private",
            "RFC 7230 Transfer 1000",
            r#"{"key":"private"}"#,
        ] {
            assert!(public_heading(s).is_empty())
        }
    }
    #[test]
    fn publication_date_needs_unambiguous_metadata() {
        assert_eq!(publication("March 2023", "which month").as_deref(), Some("March"));
        assert!(publication("2014 2015", "what year").is_none());
        assert!(publication("2020", "which author").is_none());
        assert!(publication("March April 2023", "which month").is_none());
        assert!(READ.contains("time[itemprop=\"datePublished\"]"));
        assert!(!READ.contains(".published"));
        assert!(!READ.contains(".authors"));
    }
    #[test]
    fn only_local_browser_endpoint() {
        assert!(endpoint(12000, "/devtools/browser/abce1234-9876").is_ok());
        for path in [
            "ws://outside.invalid",
            "/devtools/page/abcd1234",
            "/devtools/browser/../../evil",
            "/devtools/browser/abcdef1234?key",
        ] {
            assert!(endpoint(1234, path).is_err())
        }
    }
    #[test]
    fn no_untrusted_protocol_or_method() {
        assert!(parse("@9222 https://www.rfc-editor.org/rfc/rfc9110.html pre").is_ok());
        for q in [
            "@0 https://example.org",
            "@a:9222 https://example.org",
            "http://example.org",
            "file:///C:/",
            "https://a@b.org",
            "https://127.0.0.1/a",
            "https://example.org/?x=y",
            "https://example.org Runtime.evaluate",
        ] {
            assert!(parse(q).is_err(), "{q}")
        }
    }
    #[test]
    fn form_values_are_not_in_excerpts() {
        assert!(READ.contains("input[type=password]") && !READ.contains(".value"));
        assert_eq!(plain("Hello\npassword: redacted\nworld", 40), "Hello world");
    }
}
