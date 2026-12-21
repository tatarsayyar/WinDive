//! Russian speech input. No microphone access from the WAV test path.
mod capture;
pub(super) use capture::{session_rdp, microphones};
mod vosk;
// Only a pulse crosses the audio boundary, never an unfinished transcript.
pub(crate) static PARTIAL:AtomicU64=AtomicU64::new(0);
pub(crate) fn meaningful(text:&str)->bool {
    text.split(|c:char|!c.is_alphanumeric()).any(|w|{
        let mut chars=w.chars();
        let Some(first)=chars.next() else {return false};
        w.chars().count()>=3 && chars.any(|c|c!=first) && !matches!(w,"компьютер"|"это"|"ээм"|"umm"|"uhm"|"the"|"computer")
    })
}
#[test]
fn speech_pulse_excludes_noise(){
    assert!(!meaningful("  э-э ммм компьютер "));
    assert!(meaningful("открой") && meaningful("find the"));
}
use super::giga::Giga;
use std::{
    collections::VecDeque,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use vosk::Model;

// The owner's thread keeps only verified weights between sessions. Decoders
// borrow them and are never sent across threads or shared by two captures.
enum Weights {
    Vosk(Model),
    Giga(Box<Giga>),
}
impl Weights {
    fn open(pack: &Path) -> Result<Self, String> {
        if pack.join("network/streaming.json").is_file() {
            Ok(Self::Giga(Box::new(Giga::new(pack)?)))
        } else {
            Ok(Self::Vosk(Model::open(pack)?))
        }
    }
    // ONNX allocates and pages in weights lazily. Prime a newly loaded
    // decoder once, before opening the capture lease or accepting a WAV.
    // Discard the dry run including CTC history; never publish its output.
    fn prepared(pack: &Path,dictate:bool) -> Result<Self, String> {
        let mut weights = if dictate && pack.join("dictation").is_dir(){
            Self::Giga(Box::new(Giga::profile(pack,true)?))
        }else{Self::open(pack)?};
        if let Self::Giga(g) = &mut weights {
            // A single full streaming step primes all sessions. Finalizing
            // silence would add two unused, padded inference calls here.
            g.prime()?;
        }
        Ok(weights)
    }
    fn decoder(&mut self, rate: u32) -> Result<Decoder<'_>, String> {
        match self {
            Self::Giga(g) => Ok(Decoder::Giga(g.as_mut())),
            Self::Vosk(m) => Ok(Decoder::Vosk(m.decoder(rate)?)),
        }
    }
}
enum Decoder<'a> {
    Vosk(vosk::Decoder<'a>),
    Giga(&'a mut Giga),
}

// Both paths receive complete 20 ms blocks; each block is exactly 320 samples
// at the native GigaAM input rate. Area averaging also suppresses high frequencies.
pub(crate) fn resample(pcm: &[i16]) -> [i16; 320] {
    let mut output = [0; 320];
    let n = pcm.len();
    for (i, sample) in output.iter_mut().enumerate() {
        let a = i * n;
        let b = a + n;
        let mut sum = 0;
        for (j, &source) in pcm.iter().enumerate().take(b.div_ceil(320)).skip(a / 320) {
            let weight = ((j + 1) * 320).min(b) - (j * 320).max(a);
            sum += i32::from(source) * weight as i32;
        }
        *sample = (sum / n as i32) as i16;
    }
    output
}
impl Decoder<'_> {
    fn accept(&mut self, pcm: &[i16]) -> Result<(), String> {
        match self {
            Self::Vosk(rec) => rec.accept(pcm),
            Self::Giga(rec) if pcm.len() == 320 => rec.accept(pcm),
            Self::Giga(rec) => rec.accept(&resample(pcm)),
        }
    }
    fn finish(&mut self) -> Result<String, String> {
        match self {
            Self::Vosk(rec) => rec.finish(),
            Self::Giga(rec) => rec.finish(),
        }
    }
    fn reset(&mut self) -> Result<(), String> {
        match self {
            Self::Vosk(rec) => rec.reset(RATE)?,
            Self::Giga(rec) => rec.reset(),
        }
        Ok(())
    }
}

const RATE: u32 = 24_000;
const FRAME: usize = RATE as usize / 50; // 20 ms
const END_FRAMES: u32 = 12;
const DRAIN_QUIET: u32 = 10;
const DICTATION_END: u32 = 18;
#[test]
fn quiet_tail_overlaps_the_pause_guard() {
    assert!(DRAIN_QUIET * 20 >= 200);
    assert!(DICTATION_END > 17 && DICTATION_END * 20 <= 380);
}
// Prevent continuous background noise from holding GigaAM open indefinitely.
const MAX_UTTERANCE_FRAMES: u32 = 750; // 15 s at 20 ms/frame

// A wake name and a very short stop can be split by endpointing. Retain
// at most three seconds locally and only until the next segment or expiry.
// The extra decode is allowed to stop the session, never to issue input.
const MAX_STOP_AUDIO: usize = 3 * RATE as usize;
#[derive(Default)]
struct StopAudio {
    pcm: Vec<i16>,
    overflow: bool,
}
impl StopAudio {
    fn push(&mut self, frame: &[i16]) {
        if !self.overflow && self.pcm.len().saturating_add(frame.len()) <= MAX_STOP_AUDIO {
            self.pcm.extend_from_slice(frame);
        } else if !self.overflow {
            self.clear();
            self.overflow = true;
        }
    }
    fn clear(&mut self) {
        self.pcm.fill(0);
        self.pcm.clear();
        self.overflow = false;
    }
    // GigaAM sometimes normalizes the final syllable to a number. Only
    // re-evaluate an explicit name + isolated ambiguous word. Changing
    // cadence on the full clip preserves context; a bare number cannot stop
    // Live without a separate, explicit transcription of the full request.
    fn retry_cadence(&self, decoder: &mut Decoder<'_>, end: Instant) -> Result<bool, String> {
        if self.overflow || self.pcm.is_empty() || !matches!(decoder, Decoder::Giga(_)) {
            return Ok(false);
        }
        for speed in [105, 125] {
            if end.elapsed() >= Duration::from_millis(720) {
                break;
            }
            decoder.reset()?;
            let mut block = [0i16; FRAME];
            let speech = self.pcm.len().saturating_sub(END_FRAMES as usize * FRAME);
            let frames = (speech * 100).div_ceil(FRAME * speed);
            for i in 0..frames {
                for (j, out) in block.iter_mut().enumerate() {
                    let pos = (i * FRAME + j) * speed;
                    let k = pos / 100;
                    let rem = (pos % 100) as i32;
                    let a = i32::from(self.pcm[k]);
                    let b = i32::from(self.pcm[k + 1]);
                    *out = ((a * (100 - rem) + b * rem) / 100) as i16;
                }
                decoder.accept(&block)?;
            }
            block.fill(0);
            for _ in 0..END_FRAMES {
                decoder.accept(&block)?;
            }
            let check = decoder.finish()?;
            if super::addressed::stop_request(&check) {
                return Ok(true);
            }
        }
        Ok(false)
    }
    fn retry(&self, decoder: &mut Decoder<'_>) -> Result<bool, String> {
        if self.pcm.is_empty() || self.overflow || !matches!(decoder, Decoder::Giga(_)) {
            return Ok(false);
        }
        decoder.reset()?;
        for f in self.pcm.chunks_exact(FRAME) {
            decoder.accept(f)?;
        }
        let combined = decoder.finish()?;
        Ok(super::addressed::stop_request(&combined))
    }
}
impl Drop for StopAudio {
    fn drop(&mut self) {
        self.clear();
    }
}

