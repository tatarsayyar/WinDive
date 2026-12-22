//! Opt-in speech via GigaEdge TTS. The ONNX session never leaves its worker.
//! Only short status messages are accepted. Never interpret phrases as XML.
mod resample;
use super::{
    giga::edge,
    settings::{self, TtsVoice},
};
use std::{
    collections::VecDeque,
    hash::{BuildHasher, RandomState},
    sync::{
        LazyLock, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc::{self, RecvTimeoutError},
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Media::Audio::*,
    System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree},
};

const MAX_PLAYBACK: Duration = Duration::from_secs(14);
const MAX_MESSAGE: usize = 180;
const STOPPED: &str = "Озвучка прервана";
const FAILED: &str = "Windows не подтвердила воспроизведение речи";

// The last mixer read precedes playback on the RDP client. Keep the
// acoustic tail after drain, not after enqueue. Explicit stop stays first.
const TAIL: Duration = Duration::from_millis(120);
const REMOTE_TAIL: Duration = Duration::from_millis(320);
static PLAYED: Mutex<VecDeque<Interval>> = Mutex::new(VecDeque::new());

struct Interval {
    contains_wake: bool,
    words: u128,
    start: Instant,
    end: Option<Instant>,
}
impl Interval {
    fn includes(&self, when: Instant, tail: Duration) -> bool {
        // A stalled audio device must not keep Live deaf forever.
        let (origin, limit) = self.end.map_or((self.start, MAX_PLAYBACK + tail), |end| (end, tail));
        when >= self.start && when.saturating_duration_since(origin) <= limit
    }

    fn late_copy(&self, end: Instant, addressed: bool, words: u128) -> bool {
        (!addressed || self.contains_wake)
            && words.count_ones() >= 2
            && words & self.words == words
            && self.includes(end, Duration::from_secs(3))
    }
}

// A short-lived word sketch, never a copy of the message or microphone text.
// Only matching replies extend suppression to cover a late RDP round trip.
fn sketch(text: &str) -> u128 {
    static KEY: LazyLock<RandomState> = LazyLock::new(RandomState::new);
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 3)
        .fold(0, |bits, word| bits | (1u128 << (KEY.hash_one(word.to_lowercase()) % 128)))
}

// Half-duplex is local to GigaEdge, not Gemini Live. Compare capture time
// against actual WASAPI playback, never the time at which ASR finishes.
pub(super) fn playing(at: Instant, remote: bool) -> bool {
    let tail = if remote { REMOTE_TAIL } else { TAIL };
    PLAYED.lock().is_ok_and(|history| history.iter().rev().any(|item| item.includes(at, tail)))
}

pub fn reject_echo(end: Instant, addressed: bool, heard: &str) -> bool {
    reject_echo_at(end, addressed, heard, super::voice::session_rdp())
}
fn reject_echo_at(end: Instant, addressed: bool, heard: &str, remote: bool) -> bool {
    (playing(end, remote) && !barge_window(end)) || {
        let words = sketch(heard);
        PLAYED.lock().is_ok_and(|history| history.iter().any(|item| item.late_copy(end, addressed, words)))
    }
}
fn begin(message: &str) {
    let contains_wake = message
        .split(|c: char| !c.is_alphabetic())
        .any(|word| super::addressed::name_only(word) || word.to_lowercase() == "вин");
    let Ok(mut history) = PLAYED.lock() else { return };
    if history.len() == 16 {
        history.pop_front();
    }
    history.push_back(Interval { contains_wake, words: sketch(message), start: Instant::now(), end: None });
}
fn end() {
    let Ok(mut history) = PLAYED.lock() else { return };
    if let Some(last) = history.back_mut() {
        last.end.get_or_insert_with(Instant::now);
    }
}

// Fast Live retains one generation for all sentences of an answer. A takeover
// cancels the current device and every queued sentence without touching ASR.
static FAST: AtomicBool = AtomicBool::new(false);
static RENDER: Mutex<VecDeque<i16>> = Mutex::new(VecDeque::new());
static BARGE: Mutex<NearSpeech> = Mutex::new(NearSpeech { hot: 0, floor: 0., interrupted: None });

