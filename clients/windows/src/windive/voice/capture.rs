//! Shared-mode event-driven WASAPI input with decoupled session monitoring.
//! Eliminates WinMM handle leaks, concurrent AUDIO_INPUT DVC storms, and
//! synchronous COM stalls on the audio thread over RDP.
use super::{AtomicBool, AtomicU64, FRAME, Ordering, RATE, mpsc, thread};
use std::{
    collections::VecDeque,
    sync::Arc,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, RPC_E_CHANGED_MODE},
        Media::Audio::*,
        System::{
            Com::*,
            Threading::{CreateEventW, WaitForSingleObject},
        },
        UI::Input::KeyboardAndMouse::{GetAsyncKeyState, VK_CONTROL, VK_LWIN, VK_RWIN},
    },
    core::Interface,
};

type Samples = [i16; FRAME];

// Keep COM balanced whether Capture::open() is called on a fresh thread,
// an MTA worker, or a test thread with an existing apartment.
struct ComGuard(bool);
impl ComGuard {
    fn enter_mta() -> Result<Self, String> {
        // SAFETY: paired with CoUninitialize only when CoInitializeEx succeeded.
        let hr = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if hr.is_ok() {
            Ok(Self(true))
        } else if hr == RPC_E_CHANGED_MODE {
            Ok(Self(false))
        } else {
            Err(format!(
                "Не удалось инициализировать аудио COM (0x{:08x}).",
                hr.0 as u32
            ))
        }
    }
}
impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.0 {
            // SAFETY: balanced with our CoInitializeEx call on the same thread.
            unsafe {
                CoUninitialize();
            }
        }
    }
}

#[derive(Clone, Copy)]
enum MixFormat {
    DirectPcm16Mono24k,
    Convert {
        channels: usize,
        rate: u32,
        bits: u16,
        float: bool,
    },
}

struct Capture {
    // Rust drops fields in declaration order. Release the service before its client.
    reader: IAudioCaptureClient,
    client: IAudioClient,
    event: HANDLE,
    format: MixFormat,
    pending: VecDeque<i16>,
    resample_acc: Vec<i16>,
    _com: ComGuard,
}

fn wasapi_err(what: &str, err: windows::core::Error) -> String {
    format!(
        "Микрофон недоступен (WASAPI {what} 0x{:08x}). Проверьте доступ Windows и перенаправление звука RDP.",
        err.code().0 as u32
    )
}

fn parse_mix_format(fmt: *const WAVEFORMATEX) -> Option<MixFormat> {
    if fmt.is_null() {
        return None;
    }
    // SAFETY: pointer returned by IAudioClient::GetMixFormat, valid until CoTaskMemFree.
    unsafe {
        let base = fmt.read_unaligned();
        let channels = base.nChannels as usize;
        let rate = base.nSamplesPerSec;
        let bits = base.wBitsPerSample;
        if channels == 0 || rate == 0 || !matches!(bits, 16 | 32) {
            return None;
        }
        const WAVE_FORMAT_IEEE_FLOAT: u16 = 3;
        const WAVE_FORMAT_EXTENSIBLE: u16 = 0xFFFE;
        let tag = base.wFormatTag;
        let float = match tag {
            t if t == WAVE_FORMAT_PCM as u16 => false,
            WAVE_FORMAT_IEEE_FLOAT => true,
            WAVE_FORMAT_EXTENSIBLE if base.cbSize >= 22 => {
                let ext = fmt.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned();
                let sub = ext.SubFormat.data1;
                if sub == 3 {
                    true
                } else if sub == 1 {
                    false
                } else {
                    return None;
                }
            }
            _ => return None,
        };
        if !float && bits == 16 && channels == 1 && rate == RATE {
            Some(MixFormat::DirectPcm16Mono24k)
        } else {
            Some(MixFormat::Convert {
                channels,
                rate,
                bits,
                float,
            })
        }
    }
}

fn convert_to_24k_mono(
    raw: &[u8],
    frames: usize,
    channels: usize,
    rate: u32,
    bits: u16,
    float: bool,
    scratch: &mut Vec<i16>,
    out: &mut VecDeque<i16>,
) {
    let bytes_per_sample = (bits / 8) as usize;
    let frame_bytes = channels.saturating_mul(bytes_per_sample);
    if frame_bytes == 0 || raw.len() < frames.saturating_mul(frame_bytes) {
        return;
    }
    scratch.clear();
    scratch.reserve(frames);
    for f in 0..frames {
        let base = f * frame_bytes;
        let mut sum = 0.0f32;
        for c in 0..channels {
            let off = base + c * bytes_per_sample;
            let sample = if float && bits == 32 {
                f32::from_le_bytes(raw[off..off + 4].try_into().unwrap())
            } else if bits == 32 {
                i32::from_le_bytes(raw[off..off + 4].try_into().unwrap()) as f32 / 2_147_483_648.0
            } else {
                i16::from_le_bytes(raw[off..off + 2].try_into().unwrap()) as f32 / 32768.0
            };
            sum += sample;
        }
        let mono = (sum / channels as f32).clamp(-1.0, 1.0);
        scratch.push((mono * 32767.0).round() as i16);
    }
    if rate == RATE {
        out.extend(scratch.iter().copied());
        return;
    }
    let out_len = ((frames as u64 * RATE as u64) / rate as u64).max(1) as usize;
    let step = rate as f64 / RATE as f64;
    for i in 0..out_len {
        let pos = i as f64 * step;
        let idx = (pos as usize).min(scratch.len().saturating_sub(1));
        let next = (idx + 1).min(scratch.len().saturating_sub(1));
        let frac = (pos - idx as f64) as f32;
        let v = scratch[idx] as f32 * (1.0 - frac) + scratch[next] as f32 * frac;
        out.push_back(v.round().clamp(i16::MIN as f32, i16::MAX as f32) as i16);
    }
}

