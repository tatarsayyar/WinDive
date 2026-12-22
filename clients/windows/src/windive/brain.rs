//! WinHTTP transport for the cascade and one-turn native audio sessions.
use crate::{CANCEL, R, config, desktop, wide};
use data_encoding::BASE64;
use serde_json::{Value as V, json};
use std::{
    collections::HashMap,
    ffi::c_void,
    ptr::{null, null_mut},
    sync::{
        Arc, LazyLock, Mutex,
        atomic::{AtomicUsize, Ordering::Relaxed},
        mpsc,
    },
    time::{Duration, Instant},
};
use windows::{Win32::Networking::WinHttp::*, core::PCWSTR};

const GOOGLE: &str = "generativelanguage.googleapis.com";
const OPENAI: &str = "api.openai.com";
const ROUTER: &str = "routerai.ru";
const LIVE_PATH: &str = "/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
const CHUNK: usize = 8192;
const MAX_EVENT: usize = 256 * 1024;

fn cancelled() -> R {
    if CANCEL.load(Relaxed) {
        Err("Cancelled".into())
    } else {
        Ok(())
    }
}

struct Url<'a> {
    scheme: &'a str,
    authority: &'a str,
    host: &'a str,
    port: u16,
    target: String,
}
impl<'a> Url<'a> {
    fn parse(s: &'a str) -> R<Self> {
        let invalid = "Invalid network URL";
        if s.len() > 16384 || !s.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'\\' | b'#')) {
            return Err(invalid.into());
        }
        let (scheme, rest) = s.split_once("://").ok_or(invalid)?;
        let (authority, suffix) = rest.split_at(rest.find(['/', '?']).unwrap_or(rest.len()));
        let (host, port) = if let Some(ip) = authority.strip_prefix('[') {
            let (ip, port) = ip.split_once(']').ok_or(invalid)?;
            ip.parse::<std::net::Ipv6Addr>().map_err(|_| invalid)?;
            (
                ip,
                if port.is_empty() {
                    None
                } else {
                    Some(port.strip_prefix(':').ok_or(invalid)?)
                },
            )
        } else {
            let (host, port) = authority
                .split_once(':')
                .map_or((authority, None), |(h, p)| (h, Some(p)));
            if host.is_empty()
                || !host
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'.' | b'-'))
            {
                return Err(invalid.into());
            }
            (host, port)
        };
        let default = match scheme {
            "https" | "wss" => 443,
            // The only cleartext endpoint supported is the explicit local LM Studio preset.
            "http" if host.eq_ignore_ascii_case("localhost") || matches!(host, "127.0.0.1" | "::1") => 80,
            _ => return Err("Secure network URL required".into()),
        };
        let port = match port {
            Some(p) => p.parse::<u16>().ok().filter(|p| *p != 0).ok_or(invalid)?,
            None => default,
        };
        let target = if suffix.starts_with('/') {
            suffix.into()
        } else {
            format!("/{suffix}")
        };
        Ok(Self {
            scheme,
            authority,
            host,
            port,
            target,
        })
    }
    fn secure_host(&self, host: &str) -> bool {
        self.scheme != "http" && self.port == 443 && self.host.eq_ignore_ascii_case(host)
    }
    fn redirect(&self, location: &str) -> R<String> {
        if location.is_empty() {
            return Err("Missing download redirect location".into());
        }
        let origin = format!("https://{}", self.authority);
        let out = if location.contains("://") {
            location.to_owned()
        } else if location.starts_with("//") {
            format!("https:{location}")
        } else if location.starts_with('/') {
            format!("{origin}{location}")
        } else {
            let path = self.target.split('?').next().unwrap_or("/");
            let prefix = if location.starts_with('?') {
                path
            } else {
                &path[..=path.rfind('/').unwrap_or(0)]
            };
            format!("{origin}{prefix}{location}")
        };
        if Url::parse(&out)?.scheme != "https" {
            return Err("Unsafe download redirect".into());
        }
        Ok(out)
    }
}

struct Handle(*mut c_void);
impl Handle {
    fn new(raw: *mut c_void) -> R<Self> {
        if raw.is_null() {
            Err(windows::core::Error::from_thread().into())
        } else {
            Ok(Self(raw))
        }
    }
    fn set(&self, option: u32, value: u32) -> R {
        Ok(unsafe { WinHttpSetOption(Some(self.0), option, Some(&value.to_ne_bytes())) }?)
    }
}
impl Drop for Handle {
    fn drop(&mut self) {
        let _ = unsafe { WinHttpCloseHandle(self.0) };
    }
}
type Event = (u32, u32, WINHTTP_WEB_SOCKET_BUFFER_TYPE);
struct Pending {
    tx: mpsc::Sender<Event>,
    bytes: Mutex<Vec<u8>>,
    ws: bool,
}
// A handle's buffers stay registered through HANDLE_CLOSING, including after a cancelled wait.
static PENDING: LazyLock<Mutex<HashMap<usize, Arc<Pending>>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
static NEXT: AtomicUsize = AtomicUsize::new(1);
unsafe extern "system" fn notify(_: *mut c_void, id: usize, status: u32, info: *mut c_void, len: u32) {
    let state = if status == WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING {
        PENDING.lock().unwrap().remove(&id);
        return;
    } else {
        PENDING.lock().unwrap().get(&id).cloned()
    };
    let Some(state) = state else { return };
    let mut value = len;
    let mut kind = WINHTTP_WEB_SOCKET_BUFFER_TYPE(0);
    if status == WINHTTP_CALLBACK_STATUS_REQUEST_ERROR
        && !info.is_null()
        && len as usize == size_of::<WINHTTP_ASYNC_RESULT>()
    {
        value = unsafe { (*info.cast::<WINHTTP_ASYNC_RESULT>()).dwError };
    } else if status == WINHTTP_CALLBACK_STATUS_DATA_AVAILABLE && !info.is_null() && len == 4 {
        value = unsafe { *info.cast::<u32>() };
    } else if status == WINHTTP_CALLBACK_STATUS_READ_COMPLETE && state.ws {
        if info.is_null() || len as usize != size_of::<WINHTTP_WEB_SOCKET_STATUS>() {
            return;
        }
        let ws = unsafe { &*info.cast::<WINHTTP_WEB_SOCKET_STATUS>() };
        (value, kind) = (ws.dwBytesTransferred, ws.eBufferType);
    }
    let _ = state.tx.send((status, value, kind));
}

