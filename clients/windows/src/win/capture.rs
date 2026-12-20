//! Windows.Graphics.Capture. Full screen (the default): one capture item for
//! the chosen monitor. Private mode (opt-in): one item per top-level window of
//! the bound app instance, composited on black; no window means no frame,
//! and a failed window capture means no frame (never a fallback to the
//! monitor). D3D11 staging readback, then JPEG through WIC.
//!
//! Capture sessions stay open between frames, so Windows keeps its yellow
//! capture border around what is being shared for the whole run: the
//! system's own live indicator, next to the client's disclosure line.

use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use freefall_client_core::backend::{Capture, Frame};
use freefall_client_core::privacy::{CapturePlan, TargetBinding, WindowInfo};
use freefall_client_core::protocol::DisplayInfo;
use windows::Graphics::Capture::{
    Direct3D11CaptureFrame, Direct3D11CaptureFramePool, GraphicsCaptureItem, GraphicsCaptureSession,
};
use windows::Graphics::DirectX::Direct3D11::IDirect3DDevice;
use windows::Graphics::DirectX::DirectXPixelFormat;
use windows::Graphics::SizeInt32;
use windows::Win32::Foundation::{HMODULE, LPARAM, RECT};
use windows::Win32::Graphics::Direct3D::{D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP};
use windows::Win32::Graphics::Direct3D11::{
    D3D11_CPU_ACCESS_READ, D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_MAP_READ, D3D11_MAPPED_SUBRESOURCE,
    D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING, D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext,
    ID3D11Multithread, ID3D11Texture2D,
};
use windows::Win32::Graphics::Dxgi::IDXGIDevice;
use windows::Win32::Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO};
use windows::Win32::System::WinRT::Direct3D11::{CreateDirect3D11DeviceFromDXGIDevice, IDirect3DDxgiInterfaceAccess};
use windows::Win32::System::WinRT::Graphics::Capture::IGraphicsCaptureItemInterop;
use windows::Win32::UI::WindowsAndMessaging::MONITORINFOF_PRIMARY;
use windows::core::{BOOL, Interface};

use super::jpeg::Jpeg;
use super::probe;
use crate::frame::{self, Bgra, Layer};
use crate::winlist;

const FORMAT: DirectXPixelFormat = DirectXPixelFormat::B8G8R8A8UIntNormalized;
const FIRST_FRAME_WAIT: Duration = Duration::from_secs(2);

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("capture: {what}: {e}")
}

struct D3d {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    winrt: IDirect3DDevice,
    /// Reused staging texture `(width, height, dxgi_format, texture)` so we
    /// avoid allocating and releasing an 8+ MB GPU surface on every frame.
    staging: RefCell<Option<(u32, u32, i32, ID3D11Texture2D)>>,
}

impl D3d {
    fn new() -> Result<D3d, String> {
        let mut device: Option<ID3D11Device> = None;
        let mut context: Option<ID3D11DeviceContext> = None;
        let mut last_err = None;
        for driver in [D3D_DRIVER_TYPE_HARDWARE, D3D_DRIVER_TYPE_WARP] {
            // SAFETY: out pointers are valid for the call.
            match unsafe {
                D3D11CreateDevice(
                    None,
                    driver,
                    HMODULE::default(),
                    D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                    None,
                    D3D11_SDK_VERSION,
                    Some(&mut device),
                    None,
                    Some(&mut context),
                )
            } {
                Ok(()) => {
                    last_err = None;
                    break;
                }
                Err(e) => {
                    device = None;
                    context = None;
                    last_err = Some(e);
                }
            }
        }
        if let Some(e) = last_err {
            return Err(err("D3D11 device")(e));
        }
        let device = device.ok_or("capture: no D3D11 device")?;
        let context = context.ok_or("capture: no D3D11 context")?;
        // The frame pools are free-threaded: Windows uses this device from its
        // capture thread while ours copies and maps on the immediate context.
        // The immediate context is not thread-safe on its own.
        let guard: ID3D11Multithread = context.cast().map_err(err("D3D11 multithread"))?;
        // SAFETY: a valid context; the call only sets a flag.
        let _ = unsafe { guard.SetMultithreadProtected(true) };
        let dxgi: IDXGIDevice = device.cast().map_err(err("DXGI device"))?;
        // SAFETY: a valid DXGI device.
        let winrt: IDirect3DDevice = unsafe { CreateDirect3D11DeviceFromDXGIDevice(&dxgi) }
            .and_then(|i| i.cast())
            .map_err(err("WinRT device"))?;
        Ok(D3d {
            device,
            context,
            winrt,
            staging: RefCell::new(None),
        })
    }

