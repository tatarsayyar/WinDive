//! One explicit CLI request. No microphone fallback, no raw output to disk,
//! and no capture before the protected notification has finished appearing.
use std::{
    sync::atomic::{AtomicBool, Ordering},
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HWND, RECT, RPC_E_CHANGED_MODE},
        Graphics::{
            Dwm::{DWMWA_CLOAKED, DwmGetWindowAttribute},
            Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONULL, MONITORINFO, MonitorFromRect},
        },
        Media::Audio::*,
        System::Com::*,
        UI::{
            HiDpi::{
                DPI_AWARENESS_CONTEXT, DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, GetDpiForWindow,
                SetThreadDpiAwarenessContext,
            },
            Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

const LIMIT: usize = 160_000;
const HIDDEN: &str = "loopback_indicator_unavailable";
const CANCEL: &str = "loopback_cancelled";
const AUDIO: &str = "loopback_audio_unavailable";

fn cancelled(stop: &AtomicBool) -> bool {
    // SAFETY: only the physical state of Escape is queried.
    stop.load(Ordering::Acquire) || unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) } < 0
}
fn overlaps(a: RECT, b: RECT) -> bool {
    a.left < b.right && b.left < a.right && a.top < b.bottom && b.top < a.bottom
}
// Find only the capsule created by this process. Another WinDive instance
// (including a running tray installation) cannot provide permission.
fn own_capsule() -> Option<HWND> {
    // SAFETY: read-only enumeration; never read the caption of other apps.
    unsafe {
        let mut prev = None;
        for _ in 0..64 {
            let h = FindWindowExW(None, prev, w!("WinDive.ActionOverlay"), None).ok()?;
            let mut pid = 0;
            GetWindowThreadProcessId(h, Some(&mut pid));
            if pid == std::process::id() {
                return Some(h);
            }
            prev = Some(h);
        }
    }
    None
}
fn visible(h: HWND) -> bool {
    // SAFETY: all checked window/monitor handles are borrowed, no activation.
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(h, Some(&mut pid));
        if pid != std::process::id()
            || !IsWindowVisible(h).as_bool()
            || !crate::overlay::excluded(h)
            || GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOPMOST.0 == 0
        {
            return false;
        }
        let mut cloak = 0u32;
        let mut r = RECT::default();
        // Coach text is not drawn during early frames of the reveal. The
        // shorter localized message spans 372 DIPs when fully expanded.
        let dpi = GetDpiForWindow(h) as i32;
        if !(96..=384).contains(&dpi)
            || DwmGetWindowAttribute(h, DWMWA_CLOAKED, (&mut cloak as *mut u32).cast(), 4).is_err()
            || cloak != 0
            || GetWindowRect(h, &mut r).is_err()
            || r.right - r.left < 358 * dpi / 96
            || r.bottom - r.top < 60 * dpi / 96
        {
            return false;
        }
        let mon = MonitorFromRect(&r, MONITOR_DEFAULTTONULL);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(mon, &mut info).as_bool() {
            return false;
        }
        let m = info.rcMonitor;
        if r.left < m.left || r.right > m.right || r.top < m.top || r.bottom > m.bottom {
            return false;
        }
        // IsWindowVisible alone is true even underneath another topmost popup.
        let Ok(mut above) = GetTopWindow(None) else {
            return false;
        };
        for _ in 0..128 {
            if above == h {
                return true;
            }
            if IsWindowVisible(above).as_bool() && !IsIconic(above).as_bool() {
                let mut rect = RECT::default();
                if GetWindowRect(above, &mut rect).is_err() || overlaps(r, rect) {
                    return false;
                }
            }
            let Ok(next) = GetWindow(above, GW_HWNDNEXT) else {
                return false;
            };
            above = next;
        }
        false
    }
}

