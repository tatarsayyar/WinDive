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
    if err.code().0 as u32 == 0x80070005 {
        return crate::i18n::bi("Enable microphone access for desktop apps in Windows (0x80070005).",
            "Разрешите доступ к микрофону для классических приложений Windows (0x80070005).").into();
    }
    format!(
        "Микрофон недоступен (WASAPI {what} 0x{:08x}). Проверьте доступ Windows и перенаправление звука RDP.",
        err.code().0 as u32
    )
}

fn take_string(s: windows::core::PWSTR) -> String {
    // Both GetId and PropVariantToStringAlloc transfer CoTaskMem ownership.
    unsafe {
        let value = s.to_string().unwrap_or_default();
        CoTaskMemFree(Some(s.0.cast()));
        value
    }
}

fn devices(en: &IMMDeviceEnumerator) -> Vec<(String, IMMDevice)> {
    unsafe {
        let Ok(list) = en.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE) else { return Vec::new() };
        (0..list.GetCount().unwrap_or_default()).filter_map(|i| {
            let dev = list.Item(i).ok()?;
            let id = take_string(dev.GetId().ok()?);
            (!id.is_empty()).then_some((id,dev))
        }).collect()
    }
}

fn selected(en: &IMMDeviceEnumerator) -> windows::core::Result<IMMDevice> {
    let mic = crate::settings::audio().mic;
    if !mic.is_empty() {
        // Never redirect a selected, disconnected device to another microphone.
        return devices(en).into_iter().find(|(id,_)| *id == mic).map(|(_,dev)| dev)
            .ok_or_else(|| windows::core::Error::from_hresult(windows::core::HRESULT(0x80070490u32 as i32)));
    }
    unsafe { en.GetDefaultAudioEndpoint(eCapture,eCommunications).or_else(|_| en.GetDefaultAudioEndpoint(eCapture,eConsole)) }
}

// UI thread already owns an OleInitialize guard. Never open an input stream for a menu.
pub(crate) fn microphones() -> Vec<(String, String)> {
    use windows::Win32::System::Com::StructuredStorage::{PropVariantToStringAlloc, PropVariantClear};
    let key = windows::Win32::Foundation::PROPERTYKEY {
        fmtid: windows::core::GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0), pid: 14,
    };
    unsafe {
        let Ok(en) = CoCreateInstance(&MMDeviceEnumerator,None,CLSCTX_ALL) else { return Vec::new() };
        devices(&en).into_iter().enumerate().map(|(i,(id,dev))| {
            let title = dev.OpenPropertyStore(STGM_READ).and_then(|store| store.GetValue(&key)).ok()
                .and_then(|mut value| {
                    let label = PropVariantToStringAlloc(&value).ok().map(take_string);
                    let _ = PropVariantClear(&mut value);
                    label
                }).filter(|s| !s.is_empty()).unwrap_or_else(|| format!("Mic {}", i+1));
            (id,title)
        }).collect()
    }
}

// Read-only endpoint discovery at session start. No audio stream or device lease.
pub(super) fn check_input() -> Result<(), String> {
    let _com = ComGuard::enter_mta()?;
    // SAFETY: all COM handles die before the guard on the same worker.
    unsafe {
        let devices: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|e| wasapi_err("enum", e))?;
        selected(&devices)
            .map(|_| ())
            .map_err(|e| format!("{} (0x{:08x})", crate::i18n::bi(
                "No microphone. Select a Windows input or enable RDP audio recording.",
                "Нет микрофона. Выберите устройство ввода в Windows или включите запись звука в RDP.",
            ), e.code().0 as u32))
    }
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
            let device = selected(&enumerator)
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