#[derive(Default)]
struct Gate {
    hotkey: bool,
    stop_audio: StopAudio,
    addressed: bool,
    wake: Option<super::addressed::Wake>,
    onset: Option<super::addressed::Focus>,
    frames: u32,
    peak_rms: u32,
    voiced_frames: u32,
    pre: VecDeque<Vec<i16>>,
    voiced: u32,
    quiet: u32,
    noise: f32,
    levels: VecDeque<f32>,
    last_voice: Option<Instant>,
}
impl Gate {
    fn new(addressed: bool) -> Self {
        Self {
            addressed,
            ..Default::default()
        }
    }
    // Estimate the low end of the last 800 ms without training on loud
    // syllables. A steady background can start while the gate is open.
    fn talking(&mut self, level: f32) -> bool {
        if self.levels.len() == 40 {
            self.levels.pop_front();
        }
        self.levels.push_back(level);
        let mut sorted = [0.0f32; 40];
        let n = self.levels.len();
        sorted[..n].copy_from_slice(self.levels.make_contiguous());
        sorted[..n].sort_unstable_by(f32::total_cmp);
        let low = sorted[n / 8];
        let active = self.voiced >= 2;
        // Adapt during speech only when the bottom of the distribution
        // is stable. Lower the threshold promptly when the room goes quiet.
        if low < self.noise {
            self.noise += 0.3 * (low - self.noise);
        } else if n >= 5 && sorted[n / 2] <= low * 1.45 + 12.0 {
            self.noise += 0.5 * (low - self.noise);
        } else if !active && level <= 140.0 {
            self.noise += 0.08 * (low - self.noise);
        }
        let threshold = if active {
            (self.noise * 1.65).clamp(75., 1400.)
        } else {
            (self.noise * 2.35).clamp(105., 1800.)
        };
        // A fixed ceiling alone keeps the decoder running forever on a
        // steady high-gain RDP input. Above the ceiling require a small rise
        // over the measured floor, still allowing speech over a loud fan.
        level > threshold.max(self.noise * if active { 1.18 } else { 1.30 })
    }

    // Keep short leading consonants and require a complete utterance before dispatch.
    fn feed(
        &mut self,
        decoder: &mut Decoder<'_>,
        frame: &[i16],
        at: Instant,
    ) -> Result<Option<(String, Instant)>, String> {
        let level = (frame.iter().map(|&x| f32::from(x).powi(2)).sum::<f32>() / frame.len() as f32).sqrt();
        let talking = self.talking(level);
        self.frames += 1;
        self.peak_rms = self.peak_rms.max(level as u32);
        self.voiced_frames += u32::from(talking);
        if self.frames == 50 {
            super::health(format_args!(
                "pcm peak_rms={} noise={} voiced_frames={}",
                self.peak_rms, self.noise as u32, self.voiced_frames
            ));
            self.frames = 0;
            self.voiced_frames = 0;
            self.peak_rms = 0;
        }
        if talking {
            self.last_voice = Some(at);
        }
        let joint = self.addressed && matches!(decoder, Decoder::Giga(_));
        if self.voiced < 2 && self.wake.is_some_and(|w| w.expired(at)) {
            self.wake = None;
            self.stop_audio.clear();
        }
        if joint && (self.voiced >= 2 || self.wake.is_some()) {
            self.stop_audio.push(frame);
        }
        if self.voiced < 2 {
            // Dictation tolerates a longer onset history than interactive commands.
            // Preserve the first consonant when the VAD waits for two voiced frames.
            let history=if matches!(decoder,Decoder::Giga(g) if g.dictation){24}else{10};
            if self.pre.len() >= history {
                self.pre.pop_front();
            }
            self.pre.push_back(frame.to_vec());
            if !talking {
                self.voiced = 0;
                return Ok(None);
            }
            if self.voiced == 0 {
                // Snapshot on speech onset, before the silence timer and ASR.
                // No desktop contents are queried. Capture stays on its own thread.
                self.onset = Some(speech_focus(self.hotkey));
            }
            self.voiced += 1;
            if self.voiced < 2 {
                return Ok(None);
            }
            for data in self.pre.drain(..) {
                if joint && self.wake.is_none() {
                    self.stop_audio.push(&data);
                }
                decoder.accept(&data)?;
            }
        } else {
            // A 240 ms pause split ordinary dictation. Decode the acoustic
            // tail at 200 ms, then keep intervening frames until speech resumes.
            // The final 160 ms cost no extra encoder calls for trailing silence.
            let defer = !talking && self.quiet >= DRAIN_QUIET
                && matches!(decoder,Decoder::Giga(g) if g.dictation);
            if defer {
                self.pre.push_back(frame.to_vec());
            } else {
                for pending in self.pre.drain(..) { decoder.accept(&pending)?; }
                decoder.accept(frame)?;
            }
            if talking {
                self.quiet = 0;
                self.voiced = self.voiced.saturating_add(1);
            } else {
                self.quiet += 1;
            }
        }
        let end_frames = if let Decoder::Giga(g) = decoder && g.dictation {
            if self.quiet == DRAIN_QUIET { g.drain_quiet()?; }
            DICTATION_END
        } else { END_FRAMES };
        if self.quiet < end_frames && self.voiced < MAX_UTTERANCE_FRAMES {
            return Ok(None);
        }
        let keep = self.voiced >= 5;
        let short_reply = self.voiced <= 60 && joint && self.wake.is_some_and(|w| w.current(self.onset));
        let end = self.last_voice.take().unwrap_or(at);
        let quiet_ms = self.quiet.saturating_mul(20);
        self.pre.clear();
        self.voiced = 0;
        self.quiet = 0;
        // Do not flush an extra neural inference for an impulse that the
        // minimum utterance rule would unconditionally discard.
        if !keep && !short_reply && !matches!(decoder, Decoder::Vosk(_)) {
            self.wake = None;
            self.stop_audio.clear();
            decoder.reset()?;
            return Ok(None);
        }
        // The streaming CTC decoder flushes its own last partial frame.
        // Padding it to 400 ms can force an extra 160 ms encoder run.
        if matches!(decoder, Decoder::Vosk(_)) {
            let silence = vec![0i16; frame.len()];
            for _ in END_FRAMES..20 {
                decoder.accept(&silence)?;
            }
        }
        let text = match decoder {
            Decoder::Giga(g) if g.dictation => g.finish_after_quiet(quiet_ms)?,
            _ => decoder.finish()?,
        };
        super::health(format_args!("segment kept={keep} empty={}", text.is_empty()));
        let wake = self.wake.take();
        if keep && self.addressed && super::addressed::name_only(&text) {
            if wake.is_some() {
                self.stop_audio.clear();
            }
            self.wake = self.onset.map(|focus| super::addressed::Wake::new(end, focus));
            // Keep up to 200 ms of low-energy consonants around the split
            // for the immediate next pass. VAD already counted these frames.
            for f in self.stop_audio.pcm.chunks_exact(FRAME).rev().take(10) {
                self.pre.push_front(f.to_vec());
            }
            super::health(format_args!("wake_only"));
            return Ok(None);
        }
        if keep
            && joint
            && wake.is_none()
            && super::addressed::needs_stop_check(&text)
            && self.stop_audio.retry_cadence(decoder, end)?
        {
            self.stop_audio.clear();
            super::health(format_args!("stop_confirmed full_phrase"));
            return Ok(Some(("Компьютер, стоп".into(), end)));
        }
        if short_reply && wake.is_some_and(|w| w.current(self.onset)) {
            let direct = super::addressed::stop_word(&text) || super::addressed::stop_request(&text);
            // Do not let a second interpretation replace a valid action.
            let task = super::drive::spoken(&text);
            let uncertain = task.split_whitespace().count() <= 2
                && super::drive::local(&task).is_none()
                && !super::drive::partial(&task)
                && super::drive::note_request(&task).is_none();
            let recovered = !direct && uncertain && self.stop_audio.retry(decoder)?;
            if direct || recovered {
                self.stop_audio.clear();
                super::health(format_args!("split_stop recovered={recovered}"));
                return Ok(Some(("Компьютер, стоп".into(), end)));
            }
        }
        self.stop_audio.clear();
        if !keep || text.is_empty() {
            return Ok(None);
        }
        if wake.is_some_and(|name| name.current(self.onset)) && super::addressed::addressed(&text).is_none() {
            return Ok(Some((format!("Компьютер, {text}"), end)));
        }
        Ok(Some((text, end)))
    }
}