struct Notice {
    owner: isize,
    handle: HWND,
    frame: u64,
}
impl Drop for Notice {
    fn drop(&mut self) {
        crate::overlay::hide();
    }
}
impl Notice {
    fn show(stop: &AtomicBool) -> Result<Self, String> {
        let owner = crate::scene::window();
        if cancelled(stop) {
            return Err(CANCEL.into());
        }
        // Dedicated CLI process only. No status or transcription may replace
        // the warning. After the animation every new presentation cancels it.
        if owner == 0 || crate::overlay::presented() != 0 || own_capsule().is_some() {
            return Err(HIDDEN.into());
        }
        let mut notice = Self {
            owner,
            handle: HWND::default(),
            frame: 0,
        };
        crate::overlay::coach(
            owner,
            crate::i18n::bi(
                "Listening to system audio · Esc to stop",
                "Слушаю звук системы · Esc для остановки",
            ),
        );
        let start = Instant::now();
        let mut stable = start;
        while start.elapsed() < Duration::from_millis(1500) {
            if cancelled(stop) {
                return Err(CANCEL.into());
            }
            if crate::scene::window() != owner {
                return Err(HIDDEN.into());
            }
            let frame = crate::overlay::presented();
            if frame != notice.frame {
                stable = Instant::now();
                notice.frame = frame;
            }
            if frame != 0
                && start.elapsed() >= Duration::from_millis(300)
                && stable.elapsed() >= Duration::from_millis(170)
                && let Some(h) = own_capsule()
                && visible(h)
            {
                notice.handle = h;
                return Ok(notice);
            }
            thread::sleep(Duration::from_millis(10));
        }
        Err(HIDDEN.into())
    }
    fn check(&self, stop: &AtomicBool) -> Result<(), String> {
        if cancelled(stop) {
            return Err(CANCEL.into());
        }
        if self.owner != crate::scene::window() || crate::overlay::presented() != self.frame || !visible(self.handle) {
            return Err(HIDDEN.into());
        }
        Ok(())
    }
}

struct Mix {
    channels: usize,
    rate: u32,
    bytes: usize,
    float: bool,
    left: u32,
    sum: f64,
}
impl Mix {
    fn format(p: *const WAVEFORMATEX) -> Option<Self> {
        if p.is_null() {
            return None;
        }
        // SAFETY: the format and its cbSize extension are owned by GetMixFormat.
        let f = unsafe { p.read_unaligned() };
        let channels = f.nChannels as usize;
        let rate = f.nSamplesPerSec;
        let bits = f.wBitsPerSample;
        let bytes = bits as usize / 8;
        let tag = if f.wFormatTag == 0xfffe && f.cbSize >= 22 {
            // SAFETY: the standard extensible format has a 22-byte extension.
            let ext = unsafe { p.cast::<WAVEFORMATEXTENSIBLE>().read_unaligned() };
            let id = ext.SubFormat;
            if id.data2 != 0 || id.data3 != 16 || id.data4 != [128, 0, 0, 170, 0, 56, 155, 113] {
                return None;
            }
            id.data1
        } else {
            f.wFormatTag as u32
        };
        if !(1..=32).contains(&channels)
            || !(8000..=192000).contains(&rate)
            || bytes * channels != f.nBlockAlign as usize
            || !matches!((tag, bits), (1, 16 | 24 | 32) | (3, 32))
        {
            return None;
        }
        Some(Self {
            channels,
            rate,
            bytes,
            float: tag == 3,
            left: rate,
            sum: 0.,
        })
    }
    // Area resampling with fractional phase carried between WASAPI packets.
    fn push(&mut self, value: f64, out: &mut Vec<i16>) {
        let mut ticks = 16_000;
        while ticks > 0 && out.len() < LIMIT {
            let dt = self.left.min(ticks);
            self.sum += value * f64::from(dt);
            ticks -= dt;
            self.left -= dt;
            if self.left == 0 {
                out.push((self.sum / f64::from(self.rate)).round() as i16);
                self.left = self.rate;
                self.sum = 0.;
            }
        }
    }
    fn packet(&mut self, raw: &[u8], out: &mut Vec<i16>) {
        for frame in raw.chunks_exact(self.channels * self.bytes) {
            let mut sum = 0.;
            for ch in frame.chunks_exact(self.bytes) {
                sum += match ch {
                    [a, b] => f64::from(i16::from_le_bytes([*a, *b])),
                    [a, b, c] => f64::from(i32::from_le_bytes([0, *a, *b, *c])) / 65536.,
                    [a, b, c, d] if self.float => {
                        let s = f32::from_le_bytes([*a, *b, *c, *d]);
                        if s.is_finite() {
                            f64::from(s.clamp(-1., 1.)) * 32768.
                        } else {
                            0.
                        }
                    }
                    [a, b, c, d] => f64::from(i32::from_le_bytes([*a, *b, *c, *d])) / 65536.,
                    _ => return,
                };
            }
            self.push(sum / self.channels as f64, out);
        }
    }
}

struct Dpi(DPI_AWARENESS_CONTEXT);
impl Drop for Dpi {
    fn drop(&mut self) {
        unsafe {
            let _ = SetThreadDpiAwarenessContext(self.0);
        }
    }
}
struct Com(bool);
impl Drop for Com {
    fn drop(&mut self) {
        if self.0 {
            unsafe { CoUninitialize() }
        }
    }
}
struct Stream(IAudioClient);
impl Drop for Stream {
    fn drop(&mut self) {
        unsafe {
            let _ = self.0.Stop();
        }
    }
}