pub(crate) fn session_rdp() -> bool {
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
// Check process lifetime around the path and session queries on
// every observation; neither an executable basename nor a cached PID suffices.
fn system_mstsc() -> Option<String> {
    use windows::Win32::System::SystemInformation::GetSystemDirectoryW;
    let mut buf = [0u16; 1024];
    // Get the trusted native system directory, independent of PATH and SystemRoot.
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    if n == 0 || n >= buf.len() {
        return None;
    }
    Some(format!(r"{}\mstsc.exe", String::from_utf16(&buf[..n]).ok()?))
}

fn verified_recorder(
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
struct Monitor {
    devices: IMMDeviceEnumerator,
    managers: Vec<IAudioSessionManager2>,
    managers_at: Option<Instant>,
    own: u32,
    expected_rdp: Option<String>,
    rdp_shared: bool,
    inventory_complete: bool,
    warm_hosts: std::collections::HashMap<u32, u64>,
    initial: Option<Instant>,
    _com: ComGuard,
}
impl Monitor {
    fn new(started: Instant) -> Option<Self> {
        let com = ComGuard::enter_mta().ok()?;
        // SAFETY: dedicated watcher thread owns the COM apartment and cached session managers.
        unsafe {
            Some(Self {
                devices: CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).ok()?,
                managers: Vec::new(),
                managers_at: None,
                own: session(std::process::id())?,
                expected_rdp: (!session_rdp()).then(system_mstsc).flatten(),
                rdp_shared: false,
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
            // A complete empty inventory is valid for offline WAV replay.
            // Live capture independently requires a Windows input endpoint.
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
        !self.managers.is_empty() || self.inventory_complete
    }
    fn busy(&mut self) -> Option<bool> {
        let stale = self.managers_at.is_none_or(|t| t.elapsed() >= Duration::from_secs(2));
        if (self.managers.is_empty() || stale) && !self.refresh_managers() {
            super::super::dictation::observe(false);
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
        let mut rdp_shared = false;
        let mut complete = self.inventory_complete;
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
                                // Never short-circuit the initial scan on another owner.
                                use crate::platform::win::probe::{image_path, start_time};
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
                                complete &= path.is_some()
                                    && created.is_some()
                                    && created == after
                                    && observed_owner == Some(self.own);
                                // A local RDP client can already be forwarding this input.
                                // Keep scanning: another capture owner must still pause us.
                                let rdp = verified_recorder(
                                    self.expected_rdp.as_deref(),
                                    path.as_deref(),
                                    self.own,
                                    observed_owner,
                                    created,
                                    after,
                                );
                                rdp_shared |= rdp;
                                busy |= !rdp;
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
        if rdp_shared != self.rdp_shared {
            self.rdp_shared = rdp_shared;
            super::super::health(format_args!("rdp_shared={}", u8::from(rdp_shared)));
        }
        super::super::dictation::observe(complete && !unknown && !busy);
        if busy { Some(true) } else { (!unknown).then_some(false) }
    }
}
// Exercise the same ownership checks during real-time WAV replay. The observer
// enumerates active sessions, never creates a capture client or acquires PCM.
pub(super) fn track_owners(done: &std::sync::atomic::AtomicBool) {
    let Some(mut monitor) = Monitor::new(Instant::now()) else {
        return;
    };
    while !done.load(std::sync::atomic::Ordering::Acquire) {
        let _ = monitor.busy();
        std::thread::sleep(Duration::from_millis(55));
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
// Once recording has actually started, require two clean polls before reclaiming
// the microphone. An inconclusive poll cannot release a known recording client.
#[derive(Default)]
struct Handoff {
    launching_until: Option<Instant>,
    recording: bool,
    idle_once: bool,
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
    fn paused(&mut self, now: Instant) -> bool {
        // If the endpoint inventory is unavailable, do not deadlock startup.
        // A confirmed recorder still requires two distinct clean observations.
        if self
            .launching_until
            .is_some_and(|until| now.saturating_duration_since(until) >= Duration::from_millis(450))
        {
            self.launching_until = None;
        }
        self.recording || self.launching_until.is_some()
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
) -> Result<(), String> {
    run_draining(stop, quit, epoch, send, &Arc::new(()))
}

fn outstanding(delivery: &Arc<()>, stop: &AtomicBool, elapsed: Duration) -> bool {
    Arc::strong_count(delivery) > 1 && !stop.load(Ordering::Acquire) && elapsed < Duration::from_secs(12)
}

#[test]
fn last_phrase_retains_only_the_audio_watcher_until_dispatch_or_cancel() {
    let ticket = Arc::new(());
    let stop = AtomicBool::new(false);
    let queued = ticket.clone();
    assert!(outstanding(&ticket, &stop, Duration::from_millis(1266)));
    assert!(!outstanding(&ticket, &stop, Duration::from_secs(12)));
    stop.store(true, Ordering::Release);
    assert!(!outstanding(&ticket, &stop, Duration::ZERO));
    stop.store(false, Ordering::Release);
    drop(queued);
    assert!(!outstanding(&ticket, &stop, Duration::ZERO));
}

pub(super) fn run_draining(
    stop: &AtomicBool,
    quit: &AtomicBool,
    epoch: &AtomicU64,
    send: mpsc::SyncSender<(u64, Option<(Instant, Samples)>)>,
    delivery: &Arc<()>,
) -> Result<(), String> {
    let started = Instant::now();
    // Publish the sequence and observation together. A single idle observation
    // must not count twice when reclaiming the microphone.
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
            let mut monitor = Monitor::new(started);

            while !stop.load(Ordering::Acquire) && !w_done.load(Ordering::Acquire) {
                if monitor.is_none() {
                    monitor = Monitor::new(started);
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
                // Leave room for AudioSrv jitter without extending the 350 ms lease.
                let cadence = if fast { 75 } else { 100 };
                let deadline = Instant::now() + Duration::from_millis(cadence);
                while Instant::now() < deadline
                    && (fast || !w_fast.load(Ordering::Acquire))
                    && !stop.load(Ordering::Acquire)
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
                let paused = handoff.paused(now);
                watch_fast.store(paused, Ordering::Release);
                paused
            },
            Capture::open,
            Capture::next,
        );
        // capture_loop already closed the microphone. Keep observing other
        // recorders until the editor consumes the last phrase. Do NOT extend
        // the 350 ms freshness check or freeze the last "idle" observation.
        let closed = Instant::now();
        while res.is_ok() && outstanding(delivery, stop, closed.elapsed()) {
            thread::sleep(Duration::from_millis(8));
        }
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
                Err(e) if e.contains("0x80070005") || exhausted(remote, restarts, recovering, retry_since.elapsed()) => return Err(e),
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
                crate::overlay::microphone(&frame);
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