#[derive(Default)]
struct NearSpeech {
    hot: u8,
    floor: f32,
    interrupted: Option<Instant>,
}
impl NearSpeech {
    fn interrupted_at(&self, at: Instant) -> bool {
        self.interrupted.is_some_and(|t| at >= t)
    }

    fn detect(&mut self, energy: f32) -> bool {
        // Require sustained near speech above the noise floor; ignore isolated peaks.
        let near = energy >= (self.floor * 3.8).max(1050.);
        self.hot = if near { self.hot.saturating_add(1) } else { 0 };
        if !near {
            self.floor = 0.89 * self.floor + 0.11 * energy;
        }
        self.hot >= 3
    }
}

// Echo veto, not a general acoustic echo canceller. Compare at 4 kHz
// across unknown delay (including RDP) and gain before interrupting speech.
fn echo_match(output: &[i16], mic: &[i16]) -> bool {
    if mic.len() != 320 || output.len() < 480 {
        return false;
    }
    let energy = mic.iter().step_by(4).map(|s| f32::from(*s).powi(2)).sum::<f32>();
    output.windows(480).step_by(2).any(|part| {
        let (mut dot, mut power) = (0., 0.);
        for (x, y) in mic.iter().step_by(4).zip(part.iter().step_by(6)) {
            dot += f32::from(*x) * f32::from(*y);
            power += f32::from(*y).powi(2);
        }
        power > 0. && dot * dot > 0.48 * power * energy
    })
}

pub(crate) fn fast_session(enabled: bool) {
    FAST.store(enabled, Ordering::Release);
    if let Ok(mut tape) = RENDER.lock() {
        tape.clear();
    }
    if let Ok(mut s) = BARGE.lock() {
        *s = NearSpeech::default();
    }
}
fn barge_window(at: Instant) -> bool {
    FAST.load(Ordering::Acquire) && BARGE.lock().is_ok_and(|s| s.interrupted_at(at))
}

pub(crate) fn suppress(at: Instant, remote: bool, pcm: &[i16]) -> bool {
    let muted = playing(at, remote);
    if !FAST.load(Ordering::Acquire) {
        return muted;
    }
    let Ok(mut s) = BARGE.lock() else { return muted };
    if !muted {
        s.hot = 0;
        return false;
    }
    if s.interrupted_at(at) {
        return false;
    }
    // No barge-in on trailing acoustic echoes, only an active render stream.
    if !PLAYED.lock().is_ok_and(|p| p.back().is_some_and(|x| x.end.is_none() && at >= x.start)) {
        return true;
    }
    let energy = (pcm.iter().map(|x| f32::from(*x).powi(2)).sum::<f32>() / pcm.len().max(1) as f32).sqrt();
    if !s.detect(energy) {
        return true;
    }
    if RENDER.lock().is_ok_and(|mut tape| echo_match(tape.make_contiguous(), pcm)) {
        s.hot = 0;
        s.floor = s.floor.max(energy * 0.40);
        return true;
    }
    s.interrupted = Some(at);
    drop(s);
    quiet();
    crate::health(format_args!("barge_in=near_speech"));
    false
}
pub(crate) fn user_speaking() {
    if FAST.load(Ordering::Acquire) {
        quiet();
    }
}

static GENERATION: AtomicU64 = AtomicU64::new(0);
static LAST: Mutex<Option<Playback>> = Mutex::new(None);
thread_local! {
    static REQUESTED: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}
fn current(ticket: u64) -> bool {
    GENERATION.load(Ordering::Acquire) == ticket
}
fn cancel(ticket: u64) {
    // A caller that times out must not stop a newer reply.
    let _ = GENERATION.compare_exchange(ticket, ticket.wrapping_add(1), Ordering::AcqRel, Ordering::Acquire);
}

#[derive(Clone, Copy, Debug)]
struct Playback {
    ticket: u64,
    requested: Instant,
    started: Option<Instant>,
    ended: Option<Instant>,
    error: Option<&'static str>,
}
impl Playback {
    fn new(ticket: u64) -> Self {
        Self { ticket, requested: Instant::now(), started: None, ended: None, error: None }
    }