impl Capture {
    fn open() -> Result<Self, String> {
        let com = ComGuard::enter_mta()?;
        // SAFETY: valid COM apartment; every COM interface and Win32 HANDLE is cleaned up on drop/error.
        unsafe {
            let enumerator: IMMDeviceEnumerator =
                CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| wasapi_err("enum", e))?;
            let device = enumerator
                .GetDefaultAudioEndpoint(eCapture, eCommunications)
                .or_else(|_| enumerator.GetDefaultAudioEndpoint(eCapture, eConsole))
                .map_err(|e| wasapi_err("endpoint", e))?;
            let mut client: IAudioClient = device
                .Activate(CLSCTX_ALL, None)
                .map_err(|e| wasapi_err("activate", e))?;

            let target = WAVEFORMATEX {
                wFormatTag: WAVE_FORMAT_PCM as u16,
                nChannels: 1,
                nSamplesPerSec: RATE,
                nAvgBytesPerSec: RATE * 2,
                nBlockAlign: 2,
                wBitsPerSample: 16,
                cbSize: 0,
            };
            // 200 ms shared-mode buffer absorbs RDP virtual-channel jitter without drops.
            const BUFFER_100NS: i64 = 2_000_000;
            const AUTO_FLAGS: u32 = AUDCLNT_STREAMFLAGS_EVENTCALLBACK
                | AUDCLNT_STREAMFLAGS_AUTOCONVERTPCM
                | AUDCLNT_STREAMFLAGS_SRC_DEFAULT_QUALITY;

            let format = if client
                .Initialize(AUDCLNT_SHAREMODE_SHARED, AUTO_FLAGS, BUFFER_100NS, 0, &target, None)
                .is_ok()
            {
                MixFormat::DirectPcm16Mono24k
            } else {
                // A failed Initialize can leave the interface unusable for a retry.
                drop(client);
                client = device
                    .Activate(CLSCTX_ALL, None)
                    .map_err(|e| wasapi_err("reactivate", e))?;
                let mix_ptr = client.GetMixFormat().map_err(|e| wasapi_err("mixfmt", e))?;
                let parsed = parse_mix_format(mix_ptr);
                let init_res = if parsed.is_some() {
                    client.Initialize(
                        AUDCLNT_SHAREMODE_SHARED,
                        AUDCLNT_STREAMFLAGS_EVENTCALLBACK,
                        BUFFER_100NS,
                        0,
                        mix_ptr,
                        None,
                    )
                } else {
                    Err(windows::core::Error::from(AUDCLNT_E_UNSUPPORTED_FORMAT))
                };
                CoTaskMemFree(Some(mix_ptr.cast()));
                init_res.map_err(|e| wasapi_err("init", e))?;
                parsed.unwrap()
            };

            let event = CreateEventW(None, false, false, None).map_err(|e| wasapi_err("event", e))?;
            if let Err(e) = client.SetEventHandle(event) {
                let _ = CloseHandle(event);
                return Err(wasapi_err("setevent", e));
            }
            let reader: IAudioCaptureClient = match client.GetService() {
                Ok(r) => r,
                Err(e) => {
                    let _ = CloseHandle(event);
                    return Err(wasapi_err("service", e));
                }
            };
            if let Err(e) = client.Start() {
                let _ = CloseHandle(event);
                return Err(wasapi_err("start", e));
            }
            Ok(Self {
                client,
                reader,
                event,
                format,
                pending: VecDeque::with_capacity(FRAME * 8),
                resample_acc: Vec::new(),
                _com: com,
            })
        }
    }

    fn drain_packets(&mut self) -> Result<(), String> {
        // SAFETY: reader belongs exclusively to this Capture instance; every GetBuffer is paired with ReleaseBuffer.
        unsafe {
            loop {
                let packet_len = self.reader.GetNextPacketSize().map_err(|e| wasapi_err("packet", e))?;
                if packet_len == 0 {
                    break;
                }
                let mut data_ptr = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                self.reader
                    .GetBuffer(&mut data_ptr, &mut frames, &mut flags, None, None)
                    .map_err(|e| wasapi_err("read", e))?;
                let silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null();
                let n = frames as usize;
                if n > 0 {
                    match self.format {
                        MixFormat::DirectPcm16Mono24k => {
                            if silent {
                                self.pending.extend(std::iter::repeat_n(0i16, n));
                            } else {
                                let raw = std::slice::from_raw_parts(data_ptr, n * 2);
                                for pair in raw.chunks_exact(2) {
                                    self.pending.push_back(i16::from_le_bytes([pair[0], pair[1]]));
                                }
                            }
                        }
                        MixFormat::Convert {
                            channels,
                            rate,
                            bits,
                            float,
                        } => {
                            if silent {
                                let out_n = ((n as u64 * RATE as u64) / rate as u64).max(1) as usize;
                                self.pending.extend(std::iter::repeat_n(0i16, out_n));
                            } else {
                                let bytes = n * channels * (bits / 8) as usize;
                                let raw = std::slice::from_raw_parts(data_ptr, bytes);
                                convert_to_24k_mono(
                                    raw,
                                    n,
                                    channels,
                                    rate,
                                    bits,
                                    float,
                                    &mut self.resample_acc,
                                    &mut self.pending,
                                );
                            }
                        }
                    }
                }
                self.reader
                    .ReleaseBuffer(frames)
                    .map_err(|e| wasapi_err("release", e))?;
                // Cap backlog to 1 second so a sudden RDP burst cannot cause multi-second latency.
                if self.pending.len() > FRAME * 50 {
                    let drop_n = self.pending.len() - FRAME * 10;
                    self.pending.drain(..drop_n);
                }
            }
        }
        Ok(())
    }

    fn next(&mut self) -> Result<Option<Samples>, String> {
        if self.pending.len() < FRAME {
            self.drain_packets()?;
        }
        if self.pending.len() >= FRAME {
            let mut out = [0i16; FRAME];
            for sample in &mut out {
                *sample = self.pending.pop_front().unwrap();
            }
            return Ok(Some(out));
        }
        // Wait briefly on the WASAPI buffer-ready event instead of blind polling.
        // SAFETY: valid Win32 event handle owned by self.
        unsafe {
            let _ = WaitForSingleObject(self.event, 12);
        }
        self.drain_packets()?;
        if self.pending.len() >= FRAME {
            let mut out = [0i16; FRAME];
            for sample in &mut out {
                *sample = self.pending.pop_front().unwrap();
            }
            return Ok(Some(out));
        }
        Ok(None)
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // SAFETY: stop stream before releasing COM interfaces and closing the event handle.
        unsafe {
            let _ = self.client.Stop();
            let _ = CloseHandle(self.event);
        }
    }
}

// The PCM worker that called GetService must also release the reader.
// capture_loop drops its previous endpoint before opening a new one. The
// UI and session watcher never own a COM object from the PCM worker.

#[link(name = "kernel32")]
unsafe extern "system" {
    fn ProcessIdToSessionId(pid: u32, session: *mut u32) -> i32;
}
fn session(pid: u32) -> Option<u32> {
    let mut id = 0;
    // SAFETY: a writable u32 is supplied.
    (unsafe { ProcessIdToSessionId(pid, &mut id) } != 0).then_some(id)
}

#[link(name = "wtsapi32")]
unsafe extern "system" {
    fn WTSQuerySessionInformationW(server: isize, session: u32, info: i32, data: *mut *mut u16, bytes: *mut u32)
    -> i32;
    fn WTSFreeMemory(data: *mut u16);
}