struct Io {
    handle: Handle,
    _connection: Option<Handle>,
    state: Arc<Pending>,
    rx: mpsc::Receiver<Event>,
    end: Instant,
}
fn register(ws: bool) -> (usize, Arc<Pending>, mpsc::Receiver<Event>) {
    let id = NEXT.fetch_add(1, Relaxed);
    let (tx, rx) = mpsc::channel();
    let state = Arc::new(Pending {
        tx,
        bytes: Mutex::new(Vec::new()),
        ws,
    });
    PENDING.lock().unwrap().insert(id, state.clone());
    (id, state, rx)
}
fn immediate(result: windows::core::Result<()>) -> R {
    match result {
        Err(e) if e.code() != windows::core::HRESULT::from_win32(997) => Err(e.into()), // ERROR_IO_PENDING
        _ => Ok(()),
    }
}
fn ws_immediate(code: u32) -> R {
    if matches!(code, 0 | 997) {
        Ok(())
    } else {
        Err(format!("WebSocket error {code}").into())
    }
}
impl Io {
    fn raw(&self) -> *mut c_void {
        self.handle.0
    }
    fn wait(&self, expected: u32) -> R<(usize, WINHTTP_WEB_SOCKET_BUFFER_TYPE)> {
        let idle = self.end.min(Instant::now() + Duration::from_secs(25));
        loop {
            cancelled()?;
            let remaining = idle.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                return Err("Network timed out".into());
            }
            match self.rx.recv_timeout(remaining.min(Duration::from_millis(25))) {
                Ok((WINHTTP_CALLBACK_STATUS_REQUEST_ERROR, code, _)) => {
                    return Err(format!("WinHTTP error {code}").into());
                }
                Ok((status, n, kind)) if status == expected => {
                    cancelled()?;
                    return Ok((n as usize, kind));
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return Err("Network operation closed".into()),
                _ => {}
            }
        }
    }
    fn header(&self, what: u32) -> Option<String> {
        let mut buf = [0u16; 8192];
        let mut size = size_of_val(&buf) as u32;
        unsafe {
            WinHttpQueryHeaders(
                self.raw(),
                what,
                PCWSTR::null(),
                Some(buf.as_mut_ptr().cast()),
                &mut size,
                null_mut(),
            )
            .ok()?;
        }
        String::from_utf16(&buf[..(size as usize / 2).min(buf.len())]).ok()
    }
    fn status(&self) -> R<u16> {
        Ok(self
            .header(WINHTTP_QUERY_STATUS_CODE)
            .ok_or("Missing HTTP status")?
            .parse()?)
    }
    fn read<T>(&self, sse: bool, use_bytes: impl FnOnce(&[u8], WINHTTP_WEB_SOCKET_BUFFER_TYPE) -> R<T>) -> R<T> {
        cancelled()?;
        let mut wanted = CHUNK;
        if sse {
            // Don't wait for a full transport buffer before handing tiny SSE deltas to TTS.
            immediate(unsafe { WinHttpQueryDataAvailable(self.raw(), null_mut()) })?;
            wanted = CHUNK.min(self.wait(WINHTTP_CALLBACK_STATUS_DATA_AVAILABLE)?.0);
            if wanted == 0 {
                return use_bytes(&[], WINHTTP_WEB_SOCKET_BUFFER_TYPE(0));
            }
        }
        let (buf, len) = {
            let mut bytes = self.state.bytes.lock().unwrap();
            bytes.resize(CHUNK, 0);
            (bytes.as_mut_ptr().cast(), wanted as u32)
        };
        if self.state.ws {
            ws_immediate(unsafe { WinHttpWebSocketReceive(self.raw(), buf, len, null_mut(), null_mut()) })?;
        } else {
            immediate(unsafe { WinHttpReadData(self.raw(), buf, len, null_mut()) })?;
        }
        let (n, kind) = self.wait(WINHTTP_CALLBACK_STATUS_READ_COMPLETE)?;
        let bytes = self.state.bytes.lock().unwrap();
        use_bytes(bytes.get(..n).ok_or("Invalid WinHTTP read size")?, kind)
    }
    fn all(&self, limit: usize) -> R<Vec<u8>> {
        let length = self
            .header(WINHTTP_QUERY_CONTENT_LENGTH)
            .and_then(|n| n.parse::<u64>().ok());
        if length.is_some_and(|n| n > limit as u64) {
            return Err("Response exceeds size limit".into());
        }
        let mut result = Vec::new();
        // Range and Content-Length are hints; the actual body is always checked too.
        while self.read(false, |bytes, _| {
            let next = result.len() + bytes.len();
            if next > limit {
                return Err("Response exceeds size limit".into());
            }
            if next > result.capacity() {
                let capacity = next.max(result.capacity().saturating_mul(2)).min(limit);
                result.try_reserve_exact(capacity - result.len())?;
            }
            result.extend_from_slice(bytes);
            Ok(!bytes.is_empty())
        })? {}
        Ok(result)
    }
    fn upgrade(&self) -> R<Io> {
        let (id, state, rx) = register(true);
        match Handle::new(unsafe { WinHttpWebSocketCompleteUpgrade(self.raw(), Some(id)) }) {
            Ok(handle) => Ok(Io {
                handle,
                _connection: None,
                state,
                rx,
                end: self.end,
            }),
            Err(e) => {
                PENDING.lock().unwrap().remove(&id);
                Err(e)
            }
        }
    }
    fn send(&self, msg: V) -> R {
        cancelled()?;
        {
            let mut bytes = self.state.bytes.lock().unwrap();
            *bytes = serde_json::to_vec(&msg)?;
            ws_immediate(unsafe {
                WinHttpWebSocketSend(self.raw(), WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE, Some(&bytes))
            })?;
        }
        self.wait(WINHTTP_CALLBACK_STATUS_WRITE_COMPLETE)?;
        Ok(())
    }
    fn event(&self) -> R<V> {
        let mut frame = Vec::new();
        while !self.read(false, |bytes, kind| {
            if kind == WINHTTP_WEB_SOCKET_CLOSE_BUFFER_TYPE {
                return Err("Native Live closed before completing the turn".into());
            }
            if frame.len() + bytes.len() > MAX_EVENT {
                return Err("Native Live frame exceeds size limit".into());
            }
            frame.extend_from_slice(bytes);
            Ok(matches!(
                kind,
                WINHTTP_WEB_SOCKET_UTF8_MESSAGE_BUFFER_TYPE | WINHTTP_WEB_SOCKET_BINARY_MESSAGE_BUFFER_TYPE
            ))
        })? {}
        let msg = parse(&frame)?;
        if msg["type"] == "error" || msg.get("error").is_some() {
            return Err("Native Live provider rejected the turn".into());
        }
        Ok(msg)
    }
}