    fn start_after(self, reference: Instant) -> Option<Result<Instant, &'static str>> {
        (self.requested >= reference).then_some(())?;
        self.error.map(Err).or_else(|| self.started.map(Ok))
    }

    #[cfg(feature = "desktop-lab")]
    fn result(self, ticket: u64, reference: Instant) -> Option<Result<(Duration, Duration), String>> {
        if self.ticket != ticket {
            return Some(Err(STOPPED.into()));
        }
        let start = match self.start_after(reference)? {
            Ok(start) => start,
            Err(error) => return Some(Err(error.into())),
        };
        let end = self.ended?;
        if start < self.requested || end < start {
            return Some(Err("Недостоверное время GigaEdge".into()));
        }
        Some(Ok((start.duration_since(reference), end.duration_since(reference))))
    }
}

// Synchronous speech waits for the mixer; a queued stream isn't a playback error.
pub fn started_since(start: Instant) -> Option<Result<Duration, &'static str>> {
    let report = LAST.lock().ok()?.filter(|p| REQUESTED.get() == Some(p.ticket))?;
    Some(report.start_after(start)?.and_then(|at| at.checked_duration_since(start).ok_or(FAILED)))
}

/// Diagnostic path only. Live waits for mixer consumption, not completion.
#[cfg(feature = "desktop-lab")]
pub fn playback_after(end: Instant, timeout: Duration) -> Result<(Duration, Duration), String> {
    let ticket = REQUESTED.get().ok_or(FAILED)?;
    let since = Instant::now();
    loop {
        if let Some(result) = LAST.lock().map_err(|_| FAILED)?.and_then(|v| v.result(ticket, end)) {
            return result;
        }
        if since.elapsed() >= timeout {
            return Err(FAILED.into());
        }
        thread::sleep(Duration::from_millis(8));
    }
}

fn mark(ticket: u64, f: impl FnOnce(&mut Playback)) {
    let Ok(mut slot) = LAST.lock() else { return };
    if let Some(report) = slot.as_mut().filter(|_| current(ticket)) {
        f(report);
    }
}

pub fn quiet() {
    let Ok(mut last) = LAST.lock() else { return };
    GENERATION.fetch_add(1, Ordering::AcqRel);
    if let Some(v) = last.as_mut().filter(|v| v.ended.is_none()) {
        v.error = Some(STOPPED);
    }
}
type Reply<T> = mpsc::Sender<Result<T, String>>;

struct Request {
    issued: Instant,
    start_budget: Duration,
    ticket: u64,
    message: String,
    voice: TtsVoice,
    // Streaming sentences don't wait for mixer acknowledgement.
    reply: Option<Reply<()>>,
}
impl Request {
    fn new(ticket: u64, message: String, start_budget: Duration, reply: Option<Reply<()>>) -> Self {
        Self { ticket, message, voice: settings::audio().tts_voice, issued: Instant::now(), start_budget, reply }
    }

    fn validate(&self) -> Result<(), &'static str> {
        if !current(self.ticket) {
            return Err(STOPPED);
        }
        (self.issued.elapsed() < MAX_PLAYBACK).then_some(()).ok_or(FAILED)
    }

    fn respond(&self, result: Result<(), String>) -> Result<(), &'static str> {
        self.reply.as_ref().map_or(Ok(()), |reply| reply.send(result).map_err(|_| STOPPED))
    }

    fn ready(&mut self) -> bool {
        // Check before and after loading the model. Streaming deadlines exclude queueing and model load.
        if self.reply.is_none() {
            self.issued = Instant::now();
        }
        if self.validate().is_err() {
            let _ = self.respond(Err(STOPPED.into()));
            return false;
        }
        true
    }
}

