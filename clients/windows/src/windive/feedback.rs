//! Opt-in speech via GigaEdge TTS. The ONNX session never leaves its worker.
//! Only short status messages are accepted. Never interpret phrases as XML.
mod resample;
use super::{giga::edge, settings::{self, TtsVoice}};
use std::{
    collections::VecDeque,
    sync::{
        Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Media::Audio::*,
    System::Com::{CLSCTX_ALL, CoCreateInstance, CoTaskMemFree},
};
// The last mixer read precedes playback on the RDP client. Keep an
// acoustic tail after drain, not after enqueue. Explicit stop stays first.
const TAIL: Duration = Duration::from_millis(120);
const REMOTE_TAIL: Duration = Duration::from_millis(320);
const MAX_PLAYBACK: Duration = Duration::from_secs(14);
// Only the worker publishes readiness. A cold first reply needs time to
// load and verify the TTS models; warm feedback retains its short deadline.
static READY: AtomicBool = AtomicBool::new(false);
static SPEAKER: Mutex<Option<mpsc::Sender<Job>>> = Mutex::new(None);
static PLAYED: Mutex<VecDeque<Interval>> = Mutex::new(VecDeque::new());

#[derive(Clone, Copy)]
struct Interval {
    contains_wake: bool,
    words: u128,
    start: Instant,
    end: Option<Instant>,
}

impl Interval {
    fn includes(self, when: Instant, tail: Duration) -> bool {
        // A stalled audio device must not keep Live deaf forever.
        when >= self.start
            && self.end.map_or_else(
                || when.duration_since(self.start) <= MAX_PLAYBACK + tail,
                |end| when.saturating_duration_since(end) <= tail,
            )
    }
}

// A short-lived word sketch, never a copy of the message or microphone text.
// It extends suppression only for very late matching replies, so unrelated
// commands do not have to wait for the full RDP round trip.
fn sketch(text: &str) -> u128 {
    use std::hash::{BuildHasher, RandomState};
    static KEY: std::sync::LazyLock<RandomState> = std::sync::LazyLock::new(RandomState::new);
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 3)
        .fold(0, |bits, word| bits | (1u128 << (KEY.hash_one(word.to_lowercase()) % 128)))
}

fn late_copy(item: Interval, end: Instant, words: u128) -> bool {
    words.count_ones() >= 2 && words & item.words == words
        && item.includes(end, Duration::from_secs(3))
}

// Half-duplex is local to GigaEdge, not Gemini Live. Compare capture time
// against actual WASAPI playback, never the time at which ASR finishes.
pub(super) fn playing(at: Instant, remote: bool) -> bool {
    let tail = if remote { REMOTE_TAIL } else { TAIL };
    PLAYED.lock().is_ok_and(|history| history.iter().rev().any(|item| item.includes(at, tail)))
}

pub fn reject_echo(end: Instant, addressed: bool, heard: &str) -> bool {
    if playing(end, super::voice::session_rdp()) && !barge_window(end) {
        return true;
    }
    let words = sketch(heard);
    PLAYED.lock().is_ok_and(|history| {
        history.iter().any(|item| (!addressed || item.contains_wake) && late_copy(*item, end, words))
    })
}

fn begin(message: &str) {
    let contains_wake = message
        .split(|c: char| !c.is_alphabetic())
        .any(|word| super::addressed::name_only(word) || word.to_lowercase() == "вин");
    if let Ok(mut history) = PLAYED.lock() {
        if history.len() == 16 {
            history.pop_front();
        }
        history.push_back(Interval {
            contains_wake,
            words: sketch(message),
            start: Instant::now(),
            end: None,
        });
    }
}

fn end() {
    if let Ok(mut history) = PLAYED.lock()
        && let Some(last) = history.back_mut()
        && last.end.is_none()
    {
        last.end = Some(Instant::now());
    }
}