// Keep speech models loaded across idle gaps so ONNX Runtime is not repeatedly
// unloaded and reloaded (avoiding repeated commit spikes and RADAR_PRE_LEAK_64).
const MODEL_IDLE: Duration = Duration::from_secs(1800);
const NO_WORKER: &str = "Модуль речи завершил работу. Снова включите голосовое управление.";
/// Guard the small gap between transcription and actual input. The capture
/// generation changes immediately, before the asynchronous pause is delivered.
pub(super) struct Origin {
    pub(super) hotkey: bool,
    // Held through dispatch, not for the lifetime of the editor binding.
    pub(super) delivery: Option<Arc<()>>,
    focus: super::addressed::Focus,
    epoch: Arc<AtomicU64>,
    generation: u64,
}
pub(super) fn track_for_check(done: &AtomicBool) {
    capture::track_owners(done)
}
impl Origin {
    pub(super) fn current_for_check() -> Self {
        Self {
            hotkey: false,
            delivery: None,
            focus: super::addressed::focus(),
            epoch: Arc::new(AtomicU64::new(0)),
            generation: 0,
        }
    }
    fn matches(&self, now: super::addressed::Focus) -> bool {
        self.epoch.load(Ordering::Acquire) == self.generation && super::addressed::valid_focus(self.focus, now)
    }

    pub(super) fn valid(&self) -> bool {
        self.matches(speech_focus(self.hotkey))
    }

    // Only steering may carry a command through its own typing interrupt.
    // Advance by exactly one, never resnapshot a possibly unrelated event.
    pub(super) fn interrupt_for_steer(&mut self) -> bool {
        if self.hotkey || !self.valid() { return false; }
        crate::platform::win::monitor::interrupt_typing();
        self.focus.1 = self.focus.1.saturating_add(1);
        self.valid()
    }

    pub(super) fn input_valid(&self) -> bool {
        self.epoch.load(Ordering::Acquire) == self.generation
            && self.focus.1 != u64::MAX
            && self.focus.1 == speech_input(self.hotkey)
    }

    pub(super) fn retarget(&mut self, window: isize) {
        // Only after an explicit window transition has verified its target.
        // Keep the original physical-input counter and microphone generation.
        self.focus.0 = window;
    }
}
pub(super) fn speech_input(hotkey: bool) -> u64 {
    use crate::platform::win::monitor;
    if hotkey { monitor::dictation_input_count() } else { monitor::user_input_count() }
}

pub(super) fn speech_focus(hotkey: bool) -> super::addressed::Focus {
    let mut focus = super::addressed::focus();
    if hotkey { focus.1 = speech_input(true); }
    focus
}

// A second hotkey press closes this capture at a fixed PCM timestamp. This
// is deliberately separate from Esc/Stop, which MUST discard all pending text.
type Cutoff = OnceLock<Instant>;
pub(crate) fn finishing(at: Instant) -> bool {
    DICTATION_END_REQUEST.lock().ok().and_then(|r|r.upgrade())
        .and_then(|request|request.get().copied()).is_some_and(|end|at<=end)
}
static DICTATION_END_REQUEST: Mutex<Weak<Cutoff>> = Mutex::new(Weak::new());
pub(crate) fn finish_dictation() -> bool {
    let Some(request) = DICTATION_END_REQUEST.lock().ok().and_then(|active| active.upgrade()) else {
        return false;
    };
    request.get_or_init(Instant::now);
    true
}

type VoiceEvent = Result<(u64, String, Instant, Option<super::addressed::Focus>, bool, Option<Arc<()>>), String>;
struct Listening {
    cutoff: Option<Arc<Cutoff>>,
    dictate: bool,
    wake: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    epoch: Arc<AtomicU64>,
    events: mpsc::Sender<VoiceEvent>,
    playback: Option<(Vec<std::ffi::OsString>, mpsc::Receiver<()>)>,
}
struct Request {
    pack: PathBuf,
    live: Option<Listening>,
}

fn submit(request: Request) -> Result<(), String> {
    static OWNER: Mutex<Option<mpsc::Sender<Request>>> = Mutex::new(None);
    let mut sender = OWNER.lock().map_err(|_| NO_WORKER)?;
    let request = if let Some(tx) = sender.as_ref() {
        match tx.send(request) {
            Ok(()) => return Ok(()),
            Err(e) => e.0,
        }
    } else {
        request
    };
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("WinDive-Speech".into())
        .spawn(move || owner(rx))
        .map_err(|_| NO_WORKER)?;
    tx.send(request).map_err(|_| NO_WORKER)?;
    *sender = Some(tx);
    Ok(())
}