// Per-reply WASAPI shared stream: no changes to endpoint defaults, microphone
// ownership or other applications' sessions. It stays on its COM thread.
struct Audio {
    client: IAudioClient,
    render: IAudioRenderClient,
    capacity: u32,
    sent: u32,
    started: bool,
    confirmed: bool,
    resampler: Option<resample::Sinc>,
}
impl Drop for Audio {
    fn drop(&mut self) {
        if self.started {
            // SAFETY: stream and COM apartment stay on this thread.
            unsafe {
                let _ = self.client.Stop();
            }
        }
    }
}
impl Audio {
    fn open() -> windows::core::Result<Self> {
        // SAFETY: called in the owning COM apartment. The format describes mono i16 PCM.
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let rate = client
                .GetMixFormat()
                .map(|mix| {
                    let rate = (*mix).nSamplesPerSec;
                    CoTaskMemFree(Some(mix.cast()));
                    rate
                })
                .ok()
                .filter(|rate| (8000..=192000).contains(rate))
                .unwrap_or(edge::RATE);
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: 1,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * 2,
                nBlockAlign: 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            // Room for an activation phrase; partial writes handle smaller device buffers.
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
                22_000_000,
                0,
                &format,
                None,
            )?;
            Ok(Self {
                render: client.GetService()?,
                capacity: client.GetBufferSize()?,
                client,
                sent: 0,
                started: false,
                confirmed: false,
                resampler: resample::Sinc::new(edge::RATE, rate),
            })
        }
    }

    fn padding(&self) -> Result<u32, &'static str> {
        // SAFETY: the client was initialized on the current COM thread.
        unsafe { self.client.GetCurrentPadding() }.map_err(|_| FAILED)
    }

    fn enqueue(&self, pcm: &[i16]) -> Result<(), &'static str> {
        // SAFETY: GetBuffer grants the requested mono i16 frames on this thread.
        // Each caller caps the nonzero write to the available frames; release it once.
        unsafe {
            let frames = pcm.len() as u32;
            let dest = self.render.GetBuffer(frames).map_err(|_| FAILED)?;
            std::ptr::copy_nonoverlapping(pcm.as_ptr().cast::<u8>(), dest, std::mem::size_of_val(pcm));
            self.render.ReleaseBuffer(frames, 0).map_err(|_| FAILED)
        }
    }

    fn start(&mut self) -> Result<(), &'static str> {
        // SAFETY: the client is initialized and the buffer has been released on this thread.
        unsafe { self.client.Start() }.map_err(|_| FAILED)?;
        self.started = true;
        Ok(())
    }

    fn pending(&mut self, req: &Request) -> Result<u32, &'static str> {
        req.validate()?;
        let pending = self.padding()?;
        if !self.confirmed && self.started && self.sent > pending {
            self.confirmed = true;
            mark(req.ticket, |v| v.started = Some(Instant::now()));
            req.respond(Ok(()))?;
        }
        Ok(pending)
    }

    fn write(&mut self, data: &[i16], req: &Request) -> Result<(), &'static str> {
        req.validate()?;
        if FAST.load(Ordering::Acquire)
            && let Ok(mut tape) = RENDER.lock()
        {
            // Echo correlation uses the original 24 kHz stream.
            tape.extend(data);
            let excess = tape.len().saturating_sub(edge::RATE as usize);
            tape.drain(..excess);
        }
        let output = self.resampler.as_mut().map(|resampler| resampler.push(data));
        let mut data = output.as_deref().unwrap_or(data);
        while !data.is_empty() {
            let n = (self.capacity.saturating_sub(self.pending(req)?) as usize).min(data.len());
            if n == 0 {
                thread::sleep(Duration::from_millis(4));
                continue;
            }
            self.enqueue(&data[..n])?;
            self.sent += n as u32;
            if !self.started {
                req.validate()?;
                if req.issued.elapsed() > req.start_budget {
                    return Err(STOPPED);
                }
                self.start()?;
                if FAST.load(Ordering::Acquire)
                    && let Ok(mut detector) = BARGE.lock()
                {
                    detector.interrupted = None;
                    detector.hot = 0;
                }
                begin(&req.message);
            }
            data = &data[n..];
        }
        while !self.confirmed && self.pending(req)? > 0 {
            thread::sleep(Duration::from_millis(3));
        }
        Ok(())
    }
}