pub(super) fn listen(stop: &AtomicBool) -> Result<Vec<i16>, String> {
    if cancelled(stop) {
        return Err(CANCEL.into());
    }
    // SAFETY: COM objects and buffers stay on this thread. RAII closes the
    // stream before removing the notice, including on cancellation or errors.
    unsafe {
        // Compare physical client/monitor dimensions, including on scaled RDP.
        // Restore this caller's DPI context on every exit.
        let old = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        if old.0.is_null() {
            return Err(HIDDEN.into());
        }
        let _dpi = Dpi(old);
        let init = CoInitializeEx(None, COINIT_MULTITHREADED);
        if init.is_err() && init != RPC_E_CHANGED_MODE {
            return Err(AUDIO.into());
        }
        let _com = Com(init.is_ok());
        let devices: IMMDeviceEnumerator =
            CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL).map_err(|_| AUDIO)?;
        let device = devices.GetDefaultAudioEndpoint(eRender, eConsole).map_err(|_| AUDIO)?;
        let client: IAudioClient = device.Activate(CLSCTX_ALL, None).map_err(|_| AUDIO)?;
        let ptr = client.GetMixFormat().map_err(|_| AUDIO)?;
        let parsed = Mix::format(ptr);
        let initialized = parsed.as_ref().map(|_| {
            client.Initialize(
                AUDCLNT_SHAREMODE_SHARED,
                AUDCLNT_STREAMFLAGS_LOOPBACK,
                1_000_000,
                0,
                ptr,
                None,
            )
        });
        CoTaskMemFree(Some(ptr.cast()));
        initialized.ok_or(AUDIO)?.map_err(|_| AUDIO)?;
        let mut mix = parsed.ok_or(AUDIO)?;
        let max = client.GetBufferSize().map_err(|_| AUDIO)?;
        let reader: IAudioCaptureClient = client.GetService().map_err(|_| AUDIO)?;
        let mut out = Vec::with_capacity(LIMIT);
        let notice = Notice::show(stop)?;
        notice.check(stop)?;
        let start = Instant::now();
        client.Start().map_err(|_| AUDIO)?;
        let stream = Stream(client);
        let outcome = (|| -> Result<(), String> {
            while start.elapsed() < Duration::from_millis(9950) && out.len() < LIMIT {
                notice.check(stop)?;
                if reader.GetNextPacketSize().map_err(|_| AUDIO)? == 0 {
                    thread::sleep(Duration::from_millis(6));
                    continue;
                }
                let mut data = std::ptr::null_mut();
                let (mut n, mut flags) = (0, 0);
                reader
                    .GetBuffer(&mut data, &mut n, &mut flags, None, None)
                    .map_err(|_| AUDIO)?;
                let silent = flags & AUDCLNT_BUFFERFLAGS_SILENT.0 as u32 != 0;
                let invalid = n > max || n > mix.rate || !silent && data.is_null() && n > 0;
                if !invalid && n > 0 {
                    if silent {
                        for _ in 0..n {
                            mix.push(0., &mut out);
                        }
                    } else {
                        // The validated nBlockAlign bounds precisely this buffer.
                        mix.packet(
                            std::slice::from_raw_parts(data, n as usize * mix.channels * mix.bytes),
                            &mut out,
                        );
                    }
                }
                reader.ReleaseBuffer(n).map_err(|_| AUDIO)?;
                if invalid {
                    return Err(AUDIO.into());
                }
            }
            notice.check(stop)
        })();
        drop(stream);
        drop(reader);
        if let Err(e) = outcome {
            out.fill(0);
            return Err(e);
        }
        if out.is_empty() {
            return Err("loopback_no_samples".into());
        }
        Ok(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn stereo_downmix_preserves_time_across_packets() {
        let mut mix = Mix {
            channels: 2,
            rate: 44100,
            bytes: 2,
            float: false,
            left: 44100,
            sum: 0.,
        };
        let mut out = vec![];
        for _ in 0..441 {
            mix.packet(&[8, 0, 4, 0], &mut out);
        }
        assert_eq!(out, vec![6; 160]);
    }
    #[test]
    fn peak_float_packets_are_clipped_and_sample_count_is_bounded() {
        let mut mix = Mix {
            channels: 1,
            rate: 16000,
            bytes: 4,
            float: true,
            left: 16000,
            sum: 0.,
        };
        let mut out = vec![0; LIMIT - 2];
        for s in [2.0f32, -2.0, 1.0] {
            mix.packet(&s.to_le_bytes(), &mut out);
        }
        assert_eq!(&out[LIMIT - 2..], &[i16::MAX, i16::MIN]);
    }
    #[test]
    fn cancelled_before_com_or_indicator() {
        assert_eq!(listen(&AtomicBool::new(true)).unwrap_err(), CANCEL);
    }
}
