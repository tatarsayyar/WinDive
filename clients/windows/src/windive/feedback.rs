//! Google speech (sentence-prefetch streaming TTS), tactile Earcons, and Live 24 kHz WASAPI stream.
use super::settings::{self, TtsVoice};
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
    System::Com::{CLSCTX_ALL, CoCreateInstance},
};

const TAIL: Duration = Duration::from_millis(120);
const REMOTE_TAIL: Duration = Duration::from_millis(320);
const MAX_PLAYBACK: Duration = Duration::from_secs(20);
const STOPPED: &str = "Озвучка прервана";
const FAILED: &str = "Windows не подтвердила воспроизведение речи";

static TTS_STOP: AtomicBool = AtomicBool::new(false);
static GENERATION: AtomicU64 = AtomicU64::new(0);
static SPEAKER: Mutex<Option<mpsc::Sender<Request>>> = Mutex::new(None);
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
        when >= self.start
            && self.end.map_or_else(
                || when.duration_since(self.start) <= MAX_PLAYBACK + tail,
                |end| when.saturating_duration_since(end) <= tail,
            )
    }
}

fn sketch(text: &str) -> u128 {
    use std::hash::{BuildHasher, RandomState};
    static KEY: std::sync::LazyLock<RandomState> = std::sync::LazyLock::new(RandomState::new);
    text.split(|c: char| !c.is_alphanumeric())
        .filter(|w| w.chars().count() >= 3)
        .fold(0, |bits, word| bits | (1u128 << (KEY.hash_one(word.to_lowercase()) % 128)))
}

fn late_copy(item: Interval, end: Instant, words: u128) -> bool {
    words.count_ones() >= 2 && words & item.words == words && item.includes(end, Duration::from_secs(3))
}

pub(super) fn playing(at: Instant, remote: bool) -> bool {
    let tail = if remote { REMOTE_TAIL } else { TAIL };
    PLAYED.lock().is_ok_and(|h| h.iter().rev().any(|item| item.includes(at, tail)))
}

pub fn reject_echo(end: Instant, addressed: bool, heard: &str) -> bool {
    if playing(end, super::voice::session_rdp()) { return true; }
    let words = sketch(heard);
    PLAYED.lock().is_ok_and(|h| h.iter().any(|item| (!addressed || item.contains_wake) && late_copy(*item, end, words)))
}

pub(crate) fn suppress(at: Instant, remote: bool, _pcm: &[i16]) -> bool { playing(at, remote) }
pub(crate) fn user_speaking() {}

fn begin(message: &str) {
    let contains_wake = message.split(|c: char| !c.is_alphabetic())
        .any(|w| super::addressed::name_only(w) || w.to_lowercase() == "вин");
    if let Ok(mut h) = PLAYED.lock() {
        if h.len() == 16 { h.pop_front(); }
        h.push_back(Interval { contains_wake, words: sketch(message), start: Instant::now(), end: None });
    }
}

fn end() {
    if let Ok(mut h) = PLAYED.lock() && let Some(last) = h.back_mut() && last.end.is_none() {
        last.end = Some(Instant::now());
    }
}

/// Split reply text into concise natural sentences for low-latency prefetch streaming TTS.
pub(crate) fn split_sentences(text: &str) -> Vec<String> {
    let clean: String = text.trim().chars().filter(|c| !c.is_control()).take(480).collect();
    if clean.is_empty() { return Vec::new(); }
    let mut out = Vec::new();
    let mut cur = String::new();
    for ch in clean.chars() {
        cur.push(ch);
        let boundary = matches!(ch, '.' | '!' | '?' | '…') && cur.chars().count() >= 12;
        if boundary || cur.chars().count() >= 160 {
            let trimmed = cur.trim();
            if !trimmed.is_empty() { out.push(trimmed.to_owned()); }
            cur.clear();
        }
    }
    let tail = cur.trim();
    if !tail.is_empty() { out.push(tail.to_owned()); }
    out
}

struct Request {
    ticket: u64,
    sentences: Vec<String>,
    voice: TtsVoice,
}

