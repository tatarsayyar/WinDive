//! A growing dictation prefix is literal. Only whole provider finals may control WinDive.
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
fn open() -> Result<Socket, String> {
    let keys = keys()?;
    let mut denied = false;
    for key in keys {
        if !key_pool::available(WS, &key, MODEL) {
            continue;
        }
        let result = connect(key.clone());
        key_pool::record(WS, &key, MODEL, result.as_ref().err().map(String::as_str));
        match result {
            Err(e) if e.contains("401") || e.contains("403") => denied = true,
            Err(e) if key_pool::is_quota_error(&e) => {
                return Err("Лимит речи Google. Проверьте квоту в AI Studio.".into());
            }
            other => return other,
        }
    }
    Err(if denied {
        "Google отклонил ключ. Проверьте доступ в AI Studio."
    } else {
        "Для речи нужен доступный ключ Google API."
    }
    .into())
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
        return Ok(key_pool::split_keys(k));
    }
    settings::require_speech()?;
    Ok(key_pool::split_keys(&settings::for_endpoint(settings::GOOGLE).key))
}
fn connect(key: String) -> Result<Socket, String> {
    let ws = Socket::connect(&Slot {
        key,
        protocol: "google-live".into(),
        url: WS.into(),
        model: MODEL.into(),
    })?;
    ws.send(json!({"setup":{"model":format!("models/{MODEL}"),"generationConfig":{"responseModalities":["TEXT"]},"inputAudioTranscription":{"languageCodes":["ru-RU"],"customVocabulary":[settings::audio().control_word_display()]}}}))?;
    let reply = ws.recv(Duration::from_secs(6)).map_err(|_| LOST)??;
    if !reply["setupComplete"].is_object() {
        return Err(LOST.into());
    }
    Ok(ws)
}
enum Engine { Cloud(Socket), Local(tiny::Local) }
struct Link {
    engine: Engine,
    reserve: bool,
    // Keep only the current unfinished segment with a short pre-roll.
    saved: Vec<u8>,
    overflow: bool,
    issued: bool,
    aligning: bool,
}
impl Link {
    fn new() -> Result<Self,String> {
        let reserve=tiny::ready();
        // Do not stall the first utterance on a slow connect. No PCM is sent
        // until we own this socket, so a late connection cannot duplicate input.
        let service=if reserve {
            let (tx,rx)=mpsc::sync_channel(1);
            let _=thread::Builder::new().name("Speech connect".into()).spawn(move||{let _=tx.send(open());});
            rx.recv_timeout(Duration::from_millis(1800)).unwrap_or_else(|_|Err(LOST.into()))
        }else{open()};
        let engine=match service {
            Ok(ws)=>Engine::Cloud(ws),
            Err(_) if reserve=>Engine::Local(tiny::Local::start()?),
            Err(e)=>return Err(e),
        };
        Ok(Self{engine,reserve,saved:Vec::new(),overflow:false,issued:false,aligning:false})
    }
    fn cloud(&self)->bool{ matches!(self.engine,Engine::Cloud(_)) }
    fn commit(&mut self){
        self.saved.clear();
        self.issued=false;
        self.overflow=false;
    }
    fn switch(&mut self, error:String, finishing:bool)->Result<(),String>{
        if !self.reserve || !self.cloud(){return Err(error)}
        if self.overflow {
            return Err("Связь прервалась после начала ввода. Проверьте текст и повторите только недостающее.".into());
        }
        let mut local=tiny::Local::start()?;
        if !self.saved.is_empty(){local.send(&self.saved)?}
        if finishing {local.finish()}
        self.engine=Engine::Local(local);
        self.aligning=self.issued;
        self.commit();
        crate::health(format_args!("asr_local_handoff=1"));
        Ok(())
    }
    fn send(&mut self, packet:&mut Vec<u8>, speaking:bool)->Result<(),String>{
        if packet.is_empty(){return Ok(())}
        let result=match &mut self.engine {
            Engine::Local(local)=>local.send(packet),
            Engine::Cloud(ws)=>{
                if self.reserve && !self.overflow {
                    if !speaking && self.saved.len()>=12800 {self.saved.drain(..self.saved.len()-11520);}
                    if self.saved.len()+packet.len()<=16*32000 {self.saved.extend_from_slice(packet)}
                    else {self.overflow=true;self.saved.clear();}
                }
                ws.send(json!({"realtimeInput":{"audio":{"mimeType":"audio/pcm;rate=16000","data":BASE64.encode(&packet)}}}))
            }
        };
        packet.clear();
        result.or_else(|e|self.switch(e,false))
    }
    fn end(&mut self, final_stop:bool, prompted:bool)->Result<(),String>{
        match &mut self.engine {
            Engine::Local(local)=>if final_stop{local.finish()},
            Engine::Cloud(ws) if !prompted=>return ws.send(json!({"realtimeInput":{"audioStreamEnd":true}}))
                .or_else(|e|self.switch(e,final_stop)),
            _=>{}
        }
        Ok(())
    }
    fn poll(&mut self)->Result<Option<serde_json::Value>,String>{
        match &mut self.engine {
            Engine::Local(local)=>local.poll(),
            Engine::Cloud(ws)=>match ws.recv(Duration::ZERO) {
                Ok(Ok(v)) if v.get("error").is_none()=>Ok(Some(v)),
                Ok(Err(e)) if key_pool::is_quota_error(&e)=>Err("Лимит речи Google. Проверьте квоту в AI Studio.".into()),
                Err(mpsc::RecvTimeoutError::Timeout)=>Ok(None),
                _=>Err(LOST.into()),
            }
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
    fn word(s:&str)->String{s.trim_matches(|c:char|!c.is_alphanumeric()).to_lowercase()}
    // A decoder switch must never blindly append or replay an already typed prefix.
    fn agrees(&self,text:&str)->bool {
        let mut words=text.split_whitespace();
        self.written.split_whitespace().all(|word|words.next().is_some_and(|w|Self::word(w)==Self::word(word)))
    }
    fn advance(&mut self, text: &str, done: bool) -> String {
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
            // The inflection of a word can still change as its neighbour
            // arrives. Keep an extra word of context after the first packet.
            common.min(words.len().saturating_sub(if self.written.is_empty() { 1 } else { 2 }))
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
        // Realign around the last stable words if the final revised earlier
        // punctuation, case, or the number of words (dates and numerals).
        if pos > 0 {
            let anchor = self.written.split_whitespace().rev().take(3).collect::<Vec<_>>();
            let at = (pos.saturating_sub(3)..=words.len().min(pos + 3))
                .filter(|&j| j >= anchor.len() && anchor.iter().zip(words[..j].iter().rev()).all(|(a, b)| Self::word(a)==Self::word(b)))
                .min_by_key(|j| j.abs_diff(pos));
            if let Some(j) = at {
                pos = j
            } else if !done {
                return String::new();
            }
        }
        if n <= pos {
            return String::new();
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
    let mut opened = Instant::now();
    let generation = l.epoch.load(Ordering::Acquire);
    crate::health(format_args!("asr_open_ms={} local={}", start.elapsed().as_millis(), !ws.cloud()));
    let remote = session_rdp();
    let mode = || (l.dictate.load(Ordering::Acquire), l.wake.load(Ordering::Acquire));
    let (mut dictate, mut addressed) = mode();
    let mut gate = Gate::new(addressed);
    gate.hotkey = dictate;
    let mut packet = Vec::with_capacity(1280);
    let mut flushing = None::<Instant>;
    let mut pending = false;
    let mut last = Instant::now();
    let mut prompted = false;
    let mut tail = 0u32;
    let mut peak = 0f32;
    let mut ending = false;
    let mut prefix = Prefix::default();
    let mut last_emit = start;
    let mut renew = false;
    let mut recovered = false;
    let mut await_final=None::<Instant>;
    let mut quiet = 0u32;
    // Recover very low digital levels before both endpoint detection and
    // transmission. A loud frame reduces gain immediately, even mid-word.
    let mut envelope = 0.0_f32;
    loop {
        if l.cancel.load(Ordering::Acquire) {
            return Ok(());
        }
        if l.epoch.load(Ordering::Acquire) != generation {
            return Err(LOST.into());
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
            if ws.cloud(){
                drop(ws);
                ws = Link::new()?;
            }else{
                // A mode toggle is not permission to retry a failed cloud route.
                let Engine::Local(local)=ws.engine else{unreachable!()};
                drop(local);
                ws.engine=Engine::Local(tiny::Local::start()?);
                ws.commit();
                ws.aligning=false;
            }
            opened = Instant::now();
            crate::health(format_args!("asr_mode_ready_ms={}", start.elapsed().as_millis()));
        }
        #[cfg(feature="desktop-lab")]
        if l.mic.is_none() && ws.cloud() && std::env::var_os("WINDIVE_LAB_DROP").is_some()
            && std::env::args_os().nth(1).is_some_and(|s|s=="--test-google-wav") && ws.issued {
            ws.switch(LOST.into(),false)?;
        }
        loop {
            let v = match ws.poll() {
                Ok(Some(v)) if v.is_null()=>{
                    if let Some((t,at))=gate.flush_prefix(){emit(generation,t,at,gate.onset,addressed,false)}
                    return Ok(())
                }
                Ok(Some(v)) => v,
                Ok(None)=>break,
                Err(_) if ws.cloud() && !ws.reserve && !recovered && !pending && gate.voiced==0 && flushing.is_none()=>{
                    renew=true;recovered=true;break
                }
                Err(e)=>{
                    ws.switch(e,flushing.is_some())?;
                    renew=false;
                    break
                }
            };
            if v.get("goAway").is_some() {renew=true}
            let c = &v["serverContent"];
            if let Some(t) = v.get("partial").unwrap_or(&c["interimInputTranscription"]["text"])
                .as_str()
                .filter(|t| meaningful(t))
            {
                if ws.aligning {
                    if !prefix.agrees(t){continue}
                    prefix.previous.clear();
                    ws.aligning=false;
                }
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
                    let delta = prefix.advance(t.trim(), false);
                    // A stale cloud window can persist until the next final.
                    // Before any insertion, re-decode only the new audio instead.
                    if prefix.wait_final && ws.cloud() && ws.reserve && !ws.issued && !ws.overflow {
                        ws.switch(LOST.into(),false)?;
                        prefix=Prefix::default();
                        renew=false;
                        break;
                    }
                    if !delta.is_empty() {
                        ws.issued=true;

                        last_emit = Instant::now();
                        crate::health(format_args!("dictation_delta_ms={}", start.elapsed().as_millis()));
                        emit(generation, delta, last_emit, gate.onset, addressed, true);
                    }
                }
            }
            if let Some(t) = v.get("final").unwrap_or(&c["inputTranscription"]["text"])
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !can_flush(&l.cancel, &l.epoch, generation) {
                    return Ok(());
                }
                if mode() != (dictate, addressed) {
                    break;
                }
                if t.len() > 32768 {
                    return Err("Слишком длинная фраза.".into());
                }
                if ws.aligning && !prefix.agrees(t){
                    return Err("Распознавание изменилось. Проверьте последнюю фразу, уже введённый текст сохранён.".into())
                }
                ws.aligning=false;
                ws.commit();
                await_final=None;
                last = Instant::now();
                // A server final closes this segment even if the RDP noise floor
                // never crosses local silence. Do not concatenate the next command.
                let end = gate.last_voice.take().filter(|t| *t > last_emit).unwrap_or(last);
                let streamed = !prefix.written.is_empty();
                crate::health(format_args!(
                    "asr_final_ms={} streamed={streamed}",
                    start.elapsed().as_millis()
                ));
                let reply = if streamed {
                    let rest = prefix.advance(t, true);
                    (!rest.is_empty()).then_some((rest, end))
                } else if dictate {
                    gate.dictate_segment(t.into(), end)
                } else {
                    gate.recognized(t.into(), end, true, false, false)
                };
                if let Some((text, at)) = reply {
                    last_emit = at;
                    emit(generation, text, at, gate.onset, addressed, streamed)
                }
                prefix = Prefix::after(t);
                if gate.pending_stop.is_none() {
                    gate.onset = None
                }
                gate.voiced = 0;
                pending = false;
                prompted = false;
                recovered = false;
            }
        }
        // Live transcription has a ten-minute connection ceiling. Hand off
        // in a quiet gap. Queued PCM is sent only once to the successor.
        if ws.cloud() && opened.elapsed() >= Duration::from_secs(510) && quiet >= 24 && packet.is_empty() {
            renew = true
        }
        if ws.cloud() && renew && gate.voiced == 0 && !pending && flushing.is_none() {
            drop(ws);
            ws = Link::new()?;
            #[cfg(feature = "desktop-lab")]
            if l.mic.is_none() {
                println!("renew_ms={}", start.elapsed().as_millis());
            }
            opened = Instant::now();
            renew = false;
        }
        if gate
            .pending_stop
            .as_ref()
            .is_some_and(|(_, end, _)| end.elapsed() > Duration::from_millis(1350))
            && let Some((t, at)) = gate.flush_prefix()
        {
            emit(generation, t, at, gate.onset, addressed, false)
        }
        if ws.cloud() && ws.reserve && !ws.issued && !ws.overflow && await_final.is_some_and(|at|at.elapsed()>Duration::from_millis(1600)){
            ws.switch(LOST.into(),flushing.is_some())?;
            if flushing.is_some(){flushing=Some(Instant::now())}
        }
        if let Some(flush) = flushing {
            if flush.elapsed() >= Duration::from_millis(if ws.cloud(){2400}else{6000}) {
                return Err(if ws.cloud(){LOST}else{"TinyASR не завершил фразу. Проверьте текст."}.into());
            }
            if ws.cloud() && !pending
                && gate.voiced < 2
                && flush.elapsed() >= Duration::from_millis(450)
                && last.elapsed() > Duration::from_millis(180)
            {
                if let Some((t, at)) = gate.flush_prefix() {
                    emit(generation, t, at, gate.onset, addressed, false)
                }
                return Ok(());
            }
            thread::sleep(Duration::from_millis(8));
            continue;
        }
        let cut = l.cutoff.as_ref().and_then(|c| c.get());
        match rx.recv_timeout(Duration::from_millis(12)) {
            Ok((g, Some((at, mut pcm)))) if cut.is_none_or(|t| at <= *t) => {
                if g != generation || l.cancel.load(Ordering::Acquire) {
                    return Ok(());
                }
                let muted = crate::feedback::suppress(at, remote, &pcm);
                if gate.voiced < 2 && gate.wake.is_some_and(|w| w.expired(at)) {
                    gate.wake = None;
                }
                let raw = rms(&pcm);
                envelope = raw.max(envelope * 0.94);
                if !muted && raw > 0. && envelope < 180. && gate.vad.noise < 18. {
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
                    ws.send(&mut packet,gate.voiced>0 || pending)?;
                }
                // Google Hybrid VAD: preserve server onset and only accelerate an
                // established phrase. Never replay audio.
                if ws.cloud() && dictate
                    && tail >= 13
                    && !prompted
                    && gate.voiced >= 6
                    && gate
                        .last_voice
                        .is_some_and(|end| at.saturating_duration_since(end) >= Duration::from_millis(280))
                {
                    ws.send(&mut packet,gate.voiced>0 || pending)?;
                    ws.end(false,false)?;
                    await_final=Some(Instant::now());
                    prompted = true;
                }
            }
            Ok((_, None)) => return Err(LOST.into()),
            Err(mpsc::RecvTimeoutError::Timeout) if cut.is_none_or(|t| t.elapsed() < Duration::from_millis(140)) => {
                continue;
            }
            _ => ending = true,
        }
        if ending {
            ws.send(&mut packet,gate.voiced>0 || pending)?;
            ws.end(true,prompted)?;
            if gate.voiced>=6 || pending {await_final.get_or_insert_with(Instant::now);}
            flushing = Some(Instant::now());
        }
    }
}
#[cfg(feature = "desktop-lab")]
pub(crate) fn bench(paths: &[std::ffi::OsString]) -> Result<(), String> {
    let (tx, frames) = mpsc::sync_channel(1000);
    let (events, _) = mpsc::channel();
    let l = Listening {
        mic: None,
        cutoff: None,
        dictate: Arc::new(true.into()),
        wake: Arc::new(false.into()),
        cancel: Arc::new(false.into()),
        events,
        epoch: Arc::new(0.into()),
        playback: None,
    };
    let files = paths.to_vec();
    let number = Arc::new(AtomicU64::new(0));
    let id = number.clone();
    let begin = Instant::now();
    let input = thread::spawn(move || -> Result<(), String> {
        for (i, file) in files.iter().enumerate() {
            let data = std::fs::read(file).map_err(|_| "wav")?;
            let (rate, raw) = wave(&data)?;
            if rate != RATE {
                return Err("rate".into());
            }
            id.store(i as u64 + 1, Ordering::Release);
            let start = Instant::now();
            let pad = if i + 1 == files.len() { 0 } else { 75 };
            for (j, row) in raw
                .chunks(2 * FRAME)
                .chain(std::iter::repeat_n(&[][..], pad))
                .enumerate()
            {
                let mut pcm = [0; FRAME];
                for (v, x) in pcm.iter_mut().zip(row.chunks_exact(2)) {
                    *v = i16::from_le_bytes([x[0], x[1]]);
                }
                let at = start + Duration::from_millis((j + 1) as u64 * 20);
                thread::sleep(at.saturating_duration_since(Instant::now()));
                tx.send((0, Some((at, pcm)))).map_err(|_| "capture")?;
            }
        }
        Ok(())
    });
    let r = stream(&l, &frames, |_, text, at, _, _, literal| {
        println!(
            "{}",
            json!({"literal":literal,"file":number.load(Ordering::Acquire),"text":text,"elapsed_ms":at.elapsed().as_millis(),"at":begin.elapsed().as_millis()})
        )
    });
    drop(frames);
    let sent = input.join().map_err(|_| "input")?;
    r.and(sent)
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
    }
    #[test]
    fn growing_prefix_is_append_only_and_never_reparsed() {
        let mut p = Prefix::default();
        assert_eq!(p.advance("Над лугом", false), "");
        assert_eq!(p.advance("Над лесом", false), "Над");
        assert_eq!(p.advance("Над лесом плывёт", false), "");
        assert_eq!(p.advance("Над лесом плывёт туман", false), "лесом");
        assert_eq!(p.advance("Над лесом плывёт туман", false), "");
        assert_eq!(p.advance("Над лесом плывёт туман.", true), "плывёт туман.");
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
}