    fn device_removed(&self) -> bool {
        // SAFETY: read-only status query on a live D3D11 device.
        unsafe { self.device.GetDeviceRemovedReason().is_err() }
    }

    fn read(&self, texture: &ID3D11Texture2D, size: SizeInt32, previous: Option<Bgra>) -> Result<Bgra, String> {
        let mut desc = D3D11_TEXTURE2D_DESC::default();
        // SAFETY: valid out pointer; the staging texture is cached, copied,
        // mapped and unmapped on this thread, and read only while mapped.
        unsafe {
            texture.GetDesc(&mut desc);
            let mut slot = self.staging.borrow_mut();
            let reuse = slot
                .as_ref()
                .is_some_and(|(w, h, fmt, _)| *w == desc.Width && *h == desc.Height && *fmt == desc.Format.0);
            if !reuse {
                desc.Usage = D3D11_USAGE_STAGING;
                desc.BindFlags = 0;
                desc.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                desc.MiscFlags = 0;
                let mut staging: Option<ID3D11Texture2D> = None;
                self.device
                    .CreateTexture2D(&desc, None, Some(&mut staging))
                    .map_err(err("staging texture"))?;
                let staging = staging.ok_or("capture: no staging texture")?;
                *slot = Some((desc.Width, desc.Height, desc.Format.0, staging));
            }
            let staging = &slot.as_ref().unwrap().3;
            self.context.CopyResource(staging, texture);
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(staging, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .map_err(err("map"))?;
            let w = (size.Width.max(1) as u32).min(desc.Width);
            let h = (size.Height.max(1) as u32).min(desc.Height);
            let pitch = mapped.RowPitch as usize;
            let row = w as usize * 4;
            // D3D11 guarantees `pitch` bytes per row except the last, which
            // may end right after its pixels: never claim more than that.
            let img = if mapped.pData.is_null() || h == 0 || row == 0 || pitch < row {
                Err("capture: short texture readback".into())
            } else {
                let len = pitch * (h as usize - 1) + row;
                let bytes = std::slice::from_raw_parts(mapped.pData as *const u8, len);
                Bgra::repack(w, h, pitch, bytes, previous)
            };
            self.context.Unmap(staging, 0);
            img
        }
    }
}

struct FrameGuard(Direct3D11CaptureFrame);
impl Drop for FrameGuard {
    fn drop(&mut self) {
        let _ = self.0.Close();
    }
}

/// One open capture: an item (monitor or window), its frame pool and session,
/// and the last frame (Windows only sends a frame when something changed).
struct Stream {
    pool: Direct3D11CaptureFramePool,
    session: GraphicsCaptureSession,
    size: SizeInt32,
    last: Option<Arc<Bgra>>,
    generation: u64,
}

impl Stream {
    fn open(d3d: &D3d, item: GraphicsCaptureItem) -> Result<Stream, String> {
        let size = item.Size().map_err(err("item size"))?;
        let pool =
            Direct3D11CaptureFramePool::CreateFreeThreaded(&d3d.winrt, FORMAT, 2, size).map_err(err("frame pool"))?;
        let session = pool.CreateCaptureSession(&item).map_err(err("session"))?;
        // The free-threaded WGC worker can still be unwinding after Close
        // when the last COM apartment exits (GraphicsCapture.dll_unloaded).
        // Keep only the already loaded implementation mapped until process exit.
        static PIN: std::sync::Once = std::sync::Once::new();
        PIN.call_once(|| {
            use windows::Win32::System::LibraryLoader::{GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW};
            let mut module = windows::Win32::Foundation::HMODULE::default();
            // SAFETY: no path is loaded. PIN is process-wide, once, without owning a session.
            unsafe {
                let _ = GetModuleHandleExW(
                    GET_MODULE_HANDLE_EX_FLAG_PIN,
                    windows::core::w!("GraphicsCapture.dll"),
                    &mut module,
                );
            }
        });
        session.StartCapture().map_err(err("start"))?;
        Ok(Stream {
            pool,
            session,
            size,
            last: None,
            generation: 0,
        })
    }