struct Audio {
    client: IAudioClient,
    render: IAudioRenderClient,
    capacity: u32,
    started: bool,
}
impl Drop for Audio {
    fn drop(&mut self) {
        if self.started { unsafe { let _ = self.client.Stop(); } }
    }
}
impl Audio {
    fn open() -> windows::core::Result<Self> {
        unsafe {
            let devices: IMMDeviceEnumerator = CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL)?;
            let device = devices.GetDefaultAudioEndpoint(eRender, eConsole)?;
            let client: IAudioClient = device.Activate(CLSCTX_ALL, None)?;
            let format = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: 1,
                nSamplesPerSec: 24_000,
                nAvgBytesPerSec: 48_000,
                nBlockAlign: 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY,
                22_000_000, 0, &format, None,
            )?;
            let render = client.GetService()?;
            let capacity = client.GetBufferSize()?;
            Ok(Self { client, render, capacity, started: false })
        }
    }
    fn write(&mut self, mut data: &[i16], ticket: u64, label: &str) -> Result<(), &'static str> {
        while !data.is_empty() {
            if GENERATION.load(Ordering::Acquire) != ticket { return Err(STOPPED); }
            let pending = unsafe { self.client.GetCurrentPadding() }.map_err(|_| FAILED)?;
            let n = (self.capacity.saturating_sub(pending) as usize).min(data.len());
            if n == 0 { thread::sleep(Duration::from_millis(4)); continue; }
            unsafe {
                let dest = self.render.GetBuffer(n as u32).map_err(|_| FAILED)?;
                std::ptr::copy_nonoverlapping(data.as_ptr().cast::<u8>(), dest, n * 2);
                self.render.ReleaseBuffer(n as u32, 0).map_err(|_| FAILED)?;
                if !self.started {
                    self.client.Start().map_err(|_| FAILED)?;
                    begin(label);
                    self.started = true;
                }
            }
            data = &data[n..];
        }
        Ok(())
    }
    fn drain(&mut self, ticket: u64) -> Result<(), &'static str> {
        self.write(&[0; 2000], ticket, "")?;
        let limit = Instant::now() + Duration::from_secs(4);
        while Instant::now() < limit {
            if GENERATION.load(Ordering::Acquire) != ticket { return Err(STOPPED); }
            if unsafe { self.client.GetCurrentPadding() }.map_err(|_| FAILED)? == 0 { break; }
            thread::sleep(Duration::from_millis(5));
        }
        Ok(())
    }
}

/// Stream sentences sequentially on 1 WASAPI Audio stream while prefetching sentence i+1 in parallel.
fn play_streaming(req: &Request) -> Result<(), &'static str> {
    if GENERATION.load(Ordering::Acquire) != req.ticket || req.sentences.is_empty() { return Err(STOPPED); }
    settings::require_speech().map_err(|_| FAILED)?;
    let fetch = |text: String, voice: TtsVoice| {
        let (tx, rx) = mpsc::sync_channel(1);
        let _ = thread::spawn(move || { let _ = tx.send(crate::brain::google_tts(&text, voice, &TTS_STOP)); });
        rx
    };
    let mut current = fetch(req.sentences[0].clone(), req.voice);
    let mut audio: Option<Audio> = None;
    for idx in 0..req.sentences.len() {
        if GENERATION.load(Ordering::Acquire) != req.ticket { return Err(STOPPED); }
        let next = req.sentences.get(idx + 1).map(|s| fetch(s.clone(), req.voice));
        let pcm = match current.recv_timeout(Duration::from_secs(10)) {
            Ok(Ok(pcm)) => pcm,
            _ => return Err(FAILED),
        };
        if GENERATION.load(Ordering::Acquire) != req.ticket { return Err(STOPPED); }
        let out = match audio.as_mut() {
            Some(a) => a,
            None => audio.insert(Audio::open().map_err(|_| FAILED)?),
        };
        out.write(&pcm, req.ticket, &req.sentences[idx])?;
        if let Some(rx) = next { current = rx; }
    }
    if let Some(mut out) = audio { out.drain(req.ticket)?; }
    Ok(())
}

fn worker(rx: mpsc::Receiver<Request>) {
    let Ok(_com) = super::Apartment::new() else { return };
    for req in rx {
        if GENERATION.load(Ordering::Acquire) != req.ticket { continue; }
        let _ = play_streaming(&req);
        end();
    }
}