struct Request {
    issued: Instant,
    start_budget: Duration,
    ticket: u64,
    message: String,
    voice: TtsVoice,
    reply: mpsc::Sender<Result<(), String>>,
    streaming: bool,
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
    fn start_result(self, reference: Instant) -> Option<Result<Duration, &'static str>> {
        if self.requested < reference {
            return None;
        }
        if let Some(error) = self.error {
            return Some(Err(error));
        }
        self.started.map(|at| at.checked_duration_since(reference).ok_or(FAILED))
    }

#[cfg(any(test,feature="desktop-lab"))]
    fn result(self, ticket: u64, reference: Instant) -> Option<Result<(Duration, Duration), String>> {
        if self.ticket != ticket {
            return Some(Err(STOPPED.into()));
        }
        if self.requested < reference {
            return None;
        }
        if let Some(msg) = self.error {
            return Some(Err(msg.into()));
        }
        let (start, end) = (self.started?, self.ended?);
        if start < self.requested || end < start {
            return Some(Err("Недостоверное время GigaEdge".into()));
        }
        Some(Ok((start.duration_since(reference), end.duration_since(reference))))
    }
}
static LAST: Mutex<Option<Playback>> = Mutex::new(None);
thread_local! {
    static REQUESTED: std::cell::Cell<Option<u64>> = const { std::cell::Cell::new(None) };
}
static GENERATION: AtomicU64 = AtomicU64::new(0);
const STOPPED: &str = "Озвучка прервана";
const FAILED: &str = "Windows не подтвердила воспроизведение речи";

// Synchronous speech waits for the mixer. Streaming speech may still be
// queued when the planner returns, which is distinct from a playback error.
pub fn started_since(start: Instant) -> Option<Result<Duration, &'static str>> {
    let p = (*LAST.lock().ok()?)?;
    if REQUESTED.get() != Some(p.ticket) {
        return None;
    }
    p.start_result(start)
}

#[test]
fn unfinished_stream_does_not_report_audio_failure() {
    let start = Instant::now();
    let mut queued = Playback {
        ticket: 1,
        requested: start,
        started: None,
        ended: None,
        error: None,
    };
    assert_eq!(queued.start_result(start), None);
    queued.started = Some(start + Duration::from_millis(30));
    assert_eq!(queued.start_result(start), Some(Ok(Duration::from_millis(30))));
    queued.error = Some(FAILED);
    assert_eq!(queued.start_result(start), Some(Err(FAILED)));
}

/// Diagnostic path only. The live executor waits for the matching stream to
/// consume PCM data, never for playback completion.
#[cfg(any(test,feature="desktop-lab"))]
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
    if let Ok(mut slot) = LAST.lock()
        && GENERATION.load(Ordering::Acquire) == ticket
        && let Some(report) = slot.as_mut()
    {
        f(report);
    }
}

