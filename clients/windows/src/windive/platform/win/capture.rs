//! One physical monitor per capture session. Keep the device warm while
//! closing the OS capture stream when the observer releases its preview.
use super::jpeg::Jpeg;
use crate::platform::{
    backend::Frame,
    frame::{Bgra, downscale_ref},
    protocol::DisplayInfo,
};
use std::{
    sync::{Arc, OnceLock},
    time::{Duration, Instant},
};
use windows::{
    Graphics::{
        Capture::*,
        DirectX::{Direct3D11::IDirect3DDevice, DirectXPixelFormat},
    },
    Win32::{
        Foundation::*,
        Graphics::{Direct3D::*, Direct3D11::*, Dxgi::IDXGIDevice, Gdi::HMONITOR},
        System::WinRT::{Direct3D11::*, Graphics::Capture::IGraphicsCaptureItemInterop},
    },
    core::{Interface, Result, factory},
};
type Outcome<T> = std::result::Result<T, String>;
fn message(e: windows::core::Error) -> String {
    format!("Захват экрана 0x{:08X}", e.code().0)
}
// A free-threaded capture callback may outlive the final COM apartment.
// Pin only the implementation Windows has already loaded for this monitor.
fn retain_capture_module() -> Result<()> {
    use windows::Win32::System::LibraryLoader::{GET_MODULE_HANDLE_EX_FLAG_PIN, GetModuleHandleExW};
    static RETAINED: OnceLock<Result<()>> = OnceLock::new();
    RETAINED.get_or_init(|| unsafe {
        GetModuleHandleExW(
            GET_MODULE_HANDLE_EX_FLAG_PIN,
            windows::core::w!("GraphicsCapture.dll"),
            &mut HMODULE::default(),
        )
    }).clone()
}
// windows-core projects a successful null interface as Error::empty().
// Only that case permits reusing pixels from a stationary desktop.
fn poll_frame<T>(next: Result<T>) -> Result<Option<T>> {
    match next {
        Ok(frame) => Ok(Some(frame)),
        Err(e) if e.code() == S_OK => Ok(None),
        Err(e) => Err(e),
    }
}
struct Stream {
    session: GraphicsCaptureSession,
    pool: Direct3D11CaptureFramePool,
    monitor: isize,
    readback: Option<ID3D11Texture2D>,
    last: Option<Arc<Bgra>>,
}
impl Drop for Stream {
    fn drop(&mut self) {
        let _ = self.session.Close();
        let _ = self.pool.Close();
    }
}
struct Gpu {
    rt: IDirect3DDevice,
    d3d: ID3D11Device,
    queue: ID3D11DeviceContext,
}
impl Gpu {
    fn new() -> Outcome<Self> {
        Self::create(D3D_DRIVER_TYPE_HARDWARE)
            .or_else(|_| Self::create(D3D_DRIVER_TYPE_WARP))
            .map_err(message)
    }
    fn status(&self) -> Result<()> {
        unsafe { self.d3d.GetDeviceRemovedReason() }
    }
    fn create(driver: D3D_DRIVER_TYPE) -> Result<Self> {
        unsafe {
            let (mut d, mut context) = (None, None);
            D3D11CreateDevice(
                None,
                driver,
                HMODULE::default(),
                D3D11_CREATE_DEVICE_BGRA_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut d),
                None,
                Some(&mut context),
            )?;
            let d3d = d.unwrap();
            let queue = context.unwrap();
            let guard = d3d.cast::<ID3D11Multithread>()?;
            let _ = guard.SetMultithreadProtected(true);
            let rt = CreateDirect3D11DeviceFromDXGIDevice(&d3d.cast::<IDXGIDevice>()?)?.cast()?;
            Ok(Self { rt, d3d, queue })
        }
    }
    fn stream_window(&self, hwnd: HWND) -> Result<(Stream, u32, u32)> {
        let access: IGraphicsCaptureItemInterop = factory::<GraphicsCaptureItem, _>()?;
        let target: GraphicsCaptureItem = unsafe { access.CreateForWindow(hwnd)? };
        retain_capture_module()?;
        let sz = target.Size()?;
        if sz.Width <= 0 || sz.Height <= 0 || u64::from(sz.Width as u32) * u64::from(sz.Height as u32) > 22_000_000 {
            return Err(windows::core::Error::from_hresult(E_INVALIDARG));
        }
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &self.rt,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            sz,
        )?;
        let session = pool.CreateCaptureSession(&target)?;
        let s = Stream {
            session,
            pool,
            monitor: hwnd.0 as isize,
            last: None,
            readback: None,
        };
        s.session.SetIsCursorCaptureEnabled(false)?;
        let _ = s.session.SetIsBorderRequired(false);
        s.session.StartCapture()?;
        Ok((s, sz.Width as u32, sz.Height as u32))
    }
    fn stream(&self, id: isize) -> Result<Stream> {
        let access: IGraphicsCaptureItemInterop = factory::<GraphicsCaptureItem, _>()?;
        let target: GraphicsCaptureItem = unsafe { access.CreateForMonitor(HMONITOR(id as _))? };
        retain_capture_module()?;
        let pool = Direct3D11CaptureFramePool::CreateFreeThreaded(
            &self.rt,
            DirectXPixelFormat::B8G8R8A8UIntNormalized,
            2,
            target.Size()?,
        )?;
        let session = pool.CreateCaptureSession(&target)?;
        let s = Stream {
            session,
            pool,
            monitor: id,
            last: None,
            readback: None,
        };
        s.session.SetIsCursorCaptureEnabled(false)?;
        let _ = s.session.SetIsBorderRequired(false);
        s.session.StartCapture()?;
        Ok(s)
    }
    fn read(&self, stream: &mut Stream, frame: &Direct3D11CaptureFrame, w: u32, h: u32) -> Result<()> {
        let size = frame.ContentSize()?;
        if size.Width != w as i32 || size.Height != h as i32 || u64::from(w) * u64::from(h) > 22_000_000 {
            return Err(windows::core::Error::from_hresult(E_INVALIDARG));
        }
        unsafe {
            let source: ID3D11Texture2D = frame
                .Surface()?
                .cast::<IDirect3DDxgiInterfaceAccess>()?
                .GetInterface()?;
            if let Some(existing) = stream.readback.as_ref() {
                let mut desc = D3D11_TEXTURE2D_DESC::default();
                existing.GetDesc(&mut desc);
                if desc.Width != w || desc.Height != h {
                    stream.readback = None;
                }
            }
            if stream.readback.is_none() {
                let mut layout = D3D11_TEXTURE2D_DESC::default();
                source.GetDesc(&mut layout);
                if layout.Width != w || layout.Height != h {
                    return Err(windows::core::Error::from_hresult(E_INVALIDARG));
                }
                layout.Usage = D3D11_USAGE_STAGING;
                layout.BindFlags = 0;
                layout.MiscFlags = 0;
                layout.CPUAccessFlags = D3D11_CPU_ACCESS_READ.0 as u32;
                self.d3d.CreateTexture2D(&layout, None, Some(&mut stream.readback))?;
            }
            let target = stream.readback.as_ref().unwrap();
            self.queue.CopyResource(target, &source);
            let dst = stream.last.get_or_insert_with(|| Arc::new(Bgra::black(w, h)));
            if dst.width != w || dst.height != h || Arc::get_mut(dst).is_none() {
                *dst = Arc::new(Bgra::black(w, h))
            }
            let pixels = &mut Arc::get_mut(dst).unwrap().data;
            let mut m = D3D11_MAPPED_SUBRESOURCE::default();
            self.queue.Map(target, 0, D3D11_MAP_READ, 0, Some(&mut m))?;
            let stride = w as usize * 4;
            let ok = !m.pData.is_null() && m.RowPitch as usize >= stride;
            if ok {
                for (i, line) in pixels.chunks_exact_mut(stride).enumerate() {
                    let src = m.pData.cast::<u8>().add(i * m.RowPitch as usize);
                    std::ptr::copy_nonoverlapping(src, line.as_mut_ptr(), stride);
                }
            }
            self.queue.Unmap(target, 0);
            if !ok {
                return Err(windows::core::Error::from_hresult(E_FAIL));
            }
            Ok(())
        }
    }
}
pub struct WinCapture {
    active: Option<Stream>,
    gpu: Gpu,
    layout: Vec<(isize, [f64; 4])>,
    encoder: Jpeg,
}
impl WinCapture {
    pub fn new() -> Outcome<Self> {
        Ok(Self {
            gpu: Gpu::new()?,
            active: None,
            layout: crate::panorama::display_list(),
            encoder: Jpeg::new()?,
        })
    }
    pub fn refresh(&mut self) {
        let next = crate::panorama::display_list();
        if next != self.layout {
            self.end_preview();
            self.layout = next
        }
    }
    pub fn end_preview(&mut self) {
        self.active = None
    }
    pub fn displays(&self) -> Vec<DisplayInfo> {
        self.layout
            .iter()
            .enumerate()
            .map(|(i, &(_, [x, y, width_pt, height_pt]))| DisplayInfo {
                id: i as u32 + 1,
                origin: [x, y],
                width_pt,
                height_pt,
            })
            .collect()
    }
    pub fn display_bounds(&self, id: u32) -> Option<[f64; 4]> {
        Some(self.layout.get(id.checked_sub(1)? as usize)?.1)
    }
    pub fn monitor_snapshot(&mut self, id: u32) -> Outcome<&Arc<Bgra>> {
        let (_, _, w, h) = self.dimensions(id)?;
        let monitor = self.layout[id as usize - 1].0;
        let mut recovered = false;
        loop {
            let result = self.update_frame(monitor, w, h);
            // A lost device can leave the frame pool empty indefinitely.
            // Validate it even when the pool would reuse the last frame.
            if let Err(e) = self.gpu.status() {
                self.end_preview();
                if recovered {
                    return Err(message(e));
                }
                recovered = true;
                self.gpu = Gpu::new()?;
                if crate::panorama::display_list() != self.layout {
                    return Err("Изменился экран".into());
                }
                continue;
            }
            if let Err(e) = result {
                self.end_preview();
                return Err(e);
            }
            return self.active
                .as_ref()
                .and_then(|s| s.last.as_ref())
                .ok_or_else(|| "Кадр недоступен".into());
        }
    }
    fn update_frame(&mut self, monitor: isize, w: u32, h: u32) -> Outcome<()> {
        self.gpu.status().map_err(message)?;
        if self.active.as_ref().is_none_or(|s| s.monitor != monitor) {
            self.end_preview();
            self.active = Some(self.gpu.stream(monitor).map_err(message)?);
        }
        let s = self.active.as_mut().unwrap();
        let start = Instant::now();
        loop {
            if let Some(mut frame) = poll_frame(s.pool.TryGetNextFrame()).map_err(message)? {
                match poll_frame(s.pool.TryGetNextFrame()) {
                    Ok(Some(later)) => {
                        let _ = frame.Close();
                        frame = later;
                    }
                    Ok(None) => {}
                    Err(e) => {
                        let _ = frame.Close();
                        return Err(message(e));
                    }
                }
                let result = self.gpu.read(s, &frame, w, h);
                let _ = frame.Close();
                return result.map_err(message);
            }
            if s.last.is_some() && start.elapsed() >= Duration::from_millis(4) {
                return Ok(());
            }
            if start.elapsed() > Duration::from_millis(900) {
                return Err("Нет кадра от Windows".into());
            }
            std::thread::sleep(Duration::from_millis(3))
        }
    }
    fn dimensions(&self, id: u32) -> Outcome<(i32, i32, u32, u32)> {
        let [x, y, w, h] = self.display_bounds(id).ok_or("Монитор недоступен")?;
        Ok((x as _, y as _, w as _, h as _))
    }
    pub fn monitor_pixels(&mut self, id: u32) -> Outcome<&Bgra> {
        Ok(self.monitor_snapshot(id)?.as_ref())
    }
    /// Background window capture via `CreateForWindow(HWND)` without bringing the window
    /// to the foreground or disturbing user focus. Fails cleanly on minimized/invalid windows.
    pub fn window_snapshot(&mut self, hwnd: HWND) -> Outcome<Arc<Bgra>> {
        self.gpu.status().map_err(message)?;
        let (mut s, w, h) = self.gpu.stream_window(hwnd).map_err(message)?;
        let start = Instant::now();
        loop {
            if let Some(frame) = poll_frame(s.pool.TryGetNextFrame()).map_err(message)? {
                let res = self.gpu.read(&mut s, &frame, w, h);
                let _ = frame.Close();
                res.map_err(message)?;
                return s.last.clone().ok_or_else(|| "Кадр окна недоступен".into());
            }
            if start.elapsed() > Duration::from_millis(900) {
                return Err("Нет фонового кадра окна".into());
            }
            std::thread::sleep(Duration::from_millis(4));
        }
    }
    pub fn grab(&mut self, id: u32, expected: [f64; 4]) -> Outcome<Frame> {
        if self.display_bounds(id) != Some(expected) {
            return Err("Изменился экран".into());
        }
        let pixels = self.monitor_snapshot(id)?.clone();
        let small;
        let image = if pixels.width > 1920 {
            small = downscale_ref(&pixels, 1920);
            &small
        } else {
            pixels.as_ref()
        };
        Ok(Frame {
            width: image.width,
            height: image.height,
            jpeg: self.encoder.encode(image)?,
        })
    }
}

#[test]
fn failed_pool_never_counts_as_unchanged_desktop() {
    use windows::core::Error;
    assert_eq!(poll_frame(Ok(42)).unwrap(), Some(42));
    assert_eq!(poll_frame::<u32>(Err(Error::empty())).unwrap(), None);
    for code in [E_FAIL, E_ACCESSDENIED, RO_E_CLOSED] {
        let result = poll_frame::<u32>(Err(Error::from_hresult(code)));
        assert_eq!(result.unwrap_err().code(), code);
    }
}