// A primed RNN-T can decode commands with the command VAD and punctuation
// rules. The reverse is not true: CTC must not replace enhanced dictation.
fn reusable_model(same_pack: bool, enhanced: bool, want_enhanced: bool) -> bool {
    same_pack && (enhanced || !want_enhanced)
}

#[test]
fn mode_switch_reuses_only_compatible_weights() {
    assert!(reusable_model(true, true, false));
    assert!(reusable_model(true, true, true));
    assert!(!reusable_model(true, false, true));
    assert!(!reusable_model(false, true, false));
}

#[test]
#[ignore = "requires GigaEdge and GigaAM RNN-T; no device, input or network"]
fn synthesized_named_stops() {
    let _apt = crate::Apartment::new().unwrap();
    let pack = crate::lab::speech_pack(&crate::settings::load()).unwrap();
    let speaker = crate::giga::edge::Edge::new().unwrap();
    let mut weights = Weights::prepared(&pack, true).unwrap();
    for (dictate, words) in [(true,"Стоп диктовка."), (false,"Стоп управление."), (true,"Стоп живой.")] {
        let (got, _) = synthetic_clip(&speaker, &mut weights, dictate, words);
        // The only source here is the fixed, in-memory synthesized clip above.
        assert_eq!(got.len(), 1, "{words}");
        assert!(crate::addressed::mode_stop(&got[0]), "{words} decoded as {:?}", got[0]);
        let event = if dictate { crate::duplex::dictated(&got[0]) }
            else { crate::duplex::recognize(&got[0], false, false) };
        assert_eq!(event, Some(crate::duplex::Speech::Command("стоп".into())));
        println!("synthetic control={words} accepted");
    }
}

#[test]
#[ignore = "requires GigaEdge and GigaAM RNN-T; no device, input or network"]
fn warm_command_round_trip() {
    let _apt = crate::Apartment::new().unwrap();
    let pack = crate::lab::speech_pack(&crate::settings::load()).unwrap();
    let speaker = crate::giga::edge::Edge::new().unwrap();
    let mut weights = Weights::prepared(&pack, true).unwrap();
    for (dictate, words) in [(true,"Управление"), (false,"Покажи себя"),
        (false,"Стоп"), (true,"Диктовка"), (true,"Сегодня хорошая погода")] {
        let (got, reset_ms) = synthetic_clip(&speaker, &mut weights, dictate, words);
        assert_eq!(got.len(), 1);
        // This ignored fixture contains only the fixed synthetic utterances above.
        assert_eq!(got[0].trim().trim_end_matches(['.', '!', '?']).to_lowercase(), words.to_lowercase());
        println!("dictation={dictate} reset_ms={reset_ms} matched=true");
    }
}

#[cfg(test)]
fn synthetic_clip(speaker: &crate::giga::edge::Edge, weights: &mut Weights, dictate: bool, words: &str) -> (Vec<String>, u128) {
    let pcm = speaker.render(words).unwrap();
    let switch = Instant::now();
    let Weights::Giga(g) = weights else { panic!("expected GigaAM") };
    g.dictation = dictate;
    let mut decoder = weights.decoder(RATE).unwrap();
    decoder.reset().unwrap();
    let mut gate = Gate::new(dictate);
    gate.hotkey = dictate;
    let reset_ms = switch.elapsed().as_millis();
    let mut got = Vec::new();
    let silence = [0i16; FRAME * 24];
    for (i, chunk) in silence.chunks(FRAME).chain(pcm.chunks(FRAME)).chain(silence.chunks(FRAME)).enumerate() {
        let mut block = [0i16; FRAME];
        block[..chunk.len()].copy_from_slice(chunk);
        if let Some((text,_)) = gate.feed(&mut decoder,&block,switch+Duration::from_millis(20*i as u64)).unwrap() {
            got.push(text);
        }
    }
    (got, reset_ms)
}

// Only this thread owns the cached speech model and its native handles.
// Warm-up cannot open a microphone. A cancelled request cannot start a late session.
fn owner(rx: mpsc::Receiver<Request>) {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL,
    };
    let mut cached: Option<(PathBuf, bool, Weights)> = None;
    loop {
        let req = match rx.recv_timeout(MODEL_IDLE) {
            Ok(r) => r,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                cached = None;
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        if req.live.as_ref().is_some_and(|l| l.cancel.load(Ordering::Acquire)) {
            continue;
        }
        // Prefer offline dictation on cold start. A background refresh must not
        // evict a ready model after the user has selected a different mode.
        if req.live.is_none() && cached.as_ref().is_some_and(|(p,_,_)|p==&req.pack){continue;}
        let enhanced=req.live.as_ref().is_none_or(|l|l.dictate)&&req.pack.join("dictation").is_dir();
        if cached.as_ref().is_none_or(|(path, mode,_)| !reusable_model(path == &req.pack, *mode, enhanced)) {
            cached = None;
            // Only throttle silent background warm-up; if the user already pressed
            // Live, load at normal priority so startup is immediate.
            let background = req.live.is_none();
            if background {
                // SAFETY: change only our own worker priority during idle warm-up.
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_BELOW_NORMAL);
                }
            }
            let loading = Instant::now();
            let loaded = Weights::prepared(&req.pack,enhanced);
            if req.live.as_ref().is_some_and(|l| l.playback.is_some()) {
                println!("{}", serde_json::json!({"load_ms":loading.elapsed().as_millis()}));
            }
            if background {
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_NORMAL);
                }
            }
            match loaded {
                Ok(weights) => cached = Some((req.pack,enhanced, weights)),
                Err(error) => {
                    if let Some(l) = req.live {
                        let _ = l.events.send(Err(error));
                    }
                    continue;
                }
            }
        }
        let Some(live) = req.live else { continue };
        if live.cancel.load(Ordering::Acquire) {
            continue;
        }
        let Some((_,_, weights)) = cached.as_mut() else { continue };
        if let Weights::Giga(g) = weights {
            g.dictation = live.dictate;
        }
        let mut decoder = match weights.decoder(RATE) {
            Ok(d) => d,
            Err(e) => {
                let _ = live.events.send(Err(e));
                continue;
            }
        };
        // Keep speech decoding at normal priority so it never preempts Windows
        // Raw Input, RDP rdpinpt, or our high-priority input monitor hook thread.
        let result = if let Some((paths, ack)) = live.playback {
            let addressed = live.wake.load(Ordering::SeqCst);
            play_frames(
                &mut decoder,
                &paths,
                &live.cancel,
                addressed,
                live.dictate,
                |file, text, end, focus| {
                    live.events
                        .send(Ok((file as u64, text.to_owned(), end, focus, addressed, None)))
                        .map_err(|_| NO_WORKER)?;
                    ack.recv().map_err(|_| NO_WORKER.to_string())
                },
            )
        } else {
            let delivery = Arc::new(());
            stream(
                &mut decoder,
                &delivery,
                &live.cancel,
                &live.epoch,
                &live.wake,
                live.cutoff.as_deref(),
                |generation, text, end, focus, addressed| {
                    let pending = (live.dictate && !text.trim().is_empty()).then(|| delivery.clone());
                    if live.events.send(Ok((generation, text, end, focus, addressed, pending))).is_err() {
                        live.cancel.store(true, Ordering::Release)
                    }
                },
            )
        };
        // The model weights are reusable. Never keep speech or recurrent state.
        let reset = if matches!(decoder, Decoder::Vosk(_)) {
            Ok(())
        } else {
            decoder.reset()
        };
        drop(decoder);
        // Cancellation ends a session, not the lifetime of verified model weights.
        let cancelled = live.cancel.load(Ordering::Acquire);
        if reset.is_err() || (result.is_err() && !cancelled) {
            cached = None;
        }
        if let Err(err) = reset.and(result) {
            let _ = live.events.send(Err(err));
        }
    }
}