struct Client(Handle, bool);
impl Client {
    fn new(local: bool) -> R<Self> {
        cancelled()?;
        let session = Handle::new(unsafe {
            WinHttpOpen(
                PCWSTR(wide("WinDive/5").as_ptr()),
                if local {
                    WINHTTP_ACCESS_TYPE_NO_PROXY
                } else {
                    WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY
                },
                PCWSTR::null(),
                PCWSTR::null(),
                WINHTTP_FLAG_ASYNC,
            )
        })?;
        unsafe {
            WinHttpSetTimeouts(session.0, 8000, 8000, 15000, 25000)?;
            let flags = WINHTTP_CALLBACK_STATUS_HANDLE_CLOSING
                | WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE
                | WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE
                | WINHTTP_CALLBACK_STATUS_DATA_AVAILABLE
                | WINHTTP_CALLBACK_STATUS_READ_COMPLETE
                | WINHTTP_CALLBACK_STATUS_WRITE_COMPLETE
                | WINHTTP_CALLBACK_STATUS_REQUEST_ERROR;
            if WinHttpSetStatusCallback(session.0, Some(notify), flags, 0).is_some_and(|p| p as usize == usize::MAX) {
                return Err(windows::core::Error::from_thread().into());
            }
        }
        Ok(Self(session, local))
    }
    fn open(&self, url: &Url, headers: &str, body: Option<Vec<u8>>, end: Instant) -> R<Io> {
        cancelled()?;
        if (url.scheme == "http") != self.1 {
            return Err("Network transport mismatch".into());
        }
        let connect = Handle::new(unsafe { WinHttpConnect(self.0.0, PCWSTR(wide(url.host).as_ptr()), url.port, 0) })?;
        let ws = url.scheme == "wss";
        let method = if body.is_some() { "POST" } else { "GET" };
        let handle = Handle::new(unsafe {
            WinHttpOpenRequest(
                connect.0,
                PCWSTR(wide(method).as_ptr()),
                PCWSTR(wide(&url.target).as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                null(),
                if self.1 {
                    WINHTTP_OPEN_REQUEST_FLAGS(0)
                } else {
                    WINHTTP_FLAG_SECURE
                },
            )
        })?;
        handle.set(
            WINHTTP_OPTION_DISABLE_FEATURE,
            WINHTTP_DISABLE_REDIRECTS | WINHTTP_DISABLE_COOKIES,
        )?;
        handle.set(WINHTTP_OPTION_AUTOLOGON_POLICY, WINHTTP_AUTOLOGON_SECURITY_LEVEL_HIGH)?;
        if ws {
            unsafe {
                WinHttpSetOption(Some(handle.0), WINHTTP_OPTION_UPGRADE_TO_WEB_SOCKET, None)?;
            }
        }
        if !headers.is_empty() {
            let text = wide(headers);
            unsafe {
                WinHttpAddRequestHeaders(handle.0, &text[..text.len() - 1], WINHTTP_ADDREQ_FLAG_ADD)?;
            }
        }
        let (id, state, rx) = register(false);
        if let Err(e) =
            unsafe { WinHttpSetOption(Some(handle.0), WINHTTP_OPTION_CONTEXT_VALUE, Some(&id.to_ne_bytes())) }
        {
            PENDING.lock().unwrap().remove(&id);
            return Err(e.into());
        }
        let io = Io {
            handle,
            _connection: Some(connect),
            state,
            rx,
            end,
        };
        let (pointer, length) = if let Some(body) = body {
            let mut bytes = io.state.bytes.lock().unwrap();
            *bytes = body;
            (Some(bytes.as_ptr().cast()), u32::try_from(bytes.len())?)
        } else {
            (None, 0)
        };
        immediate(unsafe { WinHttpSendRequest(io.raw(), None, pointer, length, length, id) })?;
        io.wait(WINHTTP_CALLBACK_STATUS_SENDREQUEST_COMPLETE)?;
        immediate(unsafe { WinHttpReceiveResponse(io.raw(), null_mut()) })?;
        io.wait(WINHTTP_CALLBACK_STATUS_HEADERS_AVAILABLE)?;
        Ok(io)
    }
}

fn status(io: &Io, expect: u16) -> R {
    let code = io.status()?;
    if code == expect {
        Ok(())
    } else {
        Err(format!("Provider HTTP status {code}").into())
    }
}
fn parse(bytes: &[u8]) -> R<V> {
    serde_json::from_slice(bytes).map_err(|_| "Invalid provider JSON".into())
}

pub fn get(url: &str, limit: usize) -> R<Vec<u8>> {
    let client = Client::new(false)?;
    let end = Instant::now() + Duration::from_secs(20 * 60);
    let mut target = url.to_owned();
    for redirects in 0..=5 {
        let url = Url::parse(&target)?;
        if url.scheme != "https" {
            return Err("HTTPS download required".into());
        }
        let io = client.open(&url, "", None, end)?;
        match io.status()? {
            200 => return io.all(limit),
            301 | 302 | 303 | 307 | 308 if redirects < 5 => {
                target = url.redirect(
                    &io.header(WINHTTP_QUERY_LOCATION)
                        .ok_or("Missing download redirect location")?,
                )?;
            }
            code => return Err(format!("Download HTTP status {code}").into()),
        }
    }
    Err("Too many download redirects".into())
}

fn string<'a>(v: &'a V, field: &str) -> &'a str {
    v[field].as_str().unwrap_or("").trim()
}
fn auth(key: &str, google: bool) -> R<String> {
    if key.len() > 8192 || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("Invalid API key format".into());
    }
    Ok(if key.is_empty() {
        String::new()
    } else if google {
        format!("x-goog-api-key: {key}\r\n")
    } else {
        format!("Authorization: Bearer {key}\r\n")
    })
}
fn provider_key<'a>(cfg: &'a V, host: &str) -> &'a str {
    if Url::parse(string(cfg, "endpoint")).is_ok_and(|u| u.scheme == "https" && u.secure_host(host)) {
        string(cfg, "key")
    } else {
        ""
    }
}