// Nonblocking WASAPI output for Live. Its queue is 24 kHz mono i16 PCM.
#[derive(Default)]
pub(crate) struct Stream {
    audio: Option<Audio>,
    pending: VecDeque<i16>,
}
impl Stream {
    pub fn queued(&self) -> bool {
        !self.pending.is_empty()
    }

    pub fn clear(&mut self) {
        self.audio = None;
        self.pending.clear();
    }

    pub fn push(&mut self, pcm: &[u8]) -> Result<(), String> {
        let (samples, tail) = pcm.as_chunks::<2>();
        if !tail.is_empty() || self.pending.len() + samples.len() > edge::RATE as usize * 45 {
            return Err("Неверный буфер Live PCM".into());
        }
        self.pending.extend(samples.iter().copied().map(i16::from_le_bytes));
        self.pump()
    }

    pub fn pump(&mut self) -> Result<(), String> {
        if self.pending.is_empty() {
            return Ok(());
        }
        let audio = match &mut self.audio {
            Some(audio) => audio,
            None => self.audio.insert(Audio::open().map_err(|_| FAILED)?),
        };
        let n = (audio.capacity.min(6000).saturating_sub(audio.padding()?) as usize).min(self.pending.len());
        if n > 0 {
            audio.enqueue(&self.pending.make_contiguous()[..n])?;
            self.pending.drain(..n);
            if !audio.started {
                audio.start()?;
            }
        }
        Ok(())
    }
}

pub(super) struct Voice {
    engine: edge::Edge,
    cache: VecDeque<(TtsVoice, String, Vec<i16>)>,
    pinned: usize,
}

// Keep frequent acknowledgements ready even after a run of distinct dynamic replies.
const PINNED: [&str; 4] = [edge::ENABLE, "Ввод подтверждён", "Подсказки скрыты", "Фокус подтверждён"];

pub fn screen_reply(number: usize) -> String {
    match number {
        0 => "Автовыбор экрана".into(),
        n => format!("Экран {n}"),
    }
}
impl Voice {
    pub(super) fn new() -> Result<Self, String> {
        let engine = edge::Edge::new()?;
        let voice = settings::audio().tts_voice;
        // Count displays after pinning the fixed acknowledgements. Known displays need no synthesis on command.
        let screens = std::iter::once_with(|| {
            use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CMONITORS};
            // SAFETY: this reads the monitor count without accessing any window.
            unsafe { GetSystemMetrics(SM_CMONITORS).clamp(1, 8) as usize }
        })
        .flat_map(|count| (0..=count).map(screen_reply));
        let mut cache = VecDeque::new();
        for text in PINNED.into_iter().map(str::to_owned).chain(screens) {
            let pcm = engine.render_with_voice(&text, voice)?;
            cache.push_back((voice, text, pcm));
        }
        Ok(Self { engine, pinned: cache.len(), cache })
    }

    pub(super) fn synthesize(
        &mut self,
        message: &str,
        emit: impl FnMut(&[i16]) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        self.synthesize_with_voice(message, settings::audio().tts_voice, emit)
    }

    fn synthesize_with_voice(
        &mut self,
        message: &str,
        voice: TtsVoice,
        mut emit: impl FnMut(&[i16]) -> Result<(), &'static str>,
    ) -> Result<(), &'static str> {
        if let Some((_, _, pcm)) = self.cache.iter().find(|(id, text, _)| *id == voice && text == message) {
            return emit(pcm);
        }
        let mut pcm = Vec::new();
        self.engine
            .stream_with_speaker(message, voice.speaker(), |chunk| {
                emit(chunk).map_err(str::to_owned)?;
                pcm.extend_from_slice(chunk);
                Ok(())
            })
            .map_err(|_| FAILED)?;
        // Bound memory and evict only dynamic messages.
        if self.cache.len() >= self.pinned + 6 {
            self.cache.remove(self.pinned);
        }
        self.cache.push_back((voice, message.to_owned(), pcm));
        Ok(())
    }

    fn play(&mut self, req: &Request, previous: &mut Option<Held>) -> Result<Audio, &'static str> {
        req.validate()?;
        let mut output = Audio::open().map_err(|_| FAILED)?;
        self.synthesize_with_voice(&req.message, req.voice, |chunk| {
            output.write(chunk, req)?;
            // The new stream is now running on the current default device.
            previous.take();
            Ok(())
        })?;
        // The mixer reads the final frame before the endpoint plays it. Drain a silent tail before Stop.
        output.write(&[0; (edge::RATE / 12) as usize], req)?;
        while output.pending(req)? > 0 {
            thread::sleep(Duration::from_millis(5));
        }
        output.confirmed.then_some(output).ok_or(FAILED)
    }
}