pub fn warm(pack: &Path) {
    if pack.join("network/streaming.json").is_file()
        || pack.join("libvosk.dll").is_file()
    {
        let _ = submit(Request {
            pack: pack.to_owned(),
            live: None,
        });
    }
}

fn forward_event(
    generation: u64,
    text: String,
    end: Instant,
    epoch: &AtomicU64,
    stop: &AtomicBool,
    emit: &mut impl FnMut(String, Instant),
) {
    // A decoded phrase can still be queued when the audio stream breaks or
    // RDP disconnects. Check again on the receiving side before dispatch.
    if !stop.load(Ordering::Acquire) && epoch.load(Ordering::Acquire) == generation {
        emit(text, end)
    }
}

pub(super) fn begin_input_check() -> Result<mpsc::Receiver<Result<(), String>>, String> {
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new().name("WinDive-MicrophoneCheck".into()).spawn(move || {
        let _ = tx.send(capture::check_input());
    }).map_err(|_| NO_WORKER)?;
    Ok(rx)
}

pub(super) fn check_input(stop: &AtomicBool) -> Result<(), String> {
    await_input(stop, begin_input_check()?, Duration::from_secs(4))
}

pub(super) fn await_input(stop: &AtomicBool, rx: mpsc::Receiver<Result<(), String>>, limit: Duration) -> Result<(), String> {
    let start = Instant::now();
    loop {
        if stop.load(Ordering::Acquire) {
            return Err("Остановлено".into());
        }
        match rx.recv_timeout(Duration::from_millis(40).min(limit.saturating_sub(start.elapsed()))) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(NO_WORKER.into()),
            Err(mpsc::RecvTimeoutError::Timeout) if start.elapsed() >= limit => {
                return Err(crate::i18n::bi(
                    "Microphone check timed out. Check the Windows input device.",
                    "Таймаут проверки микрофона. Проверьте устройство ввода в Windows.",
                ).into());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

#[test]
fn microphone_status_is_never_a_silent_success() {
    for result in [Ok(()), Err("Нет микрофона".into())] {
        let (tx, rx) = mpsc::channel();
        tx.send(result.clone()).unwrap();
        assert_eq!(await_input(&false.into(), rx, Duration::ZERO), result);
    }
    let (_tx, rx) = mpsc::channel();
    assert!(await_input(&false.into(), rx, Duration::ZERO).is_err());
    let (_tx, rx) = mpsc::channel();
    assert!(await_input(&true.into(), rx, Duration::MAX).is_err());
}

fn bind_origin(addressed: bool, text: &str) -> bool {
    let task = super::drive::spoken(text);
    addressed
        || super::drive::steer::prefix(&task)
        || super::drive::steer::correction(&task).is_some()
        || matches!(
            super::commands::parse(&task),
            Some(super::commands::Intent::Dictate(true))
        )
}

#[test]
fn correction_keeps_the_original_window_input_and_microphone() {
    assert!(bind_origin(false, "Поправка, открой Блокнот"));
    assert!(bind_origin(false, "Поправка…"));
    assert!(!bind_origin(false, "открой блокнот"));
    let epoch = Arc::new(AtomicU64::new(3));
    let origin = Origin { hotkey: false, delivery: None, focus: (7, 19), epoch: epoch.clone(), generation: 3 };
    assert!(origin.matches((7, 19)));
    assert!(!origin.matches((7, 20)));
    assert!(!origin.matches((8, 19)));
    epoch.fetch_add(1, Ordering::SeqCst);
    assert!(!origin.matches((7, 19)));
}

pub fn timed_with_wake(
    pack: &Path,
    stop: &AtomicBool,
    wake: Arc<AtomicBool>,
    dictate: bool,
    mut emit: impl FnMut(String, Instant, Option<Origin>),
) -> Result<(), String> {
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    let epoch = Arc::new(AtomicU64::new(0));
    let (events, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    struct Cancel(Arc<AtomicBool>);
    impl Drop for Cancel {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release)
        }
    }
    let guard = Cancel(cancel.clone());
    let cutoff = dictate.then(|| Arc::new(Cutoff::new()));
    // Register before submitting. The second chord may arrive while the first
    // PCM event is still queued behind a cold decoder or an RDP handoff.
    if let Some(end) = &cutoff {
        *DICTATION_END_REQUEST.lock().map_err(|_| NO_WORKER)? = Arc::downgrade(end);
    }
    submit(Request {
        pack: pack.to_owned(),
        live: Some(Listening {
            dictate,
            wake: wake.clone(),
            cutoff: cutoff.clone(),
            playback: None,
            cancel,
            events,
            epoch: epoch.clone(),
        }),
    })?;
    loop {
        if stop.load(Ordering::Acquire) {
            guard.0.store(true, Ordering::Release);
            // A queued warm-up or stalled driver must not block the UI's Stop.
            // The single owner serializes capture and observes this cancel token.
            return Ok(());
        }
        match rx.recv_timeout(Duration::from_millis(12)) {
            Ok(Ok((generation, text, end, focus, addressed, delivery))) => {
                // Never reinterpret a queued dictated sentence as an instruction.
                if !text.trim().is_empty() && addressed != wake.load(Ordering::SeqCst) {
                    continue;
                }
                forward_event(generation, text, end, &epoch, stop, &mut |text, end| {
                    let origin = focus.filter(|_| bind_origin(addressed, &text)).map(|focus| Origin {
                        hotkey: dictate,
                        delivery: delivery.clone(),
                        focus,
                        generation,
                        epoch: epoch.clone(),
                    });
                    emit(text, end, origin)
                });
            }
            Ok(Err(e)) => return Err(e),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return if stop.load(Ordering::Acquire) || cutoff.as_ref().is_some_and(|c| c.get().is_some()) {
                    Ok(())
                } else {
                    Err(NO_WORKER.into())
                };
            }
        }
    }
}

// A mode transition can occur while the previous phrase is in ASR or
// while older frames still wait in the bounded capture queue. Never treat
// a trailing fragment as the start of a command, especially on disarm.
#[derive(Default)]
struct ModeSwitch {
    changed: Option<Instant>,
    quiet_needed: u32,
}
impl ModeSwitch {
    fn change(&mut self, in_phrase: bool, at: Instant) {
        self.changed = Some(at);
        if in_phrase {
            self.quiet_needed = END_FRAMES
        }
    }
    fn discard(&mut self, gate: &mut Gate, frame: &[i16], at: Instant) -> bool {
        let Some(limit) = self.changed else { return false };
        if at > limit && self.quiet_needed == 0 {
            self.changed = None;
            return false;
        }
        let level = (frame.iter().map(|&v| f32::from(v).powi(2)).sum::<f32>() / frame.len() as f32).sqrt();
        if gate.talking(level) {
            self.quiet_needed = END_FRAMES
        } else {
            self.quiet_needed = self.quiet_needed.saturating_sub(1)
        }
        true
    }
}

fn stream(
    decoder: &mut Decoder<'_>,
    delivery: &Arc<()>,
    stop: &AtomicBool,
    epoch: &AtomicU64,
    wake: &AtomicBool,
    cutoff: Option<&Cutoff>,
    mut emit: impl FnMut(u64, String, Instant, Option<super::addressed::Focus>, bool),
) -> Result<(), String> {
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    let mut gate = Gate::new(wake.load(Ordering::SeqCst));
    let mut pulse=None::<Instant>;
    let mut switch = ModeSwitch::default();
    let quit = AtomicBool::new(false);
    let (send, recv) = mpsc::sync_channel(50);
    thread::scope(|scope| {
        let read = scope.spawn(|| capture::run_draining(stop, &quit, epoch, send, delivery));
        struct StopOnExit<'a>(&'a AtomicBool);
        impl Drop for StopOnExit<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let guard = StopOnExit(&quit);
        let mut current = None;
        loop {
            if stop.load(Ordering::Acquire) {
                break;
            }
            let (generation, pcm) = match recv.recv_timeout(Duration::from_millis(20)) {
                Ok((_, Some((at, _)))) if cutoff.and_then(Cutoff::get).is_some_and(|end| at > *end) => break,
                Ok(item) => item,
                Err(mpsc::RecvTimeoutError::Timeout) if cutoff.and_then(Cutoff::get).is_some_and(|end| end.elapsed() >= Duration::from_millis(260)) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            if stop.load(Ordering::Acquire) {
                break;
            }
            if generation != epoch.load(Ordering::Acquire) {
                continue;
            }
            let Some((at, pcm)) = pcm else {
                // A single space signals microphone handoff; no recognized sentence
                // can consist solely of whitespace.
                emit(
                    generation,
                    " ".to_string(),
                    std::time::Instant::now(),
                    None,
                    gate.addressed,
                );
                continue;
            };
            super::lab::acoustic::frame(at, &pcm);
            if crate::ui::coach::active() { crate::ui::coach::frame(&pcm); }
            if current != Some(generation) {
                if current.is_some() {
                    gate = Gate::new(wake.load(Ordering::SeqCst));
                    switch = ModeSwitch::default();
                    decoder.reset()?;
                }
                current = Some(generation);
                // Readiness requires actual PCM, including after a reconnect.
                emit(generation, String::new(), at, None, gate.addressed);
            }
            let required = wake.load(Ordering::SeqCst);
            if required != gate.addressed {
                switch.change(gate.voiced > 0 || gate.wake.is_some(), Instant::now());
                // Reset only the utterance. Do not recycle the model or microphone.
                gate = Gate::new(required);
                decoder.reset()?;
            }
            if switch.discard(&mut gate, &pcm, at) {
                continue;
            }
            gate.hotkey = cutoff.is_some();
            let Some((text, last_voice)) = gate.feed(decoder, &pcm, at)? else {
                if !gate.addressed && let Decoder::Giga(g)=decoder
                    && pulse.is_none_or(|p|p.elapsed()>=Duration::from_millis(550)) && meaningful(g.partial()) {
                    PARTIAL.fetch_add(1,Ordering::Release);
                    pulse=Some(Instant::now());
                }
                continue;
            };
            pulse=None;
            if generation == epoch.load(Ordering::Acquire) && !stop.load(Ordering::Acquire) {
                if gate.addressed == wake.load(Ordering::SeqCst) {
                    emit(generation, text, last_voice, gate.onset, gate.addressed);
                }
            }
        }
        // Flush only the already-started phrase. Synthetic quiet drives the
        // usual decoder endpoint; no post-toggle speech enters recognition.
        if let Some(end) = cutoff.and_then(Cutoff::get)
            && let Some(generation) = current
        {
            for _ in 0..DICTATION_END.max(END_FRAMES) {
                if gate.voiced < 2 || !can_flush(stop, epoch, generation) { break; }
                if let Some((text, last_voice)) = gate.feed(decoder, &[0; FRAME], *end)? {
                    if can_flush(stop, epoch, generation) {
                        emit(generation, text, last_voice, gate.onset, gate.addressed);
                    }
                    break;
                }
            }
        }
        drop(guard);
        read.join().map_err(|_| "Ошибка потока захвата.")?
    })
}

fn can_flush(stop: &AtomicBool, epoch: &AtomicU64, generation: u64) -> bool {
    !stop.load(Ordering::Acquire) && epoch.load(Ordering::Acquire) == generation
}

#[test]
fn hotkey_finish_never_overrides_cancel_or_mic_handoff() {
    let epoch = AtomicU64::new(1);
    let stop = AtomicBool::new(false);
    assert!(can_flush(&stop, &epoch, 1));
    assert!(!can_flush(&stop, &epoch, 0));
    stop.store(true, Ordering::Release);
    assert!(!can_flush(&stop, &epoch, 1));
}

fn wave(buf: &[u8]) -> Result<(u32, &[u8]), String> {
    const ERROR: &str = "Нужен WAV PCM 16 бит, один канал, 16–48 кГц.";
    if buf.len() < 12 || &buf[..4] != b"RIFF" || &buf[8..12] != b"WAVE" {
        return Err(ERROR.into());
    }
    let u32le = |s: &[u8]| u32::from_le_bytes(s[..4].try_into().unwrap());
    let mut rate = None;
    let mut body = buf
        .get(8..8 + u32le(&buf[4..]) as usize)
        .ok_or(ERROR)?
        .get(4..)
        .ok_or(ERROR)?;
    while body.len() >= 8 {
        let n = u32le(&body[4..]) as usize;
        let data = body.get(8..8 + n).ok_or(ERROR)?;
        match &body[..4] {
            b"fmt " if n >= 16 && data[..4] == [1, 0, 1, 0] && data[12..16] == [2, 0, 16, 0] => {
                let hz = u32le(&data[4..]);
                if (16_000..=48_000).contains(&hz) && hz % 50 == 0 {
                    rate = Some(hz);
                }
            }
            b"data" if n > 0 && n & 1 == 0 => return Ok((rate.ok_or(ERROR)?, data)),
            _ => {}
        }
        body = body.get(8 + n + n % 2..).ok_or(ERROR)?;
    }
    Err(ERROR.into())
}

pub fn transcribe(pack: &Path, wav: &Path) -> Result<String, String> {
    let mut bytes = Vec::new();
    std::fs::File::open(wav)
        .map_err(|e| e.to_string())?
        .take(128 * 1024 * 1024)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let (rate, raw) = wave(&bytes)?;
    let mut model = Weights::open(pack)?;
    let mut decoder = model.decoder(rate)?;
    let mut gate = Gate::default();
    let mut text = Vec::new();
    let size = rate as usize / 50;
    let mut frame = vec![0; size];
    for data in raw.chunks(size * 2) {
        frame.fill(0);
        for (sample, pair) in frame.iter_mut().zip(data.chunks_exact(2)) {
            *sample = i16::from_le_bytes([pair[0], pair[1]]);
        }
        if let Some((line, _)) = gate.feed(&mut decoder, &frame, Instant::now())? {
            text.push(line);
        }
    }
    frame.fill(0);
    for _ in 0..20 {
        if let Some((line, _)) = gate.feed(&mut decoder, &frame, Instant::now())? {
            text.push(line);
        }
    }
    Ok(text.join("\n"))
}

/// Replay only explicit PCM files at capture cadence. No microphone or actions.
pub fn benchmark(pack: &Path, paths: &[std::ffi::OsString]) -> Result<(), String> {
    replay_pcm(pack, paths, &AtomicBool::new(false), |_, _, _| Ok(()))
}

pub(super) fn trial_audio(
    pack: &Path,
    paths: &[std::ffi::OsString],
    stop: &AtomicBool,
    dictate: bool,
    mut emit: impl FnMut(String, Instant, Option<Origin>),
) -> Result<(), String> {
    monitored_replay(pack, paths, stop, dictate, |index, text, end, origin| {
        println!("sample={}", index + 1);
        emit(text.to_owned(), end, origin);
        Ok(())
    })
}

fn monitored_replay(
    pack: &Path,
    paths: &[std::ffi::OsString],
    stop: &AtomicBool,
    dictate: bool,
    accept: impl FnMut(usize, &str, Instant, Option<Origin>) -> Result<(), String>,
) -> Result<(), String> {
    let done = AtomicBool::new(false);
    thread::scope(|s| {
        s.spawn(|| capture::track_owners(&done));
        struct Finish<'a>(&'a AtomicBool);
        impl Drop for Finish<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release)
            }
        }
        let _finish = Finish(&done);
        playback(pack, paths, stop, true, dictate, accept)
    })
}
pub fn replay_pcm(
    pack: &Path,
    paths: &[std::ffi::OsString],
    stop: &AtomicBool,
    mut accept: impl FnMut(usize, &str, Instant) -> Result<(), String>,
) -> Result<(), String> {
    replay_mode(pack, paths, stop, false, |file, text, end, _| accept(file, text, end))
}