    /// The newest frame: drain what Windows queued, keep the last, read it
    /// back. Waits for the first frame; later, an unchanged screen reuses the
    /// previous one without incrementing `generation`.
    fn latest(&mut self, d3d: &D3d) -> Result<(&Bgra, u64), String> {
        let deadline = Instant::now()
            + if self.last.is_none() {
                FIRST_FRAME_WAIT
            } else {
                Duration::ZERO
            };
        loop {
            let mut newest: Option<FrameGuard> = None;
            while let Ok(f) = self.pool.TryGetNextFrame() {
                newest = Some(FrameGuard(f));
            }
            if let Some(frame_guard) = newest {
                let content = frame_guard.0.ContentSize().map_err(err("content size"))?;
                if frame::has_pixels(content.Width, content.Height) {
                    let surface = frame_guard.0.Surface().map_err(err("surface"))?;
                    let access: IDirect3DDxgiInterfaceAccess = surface.cast().map_err(err("surface access"))?;
                    // SAFETY: the surface wraps a D3D11 texture on our device.
                    let texture: ID3D11Texture2D = unsafe { access.GetInterface() }.map_err(err("texture"))?;
                    // A planner or WIC job can still own the preceding generation.
                    // Only recycle the allocation if absolutely no other owner exists.
                    let previous = self.last.take().and_then(Arc::into_inner);
                    let img = d3d.read(&texture, content, previous);
                    drop(frame_guard);
                    if content.Width != self.size.Width || content.Height != self.size.Height {
                        // The window or monitor changed size: new buffers for the next frames.
                        self.pool
                            .Recreate(&d3d.winrt, FORMAT, 2, content)
                            .map_err(err("recreate"))?;
                        self.size = content;
                    }
                    self.last = Some(Arc::new(img?));
                    self.generation = self.generation.wrapping_add(1);
                }
            }
            if self.last.is_some() || Instant::now() >= deadline {
                break;
            }
            std::thread::sleep(Duration::from_millis(5));
        }
        let rev = self.generation;
        self.last
            .as_ref()
            .map(|img| (img.as_ref(), rev))
            .ok_or_else(|| "capture: Windows.Graphics.Capture sent no frame".into())
    }
}

impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Monitor {
    handle: HMONITOR,
    /// `[left, top, right, bottom]`, physical pixels.
    rect: [i32; 4],
}

unsafe extern "system" fn collect_monitor(m: HMONITOR, _: HDC, _: *mut RECT, lparam: LPARAM) -> BOOL {
    // SAFETY: lparam is the &mut Vec<(HMONITOR, bool, RECT)> passed below.
    let out = unsafe { &mut *(lparam.0 as *mut Vec<(HMONITOR, bool, RECT)>) };
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    // SAFETY: valid monitor handle from the enumeration and a sized struct.
    if unsafe { GetMonitorInfoW(m, &mut info) }.as_bool() {
        out.push((m, info.dwFlags & MONITORINFOF_PRIMARY != 0, info.rcMonitor));
    }
    BOOL(1)
}

/// Monitors, the primary first: display 1 is the primary monitor.
fn monitors() -> Vec<Monitor> {
    let mut found: Vec<(HMONITOR, bool, RECT)> = Vec::new();
    // SAFETY: the callback only pushes into `found`, which outlives the call.
    let _ = unsafe { EnumDisplayMonitors(None, None, Some(collect_monitor), LPARAM(&mut found as *mut _ as isize)) };
    found.sort_by_key(|(_, primary, r)| (!primary, r.left, r.top));
    found
        .into_iter()
        .map(|(handle, _, r)| Monitor {
            handle,
            rect: [r.left, r.top, r.right, r.bottom],
        })
        .collect()
}

pub struct WinCapture {
    d3d: D3d,
    jpeg: Jpeg,
    monitors: Vec<Monitor>,
    /// Open streams: monitors keyed by -(display id), windows by HWND.
    streams: HashMap<isize, Stream>,
    /// Private mode: the bound app instance. None: full screen only.
    target: Option<TargetBinding>,
    /// Cached JPEG for unchanged full-screen captures: `(stream_key, gen, region_bits, frame)`.
    last_encoded: Option<(isize, u64, [u64; 4], Frame)>,
}

impl Drop for WinCapture {
    fn drop(&mut self) {
        // Close sessions and their frame pools before releasing the D3D device.
        self.streams.clear();
    }
}

impl WinCapture {
    pub fn new(target: Option<TargetBinding>) -> Result<WinCapture, String> {
        if !GraphicsCaptureSession::IsSupported().unwrap_or(false) {
            return Err("capture: Windows.Graphics.Capture is not supported here (Windows 10 1903 or later)".into());
        }
        let monitors = monitors();
        if monitors.is_empty() {
            return Err("capture: no monitor".into());
        }
        Ok(WinCapture {
            d3d: D3d::new()?,
            jpeg: Jpeg::new()?,
            monitors,
            streams: HashMap::new(),
            target,
            last_encoded: None,
        })
    }