// Drained local stream, generation, and idle deadline. Never hold a redirected stream.
type Held = (Audio, u64, Instant);
enum Job {
    Warm(Reply<Vec<i16>>),
    Say(Request),
}

// Only the worker publishes readiness; cold first replies get a longer budget.
static READY: AtomicBool = AtomicBool::new(false);
static SPEAKER: Mutex<Option<mpsc::Sender<Job>>> = Mutex::new(None);
fn worker(rx: mpsc::Receiver<Job>) {
    let Ok(_com) = super::Apartment::new() else { return };
    let (mut voice, mut held, mut last_use) = (None, None, Instant::now());
    loop {
        let received = if held.is_some() {
            rx.recv_timeout(Duration::from_millis(80))
        } else if voice.is_some() {
            rx.recv_timeout(super::voice::MODEL_IDLE.saturating_sub(last_use.elapsed()))
        } else {
            rx.recv().map_err(|_| RecvTimeoutError::Disconnected)
        };
        let mut job = match received {
            Ok(job) => job,
            Err(RecvTimeoutError::Disconnected) => break,
            Err(RecvTimeoutError::Timeout) => {
                if held.is_some() {
                    held = held.filter(|(_, ticket, until)| current(*ticket) && Instant::now() < *until);
                } else {
                    READY.store(false, Ordering::Release);
                    voice = None;
                }
                continue;
            }
        };
        if let Job::Say(req) = &mut job
            && !req.ready()
        {
            continue;
        }
        let v = match &mut voice {
            Some(v) => v,
            None => match Voice::new() {
                Ok(v) => {
                    let v = voice.insert(v);
                    READY.store(true, Ordering::Release);
                    v
                }
                Err(e) => {
                    match job {
                        Job::Say(r) => {
                            mark(r.ticket, |v| v.error = Some(FAILED));
                            let _ = r.respond(Err(e));
                        }
                        Job::Warm(tx) => {
                            let _ = tx.send(Err(e));
                        }
                    }
                    continue;
                }
            },
        };
        match job {
            Job::Warm(tx) => {
                let mut sample = Vec::new();
                let result = v.synthesize(edge::ENABLE, |pcm| {
                    sample.extend_from_slice(pcm);
                    Ok(())
                });
                let _ = tx.send(result.map(|()| sample).map_err(str::to_owned));
            }
            Job::Say(mut req) => {
                if !req.ready() {
                    continue;
                }
                match v.play(&req, &mut held) {
                    Ok(stream) => {
                        mark(req.ticket, |v| v.ended = Some(Instant::now()));
                        if !super::voice::session_rdp() {
                            held = Some((stream, req.ticket, Instant::now() + Duration::from_secs(10)));
                        }
                    }
                    Err(e) => {
                        held = None;
                        mark(req.ticket, |v| v.error = Some(e));
                        let _ = req.respond(Err(e.into()));
                    }
                }
                end();
            }
        }
        last_use = Instant::now();
    }
}

fn submit(mut job: Job) -> Result<(), String> {
    let mut speaker = SPEAKER.lock().map_err(|_| FAILED)?;
    if let Some(tx) = speaker.as_ref() {
        match tx.send(job) {
            Ok(()) => return Ok(()),
            Err(e) => job = e.0,
        }
    }
    let (tx, rx) = mpsc::channel();
    thread::Builder::new().name("WinDive GigaEdge".into()).spawn(move || worker(rx)).map_err(|e| e.to_string())?;
    tx.send(job).map_err(|_| FAILED)?;
    *speaker = Some(tx);
    Ok(())
}