pub fn replay_mode(
    pack: &Path,
    paths: &[std::ffi::OsString],
    stop: &AtomicBool,
    addressed: bool,
    accept: impl FnMut(usize, &str, Instant, Option<Origin>) -> Result<(), String>,
) -> Result<(), String> {
    playback(pack, paths, stop, addressed, false, accept)
}

// A single explicit WAV, restricted to an empty, focused Chrome address bar
// in a caller-bound test process. Never synthesize Enter or read back an address.
pub fn check_address(pack: &Path, clip: &std::ffi::OsString, expected: &str) -> Result<(), String> {
    use crate::{drive, duplex, lab, scene};
    use crate::platform::win::probe;
    const FAILED: &str = "Нужна пустая адресная строка в тестовом Chrome.";
    let pid = lab::bound_pid().filter(|p|*p>0).ok_or(FAILED)?;
    let window = scene::window();
    let birth = probe::start_time(pid).ok_or(FAILED)?;
    if !probe::image_path(pid).is_some_and(|s| s.to_ascii_lowercase().ends_with(r"\chrome.exe"))
        || expected.trim().is_empty() || expected.len()>256 || expected.chars().any(char::is_control) {
        return Err(FAILED.into());
    }
    let focused = || scene::window()==window && probe::pid_of(probe::hwnd(window))==pid
        && probe::start_time(pid)==Some(birth);
    let matches = |value: &str| focused() && duplex::address_matches(pid, window, value) && focused();
    let stop = Arc::new(AtomicBool::new(false));
    let mut engine = drive::Drive::new(stop.clone())?;
    engine.local_only = true;
    if !matches("") {return Err(FAILED.into());}
    let mut confirmed = false;
    let mut session = duplex::Session::default();
    let start = Instant::now();
    let outcome = replay_dictation(pack, std::slice::from_ref(clip), &stop, |_, text, end, origin| {
        let Some(duplex::Speech::Literal(line)) = duplex::dictated(text) else {return Err(FAILED.into());};
        if confirmed || line!=expected || !origin.as_ref().is_some_and(Origin::valid) || !matches("") {
            return Err(FAILED.into());
        }
        engine.origin = origin;
        session.dictate(&mut engine, &line, end, start)?;
        let tick = Instant::now();
        while focused() && tick.elapsed()<Duration::from_millis(450) {
            if matches(expected) {confirmed=true; break;}
            thread::sleep(Duration::from_millis(15));
        }
        println!("dictation_verified={confirmed} elapsed_ms={}", end.elapsed().as_millis());
        if !confirmed {return Err(FAILED.into());}
        Ok(())
    });
    session.cancel();
    outcome?;
    if !confirmed {return Err(FAILED.into());}
    Ok(())
}