// A separate WASAPI shared stream is created per reply. No change to
// endpoint defaults, microphone ownership, or other applications' sessions.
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
        // SAFETY: stream and COM apartment stay on this thread.
        if self.started {
            unsafe {
                let _ = self.client.Stop();
            }
        }
    }
}
fn valid(req: &Request) -> Result<(), &'static str> {
    if GENERATION.load(Ordering::Acquire) != req.ticket {
        return Err(STOPPED);
    }
    if req.issued.elapsed() >= MAX_PLAYBACK {
        return Err(FAILED);
    }
    Ok(())
}
impl Audio {
    fn open() -> windows::core::Result<Self> {
        // SAFETY: called in the worker's COM apartment. The PCM format describes
        // the mono i16 samples produced by Edge::stream exactly.
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let rate = client.GetMixFormat().map(|mix| {
                let rate = (*mix).nSamplesPerSec;
                CoTaskMemFree(Some(mix.cast()));
                rate
            }).unwrap_or(edge::RATE);
            let rate = if (8000..=192000).contains(&rate) {rate} else {edge::RATE};
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: 1,
                nSamplesPerSec: rate,
                nAvgBytesPerSec: rate * 2,
                nBlockAlign: 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM,
                // Queue the complete activation phrase before starting. A
                // smaller device buffer still works via partial writes.
                22_000_000,
                0,
                &format,
                None,
            )?;
            let render = client.GetService()?;
            let capacity = client.GetBufferSize()?;
            Ok(Self {
                client,
                render,
                capacity,
                sent: 0,
                started: false,
                confirmed: false,
                resampler: resample::Sinc::new(edge::RATE,rate),
            })
        }
    }
    fn pending(&mut self, req: &Request) -> Result<u32, &'static str> {
        valid(req)?;
        // SAFETY: client belongs to the current worker and was initialized.
        let pending = unsafe { self.client.GetCurrentPadding() }.map_err(|_| FAILED)?;
        if !self.confirmed && self.started && self.sent > pending {
            self.confirmed = true;
            mark(req.ticket, |v| v.started = Some(Instant::now()));
            if !req.streaming { req.reply.send(Ok(())).map_err(|_| STOPPED)?; }
        }
        Ok(pending)
    }
    fn write(&mut self, data: &[i16], req: &Request) -> Result<(), &'static str> {
        valid(req)?;
        if FAST.load(Ordering::Acquire) && let Ok(mut tape)=RENDER.lock() {
            // Echo correlation uses the original 24 kHz stream.
            tape.extend(data);
            let excess=tape.len().saturating_sub(edge::RATE as usize);
            tape.drain(..excess);
        }
        if let Some(resampler)=self.resampler.as_mut() {
            let output=resampler.push(data);
            self.write_device(&output,req)
        } else {
            self.write_device(data,req)
        }
    }

    fn write_device(&mut self, mut data: &[i16], req: &Request) -> Result<(), &'static str> {
        while !data.is_empty() {
            let n = (self.capacity.saturating_sub(self.pending(req)?) as usize).min(data.len());
            if n == 0 {
                thread::sleep(Duration::from_millis(4));
                continue;
            }
            // SAFETY: GetBuffer grants n mono i16 frames, released once on this thread.
            unsafe {
                let dest = self.render.GetBuffer(n as u32).map_err(|_| FAILED)?;
                std::ptr::copy_nonoverlapping(data.as_ptr().cast::<u8>(), dest, n * 2);
                self.render.ReleaseBuffer(n as u32, 0).map_err(|_| FAILED)?;
                self.sent += n as u32;
                if !self.started {
                    valid(req)?;
                    if req.issued.elapsed() > req.start_budget {
                        return Err(STOPPED);
                    }
                    self.client.Start().map_err(|_| FAILED)?;
                    if FAST.load(Ordering::Acquire) && let Ok(mut detector) = BARGE.lock() {
                        detector.interrupted = None;
                        detector.hot = 0;
                    }
                    begin(&req.message);
                    self.started = true;
                }
            }
            data = &data[n..];
        }
        while !self.confirmed && self.pending(req)? > 0 {
            thread::sleep(Duration::from_millis(3))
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
const PINNED: [&str; 4] = [
    edge::ENABLE,
    "Ввод подтверждён",
    "Подсказки скрыты",
    "Фокус подтверждён",
];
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
        let mut cache = VecDeque::new();
        for phrase in PINNED {
            cache.push_back((voice, phrase.to_owned(), engine.render_with_voice(phrase, voice)?));
        }
        // Synthesize connected display names before listening. Do not run the
        // neural model on the command path for a known display.
        let displays = unsafe {
            use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_CMONITORS};
            GetSystemMetrics(SM_CMONITORS).clamp(1, 8) as usize
        };
        for number in 0..=displays {
            let text = screen_reply(number);
            let pcm = engine.render_with_voice(&text, voice)?;
            cache.push_back((voice, text, pcm));
        }
        Ok(Self {
            engine,
            pinned: cache.len(),
            cache,
        })
    }
    #[cfg(feature = "desktop-lab")]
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
            emit(pcm)?;
        } else {
            let mut pcm = vec![];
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
        }
        Ok(())
    }
    fn play(&mut self, req: &Request, previous: &mut Option<Held>) -> Result<Audio, &'static str> {
        valid(req)?;
        let mut output = Audio::open().map_err(|_| FAILED)?;
        self.synthesize_with_voice(&req.message, req.voice, |chunk| {
            output.write(chunk, req)?;
            // The new stream is now running on the current default device.
            previous.take();
            Ok(())
        })?;
        // Padding reaches zero when the mixer *reads* our final frame, before
        // the endpoint has played it. Drain a short silent tail before Stop.
        output.write(&[0; (edge::RATE / 12) as usize], req)?;
        while output.pending(req)? > 0 {
            thread::sleep(Duration::from_millis(5))
        }
        if !output.confirmed {
            return Err(FAILED);
        }
        Ok(output)
    }
}

