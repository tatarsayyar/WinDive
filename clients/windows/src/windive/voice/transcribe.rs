//! A growing dictation prefix is literal. Only the current segment owner may issue text.
use super::*;
use crate::{
    brain::{key_pool, socket::Socket},
    settings::{
        self,
        routes::{Slot, WS},
    },
};
use data_encoding::BASE64;
use serde_json::json;
const MODEL: &str = "gemini-transcribe-live-1";
const LOST: &str = "Связь с Google прервалась. Проверьте последний фрагмент.";
const QUOTA: &str = "Лимит речи Google. Проверьте квоту в AI Studio.";
const FINAL_WAIT: Duration = Duration::from_millis(850);
const FINAL_WAIT_STREAMING: Duration = Duration::from_millis(2000);
const DENIED: &str = "Google отклонил ключ. Проверьте доступ в AI Studio.";
type Connection = Result<(Socket, u64), String>;

fn key_error(e: &str) -> bool {
    e.contains("401") || e.contains("403") || key_pool::is_quota_error(e)
}
fn open(deadline: Option<Instant>) -> Connection {
    let mut error = DENIED;
    for key in keys()? {
        if deadline.is_some_and(|at| Instant::now() >= at) { return Err(LOST.into()); }
        if !key_pool::available(WS, &key, MODEL) { continue; }
        let result = connect(key.clone(), deadline);
        key_pool::record(WS, &key, MODEL, result.as_ref().err().map(String::as_str));
        match result {
            Err(e) if key_error(&e) => error = if key_pool::is_quota_error(&e) { QUOTA } else { DENIED },
            other => return other.map(|ws| (ws, key_pool::key_id(&key))),
        }
    }
    Err(error.into())
}
fn keys() -> Result<Vec<String>, String> {
    if settings::ui_route() == 4 {
        return Err("Включён офлайн-режим.".into());
    }
    #[cfg(feature = "desktop-lab")]
    let fixture = std::env::args_os().nth(1).is_some_and(|a| a == "--test-google-wav");
    #[cfg(feature = "desktop-lab")]
    if fixture {
        static KEY: OnceLock<String> = OnceLock::new();
        let k = KEY.get_or_init(|| {
            let mut s = String::new();
            let _ = std::io::stdin().read_line(&mut s);
            s
        });
        if !k.trim().is_empty() {
            return Ok(key_pool::split_keys(k));
        }
    }
    settings::require_speech()?;
    Ok(key_pool::split_keys(&settings::for_endpoint(settings::GOOGLE).key))
}
fn connect(key: String, deadline: Option<Instant>) -> Result<Socket, String> {
    let ws = Socket::connect(&Slot {
        key,
        protocol: "google-live".into(),
        url: WS.into(),
        model: MODEL.into(),
    })?;
    let vocab = super::vocab::merged(crate::scene::window());
    ws.send(json!({"setup":{"model":format!("models/{MODEL}"),"generationConfig":{"responseModalities":["TEXT"]},"inputAudioTranscription":{"languageCodes":["ru-RU"],"customVocabulary":vocab}}}))?;
    let timeout = deadline.map_or(Duration::from_secs(6), |at| at.saturating_duration_since(Instant::now()));
    let reply = ws.recv(timeout).map_err(|_| LOST)??;
    if let Some(error) = reply.get("error") { return Err(service_error(error)); }
    if !reply["setupComplete"].is_object() {
        return Err(LOST.into());
    }
    Ok(ws)
}
// Never forward the server body (it can contain request details).
fn service_error(error: &serde_json::Value) -> String {
    match error["code"].as_u64() {
        Some(401 | 403) => "HTTP 403".into(),
        Some(429) => "HTTP 429".into(),
        _ if matches!(error["status"].as_str(), Some("PERMISSION_DENIED" | "UNAUTHENTICATED")) => "HTTP 403".into(),
        _ if key_pool::is_quota_error(&error.to_string()) => "HTTP 429".into(),
        _ => LOST.into(),
    }
}

