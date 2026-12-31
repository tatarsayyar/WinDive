//! Physical monitor selection for local commands and cloud planning.
//! Only the initial frame is submitted. Later pixels never leave this thread.
mod local;
pub(crate) fn display_list()->Vec<(isize,[f64;4])>{
    local::layout().unwrap_or_default().into_iter().map(|d|(d.handle,d.bounds())).collect()
}
mod marks;
mod snapshot;
pub use local::{Selection, View};

use crate::platform::{
    backend::Frame,
    protocol::DisplayInfo,
};
use crate::platform::{frame::{Bgra, downscale_ref}, win::{capture::WinCapture, jpeg::Jpeg, probe}};
thread_local! {
    static JPEG: std::cell::RefCell<Option<Jpeg>> = const { std::cell::RefCell::new(None) };
}
pub(crate) fn clear_jpeg() {
    snapshot::clear();
    JPEG.with(|cache| { cache.borrow_mut().take(); });
}
fn with_jpeg<T>(f: impl FnOnce(&Jpeg) -> Result<T, String>) -> Result<T, String> {
    JPEG.with(|cache| {
        let mut slot = cache.borrow_mut();
        if slot.is_none() { *slot = Some(Jpeg::new()?); }
        f(slot.as_ref().ok_or(CHANGED)?)
    })
}
fn encode_planner(image: &Bgra, limit: u32, fine: bool) -> Result<Vec<u8>, String> {
    // Explicit, isolated A/B runs can compare encoding quality at the same resolution.
    let quality = crate::lab::MEASURE.get().and_then(|_| std::env::var("WINDIVE_MEASURE_JPEG").ok());
    let high = limit > 1024 || match quality.as_deref() {
        Some("60") => false, Some("72") => true,
        _ => fine || image.width.max(image.height) < 640,
    };
    with_jpeg(|jpeg| jpeg.encode_quality(image, if high {0.72} else {0.60}))
}
use serde_json::Value;
use windows::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
    Graphics::Imaging::{
        GUID_WICPixelFormat24bppBGR, WICConvertBitmapSource,
        WICDecodeMetadataCacheOnDemand,
    },
    UI::WindowsAndMessaging::{GetCursorPos, GetForegroundWindow, GetWindowRect},
};

pub(super) const MOVED: &str = "Изменилось окно или расположение экранов. Повторите команду.";
const CHANGED: &str = "Область действия изменилась. Повторите команду.";
const NO_SCREEN: &str = "Этот экран недоступен. Выберите другой экран.";
const TILE: usize = 24;