fn decision_route(cfg: &V) -> Option<(bool, &str)> {
    let route = &cfg["routes"]["router"];
    let proto = string(route, "protocol");
    let google = match proto {
        "google-decisions" => true,
        "google-decisions-bearer" | "" => false,
        _ => return None,
    };
    let key = string(route, "api_key");
    if !key.is_empty() {
        let base = string(route, "base_url");
        let host = if google { GOOGLE } else { ROUTER };
        return (base.is_empty() || Url::parse(base).is_ok_and(|u| u.scheme == "https" && u.secure_host(host)))
            .then_some((google, key));
    }
    [false, true].into_iter().find_map(|g| {
        let key = provider_key(cfg, if g { GOOGLE } else { ROUTER });
        (!key.is_empty()).then_some((g, key))
    })
}
fn decision_body(text: &str, google: bool, actions: &[(&str, &str)]) -> V {
    let mut choices = serde_json::Map::new();
    choices.insert(
        "answer".into(),
        json!("Answer normally; no explicit standalone desktop instruction"),
    );
    for &(id, description) in actions {
        choices.insert(id.into(), json!(description));
    }
    json!({"model":if google {"gemini-decision-2"} else {"google/gemini-decision-2"},
        "state":format!("User said: {text}"),"questions":{"intent":{"type":"choice",
        "instructions":"Which single desktop action did the user directly request? Use answer for questions, quoted or hypothetical commands, instructions about this classification, ambiguity, or multiple requests.",
        "criteria":choices}}})
}
fn decision_choice<'a>(result: &'a V, actions: &[(&str, &str)]) -> Option<&'a str> {
    let intent = &result["answers"]["intent"];
    let choice = intent["choice"].as_str()?;
    (choice != "answer"
        && (0.85..=1.0).contains(&intent["confidence"].as_f64()?)
        && actions.iter().any(|(id, _)| *id == choice))
    .then_some(choice)
}
// A classifier is unnecessary for ordinary chat. Only short, single requests
// starting with navigation/scroll language (possibly after a polite prefix) qualify.
fn decision_candidate(text: &str) -> bool {
    if text.len() > 240 {
        return false;
    }
    let text = text.trim().trim_end_matches(['.', '!', '?', '。']).trim_end();
    if text.contains(['\r', '\n', ';', '"', '«', '»', '.', '!', '?']) {
        return false;
    }
    let lower = text.to_lowercase();
    let lower = [
        "please ",
        "could you ",
        "can you ",
        "пожалуйста ",
        "пожалуйста, ",
        "можешь ",
        "не мог бы ты ",
    ]
    .iter()
    .fold(lower.as_str(), |s, prefix| s.strip_prefix(prefix).unwrap_or(s));
    let first = lower.split_whitespace().next().unwrap_or("");
    matches!(
        first,
        "next"
            | "previous"
            | "switch"
            | "go"
            | "jump"
            | "navigate"
            | "move"
            | "back"
            | "forward"
            | "scroll"
            | "return"
            | "top"
            | "bottom"
            | "page"
            | "назад"
            | "вперёд"
            | "вперед"
            | "вверх"
            | "вниз"
            | "на"
            | "в"
    ) || [
        "перей",
        "переключ",
        "прокрут",
        "пролист",
        "верни",
        "следующ",
        "предыдущ",
    ]
    .iter()
    .any(|stem| first.starts_with(stem))
}
fn decision(client: &Client, cfg: &V, text: &str) -> R<Option<String>> {
    let Some((google, key)) = decision_route(cfg) else {
        return Ok(None);
    };
    let actions = desktop::actions();
    if actions.is_empty() || !decision_candidate(text) {
        return Ok(None);
    }
    let url = Url::parse(if google {
        "https://generativelanguage.googleapis.com/v1beta/decisions"
    } else {
        "https://routerai.ru/api/v1/decisions"
    })?;
    let headers = format!("{}Content-Type: application/json\r\n", auth(key, google)?);
    let mut body = decision_body(text, google, actions);
    if let Ok(view) = desktop::observe() {
        body["state"] = json!(format!("User said: {text}\nDesktop: {view}"));
    }
    let io = client.open(
        &url,
        &headers,
        Some(serde_json::to_vec(&body)?),
        Instant::now() + Duration::from_secs(3),
    )?;
    status(&io, 200)?;
    Ok(decision_choice(&parse(&io.all(64 * 1024)?)?, actions).map(str::to_owned))
}

