//! Russian speech input. No microphone access from the WAV test path.
mod capture;
mod vosk;
use super::giga::{
    Giga,
    local_asr::{self, LocalAsr},
};
use std::{
    collections::VecDeque,
    io::Read,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex,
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
    Local(Box<LocalAsr>),
}
impl Weights {
    fn open(pack: &Path) -> Result<Self, String> {
        if pack.join("model.onnx").is_file() && pack.join("model.weights").is_file() {
            Ok(Self::Local(Box::new(LocalAsr::open(pack)?)))
        } else if pack.join("network/streaming.json").is_file() {
            Ok(Self::Giga(Box::new(Giga::new(pack)?)))
        } else {
            Ok(Self::Vosk(Model::open(pack)?))
        }
    }
    fn decoder(&mut self, rate: u32) -> Result<Decoder<'_>, String> {
        match self {
            Self::Giga(g) => Ok(Decoder::Giga(g.as_mut())),
            Self::Local(g) => Ok(Decoder::Local(g.as_mut())),
            Self::Vosk(m) => Ok(Decoder::Vosk(m.decoder(rate)?)),
        }
    }
}
enum Decoder<'a> {
    Vosk(vosk::Decoder<'a>),
    Giga(&'a mut Giga),
    Local(&'a mut LocalAsr),
}

// Both paths receive complete 20 ms blocks; each block is exactly 320 samples
// at the native GigaAM input rate. Area averaging also suppresses high frequencies.
fn resample(pcm: &[i16]) -> [i16; 320] {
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
            Self::Local(rec) if pcm.len() == 320 => rec.accept(pcm),
            Self::Local(rec) => rec.accept(&resample(pcm)),
        }
    }
    fn finish(&mut self) -> Result<String, String> {
        match self {
            Self::Vosk(rec) => rec.finish(),
            Self::Giga(rec) => rec.finish(),
            Self::Local(rec) => rec.finish(),
        }
    }
    fn reset(&mut self) -> Result<(), String> {
        match self {
            Self::Vosk(rec) => rec.reset(RATE)?,
            Self::Giga(rec) => rec.reset(),
            Self::Local(rec) => rec.reset(),
        }
        Ok(())
    }
}