pub fn prepare(stop: &AtomicBool) -> Result<(), String> {
    let rx = warm()?;
    let start = Instant::now();
    while !stop.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(45) {
        match rx.recv_timeout(Duration::from_millis(60)) {
            Ok(result) => return result.map(|_| ()),
            Err(RecvTimeoutError::Timeout) => continue,
            Err(RecvTimeoutError::Disconnected) => break,
        }
    }
    Err("GigaEdge не готов".into())
}
pub fn warm() -> Result<mpsc::Receiver<Result<Vec<i16>, String>>, String> {
    let (tx, rx) = mpsc::channel();
    submit(Job::Warm(tx))?;
    Ok(rx)
}

fn plain(s: &str) -> String {
    s.trim().chars().filter(|c| !c.is_control()).take(MAX_MESSAGE).collect()
}
fn status_text(message: &str) -> Option<String> {
    (message.chars().count() <= MAX_MESSAGE
        && message.chars().all(|c| !c.is_alphabetic() || matches!(c, 'А'..='я' | 'ё' | 'Ё')))
    .then(|| plain(message))
}

pub fn say(message: &str) -> Result<(), String> {
    speak(message, &AtomicBool::new(false), Duration::from_millis(390))
}

// Long walkthrough sentences are synthesized off the UI thread. A late
// first frame must not switch a Russian lesson to the Windows narrator.
pub(crate) fn narrate(message: &str, canceled: &AtomicBool) -> Result<(), String> {
    speak(message, canceled, Duration::from_secs(3))
}