fn submit(mut req: Request) -> Result<(), String> {
    let mut speaker = SPEAKER.lock().map_err(|_| FAILED)?;
    if let Some(tx) = speaker.as_ref() {
        match tx.send(req) {
            Ok(()) => return Ok(()),
            Err(e) => req = e.0,
        }
    }
    let (tx, rx) = mpsc::channel();
    thread::Builder::new().name("WinDive TTS".into()).spawn(move || worker(rx)).map_err(|e| e.to_string())?;
    tx.send(req).map_err(|_| FAILED)?;
    *speaker = Some(tx);
    Ok(())
}

#[allow(dead_code)]
#[derive(Clone, Copy)]
pub(crate) enum Earcon { Start, Command, Undo, Error, Done }

fn synthesize_earcon(kind: Earcon) -> Vec<i16> {
    let notes: &[(f32, usize)] = match kind {
        Earcon::Start => &[(660.0, 960)],
        Earcon::Command => &[(587.0, 720), (880.0, 960)],
        Earcon::Undo => &[(784.0, 720), (523.0, 960)],
        Earcon::Error => &[(330.0, 1100)],
        Earcon::Done => &[(523.0, 640), (659.0, 640), (784.0, 960)],
    };
    let mut pcm = Vec::with_capacity(2400);
    for &(freq, samples) in notes {
        for i in 0..samples {
            let env = 0.5 * (1.0 - (2.0 * std::f32::consts::PI * i as f32 / samples as f32).cos());
            pcm.push(((2.0 * std::f32::consts::PI * freq * i as f32 / 24_000.0).sin() * env * 4200.0) as i16);
        }
    }
    pcm
}

pub(crate) fn earcon(kind: Earcon) {
    if !settings::audio().earcons { return; }
    let pcm = synthesize_earcon(kind);
    let _ = thread::Builder::new().name("WinDive-Earcon".into()).spawn(move || {
        let Ok(_com) = super::Apartment::new() else { return };
        let Ok(audio) = Audio::open() else { return };
        let mut s = Stream { audio: Some(audio), pending: VecDeque::from(pcm) };
        let deadline = Instant::now() + Duration::from_millis(240);
        while s.queued() && Instant::now() < deadline {
            if s.pump().is_err() { break; }
            thread::sleep(Duration::from_millis(6));
        }
        thread::sleep(Duration::from_millis(60));
        s.clear();
    });
}

pub(crate) fn narrate_delta(summary: &str) {
    let prefs = settings::audio();
    if !prefs.narrate_delta || !prefs.spoken { return; }
    let short: String = summary.trim().chars().filter(|c| !c.is_control()).take(90).collect();
    if short.is_empty() || crate::drive::private_text(&short) { return; }
    let _ = Sentences::new().push(&short);
}

fn windows_sapi_speak(text: &str) -> Result<(), &'static str> {
    use std::io::Write;
    use std::os::windows::process::CommandExt;
    use std::process::{Command, Stdio};
    let clean: String = text.trim().chars().filter(|c| !c.is_control()).take(360).collect();
    if clean.is_empty() { return Ok(()); }
    let ps = std::path::PathBuf::from(std::env::var_os("SystemRoot").ok_or(FAILED)?)
        .join(r"System32\WindowsPowerShell\v1.0\powershell.exe");
    let script = "[Console]::InputEncoding=[Text.Encoding]::UTF8; Add-Type -AssemblyName System.Speech; $s=New-Object System.Speech.Synthesis.SpeechSynthesizer; $t=[Console]::In.ReadToEnd(); if($t){$s.Speak($t)}";
    let mut child = Command::new(ps)
        .args(["-NoProfile", "-NonInteractive", "-Command", script])
        .stdin(Stdio::piped()).stdout(Stdio::null()).stderr(Stdio::null())
        .creation_flags(0x08000000)
        .spawn().map_err(|_| FAILED)?;
    if let Some(mut stdin) = child.stdin.take() {
        let _ = stdin.write_all(clean.as_bytes());
    }
    let until = Instant::now() + Duration::from_secs(12);
    while Instant::now() < until {
        if let Ok(Some(st)) = child.try_wait() {
            return if st.success() { Ok(()) } else { Err(FAILED) };
        }
        thread::sleep(Duration::from_millis(20));
    }
    let _ = child.kill();
    let _ = child.wait();
    Err(FAILED)
}