const RATE: u32 = 24_000;
const FRAME: usize = RATE as usize / 50; // 20 ms
const END_FRAMES: u32 = 16;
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
        if self.overflow || self.pcm.is_empty() || !matches!(decoder, Decoder::Local(_)) {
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
        if self.pcm.is_empty() || self.overflow || !matches!(decoder, Decoder::Local(_)) {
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
        Self { addressed, ..Default::default() }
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
        let joint = self.addressed && matches!(decoder, Decoder::Local(_));
        if self.voiced < 2 && self.wake.is_some_and(|w| w.expired(at)) {
            self.wake = None;
            self.stop_audio.clear();
        }
        if joint && (self.voiced >= 2 || self.wake.is_some()) {
            self.stop_audio.push(frame);
        }
        if self.voiced < 2 {
            if self.pre.len() >= 10 {
                self.pre.pop_front();
            }
            self.pre.push_back(frame.to_vec());
            if !talking {
                self.voiced = 0;
                return Ok(None);
            }
            if self.voiced == 0 && self.addressed {
                // Snapshot on speech onset, before the silence timer and ASR.
                // No desktop contents are queried. Capture stays on its own thread.
                self.onset = Some(super::addressed::focus());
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
            decoder.accept(frame)?;
            if talking {
                self.quiet = 0;
                self.voiced = self.voiced.saturating_add(1);
            } else {
                self.quiet += 1;
            }
        }
        if self.quiet < END_FRAMES && self.voiced < MAX_UTTERANCE_FRAMES {
            return Ok(None);
        }
        let keep = self.voiced >= 5;
        let short_reply = self.voiced <= 60 && joint
            && self.wake.is_some_and(|w| w.current(self.onset));
        let end = self.last_voice.take().unwrap_or(at);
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
        let text = decoder.finish()?;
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
        if keep && joint && wake.is_none() && super::addressed::needs_stop_check(&text)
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
            let uncertain = task.split_whitespace().count() <= 2 && super::drive::local(&task).is_none()
                && !super::drive::partial(&task) && super::drive::note_request(&task).is_none();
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

// Dedicated capture thread: even if decoding is busy, Ctrl+Win or another capture
// session can release the device. A generation change discards incomplete speech.
#[cfg(test)]
pub fn listen(pack: &Path, stop: &AtomicBool, mut emit: impl FnMut(String)) -> Result<(), String> {
    timed_with_type(pack, stop, false, |text, _, _| emit(text))
}

// Keep speech models loaded across idle gaps so ONNX Runtime is not repeatedly
// unloaded and reloaded (avoiding repeated commit spikes and RADAR_PRE_LEAK_64).
const MODEL_IDLE: Duration = Duration::from_secs(1800);
const NO_WORKER: &str = "Модуль речи завершил работу. Перезапустите Live.";
/// Guard the small gap between transcription and actual input. The capture
/// generation changes immediately, before the asynchronous pause is delivered.
pub(super) struct Origin {
    focus: super::addressed::Focus,
    epoch: Arc<AtomicU64>,
    generation: u64,
}
impl Origin {
    fn matches(&self, now: super::addressed::Focus) -> bool {
        self.epoch.load(Ordering::Acquire) == self.generation
            && super::addressed::valid_focus(self.focus, now)
    }

    pub(super) fn valid(&self) -> bool {
        self.matches(super::addressed::focus())
    }

    pub(super) fn retarget(&mut self, window: isize) {
        // Only after the explicit "new note" action verified the target.
        // Keep the original physical-input counter and microphone generation.
        self.focus.0 = window;
    }
}
type VoiceEvent = Result<(u64, String, Instant, Option<super::addressed::Focus>), String>;
struct Listening {
    parallel_type: bool,
    cancel: Arc<AtomicBool>,
    epoch: Arc<AtomicU64>,
    events: mpsc::Sender<VoiceEvent>,
    playback: Option<(Vec<std::ffi::OsString>, mpsc::Receiver<()>)>,
}
struct Request {
    pack: PathBuf,
    live: Option<Listening>,
    ready: Option<mpsc::Sender<Result<(), String>>>,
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

// Only this thread owns the cached speech model and its native handles.
// Warm-up cannot open a microphone. A cancelled request cannot start a late session.
fn owner(rx: mpsc::Receiver<Request>) {
    use windows::Win32::System::Threading::{
        GetCurrentThread, SetThreadPriority, THREAD_PRIORITY_BELOW_NORMAL, THREAD_PRIORITY_NORMAL,
    };
    let mut cached: Option<(PathBuf, Weights)> = None;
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
        if cached.as_ref().is_none_or(|(path, _)| path != &req.pack) {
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
            let loaded = Weights::open(&req.pack);
            if req.live.as_ref().is_some_and(|l| l.playback.is_some()) {
                println!("{}", serde_json::json!({"load_ms":loading.elapsed().as_millis()}));
            }
            if background {
                unsafe {
                    let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_NORMAL);
                }
            }
            match loaded {
                Ok(weights) => cached = Some((req.pack, weights)),
                Err(error) => {
                    if let Some(response) = req.ready {
                        let _ = response.send(Err(error.clone()));
                    }
                    if let Some(l) = req.live {
                        let _ = l.events.send(Err(error));
                    }
                    continue;
                }
            }
        }
        if let Some(response) = req.ready {
            let _ = response.send(Ok(()));
        }
        let Some(live) = req.live else { continue };
        if live.cancel.load(Ordering::Acquire) {
            continue;
        }
        let Some((_, weights)) = cached.as_mut() else { continue };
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
            play_frames(&mut decoder, &paths, &live.cancel, live.parallel_type, |file, text, end, focus| {
                live.events
                    .send(Ok((file as u64, text.to_owned(), end, focus)))
                    .map_err(|_| NO_WORKER)?;
                ack.recv().map_err(|_| NO_WORKER.to_string())
            })
        } else {
            stream(&mut decoder, &live.cancel, &live.epoch, live.parallel_type, |generation, text, end, focus| {
                if live.events.send(Ok((generation, text, end, focus))).is_err() {
                    live.cancel.store(true, Ordering::Release)
                }
            })
        };
        // The model weights are reusable. Never keep speech or recurrent state.
        if !matches!(decoder, Decoder::Vosk(_)) {
            let _ = decoder.reset();
        }
        drop(decoder);
        if let Err(err) = result {
            cached = None;
            let _ = live.events.send(Err(err));
        }
    }
}

// Resolve the read-only Type graph on the existing decoder worker. This
// operation does not acquire a microphone or listen for speech.
pub fn prepare_local(stop: &AtomicBool, mut emit: impl FnMut(String)) -> Result<(), String> {
    let pack = local_asr::installed().ok_or("Совместимая модель Type не найдена. Скачайте GigaAM в WinDive.")?;
    if stop.load(Ordering::Acquire) {
        return Err("Отменено".into());
    }
    emit("Проверяю и открываю GigaAM из Type…".into());
    let (tx, rx) = mpsc::channel();
    submit(Request {
        pack: pack.clone(),
        live: None,
        ready: Some(tx),
    })?;
    loop {
        if stop.load(Ordering::Acquire) {
            return Err("Отменено".into());
        }
        match rx.recv_timeout(Duration::from_millis(80)) {
            Ok(result) => {
                result?;
                break;
            }
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(NO_WORKER.into()),
        }
    }
    if stop.load(Ordering::Acquire) {
        return Err("Отменено".into());
    }
    super::settings::save_speech(&pack)
}
pub fn warm(pack: &Path) {
    if pack.join("network/streaming.json").is_file()
        || pack.join("libvosk.dll").is_file()
        || (pack.ends_with(r"asr\model") && local_asr::installed().as_deref() == Some(pack))
    {
        let _ = submit(Request {
            ready: None,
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
    // A decoded phrase can still be queued when Type takes the device or
    // RDP disconnects. Check again on the receiving side before dispatch.
    if !stop.load(Ordering::Acquire) && epoch.load(Ordering::Acquire) == generation {
        emit(text, end)
    }
}

pub fn timed_with_type(
    pack: &Path,
    stop: &AtomicBool,
    parallel_type: bool,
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
    submit(Request {
        ready: None,
        pack: pack.to_owned(),
        live: Some(Listening {
            parallel_type,
            playback: None,
            cancel,
            events,
            epoch: epoch.clone(),
        }),
    })?;
    loop {
        if stop.load(Ordering::Acquire) {
            guard.0.store(true, Ordering::Release);
        }
        match rx.recv_timeout(Duration::from_millis(12)) {
            Ok(Ok((generation, text, end, focus))) => {
                forward_event(generation, text, end, &epoch, stop, &mut |text, end| {
                    let origin = focus.map(|focus| Origin { focus, generation, epoch: epoch.clone() });
                    emit(text, end, origin)
                });
            }
            Ok(Err(e)) => return Err(e),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return if stop.load(Ordering::Acquire) {
                    Ok(())
                } else {
                    Err(NO_WORKER.into())
                };
            }
        }
    }
}

fn stream(
    decoder: &mut Decoder<'_>,
    stop: &AtomicBool,
    epoch: &AtomicU64,
    parallel_type: bool,
    mut emit: impl FnMut(u64, String, Instant, Option<super::addressed::Focus>),
) -> Result<(), String> {
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    let mut gate = Gate::new(parallel_type);
    let quit = AtomicBool::new(false);
    let (send, recv) = mpsc::sync_channel(50);
    thread::scope(|scope| {
        let read = scope.spawn(|| capture::run(stop, &quit, epoch, send, parallel_type));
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
                Ok(item) => item,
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
                emit(generation, " ".to_string(), std::time::Instant::now(), None);
                continue;
            };
            if current != Some(generation) {
                if current.is_some() {
                    gate = Gate::new(parallel_type);
                    decoder.reset()?;
                }
                current = Some(generation);
                // Readiness is signalled by actual PCM, including a fresh lease after Type.
                emit(generation, String::new(), at, None);
            }
            let Some((text, last_voice)) = gate.feed(decoder, &pcm, at)? else {
                continue;
            };
            if generation == epoch.load(Ordering::Acquire) && !stop.load(Ordering::Acquire) {
                emit(generation, text, last_voice, gate.onset);
            }
        }
        drop(guard);
        read.join().map_err(|_| "Ошибка потока захвата.")?
    })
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

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn split_stop_audio_is_bounded_expires_and_does_not_reuse_fragments() {
        let mut b = StopAudio::default();
        for _ in 0..150 {
            b.push(&[7; FRAME]);
        }
        assert_eq!(b.pcm.len(), MAX_STOP_AUDIO);
        b.push(&[9; FRAME]);
        assert!(b.overflow && b.pcm.is_empty());
        b.push(&[9; FRAME]);
        assert!(b.pcm.is_empty());
        b.clear();
        b.push(&[9; FRAME]);
        assert_eq!(b.pcm.len(), FRAME);
        b.clear();
        assert!(b.pcm.is_empty() && !b.overflow);
    }
    #[test]
    fn loud_steady_noise_can_end_an_utterance_and_does_not_reopen_it() {
        let mut gate = Gate::default();
        gate.voiced = 2;
        for _ in 0..40 {
            gate.talking(2200.);
        }
        for _ in 0..END_FRAMES {
            assert!(!gate.talking(2300.));
        }
        gate.voiced = 0;
        assert!(!gate.talking(2400.));
        assert!(gate.talking(3300.));
        for _ in 0..50 {
            gate.talking(15.);
        }
        assert!(gate.talking(180.));
    }
    #[test]
    fn gate_tracks_steady_background_and_recovers_speech() {
        let mut gate = Gate::default();
        gate.voiced = 2;
        for _ in 0..40 {
            gate.talking(310.);
        }
        assert!(!gate.talking(330.));
        gate.voiced = 0;
        assert!(gate.talking(1200.));
        for _ in 0..50 {
            gate.talking(12.);
        }
        assert!(gate.talking(165.));
    }
    #[test]
    fn gate_keeps_soft_endings_after_louder_onset() {
        let mut gate = Gate::default();
        for _ in 0..40 {
            assert!(!gate.talking(25.));
        }
        assert!(gate.talking(450.));
        gate.voiced = 2;
        assert!(gate.talking(115.));
        assert!(!gate.talking(40.));
    }
    #[test]
    fn invalid_wav() {
        assert!(wave(b"RIFF").is_err());
        assert!(wave(b"RIFF\x10\0\0\0WAVEdata\xff\xff\xff\xff\0\0\0\0").is_err());
        assert!(wave(b"RIFF\x0c\0\0\0WAVEdata\0\0\0\0").is_err());
    }
    #[test]
    fn pre_cancel_no_device() {
        let stop = AtomicBool::new(true);
        assert!(listen(Path::new("absent"), &stop, |_| panic!("no audio")).is_ok());
    }
    #[test]
    fn queued_phrase_cannot_cross_microphone_handoff() {
        let epoch = AtomicU64::new(1);
        let stop = AtomicBool::new(false);
        let mut delivered = Vec::new();
        let mut record = |text, _| delivered.push(text);
        for (generation, value) in [(0, "stale"), (1, " "), (1, ""), (1, "first")] {
            forward_event(
                generation,
                value.to_string(),
                Instant::now(),
                &epoch,
                &stop,
                &mut record,
            );
        }
        assert_eq!(delivered, [" ", "", "first"]);
    }
    #[test]
    fn shared_commands_stay_bound_across_decode_and_dispatch() {
        let epoch = Arc::new(AtomicU64::new(4));
        let mut origin = Origin { focus: (55, 7), generation: 4, epoch: epoch.clone() };
        assert!(origin.matches((55, 7)));
        assert!(!origin.matches((44, 7)));
        assert!(!origin.matches((55, 8)));
        origin.retarget(66);
        assert!(!origin.matches((66, 8)));
        assert!(origin.matches((66, 7)));
        epoch.fetch_add(1, Ordering::AcqRel);
        assert!(!origin.matches((66, 7)));
        assert!(!super::super::addressed::valid_focus((0, 3), (0, 3)));
        assert!(!super::super::addressed::valid_focus((55, u64::MAX), (55, u64::MAX)));
    }

    #[test]
    fn queued_stop_skips_loader_and_audio() {
        let (tx, rx) = mpsc::channel();
        let (events, output) = mpsc::channel();
        tx.send(Request {
            ready: None,
            pack: PathBuf::from("absent"),
            live: Some(Listening {
                parallel_type: false,
                playback: None,
                cancel: Arc::new(AtomicBool::new(true)),
                epoch: Arc::new(AtomicU64::new(0)),
                events,
            }),
        })
        .unwrap();
        drop(tx);
        owner(rx);
        // Even a failed load would have sent an error if cancellation arrived too late.
        assert!(matches!(output.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
    }
    #[test]
    fn constant_and_impulse() {
        assert_eq!(resample(&[i16::MIN; 480]), [i16::MIN; 320]);
        assert_eq!(resample(&[i16::MAX; 882]), [i16::MAX; 320]);
        let mut burst = [0; 480];
        burst[0] = 300;
        assert_eq!(&resample(&burst)[0..3], &[200, 0, 0]);
    }
}

/// Replay only explicit PCM files at capture cadence. No microphone or actions.
pub fn benchmark(pack: &Path, paths: &[std::ffi::OsString]) -> Result<(), String> {
    replay_pcm(pack, paths, &AtomicBool::new(false), |_, _, _| Ok(()))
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
    parallel_type: bool,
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
        ready: None,
        pack: pack.to_owned(),
        live: Some(Listening {
            parallel_type,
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
            Ok(Ok((file, text, end, focus))) => {
                let origin = focus.map(|focus| Origin { focus, generation: 0, epoch: epoch.clone() });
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
    parallel_type: bool,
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
        let mut gate = Gate::new(parallel_type);
        let mut count = 0usize;
        let start = Instant::now();
        let frames = raw
            .chunks(FRAME * 2)
            .chain(std::iter::repeat_n(&[][..], END_FRAMES as usize));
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