fn speak(message: &str, canceled: &AtomicBool, start_budget: Duration) -> Result<(), String> {
    REQUESTED.set(None);
    let start_budget = if READY.load(Ordering::Acquire) { start_budget } else { Duration::from_secs(8) };
    let Some(text) = status_text(message) else {
        return Ok(());
    };
    if text.is_empty() {
        return Err("Нет сообщения для озвучки.".into());
    }
    let (reply, result) = mpsc::channel();
    let mut slot = LAST.lock().map_err(|_| FAILED)?;
    // Serialize with quiet() so a canceled lesson can't start stale audio after model startup.
    if canceled.load(Ordering::Acquire) {
        return Err(STOPPED.into());
    }
    let ticket = GENERATION.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
    *slot = Some(Playback::new(ticket));
    REQUESTED.set(Some(ticket));
    drop(slot);
    if let Err(e) = submit(Job::Say(Request::new(ticket, text, start_budget, Some(reply)))) {
        mark(ticket, |v| v.error = Some(FAILED));
        return Err(e);
    }
    let deadline = Instant::now() + start_budget + Duration::from_millis(70);
    loop {
        if !current(ticket) {
            return Err(STOPPED.into());
        }
        if canceled.load(Ordering::Acquire) {
            cancel(ticket);
            return Err(STOPPED.into());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        match result.recv_timeout(remaining.min(Duration::from_millis(30))) {
            Ok(Ok(())) if !current(ticket) => return Err(STOPPED.into()),
            Ok(status) => return status,
            Err(RecvTimeoutError::Timeout) if Instant::now() < deadline => continue,
            Err(_) => {
                mark(ticket, |v| v.error = Some(FAILED));
                cancel(ticket);
                return Err(FAILED.into());
            }
        }
    }
}

// A preview is local and explicit; it invalidates audio and queued older previews.
pub(crate) fn preview_voice(message: &str) -> Result<(), String> {
    let queue = Sentences::new();
    if !edge::present() {
        return Err("Установите GigaEdge в настройках речи.".into());
    }
    queue.push(message)
}

pub(crate) struct Sentences(u64);

impl Sentences {
    pub(crate) fn new() -> Self {
        quiet();
        Self(GENERATION.load(Ordering::Acquire))
    }

    pub(crate) fn canceled(&self) -> bool {
        !current(self.0)
    }

    pub(crate) fn push(&self, text: &str) -> Result<(), String> {
        if self.canceled() {
            return Err(STOPPED.into());
        }
        let text = plain(text);
        if text.is_empty() {
            return Ok(());
        }
        let mut slot = LAST.lock().map_err(|_| FAILED)?;
        if self.canceled() {
            return Err(STOPPED.into());
        }
        if !slot.is_some_and(|v| v.ticket == self.0) {
            *slot = Some(Playback::new(self.0));
            REQUESTED.set(Some(self.0));
        }
        drop(slot);
        submit(Job::Say(Request::new(self.0, text, Duration::from_secs(10), None)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unfinished_stream_does_not_report_audio_failure() {
        let mut queued = Playback::new(1);
        let start = queued.requested;
        assert_eq!(queued.start_after(start), None);
        let playing_at = start + Duration::from_millis(30);
        queued.started = Some(playing_at);
        assert_eq!(queued.start_after(start), Some(Ok(playing_at)));
        queued.error = Some(FAILED);
        assert_eq!(queued.start_after(start), Some(Err(FAILED)));
    }

    #[test]
    fn playback_rejects_accidental_wake_and_own_speech_until_tail_expires() {
        let zero = Instant::now();
        let finished = zero + Duration::from_secs(1);
        let status = Interval { contains_wake: false, words: 0b011, start: zero, end: Some(finished) };
        let delayed = finished + Duration::from_millis(2346);
        assert!(status.late_copy(delayed, false, 0b011));
        assert!(!status.late_copy(delayed, true, 0b011));
        assert!(!status.late_copy(delayed, false, 0b110));
        assert!(!status.late_copy(delayed + Duration::from_secs(1), false, status.words));
        assert!(status.includes(finished + Duration::from_millis(280), REMOTE_TAIL));
        assert!(!status.includes(finished + Duration::from_millis(340), REMOTE_TAIL));
        assert!(status.includes(zero + Duration::from_millis(100), TAIL));
        assert!(status.includes(finished + Duration::from_millis(110), TAIL));
        assert!(!status.includes(finished + TAIL + Duration::from_millis(1), TAIL));
        begin("Компьютер, проверка.");
        let middle = Instant::now();
        assert!(playing(middle, true));
        end();
        assert!(!playing(Instant::now() + Duration::from_millis(400), true));
        assert!(reject_echo_at(middle, true, "", false));
        assert!(reject_echo_at(middle, false, "", true));
        assert_eq!(sketch("Голосовые ответы включены."), sketch("голосовые ответы включены"));
    }

    #[test]
    fn barge_in_ignores_spikes_then_cancels_after_three_hot_frames() {
        let mut detector = NearSpeech { floor: 100., ..NearSpeech::default() };
        for rms in [200., 1800., 110., 350., 1600., 2000.] {
            assert!(!detector.detect(rms));
        }
        assert!(detector.detect(1600.));
    }

    #[test]
    fn amplified_delayed_tts_is_not_barge_in() {
        let mut tape = vec![0; 34];
        let src: Vec<i16> = (0..480).map(|x| (((x * 13 + x * x * 37) % 4093) - 2046) as i16).collect();
        tape.extend_from_slice(&src);
        let mic: Vec<_> = (0..320).map(|i| 2 * src[i * 3 / 2]).collect();
        assert!(echo_match(&tape, &mic));
        assert!(!echo_match(&tape, &[1165; 320]));
    }

    #[test]
    fn status_and_stream_text_keep_distinct_admission_rules() {
        assert_eq!(status_text(" \tГот\0ово!\n "), Some("Готово!".into()));
        assert_eq!(status_text(" \0 "), Some(String::new()));
        assert_eq!(status_text("Готово Windows"), None);
        assert_eq!(plain("Готово Windows"), "Готово Windows");
        let limit = "ё".repeat(MAX_MESSAGE);
        assert_eq!(status_text(&limit), Some(limit.clone()));
        let too_long = format!("{limit}я");
        assert_eq!(status_text(&too_long), None);
        assert_eq!(plain(&too_long), limit);
    }
}