pub fn replay_dictation(
    pack: &Path,
    paths: &[std::ffi::OsString],
    stop: &AtomicBool,
    accept: impl FnMut(usize, &str, Instant, Option<Origin>) -> Result<(), String>,
) -> Result<(), String> {
    monitored_replay(pack, paths, stop, true, accept)
}

fn playback(
    pack: &Path,
    paths: &[std::ffi::OsString],
    stop: &AtomicBool,
    addressed: bool,
    dictate: bool,
    mut accept: impl FnMut(usize, &str, Instant, Option<Origin>) -> Result<(), String>,
) -> Result<(), String> {
    if paths.is_empty() {
        return Err("Укажите хотя бы один WAV.".into());
    }
    // Reuse the Live owner's model. Wait for dispatch to finish before
    // replaying the next independent clip. No audio capture or cloud path.
    let (events, rx) = mpsc::channel();
    let (ack, acks) = mpsc::channel();
    let epoch = Arc::new(AtomicU64::new(0));
    let cancel = Arc::new(AtomicBool::new(false));
    struct Cancel(Arc<AtomicBool>);
    impl Drop for Cancel {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release)
        }
    }
    let _guard = Cancel(cancel.clone());
    submit(Request {
        pack: pack.to_owned(),
        live: Some(Listening {
            dictate,
            wake: Arc::new(AtomicBool::new(addressed)),
            cutoff: None,
            cancel,
            epoch: epoch.clone(),
            events,
            playback: Some((paths.to_vec(), acks)),
        }),
    })?;
    loop {
        if stop.load(Ordering::Acquire) {
            return Err("Остановлено".into());
        }
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(Ok((file, text, end, focus, _, _))) => {
                let origin = focus.map(|focus| Origin {
                    hotkey: dictate,
                    delivery: None,
                    focus,
                    generation: 0,
                    epoch: epoch.clone(),
                });
                accept(file as usize, &text, end, origin)?;
                ack.send(()).map_err(|_| NO_WORKER)?;
            }
            Ok(Err(e)) => return Err(e),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}