/// Explicit agent/user speech request (bypasses passive auto-narration mute):
/// uses Google streaming TTS when configured, falling back cleanly to local Windows SAPI.
pub(crate) fn say_explicit(message: &str) -> Result<&'static str, String> {
    let clean: String = message.trim().chars().filter(|c| !c.is_control()).take(480).collect();
    if clean.is_empty() { return Err("Empty text".into()); }
    if settings::require_speech().is_ok() {
        Sentences::new().push(&clean)?;
        return Ok("google_tts");
    }
    windows_sapi_speak(&clean).map_err(|e| e.to_owned())?;
    Ok("windows_sapi")
}

pub fn say(message: &str) -> Result<(), String> {
    if !settings::audio().spoken { return Ok(()); }
    Sentences::new().push(message)
}

pub fn quiet() {
    TTS_STOP.store(true, Ordering::Release);
    GENERATION.fetch_add(1, Ordering::AcqRel);
}

pub(crate) fn preview_voice(message: &str) -> Result<(), String> {
    settings::require_speech()?;
    Sentences::new().push(message)
}

pub(crate) struct Sentences(u64);
impl Sentences {
    pub(crate) fn new() -> Self {
        quiet();
        TTS_STOP.store(false, Ordering::Release);
        Self(GENERATION.load(Ordering::Acquire))
    }
    pub(crate) fn push(&self, text: &str) -> Result<(), String> {
        if GENERATION.load(Ordering::Acquire) != self.0 { return Err(STOPPED.into()); }
        let sentences = split_sentences(text);
        if sentences.is_empty() { return Ok(()); }
        submit(Request { ticket: self.0, sentences, voice: settings::audio().tts_voice })
    }
}

#[derive(Default)]
pub(crate) struct Stream {
    audio: Option<Audio>,
    pending: VecDeque<i16>,
}
impl Stream {
    pub fn queued(&self) -> bool { !self.pending.is_empty() }
    pub fn clear(&mut self) { self.audio = None; self.pending.clear(); }
    pub fn push(&mut self, pcm: &[u8]) -> Result<(), String> {
        if pcm.len() % 2 != 0 || self.pending.len() + pcm.len() / 2 > 24_000 * 45 {
            return Err("Неверный буфер Live PCM".into());
        }
        self.pending.extend(pcm.chunks_exact(2).map(|x| i16::from_le_bytes([x[0], x[1]])));
        self.pump()
    }
    pub fn pump(&mut self) -> Result<(), String> {
        if self.pending.is_empty() { return Ok(()); }
        if self.audio.is_none() { self.audio = Some(Audio::open().map_err(|_| FAILED)?); }
        let a = self.audio.as_mut().ok_or(FAILED)?;
        unsafe {
            let n = (a.capacity.min(6000).saturating_sub(a.client.GetCurrentPadding().map_err(|_| FAILED)?) as usize)
                .min(self.pending.len());
            if n > 0 {
                let dst = a.render.GetBuffer(n as u32).map_err(|_| FAILED)?;
                std::ptr::copy_nonoverlapping(self.pending.make_contiguous().as_ptr().cast::<u8>(), dst, n * 2);
                a.render.ReleaseBuffer(n as u32, 0).map_err(|_| FAILED)?;
                self.pending.drain(..n);
                if !a.started { a.client.Start().map_err(|_| FAILED)?; a.started = true; }
            }
        }
        Ok(())
    }
}

#[test]
fn earcon_and_sentence_split_and_echo_reject() {
    for kind in [Earcon::Start, Earcon::Command, Earcon::Undo, Earcon::Error, Earcon::Done] {
        let pcm = synthesize_earcon(kind);
        assert!((800..=3000).contains(&pcm.len()) && pcm.iter().all(|s| s.unsigned_abs() <= 5000));
    }
    let parts = split_sentences("Первое предложение готово. Второе предложение тоже! И третье?");
    assert_eq!(parts, vec!["Первое предложение готово.", "Второе предложение тоже!", "И третье?"]);
    begin("Компьютер, проверка.");
    let middle = Instant::now();
    assert!(playing(middle, true));
    end();
    assert!(!playing(Instant::now() + Duration::from_millis(400), true));
    assert!(reject_echo(middle, true, ""));
}