    fn interop() -> Result<IGraphicsCaptureItemInterop, String> {
        windows::core::factory::<GraphicsCaptureItem, IGraphicsCaptureItemInterop>().map_err(err("interop"))
    }

    /// Re-enumerate monitors and drop streams whose layout moved (#748).
    /// The session calls this at the top of every capture cycle, so
    /// bounds, the display list and the frame crop can never disagree
    /// with live window/input coordinates. Cheap (EnumDisplayMonitors
    /// only); a failed enumeration keeps the last known layout.
    fn refresh_layout(&mut self) {
        let fresh = monitors();
        if fresh.is_empty() {
            return;
        }
        let old_pairs: Vec<(isize, [i32; 4])> = self.monitors.iter().map(|m| (m.handle.0 as isize, m.rect)).collect();
        let new_pairs: Vec<(isize, [i32; 4])> = fresh.iter().map(|m| (m.handle.0 as isize, m.rect)).collect();
        for key in winlist::stale_monitor_keys(&old_pairs, &new_pairs) {
            self.streams.remove(&key);
            if self.last_encoded.as_ref().is_some_and(|(k, _, _, _)| *k == key) {
                self.last_encoded = None;
            }
        }
        self.monitors = fresh;
    }

    /// Keep the device on its owning thread, but never keep a preview stream running in silence.
    pub fn end_preview(&mut self) {
        self.streams.clear();
        self.last_encoded = None;
        self.refresh_layout();
    }

    fn recover_device(&mut self) -> Result<(), String> {
        self.streams.clear();
        self.last_encoded = None;
        self.d3d = D3d::new()?;
        Ok(())
    }

    fn monitor_stream(&mut self, display: u32) -> Result<(u64, isize, [i32; 4]), String> {
        for attempt in 0..2 {
            if self.d3d.device_removed() {
                self.recover_device()?;
            }
            self.refresh_layout();
            let m = *self
                .monitors
                .get(display.wrapping_sub(1) as usize)
                .ok_or("capture: unknown display")?;
            let key = -(display as isize);
            let res = (|| -> Result<u64, String> {
                if !self.streams.contains_key(&key) {
                    // SAFETY: a monitor handle from EnumDisplayMonitors.
                    let item: GraphicsCaptureItem =
                        unsafe { Self::interop()?.CreateForMonitor(m.handle) }.map_err(err("monitor item"))?;
                    self.streams.insert(key, Stream::open(&self.d3d, item)?);
                }
                let d3d = &self.d3d;
                let (_, rev) = self.streams.get_mut(&key).unwrap().latest(d3d)?;
                Ok(rev)
            })();
            match res {
                Ok(rev) => return Ok((rev, key, m.rect)),
                Err(_) if attempt == 0 => {
                    self.streams.remove(&key);
                    self.last_encoded = None;
                    if self.d3d.device_removed() {
                        self.recover_device()?;
                    }
                }
                Err(e) => return Err(e),
            }
        }
        Err("capture: Windows.Graphics.Capture sent no frame".into())
    }