#[derive(Default)]
struct Sse {
    line: Vec<u8>,
    data: Vec<u8>,
    cr: bool,
}
impl Sse {
    fn line(&mut self, event: &mut impl FnMut(&[u8]) -> R<bool>) -> R<bool> {
        let mut done = false;
        let line = self.line.strip_prefix(&[0xef, 0xbb, 0xbf]).unwrap_or(&self.line);
        if line.is_empty() {
            done = self.dispatch(event)?;
        } else if let Some(data) = line.strip_prefix(b"data:").or_else(|| (line == b"data").then_some(&[])) {
            let data = data.strip_prefix(b" ").unwrap_or(data);
            if self.data.len() + data.len() >= MAX_EVENT {
                return Err("SSE event exceeds size limit".into());
            }
            self.data.extend_from_slice(data);
            self.data.push(b'\n');
        }
        self.line.clear();
        Ok(done)
    }
    fn dispatch(&mut self, event: &mut impl FnMut(&[u8]) -> R<bool>) -> R<bool> {
        let result = if self.data.pop().is_some() && !self.data.is_empty() {
            event(&self.data)?
        } else {
            false
        };
        self.data.clear();
        Ok(result)
    }
    fn feed(&mut self, bytes: &[u8], event: &mut impl FnMut(&[u8]) -> R<bool>) -> R<bool> {
        for &b in bytes {
            let cr = std::mem::replace(&mut self.cr, b == b'\r');
            match b {
                b'\n' if cr => {}
                b'\n' | b'\r' => {
                    if self.line(event)? {
                        return Ok(true);
                    }
                }
                _ if self.line.len() >= MAX_EVENT => return Err("SSE line exceeds size limit".into()),
                _ => self.line.push(b),
            }
        }
        Ok(false)
    }
}

fn boundary(text: &str) -> Option<usize> {
    for (i, c) in text.char_indices() {
        if c == '\n' {
            return Some(i + 1);
        }
        if !matches!(c, '.' | '?' | '!' | '…') {
            continue;
        }
        let tail = &text[i + c.len_utf8()..];
        let after = tail.trim_start_matches(['”', '»', '"', '\'', '’', ')', ']']);
        if after.starts_with(char::is_whitespace) || (c != '.' && after.is_empty()) {
            if c == '.' {
                let word = text[..i].split_whitespace().next_back().unwrap_or("");
                if ["mr", "mrs", "ms", "dr", "prof", "e.g", "i.e", "т.д", "т.п", "г"]
                    .contains(&word.to_lowercase().as_str())
                    || (word.chars().count() == 1 && word.starts_with(char::is_alphabetic))
                {
                    continue;
                }
            }
            return Some(i + c.len_utf8() + tail.len() - after.len());
        }
    }
    None
}
fn byte_boundary(s: &str, limit: usize) -> usize {
    let mut i = limit.min(s.len());
    while !s.is_char_boundary(i) {
        i -= 1;
    }
    i
}

fn sentences(answer: &str, spoken: &mut usize, final_chunk: bool, emit: &mut impl FnMut(&str) -> R) -> R {
    while *spoken < answer.len() {
        let rest = &answer[*spoken..];
        let cut = if rest.len() > 3500 {
            let max = byte_boundary(rest, 3500);
            boundary(&rest[..max])
                .unwrap_or_else(|| rest[..max].rfind(char::is_whitespace).filter(|i| *i > 0).unwrap_or(max))
        } else if let Some(end) = boundary(rest) {
            end
        } else if final_chunk {
            rest.len()
        } else {
            break;
        };
        cancelled()?;
        let sentence = rest[..cut].trim();
        if !sentence.is_empty() {
            emit(sentence)?;
        }
        *spoken += cut;
    }
    Ok(())
}