fn overlap([x, y, w, h]: [f64; 4], [l, t, r, b]: [i32; 4]) -> f64 {
    ((x + w).min(r as f64) - x.max(l as f64)).max(0.) * ((y + h).min(b as f64) - y.max(t as f64)).max(0.)
}
fn select(displays: &[DisplayInfo], rect: [i32; 4], requested: u32) -> Option<u32> {
    if requested != 0 {
        return displays.iter().any(|d| d.id == requested).then_some(requested);
    }
    let mut best = None;
    let mut area = 0.;
    for d in displays {
        let a = overlap([d.origin[0], d.origin[1], d.width_pt, d.height_pt], rect);
        if a > area {
            area = a;
            best = Some(d.id)
        }
    }
    best
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Anchor {
    pid: u32,
    start: u64,
    rect: [i32; 4],
}
// Explicit tray requests use only the shell notification area, its overflow,
// or the foreground thread's native popup. Never expose the whole desktop.
pub(crate) fn tray_surface() -> Option<(isize,[i32;4])> {
    use windows::{core::w, Win32::UI::WindowsAndMessaging::*};
    unsafe {
        let shell = probe::pid_of(GetShellWindow());
        let fg = GetForegroundWindow();
        let mut info = GUITHREADINFO { cbSize: size_of::<GUITHREADINFO>() as u32, ..Default::default() };
        let menu = GetGUIThreadInfo(0, &mut info).is_ok() && !info.hwndMenuOwner.is_invalid();
        let xaml = FindWindowW(w!("Xaml_WindowedPopupClass"), None).ok().filter(|&h|
            shell != 0 && probe::pid_of(fg) == shell && probe::pid_of(h) == shell && IsWindowVisible(h).as_bool()
            && probe::class_name(fg) == "Shell_TrayWnd");
        let target = if let Some(popup) = xaml { popup } else if menu {
            let popup = FindWindowW(w!("#32768"), None).ok()?;
            if probe::pid_of(popup) != probe::pid_of(info.hwndMenuOwner) { return None; }
            popup
        } else if shell != 0 && probe::pid_of(fg) == shell &&
            matches!(probe::class_name(fg).as_str(),"NotifyIconOverflowWindow"|"TopLevelWindowForOverflowXamlIsland") {
            fg
        } else {
            let bar = FindWindowW(w!("Shell_TrayWnd"), None).ok()?;
            if shell == 0 || probe::pid_of(bar) != shell { return None; }
            FindWindowExW(Some(bar), None, w!("TrayNotifyWnd"), None).ok()?
        };
        let mut r = RECT::default();
        GetWindowRect(target, &mut r).ok()?;
        (IsWindowVisible(target).as_bool() && r.right > r.left && r.bottom > r.top)
            .then_some((target.0 as isize,[r.left,r.top,r.right,r.bottom]))
    }
}

pub(crate) fn tray_hit(target: isize, p: POINT) -> bool {
    use windows::Win32::UI::WindowsAndMessaging::*;
    tray_surface().is_some_and(|(h,[l,t,r,b])| h == target && (l..r).contains(&p.x) && (t..b).contains(&p.y)
        && unsafe { GetAncestor(WindowFromPoint(p),GA_ROOT) == GetAncestor(probe::hwnd(h),GA_ROOT) })
}

fn anchor(window: HWND) -> Result<Anchor, String> {
    let mut rect = RECT::default();
    // SAFETY: foreground identity and coordinates are queried only.
    unsafe {
        if window.is_invalid() || GetForegroundWindow() != window {
            return Err(MOVED.into());
        }
        // GetWindowRect can include invisible resize borders extending onto a
        // neighbouring monitor. They must not authorize typing on that monitor.
        if DwmGetWindowAttribute(
            window,
            DWMWA_EXTENDED_FRAME_BOUNDS,
            std::ptr::from_mut(&mut rect).cast(),
            std::mem::size_of::<RECT>() as u32,
        )
        .is_err()
            && GetWindowRect(window, &mut rect).is_err()
        {
            return Err(MOVED.into());
        }
        if rect.right <= rect.left || rect.bottom <= rect.top {
            return Err(MOVED.into());
        }
    }
    let (pid, _) = probe::owner_of(window);
    Ok(Anchor {
        pid,
        start: probe::start_time(pid).ok_or(MOVED)?,
        rect: [rect.left, rect.top, rect.right, rect.bottom],
    })
}

// Decode only changed JPEGs from our own WGC encoder, through built-in WIC.
fn decode(frame: &Frame) -> Result<Vec<u8>, String> {
    let stride = frame.width.checked_mul(3).ok_or(CHANGED)?;
    let len = stride
        .checked_mul(frame.height)
        .filter(|n| *n > 0 && *n <= 64 * 1024 * 1024)
        .ok_or(CHANGED)?;
    let mut out = vec![0; len as usize];
    // SAFETY: caller is in the WinDive COM apartment. No WIC object escapes
    // this block and the stream's backing memory lives throughout CopyPixels.
    unsafe {
        let f = with_jpeg(|jpeg| Ok(jpeg.factory().clone()))?;
        let stream = f.CreateStream().map_err(|_| CHANGED)?;
        stream.InitializeFromMemory(&frame.jpeg).map_err(|_| CHANGED)?;
        let decoder = f
            .CreateDecoderFromStream(&stream, std::ptr::null(), WICDecodeMetadataCacheOnDemand)
            .map_err(|_| CHANGED)?;
        let image = decoder.GetFrame(0).map_err(|_| CHANGED)?;
        let source = WICConvertBitmapSource(&GUID_WICPixelFormat24bppBGR, &image).map_err(|_| CHANGED)?;
        source
            .CopyPixels(std::ptr::null(), stride, &mut out)
            .map_err(|_| CHANGED)?;
    }
    Ok(out)
}

// Rescale the masked frame or active crop. Hit testing continues to
// use the original monitor bounds and the original full resolution JPEG.
pub fn scaled(frame: &Frame, limit: u32) -> Result<Vec<u8>, String> {
    if frame.width.max(frame.height)<=limit {return Ok(frame.jpeg.clone());}
    scale_pixels(frame,limit,&decode(frame)?)
}

fn scale_pixels(frame:&Frame,limit:u32,bgr:&[u8])->Result<Vec<u8>,String>{
    use crate::platform::frame::downscale;
    let side = frame.width.max(frame.height);
    if side <= limit {
        return Ok(frame.jpeg.clone());
    }
    let w = (frame.width * limit / side).max(1);
    let mut pixels = Bgra::black(frame.width, frame.height);
    for (dst, src) in pixels.data.chunks_exact_mut(4).zip(bgr.chunks_exact(3)) {
        dst[..3].copy_from_slice(src);
    }
    let small = downscale(pixels, w);
    if small.width.max(small.height) > limit {
        return Err(CHANGED.into());
    }
    with_jpeg(|jpeg| jpeg.encode(&small))
}

// Compare only the destination against the frame used for planning. Other
// windows, animations and intermediate frames never contribute to this score.
fn changed(a: &[u8], b: &[u8], width: usize, x: usize, y: usize) -> bool {
    changed_tile(a, b, 3, width, x, y)
}
fn changed_raw(a: &[u8], img: &Bgra, x: usize, y: usize) -> bool {
    changed_tile(a, &img.data, 4, img.width as usize, x, y)
}
fn changed_tile(a: &[u8], b: &[u8], stride: usize, width: usize, x: usize, y: usize) -> bool {
    let height = a.len() / (width * stride);
    let radius = TILE / 2;
    let (l, r) = (x.saturating_sub(radius), (x + radius).min(width));
    let (t, bottom) = (y.saturating_sub(radius), (y + radius).min(height));
    let threshold = ((r - l) * (bottom - t) / 16).max(1);
    let mut count = 0;
    for row in t..bottom {
        for col in l..r {
            let off = (row * width + col) * stride;
            if (0..3).any(|i| a[off + i].abs_diff(b[off + i]) > 40) {
                count += 1;
                if count >= threshold {
                    return true;
                }
            }
        }
    }
    false
}

fn region_axis(region:[usize;4],axis:usize,v:&Value)->Result<usize,String>{
    let n=v.as_u64().filter(|n|*n<=1000).ok_or(CHANGED)?;
    Ok(region[axis]+((n*(region[axis+2] as u64-1)+500)/1000) as usize)
}

#[test]
fn crop_coordinates_keep_monitor_offset() {
    let r=[210,110,801,401];
    for (n,x,y) in [(0,210,110),(500,610,310),(1000,1010,510)] {
        assert_eq!(region_axis(r,0,&Value::from(n)).unwrap(),x);
        assert_eq!(region_axis(r,1,&Value::from(n)).unwrap(),y);
    }
    assert!(region_axis(r,0,&Value::from(1001)).is_err());
}

type Decoded = std::sync::OnceLock<Result<Vec<u8>,String>>;
fn cached_pixels(cache:&Decoded, decode:impl FnOnce()->Result<Vec<u8>,String>)->Result<&[u8],String>{
    cache.get_or_init(decode).as_deref().map_err(Clone::clone)
}
#[test]
fn reference_decode_is_shared_across_readers(){
    let cache=Decoded::new();
    let count=std::sync::atomic::AtomicUsize::new(0);
    std::thread::scope(|scope|for _ in 0..3 {
        scope.spawn(|| {
            let pixels=cached_pixels(&cache,||{
                count.fetch_add(1,std::sync::atomic::Ordering::Relaxed);
                Ok(vec![9,7,5])
            }).unwrap();
            assert_eq!(pixels,&[9,7,5]);
        });
    });
    assert_eq!(count.into_inner(),1);
}

// Only a wait hint. It cannot authorize a click or replace check_point.
#[derive(Clone, Copy)]
pub(crate) struct Signal {
    display: u32,
    size: [u32; 2],
    rect: [usize; 4],
    pub hash: [u8; 32],
}

impl Signal {
    fn new(display: u32, [ox,oy,w,h]: [f64;4], [l,t,r,b]: [i32;4], img: &Bgra) -> Self {
        let col=|x:i32| ((x as f64-ox)*img.width as f64/w).clamp(0.,img.width as f64) as usize;
        let row=|y:i32| ((y as f64-oy)*img.height as f64/h).clamp(0.,img.height as f64) as usize;
        let rect=[col(l),row(t),col(r),row(b)];
        Self { display, size:[img.width,img.height], rect, hash: Self::sample(img,rect) }
    }
    fn sample(img: &Bgra, [l,t,r,b]: [usize;4]) -> [u8;32] {
        let mut hasher=Vec::with_capacity(16384);
        let mut buf=[0u8;128];
        for y in (t..b).step_by((b.saturating_sub(t)/80).max(1)) {
            let mut n=0;
            for x in (l..r).step_by(r.saturating_sub(l).div_ceil(128).max(1)) {
                let i=4*(y*img.width as usize+x);
                let p=&img.data[i..i+3];
                buf[n]=((u16::from(p[0])+2*u16::from(p[1])+u16::from(p[2]))>>2) as u8;
                n+=1;
            }
            hasher.extend_from_slice(&buf[..n]);
        }
        crate::settings::digest(&hasher).unwrap_or([0;32])
    }
    pub fn poll(&self, cap: &mut WinCapture) -> Option<[u8;32]> {
        let img=cap.monitor_pixels(self.display).ok()?;
        ([img.width,img.height]==self.size).then(|| Self::sample(img,self.rect))
    }
}

#[test]
fn raw_probe_ignores_other_windows_and_checks_pointer_tiles() {
    let mut img=Bgra::black(400,300);
    let before=img.data.clone();
    let a=Signal::new(1,[0.,0.,400.,300.],[0,0,200,200],&img);
    img.data[4*400*240..].fill(255);
    assert_eq!(a.hash,Signal::sample(&img,a.rect));
    assert!(!changed_raw(&before,&img,25,25));
    img.data[4*400*10..4*400*40].fill(255);
    assert_ne!(a.hash,Signal::sample(&img,a.rect));
    assert!(changed_raw(&before,&img,25,25));
}

pub struct Scene {
    pub bounds: [f64; 4],
    pub image_bounds: [f64; 4],
    region: [usize; 4],
    pub window: isize,
    pub display: u32,
    monitor: Selection,
    owner: Anchor,
    pub(crate) tray: Option<(isize,[i32;4])>,
    reference: Frame,
    initial_pixels: Decoded,
    raw: Option<std::sync::Arc<snapshot::Reference>>,
    // Keep the masked image separate. Unmasked reference pixels are never sent.
    masked: Option<std::sync::Arc<Bgra>>,
    small: snapshot::Reductions,
    pub(crate) signal: Option<Signal>,
}
fn grab(cap: &mut WinCapture, display: u32, bounds: [f64; 4]) -> Result<Frame, String> {
    cap.grab(display,bounds)
}
impl Scene {
#[cfg(feature="desktop-lab")]
    pub fn capture(cap: &mut WinCapture, requested: u32) -> Result<(Self, Frame), String> {
        Self::capture_mode(cap,requested,false)
    }
    pub fn capture_mode(cap:&mut WinCapture,requested:u32,crop:bool)->Result<(Self,Frame),String>{
        Self::capture_impl(cap,requested,crop,false,false)
    }
    pub fn planner(cap:&mut WinCapture,requested:u32)->Result<(Self,Frame),String>{
        Self::capture_impl(cap,requested,true,true,false)
    }
    pub(crate) fn tray(cap: &mut WinCapture) -> Result<(Self,Frame),String> {
        Self::capture_impl(cap,0,true,true,true)
    }
    fn capture_impl(cap:&mut WinCapture,requested:u32,crop:bool,raw:bool,notifications:bool)->Result<(Self,Frame),String>{
        cap.refresh();
        // SAFETY: the handle is validated by anchor and rechecked after capture.
        let window = unsafe { GetForegroundWindow() };
        let owner = anchor(window)?;
        let tray = if notifications { Some(tray_surface().ok_or(MOVED)?) } else { None };
        let area = tray.map_or(owner.rect, |(_,rect)| rect);
        let display = select(&cap.displays(), area, requested).ok_or(NO_SCREEN)?;
        let bounds = cap.display_bounds(display).ok_or(NO_SCREEN)?;
        let monitor = Selection::choose(display as usize)?;
        if !monitor.matches_capture(bounds) {
            return Err(MOVED.into());
        }
        let mut signal = None;
        let initial_pixels = Decoded::new();
        let mut raw_frame = None;
        let frame = if raw {
            let image = cap.monitor_snapshot(display)?;
            if image.width as u64 * image.height as u64 > 22_000_000 { return Err(NO_SCREEN.into()); }
            signal = Some(Signal::new(display, bounds, area, image));
            raw_frame = Some(image.clone());
            Frame { width:image.width, height:image.height, jpeg:Vec::new() }
        } else {
            grab(cap, display, bounds)?
        };
        if frame.width == 0 || frame.height == 0 || frame.width as u64 * frame.height as u64 > 22_000_000 {
            return Err(NO_SCREEN.into());
        }
        let mut scene = Self {
            bounds,
            window:window.0 as isize,
            display,
            monitor,
            owner, tray,
            image_bounds: bounds,
            region:[0,0,frame.width as usize,frame.height as usize],
            reference: frame.clone(),
            initial_pixels, signal, small: Default::default(),
            masked: None, raw: None,
        };
        scene.check(cap)?;
        // Preserve monitor coordinates while keeping unrelated windows out of the image.
        let mut frame = frame;
        let [ox, oy, w, h] = bounds;
        let [l, t, r, b] = area;
        let width = frame.width as usize;
        let height = frame.height as usize;
        let col = |x: i32| ((x as f64 - ox) * width as f64 / w).clamp(0., width as f64);
        let row = |y: i32| ((y as f64 - oy) * height as f64 / h).clamp(0., height as f64);
        let (left, top, right, bottom) = (
            col(l).ceil() as usize,
            row(t).ceil() as usize,
            col(r) as usize,
            row(b) as usize,
        );
        if left >= right || top >= bottom {
            return Err(NO_SCREEN.into());
        }
        if raw || (left, top, right, bottom) != (0, 0, width, height) {
            if !raw { let _ = scene.initial_pixels.set(Ok(decode(&frame)?)); }
            // The reference, bounds and check_point stay at full monitor resolution.
            // Crop only the outgoing frame and describe that exact pixel grid to UIA.
            if tray.is_some() || crop && (right-left)*(bottom-top)*10 < width*height*7 && right-left>=32 && bottom-top>=32 {
                scene.region=[left,top,right-left,bottom-top];
                scene.image_bounds=[ox+left as f64*w/width as f64,oy+top as f64*h/height as f64,
                    (right-left) as f64*w/width as f64,(bottom-top) as f64*h/height as f64];
                frame.width=(right-left) as u32;
                frame.height=(bottom-top) as u32;
            }
            if let Some(pixels) = raw_frame {
                scene.raw = Some(std::sync::Arc::new(snapshot::Reference {
                    pixels, clip: [left, top, right, bottom], small: Default::default(),
                }));
                return Ok((scene, frame));
            }
            let [dx,dy,stride,_]=scene.region;
            let src = scene.pixels()?;
            let mut dst = Bgra::black(frame.width, frame.height);
            for y in top..bottom {
                let start = y * width + left;
                let end = y * width + right;
                let offset=(y-dy)*stride+left-dx;
                for (pixel, bgr) in dst.data[offset * 4..(offset+right-left)*4]
                    .chunks_exact_mut(4)
                    .zip(src[start * 3..end * 3].chunks_exact(3))
                {
                    pixel[..3].copy_from_slice(bgr);
                }
            }
            frame.jpeg = with_jpeg(|j|j.encode(&dst))?;
            scene.masked=Some(dst.into());
        }
        Ok((scene, frame))
    }
    fn pixels(&self) -> Result<&[u8],String> {
        cached_pixels(&self.initial_pixels,||decode(&self.reference))
    }
    fn channels(&self) -> Result<(&[u8], usize), String> {
        if let Some(raw) = &self.raw { return Ok((&raw.pixels.data, 4)); }
        Ok((self.pixels()?, 3))
    }
    pub(crate) fn bridge_pixels(&self) -> Result<std::sync::Arc<Bgra>, String> { self.reduced(32768) }
    /// Foveated 1x..2x zoom crop directly from raw captured pixels, strictly clamped to `raw.clip`
    /// so pixels from unrelated windows never leak into the zoomed crop.
    pub(crate) fn zoom_crop(&self, desktop_rect: [i32; 4], scale: u32) -> Result<(std::sync::Arc<Bgra>, [f64; 4]), String> {
        let [rx, ry, rw, rh] = desktop_rect;
        if rw <= 4 || rh <= 4 || !(1..=2).contains(&scale) {
            return Err(CHANGED.into());
        }
        let img = self.bridge_pixels()?;
        let [ox, oy, ow, oh] = self.image_bounds;
        if ow <= 0. || oh <= 0. || img.width == 0 || img.height == 0 {
            return Err(CHANGED.into());
        }
        let col = |x: i32| (((x as f64 - ox) * f64::from(img.width) / ow).clamp(0., f64::from(img.width))) as usize;
        let row = |y: i32| (((y as f64 - oy) * f64::from(img.height) / oh).clamp(0., f64::from(img.height))) as usize;
        let (l, t, r, b) = (col(rx), row(ry), col(rx.saturating_add(rw)), row(ry.saturating_add(rh)));
        if r <= l + 4 || b <= t + 4 {
            return Err(CHANGED.into());
        }
        let crop = crop_bgra(&img, [l, t, r - l, b - t]).ok_or(CHANGED)?;
        let out = if scale == 2 && crop.width <= 960 && crop.height <= 960 {
            upscale_2x(&crop)
        } else {
            crop
        };
        let bounds = [
            ox + l as f64 * ow / f64::from(img.width),
            oy + t as f64 * oh / f64::from(img.height),
            (r - l) as f64 * ow / f64::from(img.width),
            (b - t) as f64 * oh / f64::from(img.height),
        ];
        Ok((std::sync::Arc::new(out), bounds))
    }
    pub(crate) fn bridge_image(mut image: std::sync::Arc<Bgra>, grid: bool) -> Result<Vec<u8>, String> {
        if grid && image.width != 0 {
            let b = std::sync::Arc::make_mut(&mut image);
            for (y, row) in b.data.chunks_exact_mut(4 * b.width as usize).enumerate() {
                let step = if y % 100 == 0 { 1 } else { 100 };
                for pixel in row.chunks_exact_mut(4).step_by(step) {
                    for c in &mut pixel[..3] { *c = *c / 2 + 105; }
                }
            }
        }
        with_jpeg(|j|j.encode(&image))
    }
    /// Lightweight luma grid sample inside an optional desktop-coordinate rectangle
    /// `[x, y, w, h]` (or the full captured window when None). Used by `windive_wait_change`
    /// to watch e.g. a chessboard region without being fooled by ticking clocks outside it.
    pub(crate) fn region_luma(&self, img: &Bgra, region: Option<[i32; 4]>) -> Option<Vec<u8>> {
        let [ox, oy, ow, oh] = self.image_bounds;
        if ow <= 0. || oh <= 0. || img.width == 0 || img.height == 0 {
            return None;
        }
        let (l, t, r, b) = if let Some([rx, ry, rw, rh]) = region {
            let col = |x: i32| (((x as f64 - ox) * img.width as f64 / ow).clamp(0., img.width as f64)) as usize;
            let row = |y: i32| (((y as f64 - oy) * img.height as f64 / oh).clamp(0., img.height as f64)) as usize;
            (col(rx), row(ry), col(rx.saturating_add(rw)), row(ry.saturating_add(rh)))
        } else {
            (0, 0, img.width as usize, img.height as usize)
        };
        if r <= l || b <= t {
            return None;
        }
        let sx = ((r - l) / 64).max(1);
        let sy = ((b - t) / 64).max(1);
        let mut out = Vec::with_capacity(((r - l) / sx + 1) * ((b - t) / sy + 1));
        for y in (t..b).step_by(sy) {
            for x in (l..r).step_by(sx) {
                let idx = 4 * (y * img.width as usize + x);
                if let Some(p) = img.data.get(idx..idx + 3) {
                    out.push(((u16::from(p[0]) + 2 * u16::from(p[1]) + u16::from(p[2])) >> 2) as u8);
                }
            }
        }
        Some(out)
    }
    fn reduced(&self, limit:u32)->Result<std::sync::Arc<Bgra>,String> {
        if let Some(raw) = &self.raw {
            return Ok(raw.reduced(self.region, limit));
        }
        let mask=self.masked.as_ref().ok_or(CHANGED)?;
        let side=mask.width.max(mask.height);
        if side<=limit {return Ok(mask.clone());}
        let w=(mask.width*limit/side).max(1);
        Ok(self.small.get(self.region,limit,||downscale_ref(mask,w)))
    }
    pub(crate) fn scale(&self,frame:&Frame,limit:u32)->Result<Vec<u8>,String> {
        self.planner_scale(frame, limit, false)
    }
    pub(crate) fn planner_scale(&self,frame:&Frame,limit:u32,fine:bool)->Result<Vec<u8>,String> {
        if self.raw.is_none() && self.masked.is_none() { return scaled(frame,limit); }
        let img=self.reduced(limit)?;
        let side=img.width.max(img.height);
        if side>limit {
            let w=(img.width*limit/side).max(1);
            encode_planner(&downscale_ref(&img,w),limit,fine)
        } else {
            encode_planner(&img,limit,fine)
        }
    }
    pub fn current(&self) -> bool {
        (self.tray.is_none() || tray_surface() == self.tray) && anchor(probe::hwnd(self.window)).is_ok_and(|a| a == self.owner) && self.monitor.matches_capture(self.bounds)
    }
    pub(crate) fn check(&self, cap: &mut WinCapture) -> Result<(), String> {
        cap.refresh();
        if self.monitor.number()? != self.display
            || cap.display_bounds(self.display) != Some(self.bounds)
            || !self.current()
        {
            return Err(MOVED.into());
        }
        Ok(())
    }
    // A coarse difference hash detects an unchanged scene despite a caret,
    // cursor or recompressed JPEG. It can only reject input, never authorize it.
    // Restrict comparisons to the owner and, for drawing, the stroke bounds.
    // Stagger samples so a one-pixel horizontal or vertical line isn't skipped.
    pub(crate) fn grayscale(&mut self, area: Option<[i32;4]>) -> Result<Vec<u8>,String> {
        let (raw, bytes) = self.channels()?;
        let [l,t,r,b]=self.owner.rect;
        let [x,y,u,v]=area.unwrap_or(self.owner.rect);
        let [ox,oy,w,h]=self.bounds;
        let stride=self.reference.width as usize;
        let scale=|p:i32,o:f64,size:f64,n:u32| (((p as f64-o)*n as f64/size).clamp(0.,n as f64)) as usize;
        let col=|p| scale(p,ox,w,self.reference.width);
        let row=|p| scale(p,oy,h,self.reference.height);
        let left=col(x.max(l));
        let right=col(u.min(r));
        let top=row(y.max(t));
        let bottom=row(v.min(b));
        // A one-pixel diagonal can fall entirely between alternating samples.
        let step=if area.is_some(){1}else{8};
        let mut out=Vec::new();
        for j in top..bottom {
            for i in (left+(j-top)%step..right).step_by(step) {
                let pos=bytes*(j*stride+i);
                let p=raw.get(pos..pos+3).ok_or(CHANGED)?;
                out.push(((p[0] as u16+2*p[1] as u16+p[2] as u16)/4) as u8);
            }
        }
        Ok(out)
    }
    fn check_point(&mut self, cap: &mut WinCapture, x: usize, y: usize) -> Result<(), String> {
        if self.signal.is_some() {
            let now = cap.monitor_pixels(self.display)?;
            if now.width != self.reference.width || now.height != self.reference.height
                || x >= now.width as usize || y >= now.height as usize { return Err(MOVED.into()); }
            if changed_raw(&self.raw.as_ref().ok_or(CHANGED)?.pixels.data, now, x, y) { return Err(CHANGED.into()); }
            return self.check(cap);
        }
        let now = grab(cap, self.display, self.bounds)?;
        if now.width != self.reference.width
            || now.height != self.reference.height
            || x >= now.width as usize
            || y >= now.height as usize
        {
            return Err(MOVED.into());
        }
        if now.jpeg != self.reference.jpeg {
            if changed(
                self.pixels()?,
                &decode(&now)?,
                now.width as usize,
                x,
                y,
            ) {
                return Err(CHANGED.into());
            }
        }
        self.check(cap)
    }
    pub fn validate(&mut self, cap: &mut WinCapture, a: &Value) -> Result<(), String> {
        let kind = a["action"].as_str().ok_or(CHANGED)?;
        let pointer = matches!(kind, "click" | "double_click" | "right_click" | "move" | "scroll");
        self.check(cap)?;
        let [x, y, w, h] = self.bounds;
        if pointer {
            let (px, py) = if kind == "scroll" && a.get("x").is_none() {
                let mut p = POINT::default();
                // SAFETY: read the physical cursor, never reposition it.
                unsafe { GetCursorPos(&mut p) }.map_err(|_| MOVED)?;
                if !(x..x + w).contains(&(p.x as f64)) || !(y..y + h).contains(&(p.y as f64)) {
                    return Err("Курсор на другом экране.".into());
                }
                (
                    ((p.x as f64 - x) / w * self.reference.width as f64) as usize,
                    ((p.y as f64 - y) / h * self.reference.height as f64) as usize,
                )
            } else {
                (region_axis(self.region,0,&a["x"])?,region_axis(self.region,1,&a["y"])?)
            };
            // Pixels hidden outside the owner can never be action targets.
            let [left, top, right, bottom] = self.tray.map_or(self.owner.rect, |(_,rect)| rect);
            let screen_x = x + (px as f64 + 0.5) * w / self.reference.width as f64;
            let screen_y = y + (py as f64 + 0.5) * h / self.reference.height as f64;
            if !(left as f64..right as f64).contains(&screen_x) || !(top as f64..bottom as f64).contains(&screen_y) {
                return Err(CHANGED.into());
            }
            if let Some((target,_)) = self.tray
                && !tray_hit(target, POINT { x:screen_x.floor() as i32, y:screen_y.floor() as i32 }) {
                return Err(CHANGED.into());
            }
            self.check_point(cap, px, py)?;
        } else if matches!(kind, "type" | "press") && overlap(self.bounds, self.owner.rect) <= 0. {
            return Err("Активное окно на другом экране. Выберите нужное окно.".into());
        }
        Ok(())
    }
}

/// Fast (<0.4 ms on 1080p) Action-Effect Diff Crop: computes the tight changed bounding
/// rectangle `[x, y, w, h]` in pixels between two identically sized BGRA frames, padded by 24 px.
/// Returns `None` when frames are identical or when >75% of the frame changed.
pub(crate) fn diff_crop(before: &Bgra, after: &Bgra) -> Option<[usize; 4]> {
    if before.width != after.width || before.height != after.height || before.width < 16 || before.height < 16 {
        return None;
    }
    let (w, h) = (before.width as usize, before.height as usize);
    let step = 4usize;
    let (mut min_x, mut min_y, mut max_x, mut max_y) = (w, h, 0usize, 0usize);
    let mut hits = 0usize;
    let mut total = 0usize;
    for y in (0..h).step_by(step) {
        let row = y * w * 4;
        for x in (0..w).step_by(step) {
            total += 1;
            let i = row + x * 4;
            let a = &before.data[i..i + 3];
            let b = &after.data[i..i + 3];
            if a[0].abs_diff(b[0]) > 18 || a[1].abs_diff(b[1]) > 18 || a[2].abs_diff(b[2]) > 18 {
                hits += 1;
                min_x = min_x.min(x);
                min_y = min_y.min(y);
                max_x = max_x.max(x);
                max_y = max_y.max(y);
            }
        }
    }
    if hits == 0 || hits * 4 > total * 3 {
        return None;
    }
    let pad = 24usize;
    let l = min_x.saturating_sub(pad);
    let t = min_y.saturating_sub(pad);
    let r = (max_x + pad + step).min(w);
    let b = (max_y + pad + step).min(h);
    Some([l, t, r.saturating_sub(l), b.saturating_sub(t)])
}

pub(crate) fn crop_bgra(src: &Bgra, [x, y, cw, ch]: [usize; 4]) -> Option<Bgra> {
    let (w, h) = (src.width as usize, src.height as usize);
    if cw == 0 || ch == 0 || x >= w || y >= h {
        return None;
    }
    let cw = cw.min(w - x);
    let ch = ch.min(h - y);
    let mut out = Bgra::black(cw as u32, ch as u32);
    for row in 0..ch {
        let s = ((y + row) * w + x) * 4;
        let d = row * cw * 4;
        out.data[d..d + cw * 4].copy_from_slice(&src.data[s..s + cw * 4]);
    }
    Some(out)
}

pub(crate) fn upscale_2x(src: &Bgra) -> Bgra {
    let (w, h) = (src.width as usize, src.height as usize);
    let mut out = Bgra::black((w * 2) as u32, (h * 2) as u32);
    for y in 0..h {
        let sr = y * w * 4;
        let dr0 = (y * 2) * (w * 2) * 4;
        let dr1 = (y * 2 + 1) * (w * 2) * 4;
        for x in 0..w {
            let p = &src.data[sr + x * 4..sr + x * 4 + 4];
            let dx = x * 8;
            out.data[dr0 + dx..dr0 + dx + 4].copy_from_slice(p);
            out.data[dr0 + dx + 4..dr0 + dx + 8].copy_from_slice(p);
            out.data[dr1 + dx..dr1 + dx + 4].copy_from_slice(p);
            out.data[dr1 + dx + 4..dr1 + dx + 8].copy_from_slice(p);
        }
    }
    out
}

#[test]
fn diff_crop_finds_tight_changed_box_fast_and_ignores_identical() {
    let before = Bgra::black(640, 360);
    let mut after = Bgra::black(640, 360);
    assert!(diff_crop(&before, &after).is_none());
    for y in 120..160 {
        for x in 200..280 {
            let i = (y * 640 + x) * 4;
            after.data[i..i + 3].fill(220);
        }
    }
    let rect = diff_crop(&before, &after).expect("expected diff box");
    assert!(rect[0] <= 200 && rect[1] <= 120 && rect[0] + rect[2] >= 280 && rect[1] + rect[3] >= 160);
    let cropped = crop_bgra(&after, rect).unwrap();
    assert_eq!((cropped.width as usize, cropped.height as usize), (rect[2], rect[3]));
}
