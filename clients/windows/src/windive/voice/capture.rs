//! Shared-mode event-driven WASAPI input with decoupled session monitoring.
//! Eliminates WinMM handle leaks, concurrent AUDIO_INPUT DVC storms, and
//! synchronous COM stalls on the audio thread over RDP.
use super::{AtomicBool, AtomicU64, FRAME, LiveAudio, Ordering, RATE, mpsc, thread};
use std::{
    collections::{HashMap, VecDeque},
    os::windows::io::{AsRawHandle, FromRawHandle, OwnedHandle},
    sync::Arc,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, RPC_E_CHANGED_MODE},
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
    Convert(PcmFormat),
}

#[derive(Clone, Copy)]
struct PcmFormat {
    channels: usize,
    rate: u32,
    bits: u16,
    float: bool,
}

struct Capture {
    // The PCM thread releases service, client and event in order, before leaving COM.
    reader: IAudioCaptureClient,
    client: IAudioClient,
    event: OwnedHandle,
    format: MixFormat,
    pending: VecDeque<i16>,
    resample_acc: Vec<i16>,
    _com: ComGuard,
}

fn wasapi_err(what: &str, err: windows::core::Error) -> String {
    if err.code().0 as u32 == 0x80070005 {
        return crate::i18n::bi(
            "Enable microphone access for desktop apps in Windows (0x80070005).",
            "Разрешите доступ к микрофону для классических приложений Windows (0x80070005).",
        )
        .into();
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

// The caller owns a COM apartment for the lifetime of the enumerator.
fn enumerator() -> windows::core::Result<IMMDeviceEnumerator> {
    unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) }
}

fn active_endpoints(
    en: &IMMDeviceEnumerator,
) -> windows::core::Result<impl ExactSizeIterator<Item = windows::core::Result<IMMDevice>>> {
    // SAFETY: the collection is retained by the iterator on the same apartment.
    unsafe {
        let list = en.EnumAudioEndpoints(eCapture, DEVICE_STATE_ACTIVE)?;
        Ok((0..list.GetCount()?).map(move |i| list.Item(i)))
    }
}

fn identified_endpoints(en: &IMMDeviceEnumerator) -> impl Iterator<Item = (String, IMMDevice)> {
    active_endpoints(en).into_iter().flatten().filter_map(|item| {
        let dev = item.ok()?;
        let id = take_string(unsafe { dev.GetId() }.ok()?);
        (!id.is_empty()).then_some((id, dev))
    })
}

fn selected(en: &IMMDeviceEnumerator) -> windows::core::Result<IMMDevice> {
    let mic = crate::settings::audio().mic;
    if !mic.is_empty() {
        // Never redirect a selected, disconnected device to another microphone.
        return identified_endpoints(en)
            .find_map(|(id, dev)| (id == mic).then_some(dev))
            .ok_or_else(|| windows::core::Error::from_hresult(windows::core::HRESULT(0x80070490u32 as i32)));
    }
    unsafe {
        en.GetDefaultAudioEndpoint(eCapture, eCommunications)
            .or_else(|_| en.GetDefaultAudioEndpoint(eCapture, eConsole))
    }
}

// UI thread already owns an OleInitialize guard. Never open an input stream for a menu.
pub(crate) fn microphones() -> Vec<(String, String)> {
    use windows::Win32::System::Com::StructuredStorage::{PropVariantClear, PropVariantToStringAlloc};
    let key = windows::Win32::Foundation::PROPERTYKEY {
        fmtid: windows::core::GUID::from_u128(0xa45c254e_df1c_4efd_8020_67d146a850e0),
        pid: 14,
    };
    let Ok(en) = enumerator() else { return Vec::new() };
    identified_endpoints(&en)
        .enumerate()
        .map(|(i, (id, dev))| unsafe {
            let title = dev
                .OpenPropertyStore(STGM_READ)
                .and_then(|store| store.GetValue(&key))
                .ok()
                .and_then(|mut value| {
                    let label = PropVariantToStringAlloc(&value).ok().map(take_string);
                    let _ = PropVariantClear(&mut value);
                    label
                })
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| format!("Mic {}", i + 1));
            (id, title)
        })
        .collect()
}

