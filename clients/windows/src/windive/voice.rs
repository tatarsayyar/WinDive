//! Russian speech input. No microphone access from the WAV test path.
mod capture;
#[cfg(test)]
#[path = "speech_phase_b.rs"]
mod speech_phase_b;
pub(super) use capture::{session_rdp, microphones};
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
#[cfg(any(feature = "desktop-lab", test))]
use std::{
    ffi::OsString,
    io::{self, Read},
};
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
// Only the speech worker owns ORT sessions. A single dry step primes
// inference before acquiring the microphone, with no transcript or tail.
fn prepared(pack: &Path, enhanced: bool) -> Result<Box<Giga>, String> {
    let mut model = Box::new(Giga::profile(pack, enhanced)?);
    model.prime()?;
    Ok(model)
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
fn accept_frame(decoder: &mut Giga, pcm: &[i16]) -> Result<(), String> {
    if pcm.len() == 320 { decoder.accept(pcm) } else { decoder.accept(&resample(pcm)) }
}

const RATE: u32 = 24_000;
const FRAMES_PER_SECOND: u32 = 50;
const FRAME_MS: u32 = 1000 / FRAMES_PER_SECOND;
const FRAME: usize = (RATE / FRAMES_PER_SECOND) as usize;
// An undecided endpoint may extend VAD by at most 80 ms. A positive
// endpoint still releases on the existing pause guard.
const EOU_TAIL_FRAMES: u32 = 4;
const END_FRAMES: u32 = 21; // 420 ms for a command, including short pauses.
const DRAIN_QUIET: u32 = 10;
const DICTATION_END: u32 = 18;

fn max_tail_frames() -> u32 {
    END_FRAMES.max(DICTATION_END) + EOU_TAIL_FRAMES
}

#[test]
fn quiet_tail_overlaps_the_pause_guard() {
    const { assert!(DRAIN_QUIET * 20 >= 200); }
    const { assert!(DICTATION_END > 17 && DICTATION_END * 20 <= 380); }
}
// Prevent continuous background noise from holding GigaAM open indefinitely.
const MAX_UTTERANCE_FRAMES: u32 = 750; // 15 s at 20 ms/frame

// One input frame per call. A future signed Silero backend can resample
// and buffer consecutive frames here, without changing the speech gate.
trait VoiceActivity {
    fn voiced(&mut self, frame: &[i16], active: bool) -> bool;
}

fn rms(frame: &[i16]) -> f32 {
    (frame.iter().map(|&x| f32::from(x).powi(2)).sum::<f32>() / frame.len() as f32).sqrt()
}

#[derive(Default)]
struct AdaptiveVad {
    noise: f32,
    levels: VecDeque<f32>,
}
impl VoiceActivity for AdaptiveVad {
    fn voiced(&mut self, frame: &[i16], active: bool) -> bool {
        let level = rms(frame);
        if self.levels.len() == 40 {
            self.levels.pop_front();
        }
        self.levels.push_back(level);
        let mut sorted = [0.0f32; 40];
        let n = self.levels.len();
        sorted[..n].copy_from_slice(self.levels.make_contiguous());
        sorted[..n].sort_unstable_by(f32::total_cmp);
        let low = sorted[n / 8];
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

}

#[test]
fn voice_detection_respects_pauses_and_silence() {
    let mut detector = AdaptiveVad::default();
    for _ in 0..40 {
        assert!(!detector.voiced(&[2; FRAME], false));
    }
    assert!(detector.voiced(&[1800; FRAME], false));
    assert!(!detector.voiced(&[0; FRAME], true));
    const { assert!(END_FRAMES * 20 > 350); }
}

#[derive(Default)]
struct Gate<V = AdaptiveVad> {
    hotkey: bool,
    pending_stop: Option<(String, Instant, super::addressed::Focus)>,
    vad: V,
    addressed: bool,
    wake: Option<super::addressed::Wake>,
    onset: Option<super::addressed::Focus>,
    frames: u32,
    peak_rms: u32,
    voiced_frames: u32,
    pre: VecDeque<Vec<i16>>,
    voiced: u32,
    quiet: u32,
    last_voice: Option<Instant>,
}
impl Gate {
    fn new(addressed: bool) -> Self {
        Self {
            addressed,
            ..Default::default()
        }
    }

    fn restart(&mut self, decoder: &mut Giga, addressed: bool) {
        *self = Self::new(addressed);
        decoder.reset();
    }
}
impl<V: VoiceActivity> Gate<V> {
    fn active(&self) -> bool {
        self.voiced >= 2
    }

    // Only the isolated stop prefix is held. Ordinary prose is never delayed.
    // Join across a brief acoustic boundary, never across a change of focus.
    fn flush_prefix(&mut self) -> Option<(String, Instant)> {
        let (text, end, focus)=self.pending_stop.take()?;
        self.onset=Some(focus);
        Some((text,end))
    }

    fn dictate_segment(&mut self, text:String, end:Instant)->Option<(String,Instant)> {
        let Some(focus)=self.onset else {return Some((text,end));};
        if let Some((first,_,owner))=self.pending_stop.take() && owner==focus {
            return Some((format!("{first} {text}"), end));
        }
        if super::addressed::bare_stop(&text) {
            self.pending_stop=Some((text,end,focus));
            return None;
        }
        Some((text,end))
    }
    // Keep short leading consonants and require a complete utterance before dispatch.
    fn feed(
        &mut self,
        decoder: &mut Giga,
        frame: &[i16],
        at: Instant,
    ) -> Result<Option<(String, Instant)>, String> {
        let level = rms(frame);
        let was_active = self.active();
        let talking = self.vad.voiced(frame, was_active);
        self.frames += 1;
        self.peak_rms = self.peak_rms.max(level as u32);
        self.voiced_frames += u32::from(talking);
        if self.frames == 50 {
            super::health(format_args!(
                "pcm peak_rms={} voiced_frames={}",
                self.peak_rms, self.voiced_frames
            ));
            self.frames = 0;
            self.voiced_frames = 0;
            self.peak_rms = 0;
        }
        if talking {
            self.last_voice = Some(at);
        }
        // Drain at 200 ms, then defer extra dictation silence unless speech resumes.
        let defer = was_active && decoder.dictation && !talking && self.quiet >= DRAIN_QUIET;
        if !was_active {
            if self.wake.is_some_and(|w| w.expired(at)) {
                self.wake = None;
            }
            // Dictation tolerates a longer onset history than interactive commands.
            // Preserve the first consonant when the VAD waits for two voiced frames.
            let history=if decoder.dictation{24}else{10};
            if self.pre.len() >= history {
                self.pre.pop_front();
            }
            self.pre.push_back(frame.to_vec());
            if !talking {
                self.voiced = 0;
                if self.pending_stop.as_ref().is_some_and(|(_, end, _)|at.saturating_duration_since(*end)>=Duration::from_millis(1350)) {
                    return Ok(self.flush_prefix());
                }
                return Ok(None);
            }
            if self.voiced == 0 {
                // Snapshot on speech onset, before the silence timer and ASR.
                // No desktop contents are queried. Capture stays on its own thread.
                self.onset = Some(speech_focus(self.hotkey));
            }
            self.voiced += 1;
            if !self.active() {
                return Ok(None);
            }
        }
        if defer {
            self.pre.push_back(frame.to_vec());
        } else {
            for pending in self.pre.drain(..) {
                accept_frame(decoder, &pending)?;
            }
            // On the onset frame, the current samples were already in pre-roll.
            if was_active {
                accept_frame(decoder, frame)?;
            }
        }
        if was_active {
            if talking {
                self.quiet = 0;
                self.voiced = self.voiced.saturating_add(1);
            } else {
                self.quiet += 1;
            }
        }
        let end_frames = if decoder.dictation {
            if self.quiet == DRAIN_QUIET { decoder.drain_quiet()?; }
            DICTATION_END
        } else { END_FRAMES };
        // EOU is advisory within a bounded silence window. A missing or
        // invalid model retains the established VAD behavior.
        let endpoint = decoder.phrase_ended(frame);
        let silence_limit = end_frames + if endpoint == Some(false) { EOU_TAIL_FRAMES } else { 0 };
        if self.quiet < silence_limit && self.voiced < MAX_UTTERANCE_FRAMES {
            return Ok(None);
        }
        let keep = self.voiced >= 5;
        let short_reply = self.voiced <= 60 && self.addressed && self.wake.is_some_and(|w| w.current(self.onset));
        let end = self.last_voice.take().unwrap_or(at);
        let quiet_ms = self.quiet.saturating_mul(FRAME_MS);
        self.pre.clear();
        self.voiced = 0;
        self.quiet = 0;
        // Do not flush an extra neural inference for an impulse that the
        // minimum utterance rule would unconditionally discard.
        if !keep && !short_reply {
            self.wake = None;
            decoder.reset();
            return Ok(None);
        }
        let text = decoder.finish_after_quiet(quiet_ms)?;
        super::health(format_args!("segment kept={keep} empty={}", text.is_empty()));
        // Dictation is literal, including a standalone "Компьютер".
        // Only the mode controller may interpret the explicit stop chord.
        if decoder.dictation {
            return Ok(if !keep || text.is_empty() {
                None
            } else if self.hotkey {
                self.dictate_segment(text, end)
            } else {
                Some((text, end))
            });
        }
        let wake = self.wake.take();
        if keep && self.addressed && super::addressed::name_only(&text) {
            self.wake = self.onset.map(|focus| super::addressed::Wake::new(end, focus));
            super::health(format_args!("wake_only"));
            return Ok(None);
        }
        if short_reply && (super::addressed::stop_word(&text) || super::addressed::stop_request(&text)) {
            return Ok(Some(("Компьютер, стоп".into(), end)));
        }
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
pub(super) const MODEL_IDLE: Duration = Duration::from_secs(90);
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
#[cfg(feature = "desktop-lab")]
pub(super) fn track_for_check(done: &AtomicBool) {
    capture::track_owners(done)
}
impl Origin {
    #[cfg(feature = "desktop-lab")]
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
struct CutoffRegistration<'a> {
    registry: &'a Mutex<Weak<Cutoff>>,
    cutoff: Arc<Cutoff>,
}
impl<'a> CutoffRegistration<'a> {
    fn new(registry: &'a Mutex<Weak<Cutoff>>, cutoff: &Arc<Cutoff>) -> Result<Self, String> {
        *registry.lock().map_err(|_| NO_WORKER)? = Arc::downgrade(cutoff);
        Ok(Self { registry, cutoff: cutoff.clone() })
    }
}
impl Drop for CutoffRegistration<'_> {
    fn drop(&mut self) {
        if let Ok(mut active) = self.registry.lock()
            && Weak::ptr_eq(&active, &Arc::downgrade(&self.cutoff))
        {
            *active = Weak::new();
        }
    }
}
fn request_finish(registry: &Mutex<Weak<Cutoff>>) -> bool {
    let Ok(active) = registry.lock() else { return false };
    let Some(request) = active.upgrade() else { return false };
    request.get_or_init(Instant::now);
    true
}
pub(crate) fn finish_dictation() -> bool {
    request_finish(&DICTATION_END_REQUEST)
}

type VoiceEvent = Result<(u64, String, Instant, Option<super::addressed::Focus>, bool, Option<Arc<()>>), String>;
struct Listening {
    cutoff: Option<Arc<Cutoff>>,
    dictate: bool,
    wake: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    epoch: Arc<AtomicU64>,
    events: mpsc::Sender<VoiceEvent>,
    #[cfg(any(feature = "desktop-lab", test))]
    playback: Option<(Vec<OsString>, mpsc::Receiver<()>)>,
}
impl Listening {
    fn new(dictate: bool, wake: Arc<AtomicBool>) -> (Self, mpsc::Receiver<VoiceEvent>) {
        let (events, rx) = mpsc::channel();
        let listening = Self {
            dictate,
            wake,
            cutoff: None,
            cancel: Arc::new(AtomicBool::new(false)),
            epoch: Arc::new(AtomicU64::new(0)),
            events,
            #[cfg(any(feature = "desktop-lab", test))]
            playback: None,
        };
        (listening, rx)
    }
}

struct StopOnDrop<'a>(&'a AtomicBool);
impl Drop for StopOnDrop<'_> {
    fn drop(&mut self) {
        self.0.store(true, Ordering::Release);
    }
}

struct Request {
    pack: PathBuf,
    job: Job,
}
enum Job {
    #[cfg(feature = "desktop-lab")]
    Warm,
    Listen(Listening),
    Segment {
        pcm: Vec<i16>,
        cancel: Arc<AtomicBool>,
        reply: mpsc::Sender<Result<String, String>>,
    },
}

impl Job {
    fn cancelled(&self) -> bool {
        match self {
            #[cfg(feature = "desktop-lab")]
            Self::Warm => false,
            Self::Listen(l) => l.cancel.load(Ordering::Acquire),
            Self::Segment { cancel, .. } => cancel.load(Ordering::Acquire),
        }
    }
}

// One owner serializes microphone and file inference. A streaming session
// never yields a partially decoded sentence to an unrelated media job.
static LISTENING: AtomicBool = AtomicBool::new(false);
struct MicLease;
impl Drop for MicLease {
    fn drop(&mut self) {
        LISTENING.store(false, Ordering::Release);
    }
}

pub(super) fn transcribe_segment(pack: &Path, pcm: &[i16], stop: &AtomicBool) -> Result<String, String> {
    const BUSY: &str = "Остановите микрофон перед расшифровкой файла.";
    // dsp::segments emits at most 14.4 seconds, mono 16 kHz.
    if pcm.len() > 16_000 * 15 {
        return Err("Слишком длинный фрагмент речи.".into());
    }
    if stop.load(Ordering::Acquire) {
        return Err("Остановлено".into());
    }
    if LISTENING.load(Ordering::Acquire) {
        return Err(BUSY.into());
    }
    let (reply, receiver) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    submit(pack, Job::Segment { pcm: pcm.to_vec(), cancel: cancel.clone(), reply })?;
    loop {
        match receiver.recv_timeout(Duration::from_millis(25)) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(NO_WORKER.into()),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let busy = LISTENING.load(Ordering::Acquire);
                if busy || stop.load(Ordering::Acquire) {
                    cancel.store(true, Ordering::Release);
                    return Err(if busy { BUSY } else { "Остановлено" }.into());
                }
            }
        }
    }
}