fn session_rdp() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};
    const CLIENT_PROTOCOL: i32 = 16;
    const RDP: u16 = 2;
    let mut data = std::ptr::null_mut();
    let mut bytes = 0;
    // SAFETY: WTSClientProtocolType returns a USHORT for the current session.
    // Some graphics drivers do not report SM_REMOTESESSION for an RDP user.
    unsafe {
        if WTSQuerySessionInformationW(0, u32::MAX, CLIENT_PROTOCOL, &mut data, &mut bytes) == 0 || data.is_null() {
            return GetSystemMetrics(SM_REMOTESESSION) != 0;
        }
        let rdp = bytes as usize >= size_of::<u16>() && data.read_unaligned() == RDP;
        WTSFreeMemory(data);
        rdp || GetSystemMetrics(SM_REMOTESESSION) != 0
    }
}
fn session_active() -> Option<bool> {
    const CURRENT_SESSION: u32 = u32::MAX;
    const CONNECT_STATE: i32 = 8;
    const ACTIVE: i32 = 0;
    let mut data = std::ptr::null_mut();
    let mut bytes = 0;
    // SAFETY: ask only about this process's local session. The returned
    // WTS_CONNECTSTATE_CLASS is a 32-bit enum owned by WTS, not a string.
    unsafe {
        if WTSQuerySessionInformationW(0, CURRENT_SESSION, CONNECT_STATE, &mut data, &mut bytes) == 0 || data.is_null()
        {
            return None;
        }
        let active = (bytes as usize >= size_of::<i32>()).then(|| data.cast::<i32>().read_unaligned() == ACTIVE);
        WTSFreeMemory(data);
        active
    }
}

#[derive(Default)]
struct Connection {
    check: Option<Instant>,
    disconnected: bool,
}
impl Connection {
    fn suspended(&mut self, now: Instant, query: impl FnOnce() -> Option<bool>) -> bool {
        if self.check.is_none_or(|deadline| now >= deadline) {
            // A transient WTS error must never resume a disconnected session.
            if let Some(active) = query() {
                self.disconnected = !active;
            }
            self.check = Some(now + Duration::from_millis(if self.disconnected { 100 } else { 250 }));
        }
        self.disconnected
    }
}
// Only the installed Type process in this Windows session can share the
// microphone. Check process lifetime around the path and session queries on
// every observation; neither an executable basename nor a cached PID suffices.
fn type_image() -> Option<String> {
    let root = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    if !root.is_absolute() {
        return None;
    }
    root.join(r"Programs\Type\Type.exe").into_os_string().into_string().ok()
}
fn verified_type(
    expected: Option<&str>,
    actual: Option<&str>,
    own: u32,
    owner: Option<u32>,
    before: Option<u64>,
    after: Option<u64>,
) -> bool {
    owner == Some(own)
        && before.is_some_and(|t| t != 0)
        && before == after
        && expected.zip(actual).is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
}
fn blocks_recorder(parallel_type: bool, is_type: bool) -> bool {
    !(parallel_type && is_type)
}
fn type_transition(last: &mut Option<bool>, active: bool, complete: bool) -> Option<bool> {
    // A partial scan can prove presence but cannot establish absence.
    if (!active && !complete) || *last == Some(active) {
        return None;
    }
    *last = Some(active);
    Some(active)
}
struct Monitor {
    devices: IMMDeviceEnumerator,
    managers: Vec<IAudioSessionManager2>,
    managers_at: Option<Instant>,
    own: u32,
    parallel_type: bool,
    expected_type: Option<String>,
    last_type: Option<bool>,
    inventory_complete: bool,
    warm_hosts: std::collections::HashMap<u32, u64>,
    initial: Option<Instant>,
    _com: ComGuard,
}
impl Monitor {
    fn new(started: Instant, parallel_type: bool) -> Option<Self> {
        let com = ComGuard::enter_mta().ok()?;
        // SAFETY: dedicated watcher thread owns the COM apartment and cached session managers.
        unsafe {
            Some(Self {
                devices: CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?,
                managers: Vec::new(),
                managers_at: None,
                own: session(std::process::id())?,
                parallel_type,
                expected_type: type_image(),
                last_type: None,
                inventory_complete: false,
                warm_hosts: Default::default(),
                initial: Some(started),
                _com: com,
            })
        }
    }
    fn refresh_managers(&mut self) -> bool {
        self.managers.clear();
        // SAFETY: read-only endpoint enumeration and IAudioSessionManager2 activation.
        unsafe {
            let Ok(devices) = self.devices.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) else {
                return false;
            };
            let Ok(count) = devices.GetCount() else {
                return false;
            };
            if count == 0 {
                return false;
            }
            for i in 0..count {
                if let Ok(item) = devices.Item(i)
                    && let Ok(mgr) = item.Activate::<IAudioSessionManager2>(CLSCTX_ALL, None)
                {
                    self.managers.push(mgr);
                }
            }
            self.inventory_complete = self.managers.len() == count as usize;
        }
        self.managers_at = Some(Instant::now());
        !self.managers.is_empty()
    }
    fn busy(&mut self) -> Option<bool> {
        let stale = self.managers_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(2));
        if (self.managers.is_empty() || stale) && !self.refresh_managers() {
            return None;
        }
        // Do not consume the single inventory on an unavailable endpoint.
        // A late COM startup must never turn a new recorder into a warm host.
        let initial = self
            .initial
            .take()
            .is_some_and(|t| t.elapsed() < Duration::from_millis(500));
        let mut unknown = false;
        let mut busy = false;
        let mut type_active = false;
        let mut complete = self.inventory_complete && self.expected_type.is_some();
        let mut failed_mgr = false;
        // SAFETY: cached IAudioSessionManager2 proxies live exclusively on this thread.
        unsafe {
            for mgr in &self.managers {
                let result = (|| {
                    let sessions = mgr.GetSessionEnumerator().ok()?;
                    for j in 0..sessions.GetCount().ok()? {
                        let item = sessions.GetSession(j).ok()?;
                        if item.GetState().ok()? != AudioSessionStateActive {
                            continue;
                        }
                        let id = item.cast::<IAudioSessionControl2>().ok()?.GetProcessId().ok()?;
                        // Ignore our own session and PID 0 (Windows System Sounds / idle session),
                        // which previously caused false `unknown` polls and deadlocked Pause.
                        if id == std::process::id() || id == 0 {
                            continue;
                        }
                        if let Some(owner) = session(id) {
                            if owner == self.own {
                                // Complete the inventory even if Type is enumerated first.
                                // Never short-circuit the initial scan on another owner.
                                use freefall_windows::win::probe::{image_path, start_time};
                                let created = start_time(id);
                                if !initial && self.warm_hosts.get(&id).is_some_and(|&t| created == Some(t)) {
                                    continue;
                                }
                                let path = image_path(id);
                                let host = initial && path.as_deref().is_some_and(is_host);
                                if !foreign_owner(&mut self.warm_hosts, id, created, host) {
                                    continue;
                                }
                                let observed_owner = session(id);
                                let after = start_time(id);
                                let is_type = verified_type(
                                    self.expected_type.as_deref(),
                                    path.as_deref(),
                                    self.own,
                                    observed_owner,
                                    created,
                                    after,
                                );
                                complete &= path.is_some()
                                    && created.is_some()
                                    && created == after
                                    && observed_owner == Some(self.own);
                                type_active |= is_type;
                                busy |= blocks_recorder(self.parallel_type, is_type);
                            }
                        } else {
                            unknown = true;
                        }
                    }
                    Some(())
                })();
                if result.is_none() {
                    unknown = true;
                    failed_mgr = true;
                }
            }
        }
        if failed_mgr {
            // Endpoint probably re-enumerated (e.g. RDP reconnect); refresh on next poll.
            self.managers.clear();
            self.managers_at = None;
        }
        if let Some(active) = type_transition(&mut self.last_type, type_active, complete && !unknown) {
            super::super::health(format_args!("type_active={}", u8::from(active)));
        }
        if busy { Some(true) } else { (!unknown).then_some(false) }
    }
}
fn foreign_owner(
    warm: &mut std::collections::HashMap<u32, u64>,
    pid: u32,
    created: Option<u64>,
    initial_host: bool,
) -> bool {
    let Some(identity) = created else { return true };
    if initial_host {
        warm.entry(pid).or_insert(identity);
    }
    warm.get(&pid) != Some(&identity)
}
fn is_host(path: &str) -> bool {
    let lower = path.to_ascii_lowercase();
    lower.ends_with(r"\windowspowershell\v1.0\powershell.exe") || lower.ends_with(r"\pwsh.exe")
}
fn chord() -> bool {
    // SAFETY: inspect just the current states of the Type shortcut modifiers.
    unsafe {
        GetAsyncKeyState(VK_CONTROL.0 as i32) < 0
            && (GetAsyncKeyState(VK_LWIN.0 as i32) < 0 || GetAsyncKeyState(VK_RWIN.0 as i32) < 0)
    }
}