fn play_frames(
    decoder: &mut Decoder<'_>,
    paths: &[std::ffi::OsString],
    stop: &AtomicBool,
    addressed: bool,
    dictate: bool,
    mut accept: impl FnMut(usize, &str, Instant, Option<super::addressed::Focus>) -> Result<(), String>,
) -> Result<(), String> {
    use serde_json::json;
    for (file, path) in paths.iter().enumerate() {
        let mut bytes = Vec::new();
        std::fs::File::open(Path::new(path))
            .map_err(|e| e.to_string())?
            .take(128 * 1024 * 1024)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        let (rate, raw) = wave(&bytes)?;
        if rate != RATE {
            return Err("Для замера нужен WAV PCM 24 кГц, моно, 16 бит.".into());
        }
        decoder.reset()?;
        let mut gate = Gate::new(addressed);
        gate.hotkey = dictate;
        let mut count = 0usize;
        let start = Instant::now();
        let frames = raw
            .chunks(FRAME * 2)
            .chain(std::iter::repeat_n(&[][..], DICTATION_END as usize));
        for (index, data) in frames.enumerate() {
            if stop.load(Ordering::Acquire) {
                return Err("Остановлено".into());
            }
            let mut frame = [0i16; FRAME];
            for (sample, pair) in frame.iter_mut().zip(data.chunks_exact(2)) {
                *sample = i16::from_le_bytes([pair[0], pair[1]]);
            }
            // Anchor to a fixed clock so a slow decode cannot hide queue delay.
            let at = start + Duration::from_millis((index as u64 + 1) * 20);
            if let Some(wait) = at.checked_duration_since(Instant::now()) {
                thread::sleep(wait);
            }
            if let Some((text, end)) = gate.feed(decoder, &frame, at)? {
                let elapsed_ms = end.elapsed().as_millis();
                accept(file, &text, end, gate.onset)?;
                count += 1;
                println!(
                    "{}",
                    json!({
                        "file": file + 1, "segment": count, "text": text, "elapsed_ms": elapsed_ms
                    })
                );
            }
        }
        if count == 0 {
            println!(
                "{}",
                json!({"file": file + 1, "segment": 0, "text": "", "elapsed_ms": null})
            );
        }
    }
    Ok(())
}

pub(crate) type LiveAudio = (u64, Option<(Instant, [i16; FRAME])>);
// Explicit local check. No transcription, network or retained audio.
pub(super) fn check_stream()->Result<(),String> {
    let stop=AtomicBool::new(false);
    let quit=AtomicBool::new(false);
    let epoch=AtomicU64::new(0);
    let (tx,rx)=mpsc::sync_channel(16);
    thread::scope(|s| {
        let worker=s.spawn(||capture::run(&stop,&quit,&epoch,tx));
        let start=Instant::now();
        let mut frames=0;
        let mut signal=0;
        while start.elapsed()<Duration::from_secs(3) {
            match rx.recv_timeout(Duration::from_millis(60)) {
                Ok((_,Some((_,samples))))=>{
                    frames+=1;
                    if samples.iter().any(|x|x.unsigned_abs()>256) { signal+=1; }
                }
                Err(mpsc::RecvTimeoutError::Disconnected)=>break,
                _=>()
            }
        }
        quit.store(true,Ordering::Release);
        drop(rx);
        let result=worker.join().map_err(|_|"Сбой потока")?;
        println!("rdp={} frames={frames} signal_frames={signal} ms={}",session_rdp(),start.elapsed().as_millis());
        result?;
        if frames==0 {return Err("Нет кадров микрофона".into())}
        Ok(())
    })
}

pub(crate) fn live_audio(
    stop: &AtomicBool,
    quit: &AtomicBool,
    epoch: &AtomicU64,
    tx: mpsc::SyncSender<LiveAudio>,
) -> Result<(), String> {
    if let Some(path) = crate::lab::LIVE_WAV.get() {
        let data = std::fs::read(path).map_err(|_| "Нет тестового WAV")?;
        let (rate, pcm) = wave(&data)?;
        if rate != RATE || pcm.len() > RATE as usize * 2 * 90 {
            return Err("Нужен тестовый WAV 24 кГц до 90 с.".into());
        }
        let start = Instant::now();
        for (i, chunk) in pcm.chunks_exact(FRAME * 2).enumerate() {
            if stop.load(Ordering::Acquire) || quit.load(Ordering::Acquire) {
                return Ok(());
            }
            let frame = std::array::from_fn(|n| i16::from_le_bytes([chunk[n * 2], chunk[n * 2 + 1]]));
            if tx
                .send((epoch.load(Ordering::Acquire), Some((Instant::now(), frame))))
                .is_err()
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20 * (i + 1) as u64).saturating_sub(start.elapsed()));
        }
        return Ok(());
    }
    capture::run(stop, quit, epoch, tx)
}

// Explicit offline fixtures only. Never called by microphone capture.
pub fn compare_asr(pack:&Path,paths:&[std::ffi::OsString])->Result<(),String>{
    for (name,mode) in [("raw_ctc",0),("e2e",1),("rnnt",2)] {
        if mode==2&&!pack.join("dictation").is_dir(){continue;}
        if mode==1&&!pack.join("network/e2e.f32").is_file(){continue;}
        let mut g=Giga::profile(pack,mode==2)?;
        g.dictation=mode!=0;
        for (i,path) in paths.iter().enumerate(){
            let mut bytes=Vec::new();
            std::fs::File::open(path).map_err(|_|"WAV")?.take(128*1024*1024).read_to_end(&mut bytes).map_err(|_|"WAV")?;
            let (rate,raw)=wave(&bytes)?;
            for previous in [true,false]{
            if previous && mode==2 { continue; }
            let t=Instant::now();
            let mut block=vec![0i16;rate as usize/50];
            for data in raw.chunks(block.len()*2){
                block.fill(0);
                for (dst,b) in block.iter_mut().zip(data.chunks_exact(2)){*dst=i16::from_le_bytes([b[0],b[1]]);}
                g.accept(&resample(&block))?;
            }
            let text=if previous{g.reference_tail()?}else{g.finish()?};
            println!("{}",serde_json::json!({"head":name,"previous_tail":previous,"sample":i+1,"text":text,"ms":t.elapsed().as_millis()}));
            }
        }
    }
    Ok(())
}