// Some local devices take over 300 ms to start from sleep. Keep the drained
// shared stream alive briefly between replies. No more samples are submitted.
// Never keep a redirected session active, and never open another microphone.
struct Held {
    _stream: Audio,
    ticket: u64,
    since: Instant,
}
fn retain(age: Duration, same: bool) -> bool {
    same && age < Duration::from_secs(10)
}
enum Job {
    Warm(mpsc::Sender<Result<Vec<i16>, String>>),
    Say(Request),
}
fn worker(rx: mpsc::Receiver<Job>) {
    let Ok(_com) = super::Apartment::new() else { return };
    let mut voice = None;
    let mut held: Option<Held> = None;
    let mut last_use = Instant::now();
    loop {
        let mut job = if let Some(last) = &held {
            match rx.recv_timeout(Duration::from_millis(80)) {
                Ok(job) => job,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if !retain(
                        last.since.elapsed(),
                        GENERATION.load(Ordering::Acquire) == last.ticket,
                    ) {
                        held = None;
                    }
                    continue;
                }
            }
        } else if voice.is_some() {
            match rx.recv_timeout(super::voice::MODEL_IDLE.saturating_sub(last_use.elapsed())) {
                Ok(job) => job,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    READY.store(false, Ordering::Release);
                    voice = None;
                    continue;
                }
            }
        } else {
            let Ok(job) = rx.recv() else { break };
            job
        };
        if let Job::Say(req) = &mut job && req.streaming { req.issued = Instant::now(); }
        if let Job::Say(req) = &job
            && valid(req).is_err()
        {
            let _ = req.reply.send(Err(STOPPED.into()));
            continue;
        }
        if voice.is_none() {
            match Voice::new() {
                Ok(v) => {
                    voice = Some(v);
                    READY.store(true, Ordering::Release);
                }
                Err(e) => {
                    match job {
                        Job::Say(r) => {
                            mark(r.ticket, |v| v.error = Some(FAILED));
                            let _ = r.reply.send(Err(e));
                        }
                        Job::Warm(tx) => {
                            let _ = tx.send(Err(e));
                        }
                    }
                    continue;
                }
            }
        }
        let Some(v) = voice.as_mut() else { continue };
        match job {
            Job::Warm(tx) => {
                let mut sample = Vec::new();
                let result = v.synthesize_with_voice(edge::ENABLE, settings::audio().tts_voice, |pcm| {
                    sample.extend_from_slice(pcm);
                    Ok(())
                });
                let _ = tx.send(result.map(|()| sample).map_err(str::to_owned));
            }
            Job::Say(mut req) => {
                if req.streaming { req.issued = Instant::now(); }
                if valid(&req).is_err() {
                    let _ = req.reply.send(Err(STOPPED.into()));
                    continue;
                }
                match v.play(&req, &mut held) {
                    Ok(stream) => {
                        mark(req.ticket, |v| v.ended = Some(Instant::now()));
                        if !super::voice::session_rdp() {
                            held = Some(Held {
                                _stream: stream,
                                ticket: req.ticket,
                                since: Instant::now(),
                            });
                        }
                    }
                    Err(e) => {
                        held = None;
                        mark(req.ticket, |v| v.error = Some(e));
                        let _ = req.reply.send(Err(e.into()));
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
    thread::Builder::new()
        .name("WinDive GigaEdge".into())
        .spawn(move || worker(rx))
        .map_err(|e| e.to_string())?;
    tx.send(job).map_err(|_| FAILED)?;
    *speaker = Some(tx);
    Ok(())
}
pub fn prepare(stop: &std::sync::atomic::AtomicBool) -> Result<(), String> {
    let rx = warm()?;
    let start = Instant::now();
    while !stop.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(45) {
        match rx.recv_timeout(Duration::from_millis(60)) {
            Ok(result) => return result.map(|_| ()),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => break,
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
    s.trim().chars().filter(|c| !c.is_control()).take(180).collect()
}

pub fn say(message: &str) -> Result<(), String> {
    // Hard default-mute gate: never speak aloud unless the user explicitly enabled spoken replies.
    if !settings::audio().spoken {
        return Ok(());
    }
    speak(message, &std::sync::atomic::AtomicBool::new(false), Duration::from_millis(390))
}

// Long walkthrough sentences are synthesized off the UI thread. A late
// first frame must not switch a Russian lesson to the Windows narrator.
pub(crate) fn narrate(message: &str, canceled: &std::sync::atomic::AtomicBool) -> Result<(), String> {
    speak(message, canceled, Duration::from_secs(3))
}

fn speak(message: &str, canceled: &std::sync::atomic::AtomicBool, start_budget: Duration) -> Result<(), String> {
    REQUESTED.set(None);
    let start_budget = if READY.load(Ordering::Acquire) {
        start_budget
    } else {
        Duration::from_secs(8)
    };
    if message.chars().count() > 180
        || message
            .chars()
            .any(|c| c.is_alphabetic() && !matches!(c, 'А'..='я' | 'ё' | 'Ё'))
    {
        return Ok(());
    }
    let text = plain(message);
    if text.is_empty() {
        return Err("Нет сообщения для озвучки.".into());
    }
    let (reply, result) = mpsc::channel();
    let mut slot = LAST.lock().map_err(|_| FAILED)?;
    // Serialize with quiet() so leaving a lesson during model startup cannot
    // start stale audio after the next lesson or microphone session begins.
    if canceled.load(Ordering::Acquire) { return Err(STOPPED.into()); }
    let ticket = GENERATION.fetch_add(1, Ordering::AcqRel).wrapping_add(1);
    *slot = Some(Playback {
        ticket,
        requested: Instant::now(),
        started: None,
        ended: None,
        error: None,
    });
    REQUESTED.set(Some(ticket));
    drop(slot);
    let req = Request {
        ticket,
        message: text,
        voice: settings::audio().tts_voice,
        issued: Instant::now(),
        start_budget,
        reply, streaming: false,
    };
    if let Err(e) = submit(Job::Say(req)) {
        mark(ticket, |v| v.error = Some(FAILED));
        return Err(e);
    }
    let deadline = Instant::now() + start_budget + Duration::from_millis(70);
    loop {
        if GENERATION.load(Ordering::Acquire) != ticket {
            return Err(STOPPED.into());
        }
        if canceled.load(Ordering::Acquire) {
            let _ = GENERATION.compare_exchange(ticket, ticket.wrapping_add(1), Ordering::AcqRel, Ordering::Acquire);
            return Err(STOPPED.into());
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        match result.recv_timeout(remaining.min(Duration::from_millis(30))) {
            Ok(Ok(())) if GENERATION.load(Ordering::Acquire) != ticket => return Err(STOPPED.into()),
            Ok(status) => return status,
            Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => continue,
            Err(_) => {
                mark(ticket, |v| v.error = Some(FAILED));
                let _ = GENERATION.compare_exchange(ticket, ticket.wrapping_add(1), Ordering::AcqRel, Ordering::Acquire);
                return Err(FAILED.into());
            }
        }
    }
}

pub fn quiet() {
    if let Ok(mut last) = LAST.lock() {
        GENERATION.fetch_add(1, Ordering::AcqRel);
        if let Some(v) = last.as_mut()
            && v.ended.is_none()
        {
            v.error = Some(STOPPED)
        }
    }
}

// Nonblocking WASAPI output for Live. Same 24 kHz mono PCM as the local voice.
#[derive(Default)]
pub(crate) struct Stream {
    audio: Option<Audio>,
    pending: VecDeque<i16>,
}
impl Stream {
    pub fn queued(&self) -> bool { !self.pending.is_empty() }
    pub fn clear(&mut self) {
        self.audio = None;
        self.pending.clear();
    }
    pub fn push(&mut self, pcm: &[u8]) -> Result<(), String> {
        if pcm.len() % 2 != 0 || self.pending.len() + pcm.len() / 2 > 24_000 * 45 {
            return Err("Неверный буфер Live PCM".into());
        }
        self.pending
            .extend(pcm.chunks_exact(2).map(|x| i16::from_le_bytes([x[0], x[1]])));
        self.pump()
    }
    pub fn pump(&mut self) -> Result<(), String> {
        if self.pending.is_empty() {
            return Ok(());
        }
        if self.audio.is_none() {
            self.audio = Some(Audio::open().map_err(|_| FAILED)?);
        }
        let a = self.audio.as_mut().ok_or(FAILED)?;
        // SAFETY: the endpoint and its buffers are only accessed on the owning COM thread.
        unsafe {
            let n = (a
                .capacity
                .min(6000)
                .saturating_sub(a.client.GetCurrentPadding().map_err(|_| FAILED)?) as usize)
                .min(self.pending.len());
            if n > 0 {
                let dst = a.render.GetBuffer(n as u32).map_err(|_| FAILED)?;
                std::ptr::copy_nonoverlapping(self.pending.make_contiguous().as_ptr().cast::<u8>(), dst, n * 2);
                a.render.ReleaseBuffer(n as u32, 0).map_err(|_| FAILED)?;
                self.pending.drain(..n);
                if !a.started {
                    a.client.Start().map_err(|_| FAILED)?;
                    a.started = true;
                }
            }
        }
        Ok(())
    }
}

#[test]
fn playback_rejects_accidental_wake_and_own_speech_until_tail_expires() {
    let zero = Instant::now();
    let finished = zero + Duration::from_secs(1);
    let status = Interval { contains_wake: false, words: sketch("Голосовые ответы включены."), start: zero, end: Some(finished) };
    let delayed = finished + Duration::from_millis(2346);
    assert!(late_copy(status, delayed, sketch("голосовые ответы включены")));
    assert!(!late_copy(status, delayed, sketch("открой блокнот")));
    assert!(!late_copy(status, delayed + Duration::from_secs(1), status.words));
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
    assert!(reject_echo(middle, true, ""));
    assert!(reject_echo(middle, false, ""));
}

// Fast Live retains one generation for all sentences of an answer. A takeover
// cancels the current device and every queued sentence without touching ASR.
static FAST: AtomicBool = AtomicBool::new(false);
static RENDER: Mutex<VecDeque<i16>> = Mutex::new(VecDeque::new());

// Before interrupting the speaker, reject a delayed copy of that speaker.
// Compare at 4 kHz for an unknown (including RDP) delay and unknown gain.
// This is an echo veto, not a general acoustic echo canceller.
fn echo_match(output:&[i16],mic:&[i16])->bool{
    if mic.len()!=320 || output.len()<480{return false}
    let energy=mic.iter().step_by(4).map(|s|f32::from(*s).powi(2)).sum::<f32>();
    output.windows(480).step_by(2).any(|part|{
        let mut dot=0f32;
        let mut power=0f32;
        for (x,y) in mic.iter().step_by(4).zip(part.iter().step_by(6)){
            dot+=f32::from(*x)*f32::from(*y);
            power+=f32::from(*y).powi(2);
        }
        power>0. && dot*dot > 0.48*power*energy
    })
}
static BARGE: Mutex<NearSpeech> = Mutex::new(NearSpeech { hot:0, floor:0., interrupted:None });
struct NearSpeech {
    hot: u8,
    floor: f32,
    interrupted: Option<Instant>,
}
impl NearSpeech {
    fn detect(&mut self, energy:f32)->bool {
        // Require sustained near speech above both the noise floor and the
        // current acoustic return. Ignore isolated peaks from the loudspeaker.
        let near=energy >= (self.floor * 3.8).max(1050.);
        self.hot = if near {self.hot.saturating_add(1)} else {0};
        if !near {self.floor=0.89*self.floor+0.11*energy;}
        self.hot>=3
    }
}

pub(crate) fn fast_session(enabled:bool){
    FAST.store(enabled,Ordering::Release);
    if let Ok(mut tape)=RENDER.lock(){tape.clear()}
    if let Ok(mut s)=BARGE.lock(){*s=NearSpeech{hot:0,floor:0.,interrupted:None};}
}
fn barge_window(at:Instant)->bool{
    FAST.load(Ordering::Acquire) && BARGE.lock().is_ok_and(|s|s.interrupted.is_some_and(|t|at>=t))
}
pub(crate) fn suppress(at:Instant,remote:bool,pcm:&[i16])->bool{
    let muted=playing(at,remote);
    if !FAST.load(Ordering::Acquire){return muted}
    let Ok(mut s)=BARGE.lock() else{return muted};
    if !muted {
        s.hot=0;
        return false
    }
    if s.interrupted.is_some_and(|t|at>=t){return false}
    // No barge-in on trailing acoustic echoes, only an active render stream.
    if !PLAYED.lock().is_ok_and(|p|p.back().is_some_and(|x|x.end.is_none() && at>=x.start)){
        return true
    }
    let energy=(pcm.iter().map(|x|f32::from(*x).powi(2)).sum::<f32>()/pcm.len().max(1) as f32).sqrt();
    if !s.detect(energy){return true}
    if RENDER.lock().is_ok_and(|mut tape|echo_match(tape.make_contiguous(),pcm)){
        s.hot=0;
        s.floor=s.floor.max(energy*0.40);
        return true
    }
    s.interrupted=Some(at);
    drop(s);
    quiet();
    crate::health(format_args!("barge_in=near_speech"));
    false
}
pub(crate) fn user_speaking(){
    if FAST.load(Ordering::Acquire){quiet();}
}

// A preview is local and explicit. A fresh queue invalidates both the
// currently playing sentence and any older preview waiting on a cold model.
pub(crate) fn preview_voice(message: &str) -> Result<(), String> {
    let queue = Sentences::new();
    if !edge::present() {
        return Err("Установите GigaEdge в настройках речи.".into());
    }
    queue.push(message)
}

pub(crate) struct Sentences(u64);
impl Sentences {
    pub(crate) fn new()->Self {
        quiet();
        Self(GENERATION.load(Ordering::Acquire))
    }
    pub(crate) fn canceled(&self)->bool{GENERATION.load(Ordering::Acquire)!=self.0}
    pub(crate) fn push(&self,text:&str)->Result<(),String>{
        if self.canceled(){return Err(STOPPED.into())}
        let text=plain(text);
        if text.is_empty(){return Ok(())}
        let mut slot=LAST.lock().map_err(|_|FAILED)?;
        if self.canceled(){return Err(STOPPED.into())}
        if !slot.is_some_and(|v|v.ticket==self.0) {
            *slot=Some(Playback{ticket:self.0,requested:Instant::now(),started:None,ended:None,error:None});
            REQUESTED.set(Some(self.0));
        }
        drop(slot);
        let (reply, _) = mpsc::channel();
        submit(Job::Say(Request {
            ticket: self.0,
            message: text,
            voice: settings::audio().tts_voice,
            issued: Instant::now(),
            start_budget: Duration::from_secs(10),
            reply,
            streaming: true,
        }))
    }
}
#[test]
fn barge_in_ignores_spikes_then_cancels_after_three_hot_frames(){
    let mut detector=NearSpeech{floor:100.,hot:0,interrupted:None};
    for rms in [200.,1800.,110.,350.,1600.,2000.] {assert!(!detector.detect(rms));}
    assert!(detector.detect(1600.));
}

#[test]
fn amplified_delayed_tts_is_not_barge_in(){
    let mut tape=vec![0;34];
    let src:Vec<i16>=(0..480).map(|x|(((x*13+x*x*37)%4093)-2046) as i16).collect();
    tape.extend_from_slice(&src);
    let mic:Vec<_>=(0..320).map(|i|2*src[i*3/2]).collect();
    assert!(echo_match(&tape,&mic));
    assert!(!echo_match(&tape,&[1165;320]));
}