// A shortcut can precede the recording session by several audio periods.
// Once recording has actually started, require two clean polls before reclaiming
// the microphone. An inconclusive poll cannot release a known recording client.
#[derive(Default)]
struct Handoff {
    launching_until: Option<Instant>,
    recording: bool,
    idle_once: bool,
    chord_held: bool,
}
impl Handoff {
    fn starting(started: Instant) -> Self {
        Self {
            launching_until: Some(started),
            ..Self::default()
        }
    }

    fn observe(&mut self, busy: Option<bool>, poll_started: Instant) {
        // Never open on an idle scan that started before the grace period
        // ended, even if COM returned after the deadline.
        if busy == Some(false) && self.launching_until.is_some_and(|until| poll_started >= until) {
            self.launching_until = None;
        }
        match busy {
            Some(true) => {
                self.recording = true;
                self.launching_until = None;
                self.idle_once = false;
            }
            Some(false) if self.recording && self.idle_once => {
                self.recording = false;
                self.idle_once = false;
            }
            Some(false) if self.recording => self.idle_once = true,
            _ => self.idle_once = false,
        }
    }
    fn paused(&mut self, now: Instant, chord_down: bool) -> bool {
        // A held stop chord can outlast both clean polls. Do not mistake it
        // for another start and impose a second launch delay on release.
        if chord_down && !self.chord_held && !self.recording {
            self.launching_until = Some(now + Duration::from_millis(180));
        }
        self.chord_held = chord_down;
        // If the endpoint inventory is unavailable, do not deadlock startup.
        // A confirmed recorder still requires two distinct clean observations.
        if self
            .launching_until
            .is_some_and(|until| now.saturating_duration_since(until) >= Duration::from_millis(450))
        {
            self.launching_until = None;
        }
        chord_down || self.recording || self.launching_until.is_some()
    }
}

// 0 = idle (no foreign recorder), 1 = busy (another recorder active), 2 = unknown/pending
const WATCH_IDLE: u8 = 0;
const WATCH_BUSY: u8 = 1;
const WATCH_UNKNOWN: u8 = 2;

