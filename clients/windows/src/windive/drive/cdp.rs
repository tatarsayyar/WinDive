//! Bounded, loopback-only CDP. No generic protocol/JS entry point.
//! Even explicit attach creates an isolated context; never enumerate existing tabs.
use crate::{
    Settings, brain,
    runtime_tmp::{self, Run},
};
use serde_json::{Value, json};
use std::{
    io::{Read, Write},
    net::{SocketAddr, TcpStream},
    os::windows::{
        io::{AsRawHandle, OwnedHandle},
        process::CommandExt,
    },
    path::Path,
    process::{Child, Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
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
        use std::os::windows::io::FromRawHandle;
        let mut owned = Self {
            child,
            job: None,
            _run: run,
        };
        // SAFETY: only the child spawned with our own fresh profile is assigned.
        // The job is non-inheritable and the last handle also closes on abnormal exit.
        unsafe {
            let job = CreateJobObjectW(None, None).map_err(|_| BAD)?;
            owned.job = Some(std::os::windows::io::OwnedHandle::from_raw_handle(job.0));
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            SetInformationJobObject(
                job,
                JobObjectExtendedLimitInformation,
                (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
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
            (&mut info as *mut JOBOBJECT_BASIC_ACCOUNTING_INFORMATION).cast(),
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
    let child = Command::new(exe)
        .args(flags)
        .arg(format!("--user-data-dir={}", profile.display()))
        .args([
            if visible {
                "--no-startup-window"
            } else {
                "--headless=new"
            },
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
    let s = TcpStream::connect_timeout(&localhost(port), Duration::from_millis(700))
        .map_err(|_| "CDP: порт браузера недоступен.")?;
    s.set_nodelay(true).map_err(|_| BAD)?;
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
fn explicit(port: u16) -> Result<String> {
    let mut s = tcp(port)?;
    write!(
        s,
        "GET /json/version HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n"
    )
    .map_err(|_| BAD)?;
    let mut buf = Vec::new();
    let until = Instant::now() + Duration::from_secs(2);
    while buf.len() < 16384 && Instant::now() < until {
        let mut add = [0; 4096];
        let n = s.read(&mut add).map_err(|_| BAD)?;
        if n == 0 {
            break;
        }
        buf.extend_from_slice(&add[..n]);
        if let Some(i) = buf.windows(4).position(|b| b == b"\r\n\r\n") {
            if !buf.starts_with(b"HTTP/1.1 200 ") {
                return Err(BAD.into());
            }
            if let Ok(v) = serde_json::from_slice::<Value>(&buf[i + 4..]) {
                let path = v["webSocketDebuggerUrl"]
                    .as_str()
                    .and_then(|a| a.strip_prefix(&format!("ws://127.0.0.1:{port}")))
                    .ok_or(BAD)?;
                return endpoint(port, path);
            }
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
            let _ = self.ws.send(Message::Text(
                json!({"id":self.serial+1,"method":"Target.disposeBrowserContext","params":{"browserContextId":id}})
                    .to_string()
                    .into(),
            ));
        }
        if self.owned.is_some() {
            let _ = self.ws.send(Message::Text(
                json!({"id":self.serial+2,"method":"Browser.close"}).to_string().into(),
            ));
        }
        let _ = self.ws.close(None);
        if let Some(browser) = &self.owned {
            for _ in 0..30 {
                if browser.exited() {
                    break;
                }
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
        let (port, url, owned) = if let Some(p) = port {
            (p, explicit(p)?, None)
        } else {
            let child = spawn(visible)?;
            let (p, u) = started(&child, check)?;
            (p, u, Some(child))
        };
        Self::connect(port, &url, owned, check)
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
        let id =
            t.browser_call("Target.createBrowserContext", json!({"disposeOnDetach":true}), check)?["browserContextId"]
                .as_str()
                .ok_or(BAD)?
                .to_owned();
        t.context = Some(id);
        t.browser_call(
            "Browser.setDownloadBehavior",
            json!({"behavior":"deny","browserContextId":t.context}),
            check,
        )?;
        t.add(check)?;
        Ok(t)
    }
    fn add(&mut self, check: &mut Check) -> Result<()> {
        let target = self.browser_call(
            "Target.createTarget",
            json!({"url":"about:blank","browserContextId":self.context}),
            check,
        )?;
        let id = target["targetId"].as_str().ok_or(BAD)?;
        let link = self.browser_call("Target.attachToTarget", json!({"targetId":id,"flatten":true}), check)?;
        self.session = Some(link["sessionId"].as_str().ok_or(BAD)?.to_owned());
        self.call("Page.enable", json!({}), check)?;
        Ok(())
    }
    fn browser_call(&mut self, method: &'static str, params: Value, check: &mut Check) -> Result<Value> {
        self.exchange(method, params, check, true)
    }
    fn call(&mut self, method: &'static str, params: Value, check: &mut Check) -> Result<Value> {
        self.exchange(method, params, check, false)
    }
    fn exchange(&mut self, method: &'static str, params: Value, check: &mut Check, browser: bool) -> Result<Value> {
        check()?;
        let session = if browser {
            None
        } else {
            Some(self.session.as_deref().ok_or(BAD)?)
        };
        self.serial += 1;
        let mut cmd = json!({"id":self.serial,"method":method,"params":params});
        if let Some(sid) = session {
            cmd["sessionId"] = json!(sid);
        }
        self.ws.send(Message::Text(cmd.to_string().into())).map_err(|_| BAD)?;
        let until = Instant::now() + Duration::from_secs(9);
        while Instant::now() < until {
            check()?;
            match self.ws.read() {
                Ok(Message::Text(m)) => {
                    let mut v: Value = serde_json::from_str(&m).map_err(|_| BAD)?;
                    if v["id"].as_u64() != Some(self.serial) {
                        continue;
                    }
                    if v.get("error").is_some() || v["sessionId"].as_str() != session || !v["result"].is_object() {
                        return Err(BAD.into());
                    }
                    return Ok(v["result"].take());
                }
                Ok(Message::Ping(_) | Message::Pong(_)) => continue,
                Err(tungstenite::Error::Io(e))
                    if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) =>
                {
                    continue;
                }
                _ => return Err(BAD.into()),
            }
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
    fn load(&mut self, url: &str, reload: bool, check: &mut Check) -> Result<Value> {
        let prev = self.call("Page.getFrameTree", json!({}), check)?["frameTree"]["frame"]["loaderId"].take();
        if reload {
            self.call("Page.reload", json!({"ignoreCache":false}), check)?;
        } else {
            let nav = self.call("Page.navigate", json!({"url":url}), check)?;
            if nav.get("errorText").is_some() || nav["isDownload"] == true {
                return Err(DENIED.into());
            }
        }
        let until = Instant::now() + Duration::from_secs(15);
        while Instant::now() < until {
            let frames = self.call("Page.getFrameTree", json!({}), check)?;
            let f = &frames["frameTree"]["frame"];
            if f["loaderId"].is_string()
                && f["loaderId"] != prev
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
        if text.is_empty()
            || text.len() > 180
            || text.chars().any(char::is_control)
            || super::sensitive(text)
            || super::private_text(text)
        {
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
// The caller cannot pass script, selector, target ID, frame, mouse coordinates,
// arbitrary headers or a CDP method. Refuse protected forms, even read-only.
const READ: &str = r#"(()=>{
 if(!document.body||document.readyState!=='complete')return {};
 if(document.querySelector('input[type=password],input[autocomplete*=password],input[autocomplete^=cc-],input[autocomplete=one-time-code]'))return {protected:true};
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
})()"#;
const SAFE_SCREEN: &str = "!document.querySelector('input[type=password],input[autocomplete*=password],textarea,[contenteditable],iframe,object,input[autocomplete^=cc-],input[autocomplete=one-time-code]')";
const SEARCH: &str = r#"(text)=>{
 const selector='input[type=search],input[role=searchbox],form[role=search] input[type=text]';
 const protectedForm='input[type=password],input[autocomplete*=password],input[autocomplete^=cc-],input[autocomplete=one-time-code]';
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
}"#;

fn web_url(s: &str) -> bool {
    let Some(rest) = s.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or_default();
    s.len() <= 1500
        && !s.contains(['\\', '@', '?', '#', '"', '%'])
        && !s.chars().any(|c| c.is_control() || c.is_whitespace())
        && host.contains('.')
        && host.split('.').all(|p| {
            !p.is_empty()
                && !p.starts_with('-')
                && !p.ends_with('-')
                && p.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'-')
        })
        && host.rsplit('.').next().is_some_and(|v| {
            v.len() >= 2
                && v.bytes().all(|b| b.is_ascii_alphabetic())
                && !matches!(v.to_ascii_lowercase().as_str(), "local" | "localhost" | "internal")
        })
        && !super::private_text(s)
        && !super::session::blocked(s)
}
fn parse(request: &str) -> Result<(Option<u16>, &str, &str)> {
    let r = request.trim();
    let (port, r) = if let Some(p) = r.strip_prefix('@') {
        let (s, t) = p.split_once(' ').ok_or(USAGE)?;
        let n = s
            .parse::<u16>()
            .ok()
            .filter(|p| *p != 0 && p.to_string() == s)
            .ok_or(USAGE)?;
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
mod session_browser;
pub(super) use session_browser::{Browser, read_request};
fn publication(date: &str, q: &str) -> Option<String> {
    let months = [
        "january",
        "february",
        "march",
        "april",
        "may",
        "june",
        "july",
        "august",
        "september",
        "october",
        "november",
        "december",
    ];
    let month = q.contains("месяц") || q.contains("month");
    if !month && !q.contains("год") && !q.contains("year") {
        return None;
    }
    let mut parts = date.split(|c: char| !c.is_alphanumeric()).filter(|t| {
        if month {
            months.iter().any(|m| m.eq_ignore_ascii_case(t))
        } else {
            t.len() == 4 && t.parse::<i32>().is_ok_and(|n| (1500..=2200).contains(&n))
        }
    });
    let value = parts.next()?;
    parts.next().is_none().then(|| value.to_owned())
}
fn public_heading(raw: &str) -> String {
    let title = raw.split_whitespace().collect::<Vec<_>>().join(" ");
    // A transfer *amount* matters, a document number or protocol version
    // does not. Always check the intact title for credentials and cards first.
    let mut after_standard = false;
    let screened = title
        .split_whitespace()
        .filter(|word| {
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
        })
        .collect::<Vec<_>>()
        .join(" ");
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
    respond(document, op, cfg, stop, check, Box::new(tab))
}
fn respond(
    document: Value,
    op: &str,
    cfg: &Settings,
    stop: &AtomicBool,
    mut check: impl FnMut() -> Result<()>,
    mut tab: impl std::ops::DerefMut<Target = Tab>,
) -> Result<String> {
    let text = |key: &str, len| plain(document[key].as_str().unwrap_or_default(), len);
    let title = public_heading(document["title"].as_str().unwrap_or_default());
    if let Some(input) = op.strip_prefix("search ") {
        return tab.search(input, &mut check);
    }
    let reply = match op {
        "title" | "reload" => title,
        "pre" => text("pre", 1000),
        "text" => text("body", 1000),
        "screenshot" => {
            let jpeg = tab.screenshot(&mut check)?;
            format!("JPEG · {} байт · {}", jpeg.len(), title)
        }
        _ => {
            let question = op.strip_prefix("ask ").ok_or(USAGE)?;
            if question.len() > 650
                || question.is_empty()
                || super::sensitive(question)
                || super::private_text(question)
            {
                return Err(DENIED.into());
            }
            let q = question.to_lowercase();
            let date = text("date", 60);
            if (q.contains("публикац") || q.contains("опублик") || q.contains("выпуска") || q.contains("published"))
                && let Some(value) = publication(&date, &q)
            {
                check()?;
                if stop.load(Ordering::SeqCst) || (!cfg.key.is_empty() && value.contains(&cfg.key)) {
                    return Err(DENIED.into());
                }
                return Ok(value);
            }
            let body = text("body", 3800);
            if body.is_empty() || (!cfg.key.is_empty() && [&body, &title].iter().any(|s| s.contains(&cfg.key))) {
                return Err(DENIED.into());
            }
            drop(tab);
            check()?;
            let cascade = brain::Cascade::new(cfg)?;
            let (_, planner) = cascade.pick().ok_or("Нет модели для чтения.")?;
            let input = json!({"question":question,"document":{"title":title,"body":body}});
            let halt = std::sync::Arc::new(AtomicBool::new(false));
            let cancel = halt.clone();
            let (tx, rx) = std::sync::mpsc::sync_channel(1);
            std::thread::Builder::new()
                .name("cdp-quote".into())
                .spawn(move || {
                    let result = brain::quote_document(&planner, &input, &cancel).and_then(|first| {
                        let rows = [
                            input["document"]["title"].as_str().unwrap_or("").to_owned(),
                            input["document"]["body"].as_str().unwrap_or("").to_owned(),
                        ];
                        if super::agent::qa::proves(&rows, &plain(&first, 300)) || cancel.load(Ordering::Acquire) {
                            return Ok(first);
                        }
                        // Retry only a non-matching quotation, never a rejected action or HTTP failure.
                        let mut retry = input;
                        retry["format"] = json!(
                            "Use exactly one literal substring of the visible document, including original spelling."
                        );
                        brain::quote_document(&planner, &retry, &cancel)
                    });
                    let _ = tx.send(result);
                })
                .map_err(|_| BAD)?;
            let answer = loop {
                if let Err(e) = check() {
                    halt.store(true, Ordering::SeqCst);
                    return Err(e);
                }
                match rx.recv_timeout(Duration::from_millis(20)) {
                    Ok(answer) => break plain(&answer?, 300),
                    Err(std::sync::mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(_) => return Err(BAD.into()),
                }
            };
            if !super::agent::qa::proves(&[title, body], &answer) {
                return Err(DENIED.into());
            }
            answer
        }
    };
    if reply.trim().is_empty() || stop.load(Ordering::SeqCst) || (!cfg.key.is_empty() && reply.contains(&cfg.key)) {
        return Err(DENIED.into());
    }
    Ok(reply)
}
#[cfg(all(test, feature = "desktop-lab"))]
mod web_lab;

#[cfg(test)]
mod tests {
    use super::*;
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