fn chat_body(cfg: &V, model: &str, text: &str, context: &V, google: bool) -> V {
    let mut system = "You are WinDive, a voice assistant. Answer concisely, in the user's language. Do not claim to have acted on the desktop.".to_owned();
    if cfg["lang"] == "ru" {
        system.push_str(" Answer in Russian.");
    }
    if cfg["lang"] == "en" {
        system.push_str(" Answer in English.");
    }
    if let Some(laws) = context["laws"].as_array() {
        for law in laws
            .iter()
            .take(32)
            .filter_map(|v| v.as_str().or_else(|| v[0].as_str()))
        {
            system.push('\n');
            system.extend(law.chars().take(256));
        }
    }
    let mut messages = Vec::new();
    let mut add = |role, content: &str| {
        messages.push(if google {
            json!({"role":role,"parts":[{"text":content}]})
        } else {
            json!({"role":role,"content":content})
        })
    };
    if !google {
        add("system", &system);
    }
    if let Some(turns) = context["turns"].as_array() {
        for turn in turns.iter().rev().take(8).rev() {
            if let (Some(user), Some(answer)) = (
                turn["user"].as_str().or(turn[0].as_str()),
                turn["answer"].as_str().or(turn[1].as_str()),
            ) {
                add("user", &user[..byte_boundary(user, 4000)]);
                add(
                    if google { "model" } else { "assistant" },
                    &answer[..byte_boundary(answer, 4000)],
                );
            }
        }
    }
    add("user", text);
    if google {
        json!({"systemInstruction":{"parts":[{"text":system}]},"contents":messages,"generationConfig":{"maxOutputTokens":2048}})
    } else {
        json!({"model":model,"messages":messages,"stream":true})
    }
}
fn append_text(msg: &V, google: bool, answer: &mut String) -> R {
    if msg.get("error").is_some() {
        return Err("Chat provider rejected the request".into());
    }
    let mut add = |text: &str| -> R {
        if answer.len() + text.len() > MAX_EVENT {
            return Err("Chat answer exceeds size limit".into());
        }
        answer.push_str(text);
        Ok(())
    };
    if google {
        if let Some(parts) = msg["candidates"][0]["content"]["parts"].as_array() {
            for part in parts.iter().filter(|part| part["thought"] != true) {
                if let Some(text) = part["text"].as_str() {
                    add(text)?;
                }
            }
        }
    } else {
        let choice = &msg["choices"][0];
        if let Some(text) = choice["delta"]["content"]
            .as_str()
            .or(choice["message"]["content"].as_str())
        {
            add(text)?;
        }
    }
    Ok(())
}
fn model_segment(model: &str) -> R<&str> {
    if model.is_empty()
        || model.len() > 200
        || !model
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'-' | b'_' | b'.'))
    {
        return Err("Invalid provider model ID".into());
    }
    Ok(model)
}

pub fn reply(cfg: &V, text: &str, context: &V, mut emit: impl FnMut(&str) -> R) -> R<String> {
    let endpoint = string(cfg, "endpoint").trim_end_matches('/');
    let base = Url::parse(endpoint)?;
    if base.scheme == "wss" || base.target.contains('?') {
        return Err("Invalid chat endpoint".into());
    }
    if text.len() > 64 * 1024 {
        return Err("Chat input exceeds size limit".into());
    }
    let client = Client::new(base.scheme == "http")?;
    if base.scheme == "https"
        && let Ok(Some(id)) = decision(&client, cfg, text)
    {
        cancelled()?;
        if desktop::execute(&id, false)? {
            let answer = if cfg["lang"] == "ru"
                || (cfg["lang"] != "en" && text.chars().any(|c| ('\u{0400}'..='\u{052f}').contains(&c)))
            {
                "Готово."
            } else {
                "Done."
            };
            cancelled()?;
            emit(answer)?;
            return Ok(answer.into());
        }
    }
    cancelled()?;
    let model = string(cfg, "model");
    if model.is_empty() {
        return Err("Configure a chat model first".into());
    }
    let google = base.secure_host(GOOGLE) && !base.target.starts_with("/v1beta/openai");
    let target = if google {
        let m = model_segment(model.strip_prefix("models/").unwrap_or(model))?;
        format!("https://{GOOGLE}/v1beta/models/{m}:streamGenerateContent?alt=sse")
    } else if endpoint.ends_with("/chat/completions") {
        endpoint.to_owned()
    } else {
        format!("{endpoint}/chat/completions")
    };
    let key = string(cfg, "key");
    let headers = format!(
        "{}Content-Type: application/json\r\nAccept: text/event-stream\r\n",
        auth(key, google)?
    );
    let body = serde_json::to_vec(&chat_body(cfg, model, text, context, google))?;
    let io = client.open(
        &Url::parse(&target)?,
        &headers,
        Some(body),
        Instant::now() + Duration::from_secs(90),
    )?;
    status(&io, 200)?;
    let mut answer = String::new();
    let mut spoken = 0;
    if io
        .header(WINHTTP_QUERY_CONTENT_TYPE)
        .is_some_and(|h| h.to_ascii_lowercase().starts_with("application/json"))
    {
        append_text(&parse(&io.all(MAX_EVENT)?)?, google, &mut answer)?;
    } else {
        let mut sse = Sse::default();
        let mut received = 0;
        let mut event = |data: &[u8]| -> R<bool> {
            if data == b"[DONE]" {
                return Ok(true);
            }
            append_text(&parse(data)?, google, &mut answer)?;
            sentences(&answer, &mut spoken, false, &mut emit)?;
            Ok(false)
        };
        while io.read(true, |bytes, _| {
            received += bytes.len();
            if received > 8 * MAX_EVENT {
                return Err("Chat stream exceeds size limit".into());
            }
            if bytes.is_empty() {
                sse.line(&mut event)?;
                sse.dispatch(&mut event)?;
                return Ok(false);
            }
            Ok(!sse.feed(bytes, &mut event)?)
        })? {}
    }
    cancelled()?;
    if answer.trim().is_empty() {
        return Err("Chat returned no answer".into());
    }
    sentences(&answer, &mut spoken, true, &mut emit)?;
    Ok(answer.trim().to_owned())
}