pub(super) fn run(
    stop: &AtomicBool,
    quit: &AtomicBool,
    epoch: &AtomicU64,
    send: mpsc::SyncSender<(u64, Option<(Instant, Samples)>)>,
    parallel_type: bool,
) -> Result<(), String> {
    let started = Instant::now();
    // Publish the sequence and observation together. A single idle observation
    // must not count twice when releasing the microphone after Type.
    let watch_sample = Arc::new(AtomicU64::new(u64::from(WATCH_UNKNOWN)));
    let watch_fast = Arc::new(AtomicBool::new(false));
    let watch_done = Arc::new(AtomicBool::new(false));
    let remote = session_rdp();

    // Run COM audio-session monitoring off the PCM capture thread so AudioSrv
    // latency can never starve WASAPI reads or stall RDP AUDIO_INPUT.
    thread::scope(|scope| {
        let w_sample = watch_sample.clone();
        let w_fast = watch_fast.clone();
        let w_done = watch_done.clone();
        let watcher = scope.spawn(move || {
            let mut monitor = Monitor::new(started, parallel_type);

            while !stop.load(Ordering::Acquire) && !quit.load(Ordering::Acquire) && !w_done.load(Ordering::Acquire) {
                if monitor.is_none() {
                    monitor = Monitor::new(started, parallel_type);
                }
                // A monotonic poll timestamp is also a unique sequence number.
                // Reserve zero for "no observation yet".
                let stamp = (started.elapsed().as_micros() as u64 + 1) << 2;
                let sample = monitor.as_mut().and_then(Monitor::busy);
                let code = match sample {
                    Some(false) => WATCH_IDLE,
                    Some(true) => WATCH_BUSY,
                    None => WATCH_UNKNOWN,
                };
                w_sample.store(stamp | u64::from(code), Ordering::Release);
                let fast = w_fast.load(Ordering::Acquire);
                let cadence = if fast { 75 } else { 200 };
                let deadline = Instant::now() + Duration::from_millis(cadence);
                while Instant::now() < deadline
                    // Ctrl+Win may arrive just as a slow poll finishes.
                    && (fast || !w_fast.load(Ordering::Acquire))
                    && !stop.load(Ordering::Acquire)
                    && !quit.load(Ordering::Acquire)
                    && !w_done.load(Ordering::Acquire)
                {
                    thread::sleep(Duration::from_millis(15));
                }
            }
        });

        struct EndWatch(Arc<AtomicBool>);
        impl Drop for EndWatch {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let _end_watch = EndWatch(watch_done);

        let mut last_seq = 0u64;
        let mut connection = Connection::default();
        let mut handoff = Handoff::starting(started);
        let res = capture_loop(
            stop,
            quit,
            epoch,
            send,
            remote,
            |now| {
                // A redirected device can keep returning silence after an RDP
                // disconnect. Release it and acquire a fresh one only on return.
                if connection.suspended(now, session_active) {
                    watch_fast.store(true, Ordering::Release);
                    return true;
                }
                // Only the explicitly wake-word-gated mode shares Type's chord.
                // Other recorder sessions and RDP disconnects still suspend it.
                let chord_down = !parallel_type && chord();
                let sample = watch_sample.load(Ordering::Acquire);
                let seq = sample & !3;
                if seq != last_seq {
                    last_seq = seq;
                    let obs = match (sample & 3) as u8 {
                        WATCH_IDLE => Some(false),
                        WATCH_BUSY => Some(true),
                        _ => None,
                    };
                    let poll_started = started + Duration::from_micros((seq >> 2) - 1);
                    handoff.observe(obs, poll_started);
                }
                let paused = handoff.paused(now, chord_down);
                watch_fast.store(paused, Ordering::Release);
                paused
            },
            Capture::open,
            Capture::next,
        );
        drop(_end_watch);
        let _ = watcher.join();
        res
    })
}

// An RDP endpoint is commonly re-created after the desktop is already
// connected. Give it a chance to return, but surface a genuinely broken
// device and do not keep probing a missing microphone on a fresh start.
fn exhausted(remote: bool, restarts: u32, recovering: bool, elapsed: Duration) -> bool {
    !remote && restarts >= 3 && (!recovering || elapsed >= Duration::from_secs(12))
}

#[derive(Default)]
struct Tail {
    gate: super::Gate,
    quiet: u32,
}
impl Tail {
    fn ended(&mut self, samples: &Samples) -> bool {
        let level = (samples.iter().map(|&x| f32::from(x).powi(2)).sum::<f32>() / FRAME as f32).sqrt();
        self.gate.voiced = 2;
        self.quiet = if self.gate.talking(level) { 0 } else { self.quiet + 1 };
        self.quiet >= super::END_FRAMES
    }
}

fn reopen_backoff(restarts: u32) -> Duration {
    Duration::from_millis(match restarts {
        0 => 400,
        1 => 800,
        2 => 1600,
        3 => 3000,
        _ => 5000,
    })
}

// Elapsed time without a frame, not silence: quiet PCM is still a valid frame.
// Invalidate a broken phrase before the longer device reopen deadline.
fn interrupted_pcm(remote: bool, streaming: bool, elapsed: Duration) -> bool {
    remote && streaming && elapsed >= Duration::from_millis(800)
}
fn capture_loop<T>(
    stop: &AtomicBool,
    quit: &AtomicBool,
    epoch: &AtomicU64,
    send: mpsc::SyncSender<(u64, Option<(Instant, Samples)>)>,
    remote: bool,
    mut other_capture: impl FnMut(Instant) -> bool,
    open: impl Fn() -> Result<T, String>,
    next: impl Fn(&mut T) -> Result<Option<Samples>, String>,
) -> Result<(), String> {
    let mut resume = Instant::now();
    let mut mic: Option<T> = None;
    let mut last = resume;
    let mut generation = 0;
    let mut restarts = 0u32;
    let mut tail: Option<Tail> = None;
    let mut recovering = false;
    let mut retry_since = resume;
    let mut paused = false;
    let mut pending_pause = false;
    let mut streaming = false;
    while !stop.load(Ordering::Acquire) && !quit.load(Ordering::Acquire) {
        let now = Instant::now();
        let busy = other_capture(now);
        if busy && (!paused || mic.is_some()) {
            generation = epoch.fetch_add(1, Ordering::AcqRel) + 1;
            mic = None;
            paused = true;
            pending_pause = true;
            recovering = true;
            restarts = 0;
            resume = now;
            streaming = false;
        }
        if interrupted_pcm(remote, streaming, last.elapsed()) {
            streaming = false;
            generation = epoch.fetch_add(1, Ordering::AcqRel) + 1;
            pending_pause = true;
            paused = true;
        }
        if pending_pause {
            // All queued frames now belong to a stale epoch. Give the decoder
            // time to discard them, without blocking cancellation or reopening.
            match send.try_send((generation, None)) {
                Ok(()) => pending_pause = false,
                Err(mpsc::TrySendError::Full(_)) => {}
                Err(mpsc::TrySendError::Disconnected(_)) => return Ok(()),
            }
        }
        if busy || (pending_pause && mic.is_none()) || now < resume {
            thread::sleep(Duration::from_millis(10));
            continue;
        }
        if stop.load(Ordering::Acquire) || quit.load(Ordering::Acquire) {
            break;
        }
        if mic.is_none() {
            if restarts == 0 {
                retry_since = now;
            }
            streaming = false;
            match open() {
                Ok(device) => {
                    if stop.load(Ordering::Acquire) || quit.load(Ordering::Acquire) {
                        drop(device);
                        break;
                    }
                    mic = Some(device);
                    last = Instant::now();
                }
                Err(e) if exhausted(remote, restarts, recovering, retry_since.elapsed()) => return Err(e),
                Err(_) => {
                    if !paused {
                        paused = true;
                        pending_pause = true;
                        generation = epoch.fetch_add(1, Ordering::AcqRel) + 1;
                    }
                    restarts = restarts.saturating_add(1);
                    resume = Instant::now() + reopen_backoff(restarts);
                    continue;
                }
            }
        }
        match next(mic.as_mut().unwrap()) {
            Ok(Some(frame)) => {
                last = Instant::now();
                if let Some(discard) = tail.as_mut() {
                    if pending_pause || !discard.ended(&frame) {
                        continue;
                    }
                    tail = None;
                }
                match send.try_send((generation, Some((last, frame)))) {
                    Ok(()) => {
                        paused = false;
                        streaming = true;
                        recovering = true;
                        restarts = 0;
                    }
                    Err(mpsc::TrySendError::Disconnected(_)) => return Ok(()),
                    Err(mpsc::TrySendError::Full(_)) => {
                        // Drop the entire interrupted utterance. The decoder
                        // skips the old epoch and resets on the next lease.
                        generation = epoch.fetch_add(1, Ordering::AcqRel) + 1;
                        // Keep draining WinMM; wait for a real speech boundary
                        // before the decoder may receive another command.
                        tail = Some(Tail::default());
                        streaming = false;
                        paused = true;
                        pending_pause = true;
                    }
                }
            }
            Ok(None) if last.elapsed() < Duration::from_secs(if remote { 6 } else { 3 }) => {
                thread::sleep(Duration::from_millis(2))
            }
            result => {
                streaming = false;
                if !paused {
                    generation = epoch.fetch_add(1, Ordering::AcqRel) + 1;
                    pending_pause = true;
                    paused = true;
                }
                if result.is_err() {
                    tail = Some(Tail::default());
                }
                mic = None;
                // Invalidate incomplete commands across an RDP interruption,
                // just as we do when yielding to another recorder.
                if restarts == 0 {
                    retry_since = now;
                }
                if exhausted(remote, restarts, recovering, retry_since.elapsed()) {
                    return Err(result
                        .err()
                        .unwrap_or_else(|| "Нет данных с микрофона. Проверьте подключение RDP.".into()));
                }
                let delay = reopen_backoff(restarts);
                restarts = restarts.saturating_add(1);
                resume = now + delay;
            }
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn only_the_installed_type_in_this_session_can_share() {
        let expected = Some(r"C:\Users\Test\AppData\Local\Programs\Type\Type.exe");
        let matches = |path, owner, before, after| verified_type(expected, path, 2, owner, before, after);
        let actual = Some(r"c:\users\Test\AppData\Local\Programs\TYPE\type.EXE");
        assert!(matches(actual, Some(2), Some(5), Some(5)));
        for path in [
            None,
            Some("Type.exe"),
            Some(r"C:\Temp\Type.exe"),
            Some(r"C:\Users\Test\AppData\Local\Programs\Type\Type.exe.bak"),
        ] {
            assert!(!matches(path, Some(2), Some(5), Some(5)));
        }
        assert!(!verified_type(None, actual, 2, Some(2), Some(5), Some(5)));
        for (owner, before, after) in [
            (None, Some(5), Some(5)),
            (Some(1), Some(5), Some(5)),
            (Some(2), None, None),
            (Some(2), Some(0), Some(0)),
            (Some(2), Some(5), None),
            (Some(2), Some(5), Some(6)),
        ] {
            assert!(!matches(actual, owner, before, after));
        }
    }
    #[test]
    fn ordinary_live_always_yields_and_parallel_still_yields_to_other_recorders() {
        assert!(blocks_recorder(false, true));
        assert!(blocks_recorder(false, false));
        assert!(!blocks_recorder(true, true));
        assert!(blocks_recorder(true, false));
        for order in [[true, false], [false, true]] {
            let mut busy = false;
            for is_type in order {
                busy |= blocks_recorder(true, is_type);
            }
            assert!(busy);
        }
    }
    #[test]
    fn type_health_emits_transitions_without_inventing_release_on_an_incomplete_scan() {
        let mut last = None;
        assert_eq!(type_transition(&mut last, false, false), None);
        assert_eq!(type_transition(&mut last, false, true), Some(false));
        assert_eq!(type_transition(&mut last, false, true), None);
        assert_eq!(type_transition(&mut last, true, false), Some(true));
        assert_eq!(type_transition(&mut last, true, true), None);
        assert_eq!(type_transition(&mut last, false, false), None);
        assert_eq!(type_transition(&mut last, false, true), Some(false));
    }
    #[test]
    fn startup_type_before_host_does_not_permanently_pause() {
        for order in [[1, 2], [2, 1]] {
            let mut warm = std::collections::HashMap::new();
            let mut busy = false;
            for pid in order {
                busy |= foreign_owner(&mut warm, pid, Some(55), pid == 2);
            }
            assert!(busy);
            assert!(!foreign_owner(&mut warm, 2, Some(55), false));
            assert!(foreign_owner(&mut warm, 2, Some(56), false));
            assert!(foreign_owner(&mut warm, 3, Some(55), false));
            assert!(foreign_owner(&mut warm, 2, None, false));
        }
    }
    #[test]
    fn redirected_pcm_gap_is_distinct_from_silence_or_initial_wait() {
        assert!(!interrupted_pcm(true, true, Duration::from_millis(799)));
        assert!(interrupted_pcm(true, true, Duration::from_millis(800)));
        assert!(!interrupted_pcm(true, false, Duration::from_secs(1)));
        assert!(!interrupted_pcm(false, true, Duration::from_secs(1)));
    }
    #[test]
    fn short_redirected_gap_invalidates_once_without_reopening() {
        let stop = AtomicBool::new(false);
        let quit = AtomicBool::new(false);
        let epoch = AtomicU64::new(0);
        let (tx, rx) = mpsc::sync_channel(5);
        let mut polls = 0;
        let opens = std::cell::Cell::new(0);
        capture_loop(
            &stop,
            &quit,
            &epoch,
            tx,
            true,
            |_| {
                polls += 1;
                if polls == 2 {
                    thread::sleep(Duration::from_millis(810));
                }
                assert!(polls <= 4);
                false
            },
            || {
                opens.set(opens.get() + 1);
                Ok(0)
            },
            |idx| {
                *idx += 1;
                if *idx == 2 {
                    return Ok(None);
                }
                if *idx == 3 {
                    stop.store(true, Ordering::Release);
                }
                Ok(Some([*idx; FRAME]))
            },
        )
        .unwrap();
        assert_eq!(opens.get(), 1);
        assert_eq!(epoch.load(Ordering::Acquire), 1);
        assert!(matches!(rx.try_recv(), Ok((0, Some(_)))));
        assert_eq!(rx.try_recv().unwrap(), (1, None));
        assert!(matches!(rx.try_recv(), Ok((1, Some(_)))));
        assert!(rx.try_recv().is_err());
    }
    #[test]
    fn three_type_handoffs_invalidate_old_pcm_and_resume_with_a_new_device() {
        // Exercise the production handoff, capture and epoch checks together.
        // Only the owner observations and the source of PCM are synthetic.
        struct FakeMic<'a>(&'a AtomicBool, i16);
        impl Drop for FakeMic<'_> {
            fn drop(&mut self) {
                assert!(self.0.swap(false, Ordering::AcqRel));
            }
        }
        let stop = AtomicBool::new(false);
        let quit = AtomicBool::new(false);
        let epoch = AtomicU64::new(0);
        let held = AtomicBool::new(false);
        let (control, polls) = mpsc::channel::<bool>();
        let (tx, rx) = mpsc::sync_channel(4);
        let deadline = Duration::from_secs(1);
        thread::scope(|scope| {
            let (stop, quit, epoch, held) = (&stop, &quit, &epoch, &held);
            let worker = scope.spawn(move || {
                let mut handoff = Handoff::default();
                capture_loop(
                    stop,
                    quit,
                    epoch,
                    tx,
                    true,
                    |now| {
                        let recording = polls.recv_timeout(Duration::from_secs(2)).unwrap();
                        handoff.observe(Some(recording), now);
                        handoff.paused(now, false)
                    },
                    || {
                        assert!(!held.swap(true, Ordering::AcqRel), "two active capture handles");
                        Ok(FakeMic(held, epoch.load(Ordering::Acquire) as i16 + 1))
                    },
                    |mic| Ok(Some([mic.1; FRAME])),
                )
            });
            control.send(false).unwrap();
            let (first, pcm) = rx.recv_timeout(deadline).unwrap();
            assert_eq!((first, pcm.unwrap().1[0]), (0, 1));
            for turn in 1..=3u64 {
                // An unread frame is already in the channel when Type starts.
                control.send(false).unwrap();
                control.send(true).unwrap();
                let (stale, data) = rx.recv_timeout(deadline).unwrap();
                assert_eq!(stale, turn - 1);
                assert_eq!(rx.recv_timeout(deadline).unwrap(), (turn, None));
                assert!(!held.load(Ordering::Acquire));
                assert_eq!(epoch.load(Ordering::Acquire), turn);
                super::super::forward_event(stale, "stale".into(), data.unwrap().0, epoch, stop, &mut |_, _| {
                    panic!("old command crossed handoff")
                });
                // One active poll and two clean ones at the Type polling cadence.
                control.send(true).unwrap();
                let released = Instant::now();
                control.send(false).unwrap();
                assert!(matches!(
                    rx.recv_timeout(Duration::from_millis(45)),
                    Err(mpsc::RecvTimeoutError::Timeout)
                ));
                assert!(!held.load(Ordering::Acquire));
                control.send(false).unwrap();
                let (lease, data) = rx.recv_timeout(deadline).unwrap();
                let (at, frame) = data.unwrap();
                assert_eq!((lease, frame[0]), (turn, turn as i16 + 1));
                assert!(at.duration_since(released) < deadline);
            }
            stop.store(true, Ordering::Release);
            // Wake the synthetic blocking poll if it was already waiting.
            let _ = control.send(false);
            worker.join().unwrap().unwrap();
            assert!(!held.load(Ordering::Acquire), "device held after stop");
            assert!(matches!(rx.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
        });
    }

    #[test]
    fn rdp_disconnect_waits_for_positive_reconnect() {
        let mut state = Connection::default();
        let start = Instant::now();
        assert!(!state.suspended(start, || Some(true)));
        assert!(!state.suspended(start + Duration::from_millis(10), || panic!("excess WTS polling")));
        assert!(state.suspended(start + Duration::from_millis(250), || Some(false)));
        assert!(state.suspended(start + Duration::from_secs(8), || None));
        assert!(!state.suspended(start + Duration::from_millis(8100), || Some(true)));
    }
    #[test]
    fn delayed_redirected_device_can_recover_but_missing_microphone_fails() {
        assert!(exhausted(false, 3, false, Duration::from_millis(750)));
        assert!(!exhausted(false, 32, true, Duration::from_secs(8)));
        assert!(exhausted(false, 48, true, Duration::from_secs(12)));
    }
    #[test]
    fn rdp_retries_until_cancelled_even_before_first_frame() {
        for recovering in [true, false] {
            assert!(!exhausted(true, u32::MAX, recovering, Duration::from_secs(3600)));
        }
    }
    #[test]
    fn cancelled_open_drops_device_before_reading() {
        let stop = AtomicBool::new(false);
        let quit = AtomicBool::new(false);
        let epoch = AtomicU64::new(0);
        let (tx, rx) = mpsc::sync_channel(2);
        let (lease, released) = mpsc::channel::<()>();
        capture_loop(
            &stop,
            &quit,
            &epoch,
            tx,
            true,
            |_| false,
            || {
                stop.store(true, Ordering::Release);
                Ok(lease.clone())
            },
            |_| panic!("cannot consume PCM after stop"),
        )
        .unwrap();
        drop(lease);
        assert!(matches!(released.try_recv(), Err(mpsc::TryRecvError::Disconnected)));
        assert!(rx.try_recv().is_err());
    }
    #[test]
    fn decoder_overload_resumes_without_delivering_stale_audio() {
        let stop = AtomicBool::new(false);
        let quit = AtomicBool::new(false);
        let epoch = AtomicU64::new(0);
        let (tx, rx) = mpsc::sync_channel(2);
        for _ in 0..2 {
            tx.try_send((0, Some((Instant::now(), [0i16; FRAME])))).unwrap();
        }
        let mut polls = 0;
        capture_loop(
            &stop,
            &quit,
            &epoch,
            tx,
            false,
            |_| {
                polls += 1;
                if polls == 2 {
                    assert_eq!(epoch.load(Ordering::Acquire), 1);
                    assert_eq!(rx.try_recv().unwrap().0, 0);
                    assert_eq!(rx.try_recv().unwrap().0, 0);
                }
                assert!(polls <= 3 + super::super::END_FRAMES);
                false
            },
            || Ok(0u32),
            |n| {
                *n += 1;
                if *n <= 3 {
                    return Ok(Some([800i16; FRAME]));
                }
                if *n == 3 + super::super::END_FRAMES {
                    stop.store(true, Ordering::Release);
                }
                Ok(Some([1i16; FRAME]))
            },
        )
        .unwrap();
        assert_eq!(rx.try_recv().unwrap(), (1, None));
        let (id, frame) = rx.try_recv().unwrap();
        assert_eq!(id, 1);
        assert_eq!(frame.unwrap().1[0], 1);
    }
    #[test]
    fn held_stop_chord_does_not_schedule_another_launch() {
        let mut state = Handoff::default();
        let start = Instant::now();
        state.observe(Some(true), start);
        assert!(state.paused(start, true));
        for ms in [45, 90] {
            state.observe(Some(false), start);
            assert!(state.paused(start + Duration::from_millis(ms), true));
        }
        assert!(!state.paused(start + Duration::from_millis(100), false));
        assert!(state.paused(start + Duration::from_millis(110), true));
        assert!(state.paused(start + Duration::from_millis(120), false));
    }
    #[test]
    fn shortcut_before_capture_keeps_grace_period() {
        let mut state = Handoff::default();
        let start = Instant::now();
        assert!(state.paused(start, true));
        state.observe(Some(false), start);
        assert!(state.paused(start + Duration::from_millis(179), false));
        assert!(state.paused(start + Duration::from_millis(180), false));
        state.observe(Some(false), start + Duration::from_millis(179));
        assert!(state.paused(start + Duration::from_millis(201), false));
        state.observe(Some(false), start + Duration::from_millis(218));
        assert!(!state.paused(start + Duration::from_millis(219), false));
    }

    #[test]
    fn startup_waits_for_a_real_poll_or_a_bounded_timeout() {
        let start = Instant::now();
        let mut state = Handoff::starting(start);
        assert!(state.paused(start, false));
        state.observe(None, start);
        assert!(state.paused(start + Duration::from_millis(200), false));
        assert!(!state.paused(start + Duration::from_millis(451), false));
        let mut state = Handoff::starting(start);
        state.observe(Some(false), start);
        assert!(!state.paused(start, false));
        let mut state = Handoff::starting(start);
        state.observe(Some(true), start);
        assert!(state.paused(start + Duration::from_secs(1), false));
    }

    #[test]
    fn late_type_observation_prevents_transient_reopen() {
        let start = Instant::now();
        let mut state = Handoff::default();
        assert!(state.paused(start, true));
        assert!(state.paused(start + Duration::from_millis(199), false));
        state.observe(Some(true), start + Duration::from_millis(205));
        assert!(state.paused(start + Duration::from_millis(700), false));
        state.observe(Some(false), start + Duration::from_millis(760));
        assert!(state.paused(start + Duration::from_millis(761), false));
        state.observe(Some(false), start + Duration::from_millis(840));
        assert!(!state.paused(start + Duration::from_millis(841), false));
    }
    #[test]
    fn known_capture_requires_two_clean_polls() {
        let mut state = Handoff::default();
        let start = Instant::now();
        assert!(state.paused(start, true));
        state.observe(Some(true), start);
        for sample in [Some(false), None, Some(false), Some(true), Some(false)] {
            state.observe(sample, start);
            assert!(state.paused(start, false));
        }
        state.observe(Some(false), start);
        assert!(!state.paused(start + Duration::from_millis(90), false));
    }
    #[test]
    fn handoff_survives_full_frame_queue() {
        let stop = AtomicBool::new(false);
        let quit = AtomicBool::new(false);
        let epoch = AtomicU64::new(0);
        let (tx, rx) = mpsc::sync_channel(1);
        tx.try_send((0, Some((Instant::now(), [0i16; FRAME])))).unwrap();
        let mut polls = 0;
        capture_loop(
            &stop,
            &quit,
            &epoch,
            tx,
            false,
            |_| {
                polls += 1;
                if polls == 2 {
                    assert_eq!(rx.try_recv().unwrap().0, 0);
                    stop.store(true, Ordering::Release);
                }
                true
            },
            || panic!("must not capture while yielding"),
            |_: &mut ()| unreachable!(),
        )
        .unwrap();
        assert_eq!(rx.try_recv().unwrap(), (1, None));
        assert_eq!(epoch.load(Ordering::Acquire), 1);
    }
    #[test]
    fn stop_while_other_capture_active() {
        let stop = AtomicBool::new(false);
        let quit = AtomicBool::new(false);
        let epoch = AtomicU64::new(0);
        let (tx, rx) = mpsc::sync_channel(2);
        thread::scope(|scope| {
            let reader = scope.spawn(|| {
                capture_loop(
                    &stop,
                    &quit,
                    &epoch,
                    tx,
                    false,
                    |_| true,
                    || panic!("microphone must never open while paused"),
                    |_: &mut ()| unreachable!(),
                )
            });
            let paused = rx.recv_timeout(Duration::from_secs(1));
            let start = Instant::now();
            stop.store(true, Ordering::Release);
            reader.join().unwrap().unwrap();
            assert_eq!(paused.unwrap(), (1, None));
            assert!(start.elapsed() < Duration::from_millis(200));
            assert!(rx.try_recv().is_err());
        });
    }
}

// Explicit opt-in hardware test. No recording, recognizer, network or desktop actions.
// The second process is a generic WinMM client, not a simulation of a Type shortcut.
#[cfg(test)]
mod device_test {
    use super::*;
    use std::time::{SystemTime, UNIX_EPOCH};
    fn ms() -> u128 {
        SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_millis()
    }
    #[test]
    #[ignore = "requires an explicitly requested microphone test"]
    fn microphone_handoff() {
        const PEER: &str = "WINDIVE_AUDIO_TEST_PEER";
        if std::env::var_os(PEER).is_some() {
            let mut capture = Capture::open().expect("second audio client");
            let began = Instant::now();
            let mut frames = 0;
            while began.elapsed() < Duration::from_millis(850) {
                if capture.next().unwrap().is_some() {
                    frames += 1;
                }
                thread::sleep(Duration::from_millis(4));
            }
            drop(capture);
            println!(" RELEASED={} frames={}", ms(), frames);
            assert!(frames > 0);
            return;
        }
        let quit = AtomicBool::new(false);
        let stop = AtomicBool::new(false);
        let epoch = AtomicU64::new(0);
        let (tx, rx) = mpsc::sync_channel(50);
        struct Cancel<'a>(&'a AtomicBool);
        impl Drop for Cancel<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        thread::scope(|scope| {
            let started = Instant::now();
            let reader = scope.spawn(|| run(&stop, &quit, &epoch, tx, false));
            let guard = Cancel(&stop);
            let first = loop {
                let (generation, frame) = rx
                    .recv_timeout(Duration::from_secs(15).saturating_sub(started.elapsed()))
                    .expect("no redirected PCM");
                if frame.is_some() {
                    break generation;
                }
            };
            println!("first_pcm_ms={}", started.elapsed().as_millis());
            let mut current = first;
            for trial in 1..=3 {
                let child = std::process::Command::new(std::env::current_exe().unwrap())
                    .env(PEER, "1")
                    .args([
                        "--ignored",
                        "--exact",
                        "voice::capture::device_test::microphone_handoff",
                        "--nocapture",
                    ])
                    .stdout(std::process::Stdio::piped())
                    .spawn()
                    .unwrap();
                let begin = Instant::now();
                let mut pause = None;
                let mut resumed = None;
                while begin.elapsed() < Duration::from_secs(8) {
                    let Ok((n, pcm)) = rx.recv_timeout(Duration::from_millis(100)) else {
                        continue;
                    };
                    if n <= current {
                        continue;
                    }
                    if let Some((at, _)) = pcm {
                        if pause.is_some() {
                            resumed = Some((n, ms().saturating_sub(at.elapsed().as_millis())));
                            break;
                        }
                    } else {
                        pause = Some(begin.elapsed().as_millis());
                    }
                }
                let result = child.wait_with_output().unwrap();
                let info = String::from_utf8_lossy(&result.stdout);
                assert!(result.status.success(), "{info}");
                let released: u128 = info
                    .split(" RELEASED=")
                    .nth(1)
                    .unwrap()
                    .split_whitespace()
                    .next()
                    .unwrap()
                    .parse()
                    .unwrap();
                let (generation, at) = resumed.expect("no resume after competing client");
                current = generation;
                let delta = at as i128 - released as i128;
                println!("trial={trial} pause_ms={} resume_ms={delta}", pause.unwrap());
                assert!((-30..1000).contains(&delta), "early resume or >= 1 s");
            }
            drop(guard);
            reader.join().unwrap().unwrap();
        })
    }
}