#[test]
fn media_checks_bounds_and_cancellation_before_loading_weights() {
    let missing = Path::new("");
    assert_eq!(transcribe_segment(missing, &[0], &true.into()).unwrap_err(), "Остановлено");
    assert!(transcribe_segment(missing, &vec![0; 240_001], &false.into()).is_err());
    assert_eq!(MODEL_IDLE, Duration::from_secs(90));
}

fn submit(pack: &Path, job: Job) -> Result<(), String> {
    static OWNER: Mutex<Option<mpsc::Sender<Request>>> = Mutex::new(None);
    let request = Request { pack: pack.to_owned(), job };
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

#[cfg(feature = "desktop-lab")]
#[test]
#[ignore = "requires GigaEdge and GigaAM RNN-T; no device, input or network"]
fn synthesized_named_stops() {
    let _apt = crate::Apartment::new().unwrap();
    let pack = crate::lab::speech_pack(&crate::settings::load()).unwrap();
    let speaker = crate::giga::edge::Edge::new().unwrap();
    let mut weights = prepared(&pack, true).unwrap();
    use crate::addressed::Control::*;
    let mut misses=0;
    for (dictate, words, expected) in [
        (true,"Стоп диктовка.",Some(Stop)), (false,"Стоп управление.",Some(Stop)),
        (true,"Стоп живой.",Some(Stop)), (true,"Управление.",Some(Command)),
        (true,"Включи управление.",Some(Command)), (true,"Живой разговор.",Some(Live)),
        (true,"Напиши стоп диктовка.",None), (true,"Стоп.|Диктовка.",Some(Stop)),
    ] {
        let (got, _) = synthetic_clip(&speaker, &mut weights, dictate, words);
        // Only fixed, in-memory GigaEdge utterances, never microphone input.
        let ok = got.len() == 1 && crate::addressed::control(&got[0]) == expected
            && match expected {
                Some(Stop) => crate::duplex::dictated(&got[0])==Some(crate::duplex::Speech::Command("стоп".into())),
                Some(_) => crate::duplex::dictated(&got[0]).is_none(),
                None => matches!(crate::duplex::dictated(&got[0]), Some(crate::duplex::Speech::Literal(_))),
            };
        println!("synthetic control={words} decoded={got:?} accepted={ok}");
        misses+=usize::from(!ok);
    }
    assert_eq!(misses,0);
}

#[cfg(feature = "desktop-lab")]
#[test]
#[ignore = "requires GigaEdge and GigaAM RNN-T; no device, input or network"]
fn warm_command_round_trip() {
    let _apt = crate::Apartment::new().unwrap();
    let pack = crate::lab::speech_pack(&crate::settings::load()).unwrap();
    let speaker = crate::giga::edge::Edge::new().unwrap();
    let mut weights = prepared(&pack, true).unwrap();
    for (dictate, words) in [(true,"Управление"), (false,"Покажи себя"),
        (false,"Стоп"), (true,"Диктовка"), (true,"Сегодня хорошая погода")] {
        let (got, reset_ms) = synthetic_clip(&speaker, &mut weights, dictate, words);
        assert_eq!(got.len(), 1);
        // This ignored fixture contains only the fixed synthetic utterances above.
        assert_eq!(got[0].trim().trim_end_matches(['.', '!', '?']).to_lowercase(), words.to_lowercase());
        println!("dictation={dictate} reset_ms={reset_ms} matched=true");
    }
}

#[cfg(all(test, feature = "desktop-lab"))]
fn synthetic_clip(speaker: &crate::giga::edge::Edge, decoder: &mut Giga, dictate: bool, words: &str) -> (Vec<String>, u128) {
    let mut pcm=Vec::new();
    for part in words.split('|') {
        if !pcm.is_empty() {pcm.extend(std::iter::repeat_n(0,FRAME*27));}
        pcm.extend(speaker.render(part).unwrap());
    }
    let switch = Instant::now();
    decoder.dictation = dictate;
    decoder.reset();
    let mut gate = Gate::new(dictate);
    gate.hotkey = dictate;
    let reset_ms = switch.elapsed().as_millis();
    let mut got = Vec::new();
    let silence = [0i16; FRAME * 24];
    for (i, chunk) in silence.chunks(FRAME).chain(pcm.chunks(FRAME)).chain(silence.chunks(FRAME)).enumerate() {
        let mut block = [0i16; FRAME];
        block[..chunk.len()].copy_from_slice(chunk);
        if let Some((text,_)) = gate.feed(decoder,&block,switch+Duration::from_millis(20*i as u64)).unwrap() {
            got.push(text);
        }
    }
    if let Some((text,_))=gate.flush_prefix(){got.push(text);}
    (got, reset_ms)
}

// Only this thread owns the cached speech model and its native handles.
// Warm-up cannot open a microphone. A cancelled request cannot start a late session.
fn owner(rx: mpsc::Receiver<Request>) {
    let mut cached: Option<(PathBuf, bool, Box<Giga>)> = None;
    loop {
        let req = match rx.recv_timeout(MODEL_IDLE) {
            Ok(r) => r,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                cached = None;
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        if req.job.cancelled() {
            continue;
        }
        // Share the same installed RNN-T weights between commands,
        // dictation and media. CTC remains available for light packs.
        let enhanced = req.pack.join("dictation").is_dir();
        if cached.as_ref().is_none_or(|(path, mode,_)| !reusable_model(path == &req.pack, *mode, enhanced)) {
            cached = None;
            #[cfg(any(feature = "desktop-lab", test))]
            let loading = Instant::now();
            let loaded = prepared(&req.pack, enhanced);
            #[cfg(any(feature = "desktop-lab", test))]
            if matches!(&req.job, Job::Listen(l) if l.playback.is_some()) {
                println!("{}", serde_json::json!({"load_ms":loading.elapsed().as_millis()}));
            }
            match loaded {
                Ok(weights) => cached = Some((req.pack,enhanced, weights)),
                Err(error) => {
                    match req.job {
                        Job::Listen(l) => { let _ = l.events.send(Err(error)); }
                        Job::Segment { reply, .. } => { let _ = reply.send(Err(error)); }
                        #[cfg(feature = "desktop-lab")]
                        Job::Warm => {}
                    }
                    continue;
                }
            }
        }
        if req.job.cancelled() {
            continue;
        }
        let Some((_, _, weights)) = cached.as_mut() else { continue };
        let decoder = weights.as_mut();
        match req.job {
            #[cfg(feature = "desktop-lab")]
            Job::Warm => {}
            Job::Segment { pcm, cancel, reply } => {
                let result = decode_job(decoder, true, |decoder| decode_segment(decoder, &pcm, &cancel));
                let _ = reply.send(result);
            }
            Job::Listen(live) => {
                LISTENING.store(true, Ordering::Release);
                let _lease = MicLease;
                // Normal priority: never preempt Raw Input, RDP or the input hook.
                let result = decode_job(decoder, live.dictate, |decoder| listen_with(decoder, &live));
                let cancelled = live.cancel.load(Ordering::Acquire);
                if let Err(err) = result {
                    if !cancelled {
                        cached = None;
                    }
                    let _ = live.events.send(Err(err));
                }
            }
        }
    }
}

fn decode_job<T>(decoder: &mut Giga, dictate: bool, run: impl FnOnce(&mut Giga) -> T) -> T {
    decoder.dictation = dictate;
    let result = run(decoder);
    // The next job gets the same weights, never the transcript or recurrent state.
    decoder.reset();
    result
}

fn decode_segment(decoder: &mut Giga, pcm: &[i16], cancel: &AtomicBool) -> Result<String, String> {
    for chunk in pcm.chunks(6400) {
        if cancel.load(Ordering::Acquire) {
            return Err("Остановлено".into());
        }
        decoder.accept(chunk)?;
    }
    decoder.finish()
}

fn listen_with(decoder: &mut Giga, live: &Listening) -> Result<(), String> {
    #[cfg(any(feature = "desktop-lab", test))]
    if let Some((paths, ack)) = &live.playback {
        let addressed = live.wake.load(Ordering::SeqCst);
        return play_frames(
            decoder,
            paths,
            &live.cancel,
            addressed,
            live.dictate,
            |file, text, end, focus| {
                live.events
                    .send(Ok((file as u64, text.to_owned(), end, focus, addressed, None)))
                    .map_err(|_| NO_WORKER)?;
                ack.recv().map_err(|_| NO_WORKER.to_string())
            },
        );
    }
    stream(decoder, live)
}

#[cfg(feature = "desktop-lab")]
pub fn warm(pack: &Path) {
    if pack.join("network/streaming.json").is_file() {
        let _ = submit(pack, Job::Warm);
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
    if addressed {
        return true;
    }
    let task = super::drive::spoken(text);
    super::drive::steer::prefix(&task)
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
    let (mut live, rx) = Listening::new(dictate, wake.clone());
    let epoch = live.epoch.clone();
    let cancel = live.cancel.clone();
    let _cancel = StopOnDrop(&cancel);
    let cutoff = dictate.then(|| Arc::new(Cutoff::new()));
    // Register before submitting: the second chord can precede the first PCM.
    // Unregister on exit even if the owner still holds this session's cutoff.
    let _registration = cutoff.as_ref()
        .map(|end| CutoffRegistration::new(&DICTATION_END_REQUEST, end)).transpose()?;
    live.cutoff = cutoff.clone();
    submit(pack, Job::Listen(live))?;
    loop {
        if stop.load(Ordering::Acquire) {
            cancel.store(true, Ordering::Release);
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
                // A decoded phrase can be queued across a disconnect or handoff.
                if can_flush(stop, &epoch, generation) {
                    let origin = focus.filter(|_| bind_origin(addressed, &text)).map(|focus| Origin {
                        hotkey: dictate,
                        delivery: delivery.clone(),
                        focus,
                        generation,
                        epoch: epoch.clone(),
                    });
                    emit(text, end, origin);
                }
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
        let active = gate.active();
        if gate.vad.voiced(frame, active) {
            self.quiet_needed = END_FRAMES
        } else {
            self.quiet_needed = self.quiet_needed.saturating_sub(1)
        }
        true
    }
}

fn stream(decoder: &mut Giga, live: &Listening) -> Result<(), String> {
    let Listening { cancel: stop, epoch, wake, cutoff, .. } = live;
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    let cutoff_time = || cutoff.as_deref().and_then(Cutoff::get);
    let delivery = Arc::new(());
    let emit = |generation, text: String, end, focus, addressed| {
        let pending = (live.dictate && !text.trim().is_empty()).then(|| delivery.clone());
        if live.events.send(Ok((generation, text, end, focus, addressed, pending))).is_err() {
            stop.store(true, Ordering::Release);
        }
    };
    let mut gate = Gate::new(wake.load(Ordering::SeqCst));
    let mut pulse: Option<Instant> = None;
    let remote = session_rdp();
    let mut muted = false;
    let mut switch = ModeSwitch::default();
    let quit = AtomicBool::new(false);
    let (send, recv) = mpsc::sync_channel(50);
    thread::scope(|scope| {
        let read = scope.spawn(|| capture::run_draining(stop, &quit, epoch, send, &delivery));
        let guard = StopOnDrop(&quit);
        let mut current = None;
        loop {
            if stop.load(Ordering::Acquire) {
                break;
            }
            let (generation, pcm) = match recv.recv_timeout(Duration::from_millis(20)) {
                Ok((_, Some((at, _)))) if cutoff_time().is_some_and(|end| at > *end) => break,
                Ok(item) => item,
                Err(mpsc::RecvTimeoutError::Timeout) if cutoff_time().is_some_and(|end| end.elapsed() >= Duration::from_millis(260)) => break,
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
            #[cfg(feature = "desktop-lab")]
            super::lab::acoustic::frame(at, &pcm);
            #[cfg(feature = "desktop-lab")]
            if crate::ui::coach::active() { crate::ui::coach::frame(&pcm); }
            if current != Some(generation) {
                if current.is_some() {
                    switch = ModeSwitch::default();
                    gate.restart(decoder, wake.load(Ordering::SeqCst));
                }
                current = Some(generation);
                // Readiness requires actual PCM, including after a reconnect.
                emit(generation, String::new(), at, None, gate.addressed);
            }
            let required = wake.load(Ordering::SeqCst);
            if required != gate.addressed {
                switch.change(gate.voiced > 0 || gate.wake.is_some(), Instant::now());
                // Reset only the utterance. Do not recycle the model or microphone.
                gate.restart(decoder, required);
            }
            // Drop actual speaker frames before recognition. No microphone
            // restart and no timer running from the start of synthesis.
            if super::feedback::suppress(at, remote, &pcm) {
                if !muted {
                    gate.restart(decoder, required);
                    pulse = None;
                    muted = true;
                }
                continue;
            }
            muted = false;
            if switch.discard(&mut gate, &pcm, at) {
                continue;
            }
            gate.hotkey = cutoff.is_some();
            let Some((text, last_voice)) = gate.feed(decoder, &pcm, at)? else {
                if !gate.addressed
                    && pulse.is_none_or(|p| p.elapsed() >= Duration::from_millis(550))
                    && meaningful(decoder.partial())
                {
                    crate::feedback::user_speaking();
                    PARTIAL.fetch_add(1, Ordering::Release);
                    pulse = Some(Instant::now());
                }
                continue;
            };
            pulse = None;
            if generation == epoch.load(Ordering::Acquire)
                && !stop.load(Ordering::Acquire)
                && gate.addressed == wake.load(Ordering::SeqCst)
            {
                emit(generation, text, last_voice, gate.onset, gate.addressed);
            }
        }
        // Flush only the already-started phrase. Synthetic quiet drives the
        // usual decoder endpoint; no post-toggle speech enters recognition.
        if let Some(end) = cutoff_time()
            && let Some(generation) = current
        {
            let still_current = || can_flush(stop, epoch, generation);
            for _ in 0..max_tail_frames() {
                if !gate.active() || !still_current() {
                    break;
                }
                if let Some((text, last_voice)) = gate.feed(decoder, &[0; FRAME], *end)? {
                    if still_current() {
                        emit(generation, text, last_voice, gate.onset, gate.addressed);
                    }
                    break;
                }
            }
            if still_current()
                && let Some((text, last_voice)) = gate.flush_prefix()
            {
                emit(generation, text, last_voice, gate.onset, gate.addressed);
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
fn cutoff_registration_is_per_session_even_when_old_owner_is_still_alive() {
    let registry = Mutex::new(Weak::new());
    let old = Arc::new(Cutoff::new());
    let old_guard = CutoffRegistration::new(&registry, &old).unwrap();
    assert!(request_finish(&registry));
    assert!(old.get().is_some());
    drop(old_guard);
    // The speech owner can still own the old cutoff after cancellation.
    assert!(!request_finish(&registry));
    let next = Arc::new(Cutoff::new());
    let next_guard = CutoffRegistration::new(&registry, &next).unwrap();
    assert!(next.get().is_none());
    assert!(request_finish(&registry));
    assert!(next.get().is_some());
    drop(next_guard);
    assert!(!request_finish(&registry));

    let first = Arc::new(Cutoff::new());
    let second = Arc::new(Cutoff::new());
    let first_guard = CutoffRegistration::new(&registry, &first).unwrap();
    let second_guard = CutoffRegistration::new(&registry, &second).unwrap();
    drop(first_guard); // Late teardown must not unregister the newer session.
    assert!(request_finish(&registry));
    assert!(first.get().is_none());
    assert!(second.get().is_some());
    drop(second_guard);
    assert!(!request_finish(&registry));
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

#[cfg(any(feature = "desktop-lab", test))]
struct Wave<'a> {
    rate: u32,
    pcm: &'a [u8],
}

#[cfg(any(feature = "desktop-lab", test))]
impl<'a> Wave<'a> {
    fn parse(bytes: &'a [u8]) -> Result<Self, String> {
        const ERROR: &str = "Нужен WAV PCM 16 бит, один канал, 16–48 кГц.";
        let u32le = |s: &[u8]| u32::from_le_bytes(s[..4].try_into().unwrap());
        let (riff, rest) = bytes.split_at_checked(8).ok_or(ERROR)?;
        if &riff[..4] != b"RIFF" {
            return Err(ERROR.into());
        }
        let mut chunks = rest
            .get(..u32le(&riff[4..]) as usize)
            .and_then(|riff| riff.strip_prefix(b"WAVE"))
            .ok_or(ERROR)?;
        let mut rate = None;
        while let Some((header, rest)) = chunks.split_at_checked(8) {
            let size = u32le(&header[4..]) as usize;
            let (data, rest) = rest.split_at_checked(size).ok_or(ERROR)?;
            match &header[..4] {
                b"fmt " if size >= 16 && data[..4] == [1, 0, 1, 0] && data[12..16] == [2, 0, 16, 0] => {
                    let hz = u32le(&data[4..]);
                    if (16_000..=48_000).contains(&hz) && hz.is_multiple_of(FRAMES_PER_SECOND) {
                        rate = Some(hz);
                    }
                }
                b"data" if size > 0 && size.is_multiple_of(2) => return Ok(Self { rate: rate.ok_or(ERROR)?, pcm: data }),
                _ => {}
            }
            chunks = rest.get(size % 2..).ok_or(ERROR)?;
        }
        Err(ERROR.into())
    }

    fn frame_samples(&self) -> usize {
        (self.rate / FRAMES_PER_SECOND) as usize
    }

    fn frames(&self, tail: u32) -> impl Iterator<Item = &'a [u8]> {
        self.pcm
            .chunks(self.frame_samples() * 2)
            .chain(std::iter::repeat_n(&[][..], tail as usize))
    }
}

#[cfg(any(feature = "desktop-lab", test))]
fn read_wav(path: &Path) -> io::Result<Vec<u8>> {
    let mut bytes = Vec::new();
    std::fs::File::open(path)?.take(128 * 1024 * 1024).read_to_end(&mut bytes)?;
    Ok(bytes)
}

#[cfg(any(feature = "desktop-lab", test))]
fn pcm_frame(data: &[u8], frame: &mut [i16]) {
    let (pairs, _) = data.as_chunks::<2>();
    let (samples, padding) = frame.split_at_mut(pairs.len());
    for (sample, &pair) in samples.iter_mut().zip(pairs) {
        *sample = i16::from_le_bytes(pair);
    }
    padding.fill(0);
}

#[test]
fn wav_validates_chunks_and_pads_reused_frames() {
    let mut bytes = b"RIFF\0\0\0\0WAVEJUNK\x01\0\0\0a\0fmt \x10\0\0\0\x01\0\x01\0".to_vec();
    let rate = bytes.len();
    bytes.extend(16_000u32.to_le_bytes());
    bytes.extend(32_000u32.to_le_bytes());
    bytes.extend(b"\x02\0\x10\0data\x04\0\0\0\xff\xff\x02\0");
    let riff_size = (bytes.len() - 8) as u32;
    bytes[4..8].copy_from_slice(&riff_size.to_le_bytes());
    let wave = Wave::parse(&bytes).unwrap();
    assert_eq!(wave.rate, 16_000);
    let mut frame = vec![9; wave.frame_samples()];
    assert_eq!(frame.len(), 320);
    let mut frames = wave.frames(1);
    pcm_frame(frames.next().unwrap(), &mut frame);
    assert_eq!(&frame[..2], &[-1, 2]);
    assert!(frame[2..].iter().all(|&x| x == 0));
    pcm_frame(frames.next().unwrap(), &mut frame);
    assert!(frame.iter().all(|&x| x == 0));
    assert!(frames.next().is_none());
    drop(frames);

    assert!(Wave::parse(&bytes[..bytes.len() - 1]).is_err());
    bytes[rate..rate + 4].copy_from_slice(&16_001u32.to_le_bytes());
    assert!(Wave::parse(&bytes).is_err());
}

#[cfg(feature = "desktop-lab")]
pub fn transcribe(pack: &Path, wav: &Path) -> Result<String, String> {
    let bytes = read_wav(wav).map_err(|e| e.to_string())?;
    let wave = Wave::parse(&bytes)?;
    let mut decoder = Giga::new(pack)?;
    let mut gate = Gate::new(false);
    let mut text = Vec::new();
    let mut frame = vec![0; wave.frame_samples()];
    for data in wave.frames(END_FRAMES) {
        pcm_frame(data, &mut frame);
        if let Some((line, _)) = gate.feed(&mut decoder, &frame, Instant::now())? {
            text.push(line);
        }
    }
    Ok(text.join("\n"))
}

/// Replay only explicit PCM files at capture cadence. No microphone or actions.
#[cfg(feature = "desktop-lab")]
pub fn benchmark(pack: &Path, paths: &[OsString]) -> Result<(), String> {
    replay_pcm(pack, paths, &AtomicBool::new(false), |_, _, _| Ok(()))
}

#[cfg(feature = "desktop-lab")]
pub(super) fn trial_audio(
    pack: &Path,
    paths: &[OsString],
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

#[cfg(any(feature = "desktop-lab", test))]
fn monitored_replay(
    pack: &Path,
    paths: &[OsString],
    stop: &AtomicBool,
    dictate: bool,
    accept: impl FnMut(usize, &str, Instant, Option<Origin>) -> Result<(), String>,
) -> Result<(), String> {
    let done = AtomicBool::new(false);
    thread::scope(|s| {
        s.spawn(|| capture::track_owners(&done));
        let _finish = StopOnDrop(&done);
        playback(pack, paths, stop, true, dictate, accept)
    })
}
#[cfg(feature = "desktop-lab")]
pub fn replay_pcm(
    pack: &Path,
    paths: &[OsString],
    stop: &AtomicBool,
    mut accept: impl FnMut(usize, &str, Instant) -> Result<(), String>,
) -> Result<(), String> {
    replay_mode(pack, paths, stop, false, |file, text, end, _| accept(file, text, end))
}

#[cfg(feature = "desktop-lab")]
pub fn replay_mode(
    pack: &Path,
    paths: &[OsString],
    stop: &AtomicBool,
    addressed: bool,
    accept: impl FnMut(usize, &str, Instant, Option<Origin>) -> Result<(), String>,
) -> Result<(), String> {
    playback(pack, paths, stop, addressed, false, accept)
}

// A single explicit WAV, restricted to an empty, focused Chrome address bar
// in a caller-bound test process. Never synthesize Enter or read back an address.
#[cfg(feature = "desktop-lab")]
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

#[cfg(any(feature = "desktop-lab", test))]
pub fn replay_dictation(
    pack: &Path,
    paths: &[OsString],
    stop: &AtomicBool,
    accept: impl FnMut(usize, &str, Instant, Option<Origin>) -> Result<(), String>,
) -> Result<(), String> {
    monitored_replay(pack, paths, stop, true, accept)
}

#[cfg(any(feature = "desktop-lab", test))]
fn playback(
    pack: &Path,
    paths: &[OsString],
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
    let (mut live, rx) = Listening::new(dictate, Arc::new(AtomicBool::new(addressed)));
    let (ack, acks) = mpsc::channel();
    let epoch = live.epoch.clone();
    let cancel = live.cancel.clone();
    let _cancel = StopOnDrop(&cancel);
    live.playback = Some((paths.to_vec(), acks));
    submit(pack, Job::Listen(live))?;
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
#[cfg(any(feature = "desktop-lab", test))]
fn play_frames(
    decoder: &mut Giga,
    paths: &[OsString],
    stop: &AtomicBool,
    addressed: bool,
    dictate: bool,
    mut accept: impl FnMut(usize, &str, Instant, Option<super::addressed::Focus>) -> Result<(), String>,
) -> Result<(), String> {
    use serde_json::json;
    for (file, path) in paths.iter().enumerate() {
        let bytes = read_wav(Path::new(path)).map_err(|e| e.to_string())?;
        let wave = Wave::parse(&bytes)?;
        if wave.rate != RATE {
            return Err("Для замера нужен WAV PCM 24 кГц, моно, 16 бит.".into());
        }
        decoder.reset();
        let mut gate = Gate::new(addressed);
        gate.hotkey = dictate;
        let mut count = 0usize;
        let start = Instant::now();
        let mut frame = [0; FRAME];
        for (index, data) in wave.frames(max_tail_frames()).enumerate() {
            if stop.load(Ordering::Acquire) {
                return Err("Остановлено".into());
            }
            pcm_frame(data, &mut frame);
            // Anchor to a fixed clock so a slow decode cannot hide queue delay.
            let at = start + Duration::from_millis((index as u64 + 1) * u64::from(FRAME_MS));
            if let Some(wait) = at.checked_duration_since(Instant::now()) {
                thread::sleep(wait);
            }
            if let Some((text, end)) = gate.feed(decoder, &frame, at)? {
                let elapsed_ms = end.elapsed().as_millis();
                if dictate && let Some(control) = crate::addressed::control(&text) {
                    println!("mode_control={control:?}");
                }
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
        if let Some((text,end))=gate.flush_prefix() {
            accept(file,&text,end,gate.onset)?;
            count+=1;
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
#[cfg(feature = "desktop-lab")]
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
    #[cfg(feature = "desktop-lab")]
    if let Some(path) = crate::lab::LIVE_WAV.get() {
        let data = std::fs::read(path).map_err(|_| "Нет тестового WAV")?;
        let wave = Wave::parse(&data)?;
        if wave.rate != RATE || wave.pcm.len() > RATE as usize * 2 * 90 {
            return Err("Нужен тестовый WAV 24 кГц до 90 с.".into());
        }
        let start = Instant::now();
        for (i, chunk) in wave.pcm.as_chunks::<{ FRAME * 2 }>().0.iter().enumerate() {
            if stop.load(Ordering::Acquire) || quit.load(Ordering::Acquire) {
                return Ok(());
            }
            let mut frame = [0; FRAME];
            pcm_frame(chunk, &mut frame);
            if tx
                .send((epoch.load(Ordering::Acquire), Some((Instant::now(), frame))))
                .is_err()
            {
                break;
            }
            thread::sleep(Duration::from_millis((i as u64 + 1) * u64::from(FRAME_MS)).saturating_sub(start.elapsed()));
        }
        return Ok(());
    }
    capture::run(stop, quit, epoch, tx)
}

// Explicit offline fixtures only. Never called by microphone capture.
#[cfg(feature = "desktop-lab")]
pub fn compare_asr(pack: &Path, paths: &[OsString]) -> Result<(), String> {
    for (name, mode) in [("raw_ctc", 0), ("e2e", 1), ("rnnt", 2)] {
        if (mode == 2 && !pack.join("dictation").is_dir()) || (mode == 1 && !pack.join("network/e2e.f32").is_file()) {
            continue;
        }
        let mut decoder = Giga::profile(pack, mode == 2)?;
        decoder.dictation = mode != 0;
        for (i, path) in paths.iter().enumerate() {
            let bytes = read_wav(Path::new(path)).map_err(|_| "WAV")?;
            let wave = Wave::parse(&bytes)?;
            let tails: &[bool] = if mode == 2 { &[false] } else { &[true, false] };
            for &previous in tails {
                let start = Instant::now();
                let mut frame = vec![0; wave.frame_samples()];
                for data in wave.frames(0) {
                    pcm_frame(data, &mut frame);
                    decoder.accept(&resample(&frame))?;
                }
                let text = if previous { decoder.reference_tail()? } else { decoder.finish()? };
                println!("{}", serde_json::json!({
                    "head": name, "previous_tail": previous, "sample": i + 1, "text": text, "ms": start.elapsed().as_millis()
                }));
            }
        }
    }
    Ok(())
}

#[test]
fn dictation_joins_only_isolated_stop_at_same_focus(){
    let mut gate=Gate::new(true);
    gate.onset=Some((5,12));
    let now=Instant::now();
    assert!(gate.dictate_segment("Стоп.".into(),now).is_none());
    let (joined,_)=gate.dictate_segment("Диктовка.".into(),now+Duration::from_millis(800)).unwrap();
    assert_eq!(crate::addressed::control(&joined),Some(crate::addressed::Control::Stop));
    assert!(gate.dictate_segment("стоп".into(),now).is_none());
    assert_eq!(gate.flush_prefix().unwrap().0,"стоп");
    assert!(gate.dictate_segment("стоп".into(),now).is_none());
    gate.onset=Some((6,12));
    assert_eq!(gate.dictate_segment("другой текст".into(),now).unwrap().0,"другой текст");
}