fn live_route(cfg: &V) -> R<(bool, &str, &str)> {
    let route = &cfg["routes"]["live"];
    let protocol = string(route, "protocol");
    let google = match string(cfg, "live_provider") {
        "google" => true,
        "openai" => false,
        "" => match protocol {
            "google-live" => true,
            "openai-realtime" => false,
            _ => return Err("Select a native Live provider first".into()),
        },
        _ => return Err("Unsupported native Live provider".into()),
    };
    let host = if google { GOOGLE } else { OPENAI };
    let expected = if google { "google-live" } else { "openai-realtime" };
    let (mut key, mut model) = ("", "");
    if protocol == expected {
        let base = string(route, "base_url");
        if !base.is_empty() && !Url::parse(base).is_ok_and(|u| u.secure_host(host)) {
            return Err("Native Live route does not match its provider".into());
        }
        key = string(route, "api_key");
        model = string(route, "model_id");
    }
    if key.is_empty() {
        key = provider_key(cfg, host);
    }
    if model.is_empty() {
        model = if google { "gemini-4-live" } else { "gpt-realtime" };
    }
    Ok((
        google,
        key,
        model_segment(model.strip_prefix("models/").unwrap_or(model))?,
    ))
}
fn audio64(samples: &[i16]) -> String {
    BASE64.encode(&samples.iter().flat_map(|x| x.to_le_bytes()).collect::<Vec<_>>())
}
fn upsample(samples: &[i16]) -> Vec<i16> {
    let at = |i| i32::from(samples.get(i).copied().unwrap_or_default());
    (0..(samples.len() * 3).div_ceil(2))
        .map(|i| {
            let (j, fraction) = (i * 2 / 3, (i * 2 % 3) as i32);
            ((at(j) * (3 - fraction) + at(j + 1) * fraction) / 3) as i16
        })
        .collect()
}
fn emit_audio(data: &str, emit: &mut impl FnMut(&[i16]) -> R) -> R {
    cancelled()?;
    let bytes = BASE64
        .decode(data.as_bytes())
        .map_err(|_| "Invalid native Live audio encoding")?;
    if bytes.len() % 2 != 0 {
        return Err("Invalid native Live PCM framing".into());
    }
    let pcm: Vec<_> = bytes
        .as_chunks::<2>()
        .0
        .iter()
        .copied()
        .map(i16::from_le_bytes)
        .collect();
    if !pcm.is_empty() {
        emit(&pcm)?;
    }
    Ok(())
}