// Read-only endpoint discovery at session start. No audio stream or device lease.
pub(super) fn check_input() -> Result<(), String> {
    let _com = ComGuard::enter_mta()?;
    let en = enumerator().map_err(|e| wasapi_err("enum", e))?;
    selected(&en).map(|_| ()).map_err(|e| {
        let message = crate::i18n::bi(
            "No microphone. Select a Windows input or enable RDP audio recording.",
            "Нет микрофона. Выберите устройство ввода в Windows или включите запись звука в RDP.",
        );
        format!("{message} (0x{:08x})", e.code().0 as u32)
    })
}

// SAFETY: fmt is null or points to a WASAPI mix format allocation, including any extension.
unsafe fn parse_mix_format(fmt: *const WAVEFORMATEX) -> Option<MixFormat> {
    if fmt.is_null() {
        return None;
    }
    let base = unsafe { fmt.read_unaligned() };
    let (channels, rate, bits) = (base.nChannels as usize, base.nSamplesPerSec, base.wBitsPerSample);
    if channels == 0 || rate == 0 || !matches!(bits, 16 | 32) {
        return None;
    }
    const WAVE_FORMAT_IEEE_FLOAT: u32 = 3;
    const WAVE_FORMAT_EXTENSIBLE: u16 = 0xfffe;
    let tag = match base.wFormatTag {
        WAVE_FORMAT_EXTENSIBLE if base.cbSize >= 22 => unsafe {
            fmt.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned().SubFormat.data1
        },
        tag => u32::from(tag),
    };
    let float = match tag {
        WAVE_FORMAT_PCM => false,
        WAVE_FORMAT_IEEE_FLOAT => true,
        _ => return None,
    };
    Some(if !float && bits == 16 && channels == 1 && rate == RATE {
        MixFormat::DirectPcm16Mono24k
    } else {
        MixFormat::Convert(PcmFormat {
            channels,
            rate,
            bits,
            float,
        })
    })
}

impl PcmFormat {
    fn sample_bytes(self) -> usize {
        (self.bits / 8) as usize
    }

    fn frame_bytes(self) -> usize {
        self.channels * self.sample_bytes()
    }
}

fn resampled_len(frames: usize, rate: u32) -> usize {
    ((frames as u64 * RATE as u64) / rate as u64).max(1) as usize
}