    /// Local validation only. Never transmit pixels from this unmasked surface.
    pub fn monitor_pixels(&mut self, display: u32) -> Result<&Bgra, String> {
        self.monitor_snapshot(display).map(Arc::as_ref)
    }

    /// Pin this exact immutable generation for local verification. No COM
    /// resources cross threads. Only the owner's masked crop may be encoded.
    pub fn monitor_snapshot(&mut self, display: u32) -> Result<&Arc<Bgra>, String> {
        if self.target.is_some() { return Err("Private capture requires a window".into()); }
        let (_, key, _) = self.monitor_stream(display)?;
        self.streams.get(&key).and_then(|s| s.last.as_ref())
            .ok_or_else(|| "Missing display pixels".into())
    }

    fn window_image(&mut self, hwnd: isize) -> Result<&Bgra, String> {
        if self.d3d.device_removed() {
            self.recover_device()?;
        }
        if !self.streams.contains_key(&hwnd) {
            // SAFETY: a top-level window handle of the bound target, checked by the caller.
            let item: GraphicsCaptureItem =
                unsafe { Self::interop()?.CreateForWindow(probe::hwnd(hwnd)) }.map_err(err("window item"))?;
            self.streams.insert(hwnd, Stream::open(&self.d3d, item)?);
        }
        let d3d = &self.d3d;
        self.streams.get_mut(&hwnd).unwrap().latest(d3d).map(|(img, _)| img)
    }

    fn encode_ref(jpeg: &Jpeg, img: &Bgra, owner: Option<TargetBinding>) -> Result<Frame, String> {
        if img.width <= frame::MAX_WIDTH {
            return Ok(Frame {
                jpeg: jpeg.encode(img)?,
                width: img.width,
                height: img.height,
                owner,
            });
        }
        Self::encode_owned(jpeg, frame::downscale_ref(img, frame::MAX_WIDTH), owner)
    }

    fn encode_owned(jpeg: &Jpeg, img: Bgra, owner: Option<TargetBinding>) -> Result<Frame, String> {
        let img = frame::downscale(img, frame::MAX_WIDTH);
        Ok(Frame {
            jpeg: jpeg.encode(&img)?,
            width: img.width,
            height: img.height,
            owner,
        })
    }

    fn encode(&self, img: Bgra, owner: Option<TargetBinding>) -> Result<Frame, String> {
        Self::encode_owned(&self.jpeg, img, owner)
    }
}

fn intersect(a: [f64; 4], b: [f64; 4]) -> Option<[f64; 4]> {
    let x1 = a[0].max(b[0]);
    let y1 = a[1].max(b[1]);
    let x2 = (a[0] + a[2]).min(b[0] + b[2]);
    let y2 = (a[1] + a[3]).min(b[1] + b[3]);
    (x2 > x1 && y2 > y1).then_some([x1, y1, x2 - x1, y2 - y1])
}

impl Capture for WinCapture {
    fn discard_pending(&mut self) {
        for stream in self.streams.values_mut() {
            // Only two buffers. Do not starve the input monitor even on a
            // continuously animated desktop. Retain the newest pixels as
            // fallback in case the desktop has already become stationary.
            let _ = stream.latest(&self.d3d);
        }
    }

    fn refresh(&mut self) {
        self.refresh_layout();
    }

    fn displays(&self) -> Vec<DisplayInfo> {
        // Per-monitor DPI aware: points are physical pixels on Windows.
        self.monitors
            .iter()
            .enumerate()
            .map(|(i, m)| DisplayInfo {
                id: i as u32 + 1,
                width_pt: (m.rect[2] - m.rect[0]) as f64,
                height_pt: (m.rect[3] - m.rect[1]) as f64,
                scale: 1.0,
                origin: [m.rect[0] as f64, m.rect[1] as f64],
            })
            .collect()
    }