#[derive(Default, PartialEq, Eq, Debug)]
enum SegmentOwner { #[default] Google, Local, Closed }
#[derive(Default)]
struct Segment {
    owner: SegmentOwner,
    shadow: Option<(String, bool)>,
    // TinyASR has no utterance IDs. Drain a losing partial through its commit.
    draining: bool,
    local_open: bool,
}
impl Segment {
    fn begin(&mut self, cloud: bool) {
        if self.owner == SegmentOwner::Closed || !cloud {
            self.owner = if cloud { SegmentOwner::Google } else { SegmentOwner::Local };
        }
    }
    fn google(&self, content: &serde_json::Value) -> Option<(String, bool)> {
        if self.owner != SegmentOwner::Google { return None; }
        [("inputTranscription", true), ("interimInputTranscription", false)].into_iter()
            .find_map(|(key, done)| content[key]["text"].as_str().map(str::trim)
                .filter(|s| !s.is_empty()).map(|s| (s.to_owned(), done)))
    }
    fn close(&mut self) {
        self.draining |= self.local_open;
        self.local_open = false;
        self.shadow = None;
        self.owner = SegmentOwner::Closed;
    }
    fn local(&mut self, text: &str, done: bool, written: &str) {
        use crate::addressed::{Control, bare_stop, control, inline};
        if self.draining {
            self.draining = !done;
            return;
        }
        if self.owner == SegmentOwner::Closed {
            return;
        }
        self.local_open = !done;
        let stop = done && bare_stop(text);
        let ctrl = control(text);
        // Never close a ToggleCommand on a partial: "Ракомакафо, открой браузер" is one breath.
        let fast = written.is_empty() && (stop
            || ctrl.is_some_and(|c| done || c != Control::ToggleCommand)
            || (done && inline(text).is_some()));
        if fast { self.owner = SegmentOwner::Local; }
        // The main loop treats an isolated "стоп" as prose in dictation.
        // Route an explicit local final through the existing mode-stop path.
        let text = if fast && stop { "стоп управление" } else { text };
        // While Google is actively streaming words, never freeze shadow on an earlier
        // short chunk; always keep the freshest local segment in case the socket drops.
        if self.owner == SegmentOwner::Local
            || !written.is_empty()
            || self.shadow.as_ref().is_none_or(|(_, final_)| !final_)
        {
            self.shadow = Some((text.to_owned(), done || fast));
        }
    }
    fn take(&mut self, cloud: bool, expired: bool, flushing: bool, eof: bool, written_empty: bool) -> Option<(String, bool)> {
        if self.owner == SegmentOwner::Closed { return None; }
        let ready_flush = flushing && (expired || (eof && !cloud));
        let may_usurp = !cloud || (expired && (written_empty || flushing) && self.shadow.as_ref().is_some_and(|(_, done)| *done || flushing));
        if may_usurp {
            self.owner = SegmentOwner::Local;
        }
        if self.owner != SegmentOwner::Local { return None; }
        // At EOF keep the last partial until commit, local EOF, or the flush deadline.
        if flushing && !ready_flush && self.shadow.as_ref().is_some_and(|(_, done)| !done) { return None; }
        self.shadow.take().map(|(text, done)| (text, done || ready_flush))
    }
}

struct Retry {
    at: Option<Instant>,
    delay: u64,
}
impl Retry {
    fn new(route: u8) -> Self {
        Self { at: (route != 4).then(Instant::now), delay: 15 }
    }
    fn due(&self, now: Instant) -> bool {
        self.at.is_some_and(|at| now >= at)
    }
    fn fail(&mut self, now: Instant, fatal: bool) {
        self.at = (!fatal).then(|| now + Duration::from_secs(self.delay));
        self.delay = (self.delay * 2).min(60);
    }
}
struct Link {
    cloud: Option<Socket>,
    ready_cloud: Option<(Socket, u64, Instant)>,
    local: Option<tiny::Local>,
    key_id: u64,
    connecting: Option<(mpsc::Receiver<Connection>, Instant)>,
    retry: Retry,
    opened: Instant,
    segment: Segment,
    eof: bool,
}
impl Link {
    fn empty(route: u8) -> Self {
        Self {
            cloud: None, ready_cloud: None, local: None, key_id: 0, connecting: None,
            retry: Retry::new(route), opened: Instant::now(),
            segment: Segment::default(), eof: false,
        }
    }
    fn new() -> Result<Self, String> {
        let route = settings::ui_route();
        let mut link = Self::empty(route);
        if tiny::ready() {
            link.reconnect(true)?;
            match tiny::Local::start() {
                Ok(local) => link.local = Some(local),
                Err(e) if route == 4 => return Err(e),
                Err(_) => {
                    let (rx, _) = link.connecting.take().ok_or(LOST)?;
                    link.attach(rx.recv_timeout(Duration::from_secs(6)).map_err(|_| LOST)??);
                }
            }
        } else {
            if route == 4 { return Err("Включите TinyASR для автономной работы.".into()); }
            link.attach(open(None)?);
        }
        Ok(link)
    }
    fn attach(&mut self, (ws, key_id): (Socket, u64)) {
        self.cloud = Some(ws);
        self.key_id = key_id;
        self.opened = Instant::now();
        self.retry.at = None;
        if self.local.is_none() || self.segment.owner != SegmentOwner::Closed {
            self.segment.owner = SegmentOwner::Google;
        }
    }
    fn reconnect(&mut self, idle: bool) -> Result<(), String> {
        if self.cloud.is_some() { return Ok(()); }
        // Always harvest an in-flight connect even while speaking so it never
        // times out behind a first phrase; promote it to active cloud once idle.
        if let Some((rx, deadline)) = &self.connecting {
            let result = match rx.try_recv() {
                Ok(r) => r,
                Err(mpsc::TryRecvError::Empty) if Instant::now() < *deadline => return Ok(()),
                Err(_) => Err(LOST.into()),
            };
            self.connecting = None;
            match result {
                Ok((ws, kid)) => if idle { self.attach((ws, kid)); } else { self.ready_cloud = Some((ws, kid, Instant::now())); },
                Err(e) => self.failed(e)?,
            }
        }
        // Discard a parked socket before Google's 120s idle cutoff.
        if self.ready_cloud.as_ref().is_some_and(|(_, _, at)| at.elapsed() >= Duration::from_secs(90)) {
            if let Some((ws, _, _)) = self.ready_cloud.take() {
                let _ = thread::Builder::new().name("Speech close".into()).spawn(move || drop(ws));
            }
            self.retry.at = Some(Instant::now());
        }
        if idle && let Some((ws, kid, _)) = self.ready_cloud.take() {
            self.attach((ws, kid));
            return Ok(());
        }
        // Dial Google in the background even while TinyASR handles the current clause,
        // so the very first 0ms boundary between clauses promotes the warm cloud socket.
        if self.ready_cloud.is_none() && self.retry.due(Instant::now()) {
            let (tx, rx) = mpsc::sync_channel(1);
            let deadline = Instant::now() + Duration::from_millis(4500);
            self.connecting = Some((rx, deadline));
            let _ = thread::Builder::new().name("Speech connect".into()).spawn(move || {
                let _ = tx.send(open(Some(deadline)));
            });
        }
        Ok(())
    }
    fn retire(&mut self) {
        self.ready_cloud.take();
        if let Some(ws) = self.cloud.take() {
            // Socket::drop can wait up to 120ms for the writer. Always drop off the PCM/stop path.
            let _ = thread::Builder::new().name("Speech close".into()).spawn(move || drop(ws));
            self.retry.at = Some(Instant::now());
        }
    }
    fn failed(&mut self, error: String) -> Result<(), String> {
        let mut fatal = error == DENIED || error == QUOTA;
        if self.cloud.is_some() && key_error(&error) {
            let keys = keys().unwrap_or_default();
            for key in &keys {
                if key_pool::key_id(key) == self.key_id { key_pool::record(WS, key, MODEL, Some(&error)); }
            }
            fatal = !keys.iter().any(|k| key_pool::available(WS, k, MODEL));
        }
        if self.local.is_none() {
            return Err(if key_pool::is_quota_error(&error) { QUOTA.into() } else { error });
        }
        self.retire();
        self.retry.fail(Instant::now(), fatal);
        crate::health(format_args!("asr_local_handoff=1 fatal={fatal}"));
        crate::diagnostic::anomaly(crate::diagnostic::Subsystem::Voice, 0, 0, "asr_local_handoff", u32::from(fatal), [0; 4]);
        Ok(())
    }
    fn local_failed(&mut self, error: String) -> Result<(), String> {
        self.local = None;
        self.segment = Segment::default();
        if self.cloud.is_none() { return Err(error); }
        Ok(())
    }
    fn send(&mut self, packet: &mut Vec<u8>) -> Result<(), String> {
        if packet.is_empty() { return Ok(()); }
        if let Some(local) = &mut self.local && let Err(e) = local.send(packet) { self.local_failed(e)?; }
        if let Some(ws) = &self.cloud && let Err(e) = ws.send(json!({"realtimeInput":{"audio":{
            "mimeType":"audio/pcm;rate=16000","data":BASE64.encode(&packet)}}})) { self.failed(e)?; }
        packet.clear();
        Ok(())
    }
    fn end(&mut self, stop: bool, prompted: bool) -> Result<(), String> {
        if stop && let Some(local) = &mut self.local { local.finish(); }
        if !prompted && let Some(ws) = &self.cloud
            && let Err(e) = ws.send(json!({"realtimeInput":{"audioStreamEnd":true}})) { self.failed(e)?; }
        Ok(())
    }
    fn poll(&mut self, written: &str, expired: bool, flushing: bool, renew: &mut bool)
        -> Result<Option<(String, bool)>, String>
    {
        loop {
            if let Some(result) = self.segment.take(self.cloud.is_some(), expired, flushing, self.eof, written.is_empty()) {
                if self.cloud.is_some() && expired && (written.is_empty() || flushing) {
                    self.retire();
                }
                return Ok(Some(result));
            }
            if !self.eof && let Some(local) = &mut self.local {
                match local.poll() {
                    Ok(Some(v)) => {
                        if v.is_null() { self.eof = true; }
                        else if let Some(text) = v.get("final").or_else(|| v.get("partial"))
                            .and_then(|s| s.as_str()).map(str::trim).filter(|s| !s.is_empty() && s.len() <= 32768) {
                            self.segment.local(text, v.get("final").is_some(), written);
                        }
                        continue;
                    }
                    Err(e) => self.local_failed(e)?,
                    Ok(None) => {}
                }
            }
            let Some(ws) = &self.cloud else { return Ok(None); };
            let error = match ws.recv(Duration::ZERO) {
                Ok(Ok(v)) => {
                    if let Some(e) = v.get("error") { service_error(e) } else {
                        *renew |= v.get("goAway").is_some();
                        if let Some(result) = self.segment.google(&v["serverContent"]) {
                            return Ok(Some(result));
                        }
                        continue;
                    }
                }
                Ok(Err(e)) => e,
                Err(mpsc::RecvTimeoutError::Timeout) => return Ok(None),
                _ => LOST.into(),
            };
            self.failed(error)?;
        }
    }
}

// Interim hypotheses replace each other. Send only complete words shared
// by two successive hypotheses. Never erase user input to repair a revision.
#[derive(Default)]
struct Prefix {
    previous: String,
    written: String,
    tail: Vec<String>,
    wait_final: bool,
}
impl Prefix {
    fn after(text:&str)->Self{
        let mut tail:Vec<_>=text.split_whitespace().rev().take(8).map(Self::word).collect();
        tail.reverse();
        Self{tail,..Self::default()}
    }
    fn word(s:&str)->String{
        s.trim_matches(|c:char|!c.is_alphanumeric()).to_lowercase().replace('ё', "е")
    }
    // Strip 1-word ASR sliding-window carry-over at a fresh sentence boundary
    // ("... варежка." -> "варежка. Мальчик..." or "Здравствуй, сестра." -> "Здравствуй, большое...").
    fn strip_carryover(&self, text: &str) -> String {
        if !self.written.is_empty() || self.tail.is_empty() { return text.to_owned(); }
        let words: Vec<_> = text.split_whitespace().collect();
        let Some(&first) = words.first() else { return String::new(); };
        let w0 = Self::word(first);
        if w0.chars().count() < 3 { return text.to_owned(); }
        let repeats_end = self.tail.last().is_some_and(|last| *last == w0)
            && (first.ends_with(['.', '!', '?', '…', ',']) || words.len() == 1);
        let repeats_open = self.tail.len() <= 5
            && self.tail.first().is_some_and(|open| *open == w0)
            && first.ends_with(',')
            && words.get(1).is_some_and(|next| next.chars().next().is_some_and(char::is_lowercase));
        // Lowercase carry-over word from the previous sentence's sliding window (e.g. "... сидит синица." -> "ветке за окном...").
        let repeats_mid_lower = w0.chars().count() >= 4
            && first.chars().next().is_some_and(char::is_lowercase)
            && self.tail.iter().any(|prev| *prev == w0)
            && words.len() >= 2;
        if !repeats_end && !repeats_open && !repeats_mid_lower { return text.to_owned(); }
        let mut rest = words[1..].join(" ");
        if (repeats_open || repeats_mid_lower) && let Some(ch) = rest.chars().next() {
            let up: String = ch.to_uppercase().collect();
            rest.replace_range(..ch.len_utf8(), &up);
        }
        rest
    }
    fn similar(a: &str, b: &str) -> bool {
        let (a, b) = (Self::word(a), Self::word(b));
        if a == b { return true; }
        let ac: Vec<char> = a.chars().collect();
        let bc: Vec<char> = b.chars().collect();
        if ac.len().min(bc.len()) < 4 || ac.len().abs_diff(bc.len()) > 2 {
            return false;
        }
        // Prefix stem match (e.g. "используй"/"используем") or <= 2 char edits ("глянцевого"/"глинцевого").
        let shared = ac.iter().zip(&bc).take_while(|(x, y)| x == y).count();
        if shared >= 5 && shared + 2 >= ac.len().min(bc.len()) {
            return true;
        }
        let mut prev: Vec<usize> = (0..=bc.len()).collect();
        for (i, ca) in ac.iter().enumerate() {
            let mut cur = vec![i + 1; bc.len() + 1];
            for (j, cb) in bc.iter().enumerate() {
                cur[j + 1] = (prev[j + 1] + 1).min(cur[j] + 1).min(prev[j] + usize::from(ca != cb));
            }
            prev = cur;
        }
        prev[bc.len()] <= 2
    }
    // Recover only the missing closing tail after a mid-sentence cloud->local takeover:
    // handles both full-prefix inflection diffs AND shorter suffix-overlapping local chunks
    // (e.g. written="... под окнами поют", local="под окнами поют птицы.").
    fn fuzzy_tail(&self, text: &str) -> Option<String> {
        let written: Vec<_> = self.written.split_whitespace().collect();
        let words: Vec<_> = text.split_whitespace().collect();
        let pos = written.len();
        if pos == 0 || words.is_empty() {
            return None;
        }
        if words.len() > pos {
            let matched = written.iter().zip(&words).filter(|(a, b)| Self::similar(a, b)).count();
            if matched * 5 >= pos * 3 && Self::similar(written[pos - 1], words[pos - 1]) {
                return Some(words[pos..].join(" "));
            }
        }
        // Suffix-overlap recovery: align 2..=6 trailing words of `written` inside `words`
        // (or 1 trailing word when `written` has only 1 word) and emit only the new unseen tail.
        let max_k = written.len().min(6).min(words.len());
        let min_k = if written.len() == 1 { 1 } else { 2 };
        for k in (min_k..=max_k).rev() {
            let tail = &written[written.len() - k..];
            for start in 0..=words.len() - k {
                if tail.iter().zip(&words[start..start + k]).all(|(a, b)| Self::similar(a, b)) {
                    let after = start + k;
                    if after < words.len() {
                        return Some(words[after..].join(" "));
                    }
                    return None;
                }
            }
        }
        None
    }
    // True only when a shorter local fallback chunk is FULLY covered by Google's streamed
    // prefix, including its closing word (never swallow a newly spoken closing word!).
    fn covered(&self, text: &str) -> bool {
        let written: Vec<_> = self.written.split_whitespace().collect();
        let words: Vec<_> = text.split_whitespace().collect();
        if written.is_empty() || words.is_empty() || words.len() > written.len() {
            return false;
        }
        let last = words[words.len() - 1];
        if !written.iter().rev().take(8).any(|a| Self::similar(a, last)) {
            return false;
        }
        let matched = words.iter().filter(|w| written.iter().any(|a| Self::similar(a, w))).count();
        matched * 5 >= words.len() * 3
    }
    fn agrees(&self,text:&str)->bool {
        let mut words=text.split_whitespace();
        self.written.split_whitespace().all(|word|words.next().is_some_and(|w|Self::word(w)==Self::word(word)))
    }
    fn agrees_similar(&self, text: &str) -> bool {
        let written: Vec<_> = self.written.split_whitespace().collect();
        if written.is_empty() { return true; }
        let words: Vec<_> = text.split_whitespace().collect();
        if words.len() < written.len() { return false; }
        let matched = written.iter().zip(&words).filter(|(a, b)| Self::similar(a, b)).count();
        matched * 5 >= written.len() * 3
    }
    fn advance(&mut self, text: &str, done: bool) -> String {
        self.advance_hold(text, done, 1)
    }
    fn advance_hold(&mut self, text: &str, done: bool, hold: usize) -> String {
        let words: Vec<_> = text.split_whitespace().collect();
        let n = if done {
            words.len()
        } else {
            let common = self
                .previous
                .split_whitespace()
                .zip(&words)
                .take_while(|(a, b)| a == *b)
                .count();
            self.previous.clear();
            self.previous.push_str(text);
            // Hold 1 word for Google Live (low lag) and 2 words for local TinyASR RNN-T
            // so incomplete subwords ("масть" -> "мастера") or lone boundary words never leak.
            common.min(words.len().saturating_sub(hold))
        };
        let mut pos = self.written.split_whitespace().count();
        if !done && pos == 0 {
            // A windowed interim can start inside the previous final. Let the
            // authoritative final distinguish carry-over from deliberate repetition.
            if words.len()>=2 && !self.tail.is_empty() {
                let pair=[Self::word(words[0]),Self::word(words[1])];
                self.wait_final |= self.tail.windows(2).any(|w|w==pair);
            }
            if self.wait_final { return String::new() }
            // Reserve the opening for a wake phrase, including separated syllables.
            use crate::addressed as a;
            if n == 0
                || a::addressed(text).is_some()
                || a::control(text).is_some()
                || a::inline(text).is_some()
                || a::bare_stop(words[0])
                || a::name_only(words[0])
                || a::possibly_code(text)
            {
                return String::new();
            }
        }
        // Realign around the last stable words if Google/TinyASR revised earlier
        // punctuation, case, ё/е, inflection, or word count (dates and numerals).
        if pos > 0 {
            let written: Vec<_> = self.written.split_whitespace().collect();
            let anchor = written.iter().rev().take(3).copied().collect::<Vec<_>>();
            let lo = pos.saturating_sub(8);
            let hi = words.len().min(pos + 8);
            let at = (lo..=hi)
                .filter(|&j| j >= anchor.len() && anchor.iter().zip(words[..j].iter().rev()).all(|(a, b)| Self::word(a)==Self::word(b)))
                .min_by_key(|j| j.abs_diff(pos))
                .or_else(|| {
                    let fuzzy_k = written.len().min(2);
                    let f_anchor = written.iter().rev().take(fuzzy_k).copied().collect::<Vec<_>>();
                    (lo..=hi)
                        .filter(|&j| j >= f_anchor.len() && f_anchor.iter().zip(words[..j].iter().rev()).all(|(a, b)| Self::similar(a, b)))
                        .min_by_key(|j| j.abs_diff(pos))
                });
            if let Some(j) = at {
                pos = j
            } else if !done {
                let lcp = written.iter().zip(&words)
                    .take_while(|(a, b)| Self::similar(a, b))
                    .count();
                if lcp * 5 >= written.len() * 3 && n > pos {
                    pos = pos.max(lcp);
                } else {
                    return String::new();
                }
            } else {
                // On a revised final where the last emitted word changed inflection
                // (e.g. "декабря используй" -> "декабря используем"), anchor on the
                // preceding words and skip the revised word so it is never duplicated.
                let prev_anchor: Vec<_> = written[..pos - 1].iter().rev().take(2).copied().collect();
                let shifted = (!prev_anchor.is_empty()).then(|| {
                    (pos.saturating_sub(4)..=words.len().min(pos + 2))
                        .filter(|&j| j >= prev_anchor.len() && j < words.len()
                            && prev_anchor.iter().zip(words[..j].iter().rev()).all(|(a, b)| Self::word(a) == Self::word(b))
                            && Self::similar(written[pos - 1], words[j]))
                        .min_by_key(|&j| (j + 1).abs_diff(pos))
                        .map(|j| j + 1)
                }).flatten();
                if let Some(j) = shifted {
                    pos = j;
                } else {
                    // Never backtrack behind already-emitted words on a revision.
                    let lcp = written.iter().zip(&words)
                        .take_while(|(a, b)| Self::similar(a, b))
                        .count();
                    pos = pos.max(lcp);
                }
            }
        }
        if n <= pos {
            return String::new();
        }
        if !done && pos > 0 && words[pos - 1].ends_with(['.', '!', '?', '…']) {
            let tail = words[pos..].join(" ");
            if crate::addressed::possibly_code(&tail) || crate::addressed::control(&tail).is_some() {
                return String::new();
            }
        }
        let delta = words[pos..n].join(" ");
        self.written = words[..n].join(" ");
        delta
    }
}

pub(super) fn stream(
    l: &Listening,
    rx: &Frames,
    mut emit: impl FnMut(u64, String, Instant, Option<crate::addressed::Focus>, bool, bool),
) -> Result<(), String> {
    let start = Instant::now();
    let mut ws = Link::new()?;
    let mut generation = l.epoch.load(Ordering::Acquire);
    crate::health(format_args!("asr_open_ms={} local={}", start.elapsed().as_millis(), ws.local.is_some()));
    let remote = session_rdp();
    let mode = || (l.dictate.load(Ordering::Acquire), l.wake.load(Ordering::Acquire));
    let (mut dictate, mut addressed) = mode();
    let mut gate = Gate::new(addressed);
    gate.hotkey = dictate;
    let mut packet = Vec::with_capacity(1280);
    let mut flushing = None::<Instant>;
    let mut pending = false;
    let mut prompted = false;
    let mut tail = 0u32;
    let mut peak = 0f32;
    let mut ending = false;
    #[cfg(feature = "desktop-lab")]
    let mut lab_dropped = false;
    let mut prefix = Prefix::default();
    let mut last_emit = start;
    let mut renew = false;
    let mut recovered = false;
    let mut await_final=None::<Instant>;
    let mut quiet = 0u32;
    let mut frames_seen = 0u32;
    // Recover very low digital levels before both endpoint detection and
    // transmission. A loud frame reduces gain immediately, even mid-word.
    let mut envelope = 0.0_f32;
    loop {
        if l.cancel.load(Ordering::Acquire) {
            return Ok(());
        }
        let cur_epoch = l.epoch.load(Ordering::Acquire);
        if cur_epoch != generation {
            // Microphone paused/reconnected (RDP/BT/another recorder). Advance epoch
            // and reset the interrupted utterance cleanly instead of aborting the session.
            if flushing.is_some() {
                return Ok(());
            }
            generation = cur_epoch;
            gate = Gate::new(addressed);
            gate.hotkey = dictate;
            tail = 0;
            peak = 0.;
            envelope = 0.;
            packet.clear();
            prefix = Prefix::default();
            quiet = 0;
            renew = false;
            pending = false;
            await_final = None;
            prompted = false;
            ws.segment.close();
            ws.retire();
            if ws.local.is_some() {
                ws.local = tiny::Local::start().ok();
                ws.eof = false;
                if ws.local.is_none() && settings::ui_route() == 4 {
                    return Err("Локальное распознавание остановлено. Проверьте последний фрагмент.".into());
                }
            }
            crate::health(format_args!("asr_epoch_recovered epoch={generation}"));
            continue;
        }
        if mode() != (dictate, addressed) {
            // Old packets may still produce text. Drop that stream before arming a new mode.
            if flushing.is_some() {
                return Ok(());
            }
            (dictate, addressed) = mode();
            gate = Gate::new(addressed);
            gate.hotkey = dictate;
            tail = 0;
            peak = 0.;
            envelope = 0.;
            packet.clear();
            prefix = Prefix::default();
            quiet = 0;
            renew = false;
            pending = false;
            await_final=None;
            prompted = false;
            ws.segment.close();
            ws.retire();
            if settings::ui_route() == 4 {
                ws.retry.at = None;
                ws.connecting = None;
                if ws.local.is_none() { return Err("Включите TinyASR для автономной работы.".into()); }
            }
            if ws.local.is_none() { ws.attach(open(None)?); }
            crate::health(format_args!("asr_mode_ready_ms={}", start.elapsed().as_millis()));
        }
        #[cfg(feature="desktop-lab")]
        if !lab_dropped && l.mic.is_none() && ws.cloud.is_some()
            && std::env::args_os().nth(1).is_some_and(|s| s == "--test-google-wav")
            && std::env::var("WINDIVE_LAB_DROP").ok().is_some_and(|v| !prefix.written.is_empty() || (v == "mid" && gate.voiced >= 50)) {
            lab_dropped = true;
            ws.failed(LOST.into())?;
        }
        // Only arm await_final from TinyASR shadow before streaming starts or during explicit stop flush;
        // never let an early local VAD chunk kill an actively streaming Google Live turn mid-monologue.
        if ws.segment.shadow.as_ref().is_some_and(|(_, done)| (*done && prefix.written.is_empty()) || flushing.is_some()) {
            await_final.get_or_insert_with(Instant::now);
        }
        let wait_limit = if !prefix.written.is_empty() && flushing.is_none() { FINAL_WAIT_STREAMING } else { FINAL_WAIT };
        let expired = await_final.is_some_and(|at| at.elapsed() > wait_limit);
        loop {
            let (text, done) = match ws.poll(&prefix.written, expired, flushing.is_some(), &mut renew) {
                Ok(Some(result)) => result,
                Ok(None) => break,
                Err(e) if ws.cloud.is_some() && e != QUOTA && !key_error(&e) && !recovered && !pending && gate.voiced == 0 && flushing.is_none() => {
                    renew = true;
                    recovered = true;
                    break;
                }
                Err(e) => return Err(e),
            };
            let t = text.as_str();
            let local = ws.segment.owner == SegmentOwner::Local;
            if !done {
                if !meaningful(t) || local && !prefix.agrees_similar(t) { continue; }
                // Active cloud streaming proves Google is alive; don't let an earlier
                // TinyASR shadow timer expire and kill a live streaming cloud turn.
                if !local { await_final = None; }
                if !pending {
                    crate::health(format_args!("asr_interim_ms={}", start.elapsed().as_millis()));
                    crate::feedback::user_speaking();
                }
                pending = true;
                PARTIAL.fetch_add(1, Ordering::Release);
                if dictate
                    && flushing.is_none()
                    && gate.pending_stop.is_none()
                    && t.len() <= 32768
                    && gate.onset.is_some()
                    && mode() == (dictate, addressed)
                    && can_flush(&l.cancel, &l.epoch, generation)
                {
                    let cleaned = prefix.strip_carryover(t.trim());
                    let delta = if cleaned.is_empty() { String::new() } else { prefix.advance_hold(&cleaned, false, if local { 2 } else { 1 }) };
                    if !delta.is_empty() {
                        last_emit = Instant::now();
                        crate::health(format_args!("dictation_delta_ms={}", start.elapsed().as_millis()));
                        emit(generation, delta, last_emit, gate.onset, addressed, true);
                    }
                }
            } else {
                if !can_flush(&l.cancel, &l.epoch, generation) {
                    return Ok(());
                }
                if mode() != (dictate, addressed) {
                    break;
                }
                if t.len() > 32768 {
                    return Err("Слишком длинная фраза.".into());
                }
                let mismatch = local && !prefix.agrees(t);
                if !local { ws.retry.delay = 15; }
                ws.segment.close();
                if ws.local.is_none() { ws.segment.begin(true); }
                await_final = None;
                let now = Instant::now();
                // A server final closes this segment even if the RDP noise floor
                // never crosses local silence. Do not concatenate the next command.
                let end = gate.last_voice.take().filter(|t| *t > last_emit).unwrap_or(now);
                let streamed = !prefix.written.is_empty();
                crate::health(format_args!(
                    "asr_final_ms={} streamed={streamed}",
                    start.elapsed().as_millis()
                ));
                let phantom = !streamed && (gate.voiced < 2 || gate.onset.is_none());
                let hallucinated = !streamed && rnnt_noise_hallucination(t, gate.voiced, peak, gate.vad.noise);
                let reply = if phantom {
                    crate::health(format_args!("asr_phantom_dropped voiced={}", gate.voiced));
                    crate::diagnostic::anomaly(crate::diagnostic::Subsystem::Voice, 0, 0, "asr_phantom_dropped", gate.voiced, [0; 4]);
                    None
                } else if hallucinated {
                    crate::health(format_args!("asr_hallucination_dropped voiced={}", gate.voiced));
                    None
                } else if mismatch {
                    if let Some(tail) = prefix.fuzzy_tail(t) {
                        crate::health(format_args!("asr_fuzzy_tail_recovered"));
                        Some((tail, end))
                    } else if prefix.covered(t) {
                        crate::health(format_args!("asr_local_already_covered"));
                        None
                    } else {
                        crate::health(format_args!("asr_prefix_mismatch"));
                        crate::diagnostic::anomaly(crate::diagnostic::Subsystem::Voice, 0, 0, "asr_prefix_mismatch", 1, [prefix.written.len() as i32, t.len() as i32, 0, 0]);
                        if l.live_mic {
                            crate::overlay::answer(crate::scene::window(),
                                "Проверьте конец фразы. Уже введённый текст сохранён.", None);
                        }
                        None
                    }
                } else if streamed {
                    let rest = prefix.advance(t, true);
                    (!rest.is_empty()).then_some((rest, end))
                } else if dictate {
                    let cleaned = prefix.strip_carryover(t);
                    if cleaned.is_empty() { None } else { gate.dictate_segment(cleaned, end) }
                } else {
                    gate.recognized(t.into(), end, true, false, false)
                };
                if let Some((text, at)) = reply {
                    last_emit = at;
                    let literal = streamed && crate::addressed::control(&text).is_none();
                    emit(generation, text, at, gate.onset, addressed, literal)
                }
                prefix = Prefix::after(if mismatch && !prefix.written.is_empty() { &prefix.written } else { t });
                if gate.pending_stop.is_none() {
                    gate.onset = None
                }
                gate.voiced = 0;
                pending = false;
                prompted = false;
                recovered = false;
                // Yield back to the audio loop after closing a segment so any next queued
                // TinyASR clause sees `ws.segment.begin(...)` on the incoming PCM frame.
                break;
            }
        }
        // A short noise pulse with no hypothesis must not prevent a later retry.
        if ws.cloud.is_none() && quiet >= 50 && !pending && ws.segment.shadow.is_none() && !ws.segment.local_open {
            gate.voiced = 0;
            gate.last_voice = None;
            if gate.pending_stop.is_none() { gate.onset = None; }
        }
        let idle = gate.voiced == 0 && !pending && flushing.is_none()
            && ws.segment.shadow.is_none() && (!ws.segment.draining || quiet >= 24);
        // Hand off before the ten-minute Live ceiling, only between utterances.
        if ws.cloud.is_some() && ws.opened.elapsed() >= Duration::from_secs(510) && quiet >= 24 && packet.is_empty() {
            renew = true;
        }
        if idle && renew {
            ws.retire();
            if ws.local.is_none() { ws.attach(open(None)?); }
            renew = false;
        }
        ws.reconnect(idle)?;
        if gate
            .pending_stop
            .as_ref()
            .is_some_and(|(_, end, _)| end.elapsed() > Duration::from_millis(1350))
            && let Some((t, at)) = gate.flush_prefix()
        {
            emit(generation, t, at, gate.onset, addressed, false)
        }
        if ws.eof && ws.cloud.is_none() && ws.segment.shadow.is_none() {
            if pending && !prefix.previous.trim().is_empty() && gate.voiced >= 2 && gate.onset.is_some() {
                let prev = prefix.previous.clone();
                if !rnnt_noise_hallucination(&prev, gate.voiced, peak, gate.vad.noise) {
                    let rest = if !prefix.written.is_empty() {
                        prefix.advance(&prev, true)
                    } else {
                        prev
                    };
                    if !rest.is_empty() {
                        let at = gate.last_voice.take().unwrap_or_else(Instant::now);
                        emit(generation, rest, at, gate.onset, addressed, !prefix.written.is_empty());
                    }
                }
            }
            if let Some((t, at)) = gate.flush_prefix() { emit(generation, t, at, gate.onset, addressed, false); }
            return Ok(());
        }
        if let Some(flush) = flushing {
            let clean_idle = !pending && ws.segment.shadow.is_none();
            if clean_idle && (gate.voiced == 0 || (ws.eof && ws.cloud.is_none())) {
                if let Some((t, at)) = gate.flush_prefix() {
                    emit(generation, t, at, gate.onset, addressed, false)
                }
                return Ok(());
            }
            // When speech was heard right before stop (gate.voiced > 0), give Google/TinyASR
            // enough time to deliver the closing short word instead of exiting at 350ms.
            let max_flush = if ws.cloud.is_some() { 1600 } else { 3200 };
            if flush.elapsed() >= Duration::from_millis(max_flush) {
                if clean_idle {
                    if let Some((t, at)) = gate.flush_prefix() { emit(generation, t, at, gate.onset, addressed, false) }
                    return Ok(());
                }
                return Err(if ws.cloud.is_some(){LOST}else{"TinyASR не завершил фразу. Проверьте текст."}.into());
            }
            thread::sleep(Duration::from_millis(8));
            continue;
        }
        let cut = l.cutoff.as_ref().and_then(|c| c.get());
        match rx.recv_timeout(Duration::from_millis(12)) {
            Ok((g, Some((at, mut pcm)))) if cut.is_none_or(|t| at <= *t) => {
                if l.cancel.load(Ordering::Acquire) {
                    return Ok(());
                }
                if g < generation {
                    continue;
                }
                if g > generation {
                    generation = g;
                    gate = Gate::new(addressed);
                    gate.hotkey = dictate;
                    packet.clear();
                    prefix = Prefix::default();
                    pending = false;
                    await_final = None;
                    prompted = false;
                    ws.segment.close();
                    ws.retire();
                }
                frames_seen = frames_seen.saturating_add(1);
                // Suppress the opening 100ms (5 frames) on live mic against mechanical
                // Ctrl+Win release clicks so hotkey tapping never triggers phantom typing.
                let click_guard = l.live_mic && frames_seen <= 5;
                let muted = click_guard || crate::feedback::suppress(at, remote, &pcm);
                if gate.voiced < 2 && gate.wake.is_some_and(|w| w.expired(at)) {
                    gate.wake = None;
                }
                let raw = rms(&pcm);
                envelope = raw.max(envelope * 0.94);
                // Never amplify dead silence/room floor by 8x before speech onset.
                if !muted && (gate.voiced > 0 || raw >= 25.) && envelope < 180. && gate.vad.noise < 18. {
                    let max = pcm.iter().map(|x| x.unsigned_abs()).max().unwrap_or(0);
                    let gain = (180. / envelope).min(8.).min(32000. / f32::from(max));
                    if gain > 1. {
                        for sample in &mut pcm {
                            *sample = (f32::from(*sample) * gain) as i16;
                        }
                    }
                }
                let speaking = !muted && gate.vad.voiced(&pcm, gate.voiced > 1);
                quiet = if speaking { 0 } else { quiet.saturating_add(1) };
                if speaking {
                    ws.segment.begin(ws.cloud.is_some());
                    if gate.onset.is_none() {
                        gate.onset = Some(speech_focus(dictate))
                    }
                    gate.voiced = gate.voiced.saturating_add(1);
                    gate.last_voice = Some(at);
                    prompted = false;
                    await_final=None;
                }
                // Noise estimation can rise during continuous speech. A falling
                // detector alone is not evidence of a pause. Require a quiet tail too.
                let level = rms(&pcm);
                if gate.voiced == 0 {
                    tail = 0;
                    peak = 0.;
                }
                peak = peak.max(level);
                tail = if !muted && level < (peak * 0.025).clamp(4., 55.) {
                    tail.saturating_add(1)
                } else {
                    0
                };
                let block = if muted { [0; 320] } else { resample(&pcm) };
                packet.extend(block.into_iter().flat_map(i16::to_le_bytes));
                if packet.len() >= 1280 {
                    ws.send(&mut packet)?;
                }
                // Google Hybrid VAD: in continuous dictation wait for a natural phrase pause
                // (680ms / quiet>=34) so brief 220ms Russian breaths don't chop monologues;
                // keep 220ms (quiet>=11) for snappy voice commands.
                let (min_quiet, min_pause_ms) = if dictate { (34, 680) } else { (11, 220) };
                if ws.cloud.is_some() && (dictate || ws.local.is_some())
                    && (tail >= min_quiet || quiet >= min_quiet)
                    && !prompted
                    && gate.voiced >= 5
                    && gate
                        .last_voice
                        .is_some_and(|end| at.saturating_duration_since(end) >= Duration::from_millis(min_pause_ms))
                {
                    ws.send(&mut packet)?;
                    if dictate { ws.end(false,false)?; }
                    await_final.get_or_insert_with(Instant::now);
                    prompted = true;
                }
            }
            Ok((g, None)) => {
                // Capture signaled a microphone pause/handoff. Reset state cleanly and wait
                // for the reopened device instead of failing the dictation session.
                if flushing.is_some() {
                    return Ok(());
                }
                generation = g.max(l.epoch.load(Ordering::Acquire));
                gate = Gate::new(addressed);
                gate.hotkey = dictate;
                tail = 0;
                peak = 0.;
                envelope = 0.;
                packet.clear();
                prefix = Prefix::default();
                quiet = 0;
                renew = false;
                pending = false;
                await_final = None;
                prompted = false;
                ws.segment.close();
                ws.retire();
                if ws.local.is_some() {
                    ws.local = tiny::Local::start().ok();
                    ws.eof = false;
                }
                continue;
            }
            Err(mpsc::RecvTimeoutError::Timeout) if cut.is_none_or(|t| t.elapsed() < Duration::from_millis(140)) => {
                continue;
            }
            _ => ending = true,
        }
        if ending {
            ws.send(&mut packet)?;
            ws.end(true,prompted)?;
            if gate.voiced > 0 || pending || ws.segment.shadow.is_some() { await_final.get_or_insert_with(Instant::now); }
            flushing = Some(Instant::now());
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn spoken_controls_do_not_leak_into_deltas() {
        let mut p = Prefix::default();
        for text in ["рака", "рака ма", "рака мака", "рака мака фо", "рака мака фо."]
        {
            assert_eq!(p.advance(text, false), "")
        }
        assert!(p.written.is_empty());
        assert_eq!(
            crate::addressed::control("ракамакафо"),
            Some(crate::addressed::Control::ToggleCommand)
        );
        // Mid-turn Undo after a sentence period must hold "Отмени" while streaming
        // and emit clean "Отмени фразу." at final so Control::Undo dispatches.
        let mut mid = Prefix::default();
        assert_eq!(mid.advance("Бабушка читает.", true), "Бабушка читает.");
        assert_eq!(mid.advance("Бабушка читает. Отмени фразу", false), "");
        let rest = mid.advance("Бабушка читает. Отмени фразу.", true);
        assert_eq!(rest, "Отмени фразу.");
        assert_eq!(crate::addressed::control(&rest), Some(crate::addressed::Control::Undo));
    }
    #[test]
    fn growing_prefix_is_append_only_and_never_reparsed() {
        let mut p = Prefix::default();
        assert_eq!(p.advance("Над лугом", false), "");
        assert_eq!(p.advance("Над лесом", false), "Над");
        assert_eq!(p.advance("Над лесом плывёт", false), "лесом");
        assert_eq!(p.advance("Над лесом плывёт туман", false), "плывёт");
        assert_eq!(p.advance("Над лесом плывёт туман", false), "");
        assert_eq!(p.advance("Над лесом плывёт туман.", true), "туман.");
        assert_eq!(p.advance("Над лесом плывёт туман.", true), "");
    }
    #[test]
    fn speculative_tail_cannot_retype_the_previous_final() {
        let mut p=Prefix::after("Мы вернулись на берег утром.");
        assert_eq!(p.advance("вернулись на",false),"");
        assert_eq!(p.advance("вернулись на берег. Когда",false),"");
        assert_eq!(p.advance("Когда будет поезд?",true),"Когда будет поезд?");
        let mut p=Prefix::after("Закрыли дело.");
        p.advance("Закрыли дело.",false);
        assert_eq!(p.advance("Закрыли дело.",true),"Закрыли дело.");
    }
    #[test]
    fn takeover_requires_exact_issued_words() {
        let p=Prefix{written:"До встречи".into(),..Prefix::default()};
        assert!(p.agrees("до встречи, завтра"));
        assert!(!p.agrees("до"));
        assert!(!p.agrees("до вечера"));
        assert!(!p.agrees("стоп управление"));
    }
    #[test]
    fn addressed_settings_wait_for_final() {
        let mut p = Prefix::default();
        for t in [
            "Компьютер, какой",
            "Компьютер, какой голос",
            "Компьютер, какой голос выбран?",
        ] {
            assert!(p.advance(t, false).is_empty());
        }
        assert!(p.written.is_empty());
    }

    #[test]
    fn google_wins_once_and_late_local_commit_is_drained() {
        let mut s = Segment::default();
        s.local("пишем раст", false, "");
        assert_eq!(s.take(true, false, false, false, true), None);
        let cloud = json!({"inputTranscription":{"text":"Пишем Rust."}});
        assert_eq!(s.google(&cloud), Some(("Пишем Rust.".into(), true)));
        s.close();
        s.begin(true);
        s.local("пишем раст", true, "");
        assert_eq!(s.take(false, false, false, false, true), None);
        assert!(!s.draining);
    }

    #[test]
    fn hot_first_phrase_and_google_returns_only_between_phrases() {
        let mut s = Segment::default();
        let mut retry = Retry::new(0);
        let now = Instant::now();
        s.local("первая фраза", true, "");
        assert_eq!(s.take(true, false, false, false, true), None);
        retry.fail(now, false);
        assert_eq!(s.take(false, false, false, false, true), Some(("первая фраза".into(), true)));
        s.close();
        let due = now + Duration::from_secs(15);
        assert!(!retry.due(due - Duration::from_millis(1)));
        assert!(retry.due(due));
        s.begin(true);
        s.local("вторая", true, "");
        assert_eq!(s.take(true, false, false, false, true), None);
        let cloud = json!({"inputTranscription":{"text":"Вторая фраза."}});
        assert_eq!(s.google(&cloud), Some(("Вторая фраза.".into(), true)));
        for seconds in [30, 60, 60] {
            retry.fail(now, false);
            assert_eq!(retry.at, Some(now + Duration::from_secs(seconds)));
        }
        retry.fail(now, true);
        assert!(!retry.due(now + Duration::from_secs(600)));
    }

    #[test]
    fn long_monologue_never_retires_live_google_on_early_tinyasr_final() {
        let mut s = Segment::default();
        let streamed = "Давай подходить из понимания достаточности и простоты";
        // TinyASR commits early at 5 words while Google is actively streaming words 6..8.
        s.local("давай подходить из понимания достаточности", true, streamed);
        // Even if expired is true mid-monologue, shadow must NOT usurp active Google streaming.
        assert_eq!(s.take(true, true, false, false, false), None);
        assert_eq!(s.owner, SegmentOwner::Google);
        // A newer TinyASR chunk replaces the stale earlier shadow instead of freezing.
        s.local("давай подходить из понимания достаточности и простоты кода", true, streamed);
        // Only explicit flush or actual cloud disconnect transfers to local.
        assert_eq!(
            s.take(false, false, false, false, false),
            Some(("давай подходить из понимания достаточности и простоты кода".into(), true))
        );
        // A shorter local chunk already covered by streamed Google text must not trigger mismatch warning.
        let p = Prefix { written: streamed.into(), ..Prefix::default() };
        assert!(p.covered("давай подходить из понимания достаточности"));
        assert!(!p.covered("совершенно другая фраза из пяти слов"));
    }

    #[test]
    fn local_control_is_immediate_and_late_google_cannot_toggle_twice() {
        use crate::addressed::{control, inline, Control};
        // Partial wake-word must not truncate a one-breath "Ракомакафо, открой браузер" command.
        let mut wake = Segment::default();
        wake.local("ракомакафо", false, "");
        assert_eq!(wake.take(true, false, false, false, true), None);
        wake.local("ракомакафо, открой браузер", true, "");
        let (full, complete) = wake.take(true, false, false, false, true).unwrap();
        assert!(complete && inline(&full).as_deref() == Some("открой браузер"));
        for (word, done, expected) in [
            ("ракомакафо", true, Control::ToggleCommand),
            ("стоп управление", false, Control::Stop),
            ("стоп диктовка", true, Control::Stop),
            ("стоп", true, Control::Stop),
        ] {
            let mut s = Segment::default();
            s.local("стоп", false, "");
            assert_eq!(s.take(true, false, false, false, true), None);
            s.local(word, done, "");
            let (cmd, final_) = s.take(true, false, false, false, true).unwrap();
            assert!(final_ && control(&cmd) == Some(expected));
            let late = json!({"inputTranscription":{"text":word}});
            assert_eq!(s.google(&late), None);
            s.close();
            assert_eq!(s.google(&late), None);
            s.local(word, true, "");
            assert_eq!(s.take(false, true, true, false, true), None);
        }
    }

    #[test]
    fn offline_never_starts_a_google_connection() {
        let mut link = Link::empty(4);
        for idle in [true, false, true] {
            link.reconnect(idle).unwrap();
            assert!(link.connecting.is_none() && link.cloud.is_none());
            link.retire();
        }
        link.segment.local("локально", true, "");
        assert_eq!(link.segment.take(false, false, false, false, true), Some(("локально".into(), true)));
    }

    #[test]
    fn revised_final_never_duplicates_inflected_word_and_fuzzy_recovers_closing_word() {
        // Reproduces live D1: "используй" emitted during streaming, revised to "используем" on final.
        let mut p = Prefix { written: "Привет, запиши заметку с 14 декабря используй".into(), ..Prefix::default() };
        let rest = p.advance("Привет, запиши заметку с 14 декабря используем матовую бронзу и сатин без глянцевого хрома.", true);
        assert_eq!(rest, "матовую бронзу и сатин без глянцевого хрома.");
        assert!(!rest.starts_with("используем"));

        // Reproduces live D2: mid-sentence cloud->local takeover with 1-char spelling diff before closing word.
        let p2 = Prefix { written: "Привет, запиши заметку с 14 декабря используй матовую бронзу и сатин без глянцевого".into(), ..Prefix::default() };
        assert!(!p2.agrees("Привет, запиши заметку: с 14 декабря используем матовую бронзу и сатин без глинцевого хрома."));
        assert_eq!(
            p2.fuzzy_tail("Привет, запиши заметку: с 14 декабря используем матовую бронзу и сатин без глинцевого хрома.").as_deref(),
            Some("хрома.")
        );
        // Unrelated sentence must still be rejected.
        assert_eq!(p2.fuzzy_tail("Совсем другой текст из пяти слов."), None);
    }

    #[test]
    fn timeout_takes_final_or_flushing_partial_and_preserves_written_words() {
        for done in [true, false] {
            let mut s = Segment::default();
            let mut p = Prefix { written: "Проверяем Rust".into(), ..Prefix::default() };
            s.local("ракомакафо", false, &p.written);
            assert_eq!(s.take(true, false, false, false, false), None);
            s.local("проверяем Rust, сегодня", done, &p.written);
            if !done {
                assert_eq!(s.take(true, true, false, false, false), None);
                assert_eq!(s.take(true, false, true, false, false), None);
            }
            // Only during explicit flush (or after real cloud drop) does expired shadow take over.
            let (text, complete) = s.take(true, true, true, false, false).unwrap();
            assert!(complete && p.agrees(&text));
            assert_eq!(p.advance(&text, true), "сегодня");
            assert_eq!(s.take(false, true, true, false, false), None);
        }
        let mut s = Segment::default();
        s.local("хвост", false, "");
        assert_eq!(s.take(false, false, true, false, true), None);
        // Local EOF immediately promotes a remaining short partial to final.
        assert_eq!(s.take(false, false, true, true, true), Some(("хвост".into(), true)));
    }

    #[test]
    fn closed_segment_never_poisons_draining_and_monologue_streams_past_revisions() {
        // D2 regression: an early partial arriving while owner==Closed & !draining must NOT poison draining.
        let mut s = Segment::default();
        s.begin(false);
        s.local("У причала", true, "");
        assert_eq!(s.take(false, false, false, false, true), Some(("У причала".into(), true)));
        s.close();
        assert!(!s.draining);
        s.local("уже", false, "");
        assert!(!s.draining, "closed segment must never poison draining on a new clause");
        s.begin(false);
        s.local("уже ждали школьники", true, "");
        assert_eq!(s.take(false, false, false, false, true), Some(("уже ждали школьники".into(), true)));

        // D3 regression: mid-monologue ё/е or inflected revision must NOT freeze streaming.
        let mut p = Prefix::default();
        p.advance("С высоты птичьего полёта", false);
        assert_eq!(p.advance("С высоты птичьего полёта открывается", false), "С высоты птичьего полёта");
        // Now Google revises "полёта" -> "полета" and "птичьего" -> "птичьих" while continuing.
        p.advance("С высоты птичьих полета открывается вид на море", false);
        let delta = p.advance("С высоты птичьих полета открывается вид на море и горы", false);
        assert!(!delta.is_empty(), "streaming must resume immediately after ё/е or inflection revision");
        assert!(!delta.contains("высоты"), "must never re-emit already written words: {delta}");

        // T2/T3 regressions: suffix-overlap closing word recovery + covered() never swallows new closing word + local hold=2.
        let p_end = Prefix { written: "Здесь гуляют соседи, а по утрам под окнами поют".into(), ..Prefix::default() };
        assert!(!p_end.covered("по утрам под окнами поют птицы."));
        assert_eq!(p_end.fuzzy_tail("по утрам под окнами поют птицы.").as_deref(), Some("птицы."));
        let mut p_loc = Prefix::default();
        assert_eq!(p_loc.advance_hold("приехали масть", false, 2), "");
        assert_eq!(p_loc.advance_hold("приехали мастера из", false, 2), "приехали");
    }
}