fn convert_to_24k_mono(raw: &[u8], frames: usize, format: PcmFormat, scratch: &mut Vec<i16>, out: &mut VecDeque<i16>) {
    let frame_bytes = format.frame_bytes();
    let byte_len = frames.saturating_mul(frame_bytes);
    if frames == 0 || frame_bytes == 0 || raw.len() < byte_len {
        return;
    }
    scratch.clear();
    scratch.reserve(frames);
    let sample_bytes = format.sample_bytes();
    for frame in raw[..byte_len].chunks_exact(frame_bytes) {
        let mut sum = 0.0f32;
        for bytes in frame.chunks_exact(sample_bytes) {
            sum += match (format.bits, format.float) {
                (32, true) => f32::from_le_bytes(bytes.try_into().unwrap()),
                (32, false) => i32::from_le_bytes(bytes.try_into().unwrap()) as f32 / 2_147_483_648.0,
                _ => i16::from_le_bytes(bytes.try_into().unwrap()) as f32 / 32768.0,
            };
        }
        let mono = (sum / format.channels as f32).clamp(-1.0, 1.0);
        scratch.push((mono * 32767.0).round() as i16);
    }
    if format.rate == RATE {
        out.extend(scratch.iter().copied());
        return;
    }
    let step = format.rate as f64 / RATE as f64;
    let end = scratch.len() - 1;
    for i in 0..resampled_len(frames, format.rate) {
        let pos = i as f64 * step;
        let idx = (pos as usize).min(end);
        let next = (idx + 1).min(end);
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
            let en = enumerator().map_err(|e| wasapi_err("enum", e))?;
            let device = selected(&en).map_err(|e| wasapi_err("endpoint", e))?;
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

            let initialize = |client: &IAudioClient, flags, format| {
                client.Initialize(AUDCLNT_SHAREMODE_SHARED, flags, BUFFER_100NS, 0, format, None)
            };
            let format = if initialize(&client, AUTO_FLAGS, &target).is_ok() {
                MixFormat::DirectPcm16Mono24k
            } else {
                // A failed Initialize can leave the interface unusable for a retry.
                drop(client);
                client = device
                    .Activate(CLSCTX_ALL, None)
                    .map_err(|e| wasapi_err("reactivate", e))?;
                let mix_ptr = client.GetMixFormat().map_err(|e| wasapi_err("mixfmt", e))?;
                let result = parse_mix_format(mix_ptr)
                    .ok_or_else(|| windows::core::Error::from(AUDCLNT_E_UNSUPPORTED_FORMAT))
                    .and_then(|format| {
                        initialize(&client, AUDCLNT_STREAMFLAGS_EVENTCALLBACK, mix_ptr).map(|()| format)
                    });
                CoTaskMemFree(Some(mix_ptr.cast()));
                result.map_err(|e| wasapi_err("init", e))?
            };

            let handle = CreateEventW(None, false, false, None).map_err(|e| wasapi_err("event", e))?;
            let event = OwnedHandle::from_raw_handle(handle.0);
            client.SetEventHandle(handle).map_err(|e| wasapi_err("setevent", e))?;
            let reader = client.GetService().map_err(|e| wasapi_err("service", e))?;
            client.Start().map_err(|e| wasapi_err("start", e))?;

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
                if self.reader.GetNextPacketSize().map_err(|e| wasapi_err("packet", e))? == 0 {
                    break;
                }
                let mut data_ptr = std::ptr::null_mut();
                let mut frames = 0u32;
                let mut flags = 0u32;
                self.reader
                    .GetBuffer(&mut data_ptr, &mut frames, &mut flags, None, None)
                    .map_err(|e| wasapi_err("read", e))?;
                let n = frames as usize;
                if n > 0 {
                    let silent = (flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32) != 0 || data_ptr.is_null();
                    match self.format {
                        format if silent => {
                            let rate = match format {
                                MixFormat::DirectPcm16Mono24k => RATE,
                                MixFormat::Convert(pcm) => pcm.rate,
                            };
                            self.pending.extend(std::iter::repeat_n(0, resampled_len(n, rate)));
                        }
                        MixFormat::DirectPcm16Mono24k => {
                            let raw = std::slice::from_raw_parts(data_ptr, n * 2);
                            self.pending
                                .extend(raw.as_chunks::<2>().0.iter().copied().map(i16::from_le_bytes));
                        }
                        MixFormat::Convert(format) => {
                            let raw = std::slice::from_raw_parts(data_ptr, n * format.frame_bytes());
                            convert_to_24k_mono(raw, n, format, &mut self.resample_acc, &mut self.pending);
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
        if self.pending.len() < FRAME {
            // Wait briefly on our WASAPI buffer-ready event instead of blind polling.
            let _ = unsafe { WaitForSingleObject(HANDLE(self.event.as_raw_handle()), 12) };
            self.drain_packets()?;
        }
        Ok((self.pending.len() >= FRAME).then(|| std::array::from_fn(|_| self.pending.pop_front().unwrap())))
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        // SAFETY: stop the stream before releasing its interfaces and event.
        unsafe {
            let _ = self.client.Stop();
        }
    }
}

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

fn session_info<const N: usize>(info: i32) -> Option<[u8; N]> {
    const CURRENT_SESSION: u32 = u32::MAX;
    let mut data = std::ptr::null_mut();
    let mut bytes = 0;
    // SAFETY: query only our local session and copy only bytes reported by WTS.
    unsafe {
        if WTSQuerySessionInformationW(0, CURRENT_SESSION, info, &mut data, &mut bytes) == 0 || data.is_null() {
            return None;
        }
        let value = (bytes as usize >= N).then(|| data.cast::<[u8; N]>().read());
        WTSFreeMemory(data);
        value
    }
}

pub(crate) fn session_rdp() -> bool {
    use windows::Win32::UI::WindowsAndMessaging::{GetSystemMetrics, SM_REMOTESESSION};
    const CLIENT_PROTOCOL: i32 = 16;
    const RDP: u16 = 2;
    // Some graphics drivers do not report SM_REMOTESESSION for an RDP user.
    session_info(CLIENT_PROTOCOL).map(u16::from_ne_bytes) == Some(RDP)
        || unsafe { GetSystemMetrics(SM_REMOTESESSION) != 0 }
}

fn session_active() -> Option<bool> {
    const CONNECT_STATE: i32 = 8;
    const ACTIVE: i32 = 0;
    session_info(CONNECT_STATE).map(|state| i32::from_ne_bytes(state) == ACTIVE)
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

struct Monitor {
    devices: IMMDeviceEnumerator,
    managers: Vec<IAudioSessionManager2>,
    managers_at: Option<Instant>,
    own: u32,
    expected_rdp: Option<String>,
    rdp_shared: bool,
    inventory_complete: bool,
    warm_hosts: HashMap<u32, u64>,
    initial: Option<Instant>,
    _com: ComGuard,
}
impl Monitor {
    fn new(started: Instant) -> Option<Self> {
        let com = ComGuard::enter_mta().ok()?;
        Some(Self {
            devices: enumerator().ok()?,
            managers: Vec::new(),
            managers_at: None,
            own: session(std::process::id())?,
            expected_rdp: (!session_rdp()).then(system_mstsc).flatten(),
            rdp_shared: false,
            inventory_complete: false,
            warm_hosts: HashMap::new(),
            initial: Some(started),
            _com: com,
        })
    }
    fn refresh_managers(&mut self) -> bool {
        self.managers.clear();
        let Ok(endpoints) = active_endpoints(&self.devices) else {
            return false;
        };
        let count = endpoints.len();
        // SAFETY: read-only session manager activation on the watcher's apartment.
        self.managers
            .extend(endpoints.filter_map(|item| unsafe { item.ok()?.Activate(CLSCTX_ALL, None).ok() }));
        // A complete empty inventory is valid for offline WAV replay. Live input still needs an endpoint.
        self.inventory_complete = self.managers.len() == count;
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
                let mut scan = || {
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
                        let Some(owner) = session(id) else {
                            unknown = true;
                            continue;
                        };
                        if owner != self.own {
                            continue;
                        }
                        use crate::platform::win::probe::{image_path, start_time};
                        let created = start_time(id);
                        if !initial && self.warm_hosts.get(&id).is_some_and(|&t| created == Some(t)) {
                            continue;
                        }
                        let path = image_path(id);
                        if initial && let Some(identity) = created {
                            if path.as_deref().is_some_and(is_host) {
                                self.warm_hosts.entry(id).or_insert(identity);
                            }
                            if self.warm_hosts.get(&id) == Some(&identity) {
                                continue;
                            }
                        }
                        // Recheck lifetime and session after the path query; a reused PID isn't a match.
                        let (observed_owner, after) = (session(id), start_time(id));
                        let stable = created.is_some() && created == after && observed_owner == Some(self.own);
                        complete &= stable && path.is_some();
                        // A verified local RDP client may already be forwarding this input.
                        // Keep scanning; another capture owner must still pause us.
                        let rdp = stable
                            && created != Some(0)
                            && self
                                .expected_rdp
                                .as_deref()
                                .zip(path.as_deref())
                                .is_some_and(|(expected, actual)| expected.eq_ignore_ascii_case(actual));
                        rdp_shared |= rdp;
                        busy |= !rdp;
                    }
                    Some(())
                };
                failed_mgr |= scan().is_none();
            }
        }

        if failed_mgr {
            unknown = true;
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
// WAV replay uses the same read-only ownership monitor, without acquiring PCM.
#[cfg(any(feature = "desktop-lab", test))]
pub(super) fn track_owners(done: &AtomicBool) {
    let Some(mut monitor) = Monitor::new(Instant::now()) else {
        return;
    };
    while !done.load(Ordering::Acquire) {
        let _ = monitor.busy();
        thread::sleep(Duration::from_millis(55));
    }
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
const WATCH_IDLE: u64 = 0;
const WATCH_BUSY: u64 = 1;
const WATCH_UNKNOWN: u64 = 2;

pub(super) fn run(
    stop: &AtomicBool,
    quit: &AtomicBool,
    epoch: &AtomicU64,
    send: mpsc::SyncSender<LiveAudio>,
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
    send: mpsc::SyncSender<LiveAudio>,
    delivery: &Arc<()>,
) -> Result<(), String> {
    let started = Instant::now();
    // Publish the sequence and observation together. A single idle observation
    // must not count twice when reclaiming the microphone.
    let watch_sample = AtomicU64::new(WATCH_UNKNOWN);
    let watch_fast = AtomicBool::new(false);
    let watch_done = AtomicBool::new(false);
    let remote = session_rdp();

    // Run COM audio-session monitoring off the PCM capture thread so AudioSrv
    // latency can never starve WASAPI reads or stall RDP AUDIO_INPUT.
    thread::scope(|scope| {
        let watcher = scope.spawn(|| {
            let watching = || !stop.load(Ordering::Acquire) && !watch_done.load(Ordering::Acquire);
            let mut monitor = Monitor::new(started);
            while watching() {
                if monitor.is_none() {
                    monitor = Monitor::new(started);
                }
                // A monotonic poll timestamp is also a unique sequence number.
                // Reserve zero for "no observation yet".
                let stamp = (started.elapsed().as_micros() as u64 + 1) << 2;
                let sample = monitor.as_mut().and_then(Monitor::busy);
                watch_sample.store(stamp | sample.map_or(WATCH_UNKNOWN, u64::from), Ordering::Release);
                let fast = watch_fast.load(Ordering::Acquire);
                // Leave room for AudioSrv jitter without extending the 350 ms lease.
                let cadence = if fast { 75 } else { 100 };
                let deadline = Instant::now() + Duration::from_millis(cadence);
                while Instant::now() < deadline && (fast || !watch_fast.load(Ordering::Acquire)) && watching() {
                    thread::sleep(Duration::from_millis(15));
                }
            }
        });

        struct EndWatch<'a>(&'a AtomicBool);
        impl Drop for EndWatch<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
            }
        }
        let end_watch = EndWatch(&watch_done);

        let mut last_seq = 0u64;
        let mut connection = Connection::default();
        let mut handoff = Handoff::starting(started);
        let res = capture_loop(
            CaptureControl { stop, quit, epoch },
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
                    let obs = match sample & 3 {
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
        drop(end_watch);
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
    vad: super::AdaptiveVad,
    quiet: u32,
}
impl Tail {
    fn ended(&mut self, samples: &Samples) -> bool {
        use super::VoiceActivity;
        self.quiet = if self.vad.voiced(samples, true) {
            0
        } else {
            self.quiet + 1
        };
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

struct CaptureControl<'a> {
    stop: &'a AtomicBool,
    quit: &'a AtomicBool,
    epoch: &'a AtomicU64,
}
impl CaptureControl<'_> {
    fn cancelled(&self) -> bool {
        self.stop.load(Ordering::Acquire) || self.quit.load(Ordering::Acquire)
    }
}

#[derive(Default)]
struct Lease {
    generation: u64,
    paused: bool,
    pending_pause: bool,
    streaming: bool,
}
impl Lease {
    fn invalidate(&mut self, epoch: &AtomicU64) {
        self.generation = epoch.fetch_add(1, Ordering::AcqRel) + 1;
        self.streaming = false;
        self.paused = true;
        self.pending_pause = true;
    }

    // Retry on a full queue without blocking capture; return false only when the decoder disconnects.
    fn flush_pause(&mut self, send: &mpsc::SyncSender<LiveAudio>) -> bool {
        if self.pending_pause {
            match send.try_send((self.generation, None)) {
                Ok(()) => self.pending_pause = false,
                Err(mpsc::TrySendError::Full(_)) => {}
                Err(mpsc::TrySendError::Disconnected(_)) => return false,
            }
        }
        true
    }
}

fn capture_loop<T>(
    control: CaptureControl<'_>,
    send: mpsc::SyncSender<LiveAudio>,
    remote: bool,
    mut other_capture: impl FnMut(Instant) -> bool,
    open: impl Fn() -> Result<T, String>,
    next: impl Fn(&mut T) -> Result<Option<Samples>, String>,
) -> Result<(), String> {
    let mut lease = Lease::default();
    let mut resume = Instant::now();
    let mut mic: Option<T> = None;
    let mut last = resume;
    let mut restarts = 0u32;
    let mut tail: Option<Tail> = None;
    let mut recovering = false;
    let mut retry_since = resume;
    while !control.cancelled() {
        let now = Instant::now();
        let busy = other_capture(now);
        if busy && (!lease.paused || mic.is_some()) {
            lease.invalidate(control.epoch);
            mic = None;
            recovering = true;
            restarts = 0;
            resume = now;
        }
        if interrupted_pcm(remote, lease.streaming, last.elapsed()) {
            lease.invalidate(control.epoch);
        }
        if !lease.flush_pause(&send) {
            return Ok(());
        }

        if busy || (lease.pending_pause && mic.is_none()) || now < resume {
            thread::sleep(Duration::from_millis(10));
            continue;
        }
        if control.cancelled() {
            break;
        }
        if mic.is_none() {
            if restarts == 0 {
                retry_since = now;
            }
            lease.streaming = false;
            match open() {
                Ok(device) => {
                    if control.cancelled() {
                        drop(device);
                        break;
                    }
                    mic = Some(device);
                    last = Instant::now();
                }
                Err(e)
                    if e.contains("0x80070005") || exhausted(remote, restarts, recovering, retry_since.elapsed()) =>
                {
                    return Err(e);
                }
                Err(_) => {
                    if !lease.paused {
                        lease.invalidate(control.epoch);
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
                    if lease.pending_pause || !discard.ended(&frame) {
                        continue;
                    }
                    tail = None;
                }
                crate::overlay::microphone(&frame);
                match send.try_send((lease.generation, Some((last, frame)))) {
                    Ok(()) => {
                        lease.paused = false;
                        lease.streaming = true;
                        recovering = true;
                        restarts = 0;
                    }
                    Err(mpsc::TrySendError::Disconnected(_)) => return Ok(()),
                    Err(mpsc::TrySendError::Full(_)) => {
                        // Drop the interrupted utterance; drain PCM to a speech boundary before sending again.
                        lease.invalidate(control.epoch);
                        tail = Some(Tail::default());
                    }
                }
            }
            Ok(None) if last.elapsed() < Duration::from_secs(if remote { 6 } else { 3 }) => {
                thread::sleep(Duration::from_millis(2))
            }
            result => {
                lease.streaming = false;
                // Invalidate incomplete commands across an RDP interruption as when yielding the mic.
                if !lease.paused {
                    lease.invalidate(control.epoch);
                }

                if result.is_err() {
                    tail = Some(Tail::default());
                }
                mic = None;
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

#[test]
fn fallback_resamples_stereo_and_rejects_a_short_packet() {
    let format = PcmFormat {
        channels: 2,
        rate: RATE * 2,
        bits: 16,
        float: false,
    };
    let bytes = [16384i16, 16384, 0, 0, i16::MIN, i16::MIN, 0, 0].map(i16::to_le_bytes);
    let (mut scratch, mut out) = (Vec::new(), VecDeque::new());
    convert_to_24k_mono(bytes.as_flattened(), 5, format, &mut scratch, &mut out);
    assert!(out.is_empty());
    convert_to_24k_mono(bytes.as_flattened(), 4, format, &mut scratch, &mut out);
    assert_eq!(out.make_contiguous(), &[16384, -32767]);
}

#[test]
fn pause_retries_the_same_epoch_after_backpressure() {
    let epoch = AtomicU64::new(0);
    let mut lease = Lease::default();
    let (tx, rx) = mpsc::sync_channel(1);
    tx.try_send((0, Some((Instant::now(), [0; FRAME])))).unwrap();
    lease.invalidate(&epoch);
    assert!(lease.flush_pause(&tx) && lease.pending_pause);
    assert_eq!(epoch.load(Ordering::Acquire), 1);
    assert_eq!(rx.try_recv().unwrap().0, 0);
    assert!(lease.flush_pause(&tx) && !lease.pending_pause);
    assert_eq!(rx.try_recv().unwrap(), (1, None));
    assert!(lease.flush_pause(&tx));
    assert_eq!(rx.try_recv(), Err(mpsc::TryRecvError::Empty));
    drop(rx);
    lease.invalidate(&epoch);
    assert!(!lease.flush_pause(&tx));
}