pub fn native(cfg: &V, pcm: &[i16], mut emit: impl FnMut(&[i16]) -> R) -> R {
    cancelled()?;
    if pcm.is_empty() || pcm.len() > 16000 * 120 {
        return Err("Invalid native Live input length".into());
    }
    let (google, mut key, model) = live_route(cfg)?;
    let mut saved = V::Null;
    if key.is_empty() {
        let host = if google { GOOGLE } else { OPENAI };
        if let Some(index) = config::PRESETS
            .iter()
            .position(|(_, ep, _)| Url::parse(ep).is_ok_and(|u| u.secure_host(host)))
        {
            // select only fills this temporary snapshot; it doesn't change the active profile.
            config::select(&mut saved, index)?;
            key = provider_key(&saved, host);
        }
        if key.is_empty() {
            return Err("Configure a key for the selected native Live provider".into());
        }
    }
    let target = if google {
        format!("wss://{GOOGLE}{LIVE_PATH}")
    } else {
        format!("wss://{OPENAI}/v1/realtime?model={model}")
    };
    let client = Client::new(false)?;
    let handshake = client.open(
        &Url::parse(&target)?,
        &auth(key, google)?,
        None,
        Instant::now() + Duration::from_secs(150),
    )?;
    status(&handshake, 101)?;
    let ws = handshake.upgrade()?;
    if google {
        ws.send(
            json!({"setup":{"model":format!("models/{model}"),"generationConfig":{"responseModalities":["AUDIO"]},
            "realtimeInputConfig":{"automaticActivityDetection":{"disabled":true}}}}),
        )?;
        loop {
            if ws.event()?.get("setupComplete").is_some() {
                break;
            }
        }
        ws.send(json!({"realtimeInput":{"activityStart":{}}}))?;
        for chunk in pcm.chunks(3200) {
            ws.send(json!({"realtimeInput":{"audio":{"mimeType":"audio/pcm;rate=16000","data":audio64(chunk)}}}))?;
        }
        ws.send(json!({"realtimeInput":{"activityEnd":{}}}))?;
        loop {
            let msg = ws.event()?;
            let content = &msg["serverContent"];
            if let Some(parts) = content["modelTurn"]["parts"].as_array() {
                for part in parts {
                    let inline = &part["inlineData"];
                    if let Some(data) = inline["data"].as_str() {
                        let mime = string(inline, "mimeType");
                        if !mime.starts_with("audio/pcm") || (mime.contains("rate=") && !mime.contains("rate=24000")) {
                            return Err("Unexpected native Live audio format".into());
                        }
                        emit_audio(data, &mut emit)?;
                    }
                }
            }
            if content["turnComplete"] == true {
                break;
            }
        }
    } else {
        ws.send(
            json!({"type":"session.update","session":{"type":"realtime","output_modalities":["audio"],"audio":{
            "input":{"format":{"type":"audio/pcm","rate":24000},"turn_detection":null},
            "output":{"format":{"type":"audio/pcm","rate":24000},"voice":"alloy"}}}}),
        )?;
        loop {
            if ws.event()?["type"] == "session.updated" {
                break;
            }
        }
        let mut input = upsample(pcm);
        if input.len() < 2400 {
            input.resize(2400, 0);
        }
        for chunk in input.chunks(4800) {
            ws.send(json!({"type":"input_audio_buffer.append","audio":audio64(chunk)}))?;
        }
        ws.send(json!({"type":"input_audio_buffer.commit"}))?;
        ws.send(json!({"type":"response.create"}))?;
        loop {
            let msg = ws.event()?;
            match msg["type"].as_str() {
                Some("response.output_audio.delta" | "response.audio.delta") => {
                    emit_audio(msg["delta"].as_str().ok_or("Missing native Live audio")?, &mut emit)?
                }
                Some("response.done") if msg["response"]["status"] == "completed" => break,
                Some("response.done") => return Err("Native Live response did not complete".into()),
                _ => {}
            }
        }
    }
    cancelled()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn redirect_and_key_isolation() {
        let source = Url::parse("https://github.com/project/latest/models.json").unwrap();
        assert_eq!(
            source.redirect("../current/model.json").unwrap(),
            "https://github.com/project/latest/../current/model.json"
        );
        assert!(source.redirect("http://127.0.0.1/file").is_err());
        assert!(source.redirect("//google.com@evil.example/file").is_err());
        assert!(auth("key\r\ninjected", false).is_err());
        let mut cfg = json!({"endpoint":"https://routerai.ru/api/v1","key":"router","live_provider":"google"});
        assert_eq!(decision_route(&cfg), Some((false, "router")));
        assert_eq!(live_route(&cfg).unwrap(), (true, "", "gemini-4-live"));
        cfg["routes"] = json!({"live":{"protocol":"google-live","base_url":"wss://generativelanguage.googleapis.com/ws/live","api_key":"google"}});
        assert_eq!(live_route(&cfg).unwrap(), (true, "google", "gemini-4-live"));
        cfg["routes"]["live"]["base_url"] = json!("wss://routerai.ru/ws/live");
        assert!(live_route(&cfg).is_err());
        cfg["routes"]["router"] = json!({"protocol":"off"});
        assert!(decision_route(&cfg).is_none());
    }

    #[test]
    fn decision_live_contract_and_allowlist() {
        let actions = [("next_tab", "Move to next tab")];
        let msg = decision_body("Next tab.", false, &actions);
        assert_eq!(msg["state"], "User said: Next tab.");
        assert_eq!(msg["model"], "google/gemini-decision-2");
        assert_eq!(msg["questions"]["intent"]["criteria"]["next_tab"], "Move to next tab");
        assert!(msg.get("input").is_none());
        for (choice, confidence, expected) in [
            ("next_tab", 0.99, Some("next_tab")),
            ("next_tab", 0.5, None),
            ("anything", 1.0, None),
            ("answer", 1.0, None),
        ] {
            let msg = json!({"answers":{"intent":{"choice":choice,"confidence":confidence}}});
            assert_eq!(decision_choice(&msg, &actions), expected);
        }
    }

    #[test]
    fn fragmented_sse_and_sentence_latency() -> R {
        let input = "\u{feff}:keepalive\r\ndata: {\"choices\":[{\"delta\":\r\ndata: {\"content\":\"Привет! Число 3.14. Дальше\"}}]}\r\n\r\ndata: [DONE]\n\n";
        let (mut sse, mut answer, mut spoken) = (Sse::default(), String::new(), 0);
        let mut out = Vec::new();
        let mut emit = |s: &str| {
            out.push(s.to_owned());
            Ok(())
        };
        let mut done = false;
        for byte in input.as_bytes().chunks(1) {
            done |= sse.feed(byte, &mut |data| {
                if data == b"[DONE]" {
                    return Ok(true);
                }
                append_text(&parse(data)?, false, &mut answer)?;
                sentences(&answer, &mut spoken, false, &mut emit)?;
                Ok(false)
            })?;
        }
        assert!(done);
        assert_eq!(out, ["Привет!", "Число 3.14."]);
        sentences(&answer, &mut spoken, true, &mut |s| {
            out.push(s.into());
            Ok(())
        })?;
        assert_eq!(out[2], "Дальше");
        Ok(())
    }

    #[test]
    fn pcm_wire_and_resampler() -> R {
        let pcm = [0, 300, 600, -600];
        assert_eq!(upsample(&pcm), [0, 200, 400, 600, -200, -400]);
        emit_audio(&audio64(&pcm), &mut |decoded| {
            assert_eq!(decoded, pcm);
            Ok(())
        })?;
        assert!(emit_audio("AA==", &mut |_| Ok(())).is_err());
        Ok(())
    }
}