    fn display_bounds(&self, display: u32) -> Option<[f64; 4]> {
        // Layout is refreshed by the session (refresh()) before this read
        // each capture cycle; never the startup layout (#748).
        let m = self.monitors.get(display.checked_sub(1)? as usize)?;
        Some([
            m.rect[0] as f64,
            m.rect[1] as f64,
            (m.rect[2] - m.rect[0]) as f64,
            (m.rect[3] - m.rect[1]) as f64,
        ])
    }

    fn windows(&self) -> Vec<WindowInfo> {
        probe::windows().into_iter().map(|(_, w)| w).collect()
    }

    fn grab(&mut self, display: u32, plan: &CapturePlan) -> Result<Frame, String> {
        let Some(keep) = &plan.keep else {
            // Full screen: reuse the cached JPEG when WGC delivered no new frame.
            let region_bits = plan.region.map(f64::to_bits);
            let (rev, key, rect) = self.monitor_stream(display)?;
            if let Some((ck, cg, cr, cached)) = &self.last_encoded
                && *ck == key
                && *cg == rev
                && *cr == region_bits
            {
                return Ok(cached.clone());
            }
            let img = self
                .streams
                .get(&key)
                .and_then(|s| s.last.as_ref())
                .ok_or("capture: Windows.Graphics.Capture sent no frame")?;
            let origin = [rect[0] as f64, rect[1] as f64];
            let encoded = if frame::is_full_frame(img, origin, plan.region) {
                Self::encode_ref(&self.jpeg, img, None)?
            } else {
                let cropped = frame::crop(img, origin, plan.region)?;
                Self::encode_owned(&self.jpeg, cropped, None)?
            };
            self.last_encoded = Some((key, rev, region_bits, encoded.clone()));
            return Ok(encoded);
        };
        // Private mode: only the bound instance's own windows, each from its
        // own capture item. Anything missing fails closed.
        let target = self.target.ok_or("capture: Private mode without a bound target")?;
        let windows = probe::windows();
        let order = winlist::paint_order(&windows, target);
        let mut wanted: Vec<(isize, [f64; 4], [f64; 4])> = Vec::new();
        for (hwnd, rect) in order {
            // The app the window belongs to (a Store app frame: the app, not the frame host).
            let (pid, _) = probe::owner_of(probe::hwnd(hwnd));
            if pid != target.pid || probe::start_time(pid) != Some(target.start_time) {
                return Err("capture: a window changed owner".into());
            }
            for k in keep {
                if let Some(part) = intersect(rect, *k) {
                    wanted.push((hwnd, rect, part));
                }
            }
        }
        if wanted.is_empty() {
            return Err("capture: no window of the target app on screen".into());
        }
        // Close streams of windows that are gone; the monitor streams stay.
        let live: Vec<isize> = wanted.iter().map(|(h, _, _)| *h).collect();
        self.streams.retain(|k, _| *k < 0 || live.contains(k));
        let mut images: Vec<(Bgra, [f64; 4], [f64; 4])> = Vec::new();
        for (hwnd, rect, part) in wanted {
            let img = self.window_image(hwnd)?.clone();
            // Checked again after the read: a Store frame can be handed to
            // another app between the check above and the capture. Its pixels
            // are dropped, never composited.
            let (pid, _) = probe::owner_of(probe::hwnd(hwnd));
            if pid != target.pid || probe::start_time(pid) != Some(target.start_time) {
                self.streams.remove(&hwnd);
                continue;
            }
            images.push((img, rect, part));
        }
        if images.is_empty() {
            return Err("capture: no window of the target app on screen".into());
        }
        let layers: Vec<Layer> = images
            .iter()
            .map(|(image, rect, part)| Layer {
                image,
                origin: [rect[0], rect[1]],
                keep: *part,
            })
            .collect();
        let img = frame::composite(plan.region, &layers);
        self.encode(img, Some(target))
    }
}
