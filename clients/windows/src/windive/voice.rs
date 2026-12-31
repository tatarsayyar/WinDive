//! Russian speech input. No microphone access from the WAV test path.
mod capture;
pub(crate) mod kws;
pub(crate) mod transcribe;
pub(crate) mod tiny;
pub(crate) mod vocab;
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
#[cfg(feature="desktop-lab")]
use std::io::Read;
use std::{
    collections::VecDeque,
    path::Path,
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
// Both paths receive complete 20 ms blocks; each block is exactly 320 samples
// at 16 kHz. Clean 3-tap anti-aliased linear decimation
// preserves crisp Russian consonants (4-7 kHz) instead of smearing them with boxcar.
pub(crate) fn resample(pcm: &[i16]) -> [i16; 320] {
    let mut output = [0; 320];
    let n = pcm.len();
    if n == 0 {
        return output;
    }
    if n == 320 {
        output.copy_from_slice(pcm);
        return output;
    }
    let step = n as f32 / 320.0;
    let last = n - 1;
    let filtered = |idx: usize| -> f32 {
        let l = f32::from(pcm[idx.saturating_sub(1)]);
        let c = f32::from(pcm[idx]);
        let r = f32::from(pcm[(idx + 1).min(last)]);
        0.25 * l + 0.5 * c + 0.25 * r
    };
    for (i, sample) in output.iter_mut().enumerate() {
        let pos = (i as f32 + 0.5) * step - 0.5;
        let idx = (pos.max(0.0) as usize).min(last);
        let next = (idx + 1).min(last);
        let frac = (pos - idx as f32).clamp(0.0, 1.0);
        let v = filtered(idx) * (1.0 - frac) + filtered(next) * frac;
        *sample = v.round().clamp(-32768.0, 32767.0) as i16;
    }
    output
}
const RATE: u32 = 24_000;
const FRAME: usize = RATE as usize / 50; // 20 ms
// An undecided endpoint may extend VAD by at most 80 ms for commands, or 320 ms
// for natural mid-sentence dictation pauses (up to 1000 ms total).
#[cfg(test)]
const EOU_TAIL_FRAMES: u32 = 4;
#[cfg(test)]
const DICTATION_EOU_TAIL: u32 = 16;
const END_FRAMES: u32 = 21; // 420 ms for a command, including short pauses.
#[cfg(test)]
const DRAIN_QUIET: u32 = 11; // 220 ms before speculative tail decode
#[cfg(test)]
const DICTATION_END: u32 = 34; // 680 ms natural end-of-phrase pause in dictation (1000 ms with mid-clause EOU)
#[test]
fn quiet_tail_overlaps_the_pause_guard() {
    assert!(DRAIN_QUIET * 20 >= 200);
    assert!(DICTATION_END >= 20 && DICTATION_END * 20 <= 700);
    assert!(DICTATION_EOU_TAIL >= EOU_TAIL_FRAMES);
    let flush = DICTATION_END.max(END_FRAMES) + DICTATION_EOU_TAIL.max(EOU_TAIL_FRAMES) + 2;
    assert!(flush > DICTATION_END + DICTATION_EOU_TAIL);
}
// Compute RMS after a 1st-order ~230 Hz high-pass filter (at 24 kHz) so DC bias,
// laptop desk thumps, key clicks, breath puffs, and AGC ramps do not fake speech
// energy, while human speech formants (300-3400 Hz) pass at full strength.
fn speech_band_rms(frame: &[i16], prev_x: &mut f32, prev_y: &mut f32) -> f32 {
    if frame.is_empty() {
        return 0.0;
    }
    const ALPHA: f32 = 0.94;
    let mut sum = 0.0f32;
    let mut px = *prev_x;
    let mut py = *prev_y;
    for &s in frame {
        let x = f32::from(s);
        let y = ALPHA * (py + x - px);
        px = x;
        py = y;
        sum += y * y;
    }
    *prev_x = px;
    *prev_y = py;
    (sum / frame.len() as f32).sqrt()
}

// Fraction of adjacent sample sign changes in [0.0, 1.0]. Broadband hiss / white
// noise sits near ~0.50; voiced human speech (vowels/formants at 24 kHz) is < 0.28.
fn zcr(frame: &[i16]) -> f32 {
    if frame.len() < 2 {
        return 0.0;
    }
    let crossings = frame
        .windows(2)
        .filter(|w| (w[0] >= 0) != (w[1] >= 0))
        .count();
    crossings as f32 / (frame.len() - 1) as f32
}

// ASR models trained on conversational audio occasionally emit short isolated
// backchannels or caption artifacts ("Okay.", "Mm-hmm.", "Субтитры") on brief
// low-SNR breaths/key-clicks/AGC ramps. Reject only on short/weak clips; real
// Russian words or full sentences pass untouched.
pub(super) fn rnnt_noise_hallucination(text: &str, voiced_frames: u32, peak_rms: f32, noise_floor: f32) -> bool {
    let clean = text
        .trim()
        .trim_matches(|c: char| !c.is_alphanumeric() && c != '-')
        .to_lowercase();
    let filler = matches!(
        clean.as_str(),
        "okay" | "ok" | "mm-hmm" | "mmhmm" | "uh-huh" | "uhhuh" | "hmm" | "mmm" | "um" | "uh" | "oh" | "ah"
            | "субтитры" | "продолжение следует" | "подписывайтесь"
    );
    filler && (voiced_frames < 32 || peak_rms < (noise_floor * 4.5).max(900.0))
}

#[derive(Default)]
struct AdaptiveVad {
    noise: f32,
    seen: u32,
    hp_x: f32,
    hp_y: f32,
    levels: VecDeque<f32>,
}
impl AdaptiveVad {
    fn voiced(&mut self, frame: &[i16], active: bool) -> bool {
        self.detect(frame, active, rms(frame), zcr(frame))
    }
    fn detect(&mut self, frame: &[i16], active: bool, raw: f32, rate: f32) -> bool {
        let band = speech_band_rms(frame, &mut self.hp_x, &mut self.hp_y);
        // Use speech-band energy on onset to block low-freq breath/thumps/AGC ramps;
        // once active, allow soft consonant/vowel tails via raw/band max.
        let level = if active { band.max(raw * 0.6) } else { band };
        self.seen = self.seen.saturating_add(1);
        if self.levels.len() == 40 {
            self.levels.pop_front();
        }
        self.levels.push_back(level);
        let mut sorted = [0.0f32; 40];
        let n = self.levels.len();
        sorted[..n].copy_from_slice(self.levels.make_contiguous());
        sorted[..n].sort_unstable_by(f32::total_cmp);
        let low = sorted[n / 8];
        // Seed the noise floor conservatively on session start and FREEZE it during
        // active speech so continuous steady Russian speech is never absorbed into noise.
        if self.seen == 1 {
            self.noise = level.min(180.0);
        } else if !active {
            if low < self.noise {
                self.noise += 0.3 * (low - self.noise);
            } else if n >= 5 && sorted[n / 2] <= low * 1.45 + 12.0 {
                self.noise += 0.5 * (low - self.noise);
            } else if level <= 220.0 {
                self.noise += 0.15 * (low - self.noise);
            }
        }
        // Only guard the very first 80 ms (4 frames) against hotkey mechanical click
        // while letting normal-volume opening speech trigger immediately without clipping.
        if self.seen < 4 && !active {
            return level > (self.noise * 2.6).max(450.0) && rate < 0.36;
        }
        // A quiet digital input can have peaks below the fixed onset floor.
        // Lower it only after observing a quiet background, never for room noise.
        let floor = if n >= 5 { (self.noise / 18.0).clamp(0.25, 1.0) } else { 1.0 };
        let threshold = if active {
            (self.noise * 1.35).clamp(45. * floor, 1400.)
        } else {
            (self.noise * 2.25).clamp(95. * floor, 1600.)
        };
        // A high-pass tail alone cannot start speech or extend digital silence.
        let above = raw > 0.0 && level > threshold.max(self.noise * if active { 1.12 } else { 1.35 });
        // Reject broadband white hiss (ZCR ~0.50) on onset while letting bright
        // Russian fricatives ("с", "ш", "щ", "ч", "ф", "ц" up to ~0.44) trigger cleanly.
        if !active && rate >= 0.45 {
            return false;
        }
        above
    }
}

fn rms(frame: &[i16]) -> f32 {
    (frame.iter().map(|&x| f32::from(x).powi(2)).sum::<f32>() / frame.len() as f32).sqrt()
}

#[test]
fn voice_detection_respects_pauses_and_silence() {
    let mut detector = AdaptiveVad::default();
    for _ in 0..40 {
        assert!(!detector.voiced(&[2; FRAME], false));
    }
    let speech: [i16; FRAME] = std::array::from_fn(|i| ((i as f32 * 0.22).sin() * 1800.0) as i16);
    assert!(detector.voiced(&speech, false));
    assert!(!detector.voiced(&[0; FRAME], true));
    assert!(END_FRAMES * 20 > 350);
    // Cold-start room noise (~150 RMS) and broadband hiss (high ZCR) must never trigger onset.
    let mut cold = AdaptiveVad::default();
    let mut seed: u32 = 0x1234_5678;
    for _ in 0..30 {
        let mut hiss = [0i16; FRAME];
        for s in &mut hiss {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let u = ((seed >> 16) as f32 / 32768.0) - 1.0;
            *s = (u * 260.0) as i16;
        }
        assert!(!cold.voiced(&hiss, false));
    }
    assert!(rnnt_noise_hallucination("Okay.", 12, 420.0, 150.0));
    assert!(rnnt_noise_hallucination("Mm-hmm.", 15, 500.0, 150.0));
    assert!(!rnnt_noise_hallucination("Смотри.", 12, 420.0, 150.0));
    assert!(!rnnt_noise_hallucination("Okay, open browser", 45, 1800.0, 150.0));
    // Early cold speech on frame 1 must NOT poison noise floor and clip soft continuation.
    let mut early = AdaptiveVad::default();
    let loud_start: [i16; FRAME] = std::array::from_fn(|i| ((i as f32 * 0.22).sin() * 2000.0) as i16);
    let soft_cont: [i16; FRAME] = std::array::from_fn(|i| ((i as f32 * 0.22).sin() * 480.0) as i16);
    assert!(early.voiced(&loud_start, false));
    assert!(early.voiced(&soft_cont, true));
}

#[derive(Default)]
struct Gate {
    hotkey: bool,
    pending_stop: Option<(String, Instant, super::addressed::Focus)>,
    vad: AdaptiveVad,
    addressed: bool,
    wake: Option<super::addressed::Wake>,
    onset: Option<super::addressed::Focus>,
    voiced: u32,
    last_voice: Option<Instant>,
}
impl Gate {
    fn new(addressed: bool) -> Self {
        Self {
            addressed,
            ..Default::default()
        }
    }

    // Only the isolated stop prefix is held. Ordinary prose is never delayed.
    // Join across a brief acoustic boundary, never across a change of focus.
    fn flush_prefix(&mut self) -> Option<(String, Instant)> {
        let (text, end, focus)=self.pending_stop.take()?;
        self.onset=Some(focus);
        Some((text,end))
    }

    fn dictate_segment(&mut self, text:String, end:Instant)->Option<(String,Instant)> {
        let focus = self.onset?;
        if let Some((first,_,owner))=self.pending_stop.take() && owner==focus {
            return Some((format!("{first} {text}"), end));
        }
        if super::addressed::bare_stop(&text) {
            self.pending_stop=Some((text,end,focus));
            return None;
        }
        Some((text,end))
    }
    fn recognized(&mut self,text:String,end:Instant,keep:bool,short_reply:bool,dictation:bool)->Option<(String,Instant)>{
        // Dictation is literal, including a standalone "Компьютер".
        // Only the mode controller may interpret the explicit stop chord.
        if dictation {
            if keep && !text.is_empty() && self.hotkey {
                return self.dictate_segment(text,end);
            }
            return (keep && !text.is_empty()).then_some((text, end));
        }
        let wake = self.wake.take();
        if keep && self.addressed && super::addressed::name_only(&text) {
            self.wake = self.onset.map(|focus| super::addressed::Wake::new(end, focus));
            super::health(format_args!("wake_only"));
            return None;
        }
        if short_reply && (super::addressed::stop_word(&text) || super::addressed::stop_request(&text)) {
            return Some(("Компьютер, стоп".into(), end));
        }
        if !keep || text.is_empty() {
            return None;
        }
        if wake.is_some_and(|name| name.current(self.onset)) && super::addressed::addressed(&text).is_none() {
            return Some((format!("Компьютер, {text}"), end));
        }
        Some((text, end))
    }
}

pub(super) const MODEL_IDLE: Duration = Duration::from_secs(45);
#[cfg(all(test,feature="desktop-lab"))]
const SPEECH_IDLE: Duration = Duration::from_secs(300);

#[cfg(all(test,feature="desktop-lab"))]
fn idle_wait(elapsed: Duration, listened: bool, spare: impl FnOnce() -> bool) -> Duration {
    if elapsed < MODEL_IDLE { return MODEL_IDLE - elapsed; }
    if !listened || elapsed >= SPEECH_IDLE || !spare() { return Duration::ZERO; }
    (SPEECH_IDLE - elapsed).min(Duration::from_secs(15))
}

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
    #[cfg(feature="desktop-lab")]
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

    pub(super) fn same_window(&self) -> bool {
        self.epoch.load(Ordering::Acquire) == self.generation
            && self.focus.0 != 0
            && self.focus.0 == crate::scene::window()
    }

    // Never adopt a different foreground window during an utterance.
    pub(super) fn refresh_for_dictation(&mut self) -> bool {
        let hwnd = self.focus.0;
        if !self.hotkey || !self.same_window() { return false; }
        if hwnd == 0 || crate::duplex::is_desktop_or_shell(hwnd) {
            return false;
        }
        let pid = crate::platform::win::probe::owner_of(crate::platform::win::probe::hwnd(hwnd)).0;
        if pid == 0 || pid == std::process::id() {
            return false;
        }
        let now = speech_input(true);
        if now == u64::MAX {
            return false;
        }
        self.focus.1 = now;
        true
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

type VoiceEvent = Result<(u64, String, Instant, Option<super::addressed::Focus>, bool, Option<Arc<()>>, bool), String>;
type Frames = mpsc::Receiver<(u64, Option<(Instant, [i16; FRAME])>)>;
struct Microphone {
    frames: Frames,
    delivery: Weak<()>,
    quit: Arc<AtomicBool>,
    reader: Option<thread::JoinHandle<Result<(), String>>>,
}
impl Drop for Microphone {
    fn drop(&mut self) { self.quit.store(true, Ordering::Release); }
}
impl Microphone {
    // Only explicit listening starts WASAPI. Buffer up to 20s while the
    // decoder loads. On overflow the capture loop invalidates the whole epoch.
    fn start(stop: Arc<AtomicBool>, epoch: Arc<AtomicU64>, events: mpsc::Sender<VoiceEvent>) -> Result<Self,String> {
        static ACTIVE: AtomicBool = AtomicBool::new(false);
        let (send,frames) = mpsc::sync_channel(1000);
        let ticket = Arc::new(());
        let delivery = Arc::downgrade(&ticket);
        let quit = Arc::new(AtomicBool::new(false));
        let done = quit.clone();
        let reader = thread::Builder::new().name("WinDive-Capture".into()).spawn(move || {
            if ACTIVE.swap(true,Ordering::AcqRel) { return Err("Микрофон занят".into()); }
            struct Lease;
            impl Drop for Lease { fn drop(&mut self) { ACTIVE.store(false,Ordering::Release); } }
            let _lease = Lease;
            capture::run_draining(&stop, &done, &epoch, send, &ticket, || {
                let _ = events.send(Ok((epoch.load(Ordering::Acquire),String::new(),Instant::now(),None,false,None,false)));
            })
        }).map_err(|_| NO_WORKER)?;
        Ok(Self { frames, delivery, quit, reader:Some(reader) })
    }
}

struct Listening {
    mic: Option<Microphone>,
    live_mic: bool,
    cutoff: Option<Arc<Cutoff>>,
    dictate: Arc<AtomicBool>,
    wake: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    epoch: Arc<AtomicU64>,
    events: mpsc::Sender<VoiceEvent>,
    #[cfg(feature = "desktop-lab")]
    playback: Option<Frames>,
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

pub(super) fn transcribe_segment(pcm: &[i16], stop: &AtomicBool) -> Result<String, String> {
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
    crate::brain::google_file(pcm,stop)
}

#[test]
fn media_checks_bounds_and_cancellation_before_loading_weights() {
    assert_eq!(transcribe_segment(&[0], &true.into()).unwrap_err(), "Остановлено");
    assert!(transcribe_segment(&vec![0; 240_001], &false.into()).is_err());
}

#[test]
#[cfg(feature="desktop-lab")]
fn decoder_wait_is_bounded_and_yields_under_pressure() {
    let wait = |s, live, free| idle_wait(Duration::from_secs(s), live, || free).as_secs();
    assert_eq!(wait(0, false, true), 45);
    assert_eq!(wait(45, false, true), 0);
    assert_eq!(wait(45, true, true), 15);
    assert_eq!(wait(60, true, false), 0);
    assert_eq!(wait(299, true, true), 1);
    assert_eq!(wait(300, true, true), 0);
}

// A primed RNN-T can decode commands with the command VAD and punctuation
// rules. The reverse is not true: CTC must not replace enhanced dictation.
#[cfg(all(test,feature="desktop-lab"))]
fn reusable_model(same_pack: bool, enhanced: bool, want_enhanced: bool) -> bool {
    same_pack && (enhanced || !want_enhanced)
}

#[test]
#[cfg(feature="desktop-lab")]
fn mode_switch_reuses_only_compatible_weights() {
    assert!(reusable_model(true, true, false));
    assert!(reusable_model(true, true, true));
    assert!(!reusable_model(true, false, true));
    assert!(!reusable_model(false, true, false));
}

fn listen_cloud(live:&mut Listening)->Result<(),String>{
    if LISTENING.swap(true,Ordering::AcqRel){return Err("Микрофон занят".into())}
    let _lease=MicLease;
    #[cfg(feature = "desktop-lab")]
    debug_assert!(live.playback.is_none(), "microphone and replay are mutually exclusive");
    let mut mic = live.mic.take().ok_or(NO_WORKER)?;
    let emit=|generation, text:String, end, focus, addressed, literal| {
            let pending = (live.dictate.load(Ordering::Acquire) && !text.trim().is_empty()).then(|| mic.delivery.upgrade()).flatten();
            if live.events.send(Ok((generation, text, end, focus, addressed, pending, literal))).is_err() {
                live.cancel.store(true, Ordering::Release)
            }
        };
    let result=transcribe::stream(live,&mic.frames,emit);
    mic.quit.store(true,Ordering::Release);
    let capture = mic.reader.take().ok_or(NO_WORKER)?.join().map_err(|_| "Ошибка потока захвата.")?;
    result.and(capture)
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

#[cfg(feature = "desktop-lab")]
static LAST_INPUT_OK: Mutex<Option<Instant>> = Mutex::new(None);

#[cfg(feature = "desktop-lab")]
pub(super) fn check_input(stop: &AtomicBool) -> Result<(), String> {
    // Skip redundant COM endpoint re-enumeration when switching Choose -> Dictate/Commands
    // within 10 seconds of a confirmed working microphone.
    if LAST_INPUT_OK.lock().ok().and_then(|g| *g).is_some_and(|t| t.elapsed() < Duration::from_secs(10)) {
        return Ok(());
    }
    let res = await_input(stop, begin_input_check()?, Duration::from_secs(4));
    if res.is_ok() && let Ok(mut g) = LAST_INPUT_OK.lock() {
        *g = Some(Instant::now());
    }
    res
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
    // Dictation origin refreshes only for live audio generation (never stale generation).
    let ep2 = Arc::new(AtomicU64::new(5));
    let mut dict_origin = Origin { hotkey: true, delivery: None, focus: (0, 10), epoch: ep2.clone(), generation: 5 };
    ep2.fetch_add(1, Ordering::SeqCst);
    assert!(!dict_origin.refresh_for_dictation()); // stale audio generation rejected
    dict_origin.focus.0 = 42;
    assert!(!dict_origin.same_window()); // stale audio generation rejected
}

pub fn timed_with_wake(
    stop: &AtomicBool,
    wake: Arc<AtomicBool>,
    dictate: Arc<AtomicBool>,
    mut emit: impl FnMut(String, Instant, Option<Origin>, bool),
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
    let cutoff = Some(Arc::new(Cutoff::new()));
    // Register before submitting. The second chord may arrive while the first
    // PCM event is still queued behind a cold decoder or an RDP handoff.
    if let Some(end) = &cutoff {
        *DICTATION_END_REQUEST.lock().map_err(|_| NO_WORKER)? = Arc::downgrade(end);
    }
    if !tiny::ready(){super::settings::require_speech()?;}
    let mut live=Listening{
        mic: Some(Microphone::start(cancel.clone(),epoch.clone(),events.clone())?),
        live_mic: true,
        dictate: dictate.clone(),wake:wake.clone(),cutoff:cutoff.clone(),
        #[cfg(feature="desktop-lab")]
        playback:None,
        cancel,events,epoch:epoch.clone(),
    };
    thread::Builder::new().name("WinDive-Transcribe".into()).spawn(move||{
        if let Err(e)=listen_cloud(&mut live){let _=live.events.send(Err(e));}
    }).map_err(|_|NO_WORKER)?;
    loop {
        if stop.load(Ordering::Acquire) {
            guard.0.store(true, Ordering::Release);

            // The single owner serializes capture and observes this cancel token.
            return Ok(());
        }
        match rx.recv_timeout(Duration::from_millis(12)) {
            Ok(Ok((generation, text, end, focus, addressed, delivery, literal))) => {
                // Never reinterpret a queued dictated sentence as an instruction.
                if !text.trim().is_empty() && addressed != wake.load(Ordering::SeqCst) {
                    continue;
                }
                forward_event(generation, text, end, &epoch, stop, &mut |text, end| {
                    let origin = focus.filter(|_| bind_origin(addressed, &text)).map(|focus| Origin {
                        hotkey: dictate.load(Ordering::Acquire),
                        delivery: delivery.clone(),
                        focus,
                        generation,
                        epoch: epoch.clone(),
                    });
                    emit(text, end, origin, literal)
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

pub(crate) fn wave(buf: &[u8]) -> Result<(u32, &[u8]), String> {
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

#[cfg(feature = "desktop-lab")]
pub fn transcribe(wav: &std::ffi::OsString) -> Result<String, String> {
    let mut text = Vec::new();
    replay_pcm(std::slice::from_ref(wav), &false.into(), |_, s, _| {
        text.push(s.to_owned());
        Ok(())
    })?;
    Ok(text.join(" "))
}

#[cfg(feature = "desktop-lab")]
pub fn benchmark(paths: &[std::ffi::OsString]) -> Result<(), String> {
    replay_pcm(paths, &AtomicBool::new(false), |_, _, _| Ok(()))
}

#[cfg(feature = "desktop-lab")]
pub(super) fn trial_audio(
    paths: &[std::ffi::OsString],
    stop: &AtomicBool,
    dictate: bool,
    mut emit: impl FnMut(String, Instant, Option<Origin>),
) -> Result<(), String> {
    monitored_replay(paths, stop, dictate, |index, text, end, origin| {
        println!("sample={}", index + 1);
        emit(text.to_owned(), end, origin);
        Ok(())
    })
}

#[cfg(feature = "desktop-lab")]
fn monitored_replay(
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
        playback(paths, stop, true, dictate, accept)
    })
}
#[cfg(feature = "desktop-lab")]
pub fn replay_pcm(
    paths: &[std::ffi::OsString],
    stop: &AtomicBool,
    mut accept: impl FnMut(usize, &str, Instant) -> Result<(), String>,
) -> Result<(), String> {
    replay_mode(paths, stop, false, |file, text, end, _| accept(file, text, end))
}

#[cfg(feature = "desktop-lab")]
pub fn replay_mode(
    paths: &[std::ffi::OsString],
    stop: &AtomicBool,
    addressed: bool,
    accept: impl FnMut(usize, &str, Instant, Option<Origin>) -> Result<(), String>,
) -> Result<(), String> {
    playback(paths, stop, addressed, false, accept)
}

// A single explicit WAV, restricted to an empty, focused Chrome address bar
// in a caller-bound test process. Never synthesize Enter or read back an address.
#[cfg(feature = "desktop-lab")]
pub fn check_address(clip: &std::ffi::OsString, expected: &str) -> Result<(), String> {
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
    let outcome = replay_dictation(std::slice::from_ref(clip), &stop, |_, text, end, origin| {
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

#[cfg(feature = "desktop-lab")]
pub fn replay_dictation(
    paths: &[std::ffi::OsString],
    stop: &AtomicBool,
    accept: impl FnMut(usize, &str, Instant, Option<Origin>) -> Result<(), String>,
) -> Result<(), String> {
    monitored_replay(paths, stop, true, accept)
}

#[cfg(feature = "desktop-lab")]
fn playback(
    paths: &[std::ffi::OsString],
    stop: &AtomicBool,
    addressed: bool,
    dictate: bool,
    mut accept: impl FnMut(usize, &str, Instant, Option<Origin>) -> Result<(), String>,
) -> Result<(), String> {
    if paths.is_empty() {
        return Err("Укажите хотя бы один WAV.".into());
    }
    // Desktop replay is local-only, even when cloud speech is authorized.
    if !tiny::ready() { return Err("Включите TinyASR для локальной проверки WAV.".into()); }
    let epoch = Arc::new(AtomicU64::new(0));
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
        let mut local = tiny::Local::start()?;
        let mut gate = Gate::new(addressed);
        gate.hotkey = dictate;
        let mut frames = raw.chunks(FRAME * 2).chain(std::iter::repeat_n(&[][..], 52));
        let mut next = Instant::now();
        let mut draining = None;
        let mut count = 0;
        loop {
            if stop.load(Ordering::Acquire) { return Err("Остановлено".into()); }
            if draining.is_none() && Instant::now() >= next {
                if let Some(data) = frames.next() {
                    let mut frame = [0; FRAME];
                    for (s, pair) in frame.iter_mut().zip(data.chunks_exact(2)) {
                        *s = i16::from_le_bytes([pair[0], pair[1]]);
                    }
                    if gate.vad.voiced(&frame, gate.last_voice.is_some()) {
                        gate.onset.get_or_insert_with(|| speech_focus(dictate));
                        gate.last_voice = Some(next);
                    }
                    local.send(resample(&frame).map(i16::to_le_bytes).as_flattened())?;
                    next += Duration::from_millis(20);
                } else {
                    local.finish();
                    draining = Some(Instant::now());
                }
            }
            if draining.is_some_and(|at| at.elapsed() > Duration::from_secs(15)) {
                return Err("Истекло время обработки WAV.".into());
            }
            let Some(msg) = local.poll()? else {
                thread::sleep(Duration::from_millis(4));
                continue;
            };
            let result = if msg.is_null() {
                gate.flush_prefix()
            } else if let Some(text) = msg["final"].as_str().map(str::trim).filter(|s| !s.is_empty()) {
                let end = gate.last_voice.take().unwrap_or_else(Instant::now);
                gate.recognized(text.into(), end, true, false, dictate)
            } else { continue };
            if let Some((text, end)) = result {
                let origin = gate.onset.map(|focus| Origin {
                    hotkey: dictate, delivery: None, focus, generation: 0, epoch: epoch.clone(),
                });
                if stop.load(Ordering::Acquire) { return Err("Остановлено".into()); }
                let elapsed_ms = end.elapsed().as_millis();
                accept(file, &text, end, origin)?;
                count += 1;
                println!("{}", serde_json::json!({"file":file+1,"segment":count,"text":text,"elapsed_ms":elapsed_ms}));
            }
            if gate.pending_stop.is_none() { gate.onset = None; }
            if msg.is_null() { break; }
        }
        if count == 0 { return Err("Речь не распознана.".into()); }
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
