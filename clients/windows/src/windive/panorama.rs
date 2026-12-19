//! Physical monitor selection for local commands and cloud planning.
//! Only the initial frame is submitted. Later pixels never leave this thread.
mod local;
mod marks;
pub use local::{Selection, View};

use freefall_client_core::{
    backend::{Capture, Frame},
    privacy::CapturePlan,
    protocol::DisplayInfo,
};
use freefall_windows::win::probe;
use serde_json::Value;
use windows::Win32::{
    Foundation::{HWND, POINT, RECT},
    Graphics::Dwm::{DWMWA_EXTENDED_FRAME_BOUNDS, DwmGetWindowAttribute},
    Graphics::Imaging::{
        CLSID_WICImagingFactory, GUID_WICPixelFormat24bppBGR, IWICImagingFactory, WICConvertBitmapSource,
        WICDecodeMetadataCacheOnDemand,
    },
    System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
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
        let f: IWICImagingFactory =
            CoCreateInstance(&CLSID_WICImagingFactory, None, CLSCTX_INPROC_SERVER).map_err(|_| CHANGED)?;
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

/// Always derive the small model image from the exact same validated frame.
pub fn preview(frame: &Frame) -> Result<Vec<u8>, String> {
    scaled(frame, 768)
}

// Rescale the masked frame or active crop. Hit testing continues to
// use the original monitor bounds and the original full resolution JPEG.
pub fn scaled(frame: &Frame, limit: u32) -> Result<Vec<u8>, String> {
    if frame.width.max(frame.height)<=limit {return Ok(frame.jpeg.clone());}
    scale_pixels(frame,limit,&decode(frame)?)
}

fn scale_pixels(frame:&Frame,limit:u32,bgr:&[u8])->Result<Vec<u8>,String>{
    use freefall_windows::{
        frame::{Bgra, downscale},
        win::jpeg::Jpeg,
    };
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
    Jpeg::new()?.encode(&small)
}

// Compare only the destination against the frame used for planning. Other
// windows, animations and intermediate frames never contribute to this score.
fn changed(a: &[u8], b: &[u8], width: usize, x: usize, y: usize) -> bool {
    let height = a.len() / (width * 3);
    let radius = TILE / 2;
    let (l, r) = (x.saturating_sub(radius), (x + radius).min(width));
    let (t, bottom) = (y.saturating_sub(radius), (y + radius).min(height));
    let threshold = ((r - l) * (bottom - t) / 16).max(1);
    let mut count = 0;
    for row in t..bottom {
        for col in l..r {
            let off = (row * width + col) * 3;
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

pub struct Scene {
    pub bounds: [f64; 4],
    pub image_bounds: [f64; 4],
    region: [usize; 4],
    pub window: isize,
    pub display: u32,
    monitor: Selection,
    owner: Anchor,
    reference: Frame,
    initial_pixels: Decoded,
    // Keep the masked image separate. Unmasked reference pixels are never sent.
    masked: Option<freefall_windows::frame::Bgra>,
}
fn grab(cap: &mut dyn Capture, display: u32, bounds: [f64; 4]) -> Result<Frame, String> {
    cap.grab(
        display,
        &CapturePlan {
            region: bounds,
            keep: None,
            windows: None,
        },
    )
}
impl Scene {
    pub fn capture(cap: &mut dyn Capture, requested: u32) -> Result<(Self, Frame), String> {
        Self::capture_mode(cap,requested,false)
    }
    pub fn capture_mode(cap:&mut dyn Capture,requested:u32,crop:bool)->Result<(Self,Frame),String>{
        cap.refresh();
        cap.discard_pending();
        // SAFETY: the handle is validated by anchor and rechecked after capture.
        let window = unsafe { GetForegroundWindow() };
        let owner = anchor(window)?;
        let display = select(&cap.displays(), owner.rect, requested).ok_or(NO_SCREEN)?;
        let bounds = cap.display_bounds(display).ok_or(NO_SCREEN)?;
        let monitor = Selection::choose(display as usize)?;
        if !monitor.matches_capture(bounds) {
            return Err(MOVED.into());
        }
        let frame = grab(cap, display, bounds)?;
        if frame.width == 0 || frame.height == 0 || frame.width as u64 * frame.height as u64 > 22_000_000 {
            return Err(NO_SCREEN.into());
        }
        let mut scene = Self {
            bounds,
            window:window.0 as isize,
            display,
            monitor,
            owner,
            image_bounds: bounds,
            region:[0,0,frame.width as usize,frame.height as usize],
            reference: frame.clone(),
            initial_pixels: Default::default(),
            masked: None,
        };
        scene.check(cap)?;
        // Preserve monitor coordinates while keeping unrelated windows out of the image.
        let mut frame = frame;
        let [ox, oy, w, h] = bounds;
        let [l, t, r, b] = scene.owner.rect;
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
        if (left, top, right, bottom) != (0, 0, width, height) {
            use freefall_windows::{frame::Bgra, win::jpeg::Jpeg};
            let src = decode(&frame)?;
            // The reference, bounds and check_point stay at full monitor resolution.
            // Crop only the outgoing frame and describe that exact pixel grid to UIA.
            if crop && (right-left)*(bottom-top)*10 < width*height*7 && right-left>=32 && bottom-top>=32 {
                scene.region=[left,top,right-left,bottom-top];
                scene.image_bounds=[ox+left as f64*w/width as f64,oy+top as f64*h/height as f64,
                    (right-left) as f64*w/width as f64,(bottom-top) as f64*h/height as f64];
                frame.width=(right-left) as u32;
                frame.height=(bottom-top) as u32;
            }
            let [dx,dy,stride,_]=scene.region;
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
            frame.jpeg = Jpeg::new()?.encode(&dst)?;
            scene.masked=Some(dst);
            let _=scene.initial_pixels.set(Ok(src));
        }
        Ok((scene, frame))
    }
    fn pixels(&self) -> Result<&[u8],String> {
        cached_pixels(&self.initial_pixels,||decode(&self.reference))
    }
    pub(crate) fn scale(&self, frame:&Frame,limit:u32)->Result<Vec<u8>,String> {
        if frame.width.max(frame.height)<=limit {return Ok(frame.jpeg.clone());}
        if let Some(mask)=&self.masked {
            use freefall_windows::{frame::{Bgra,downscale},win::jpeg::Jpeg};
            let w=(frame.width*limit/frame.width.max(frame.height)).max(1);
            let pixels=Bgra{width:frame.width,height:frame.height,data:mask.data.clone()};
            return Jpeg::new()?.encode(&downscale(pixels,w));
        }
        scale_pixels(frame,limit,self.pixels()?)
    }
    pub fn current(&self) -> bool {
        anchor(probe::hwnd(self.window)).is_ok_and(|a| a == self.owner) && self.monitor.matches_capture(self.bounds)
    }
    fn check(&self, cap: &mut dyn Capture) -> Result<(), String> {
        cap.refresh();
        if self.monitor.number()? != self.display
            || cap.display_bounds(self.display) != Some(self.bounds)
            || anchor(probe::hwnd(self.window))? != self.owner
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
        let raw=self.pixels()?;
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
        let step=if area.is_some(){2}else{8};
        let mut out=Vec::new();
        for j in top..bottom {
            for i in (left+(j-top)%step..right).step_by(step) {
                let pos=3*(j*stride+i);
                let p=raw.get(pos..pos+3).ok_or(CHANGED)?;
                out.push(((p[0] as u16+2*p[1] as u16+p[2] as u16)/4) as u8);
            }
        }
        Ok(out)
    }
    pub(crate) fn layout_hash(&mut self) -> Result<u128, String> {
        let raw = self.pixels()?;
        let stride = self.reference.width as usize;
        let [x,y,w,h] = self.region;
        let mut rows = [[0i32;17];8];
        for dy in (0..h).step_by((h/128).max(1)) {
            for dx in (0..w).step_by((w/272).max(1)) {
                let pos = 3*((y+dy)*stride+x+dx);
                let p = raw.get(pos..pos+3).ok_or(CHANGED)?;
                rows[dy*8/h][dx*17/w] += i32::from(p[0])+i32::from(p[1])+i32::from(p[2]);
            }
        }
        let mut bits = 0u128;
        for row in rows {
            for pair in row.windows(2) {
                bits = (bits<<1) | u128::from(pair[1]-pair[0]>384);
            }
        }
        Ok(bits)
    }
    fn check_point(&mut self, cap: &mut dyn Capture, x: usize, y: usize) -> Result<(), String> {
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
    pub fn validate(&mut self, cap: &mut dyn Capture, a: &Value) -> Result<(), String> {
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
            let [left, top, right, bottom] = self.owner.rect;
            let screen_x = x + (px as f64 + 0.5) * w / self.reference.width as f64;
            let screen_y = y + (py as f64 + 0.5) * h / self.reference.height as f64;
            if !(left as f64..right as f64).contains(&screen_x) || !(top as f64..bottom as f64).contains(&screen_y) {
                return Err(CHANGED.into());
            }
            self.check_point(cap, px, py)?;
        } else if matches!(kind, "type" | "press") && overlap(self.bounds, self.owner.rect) <= 0. {
            return Err("Активное окно на другом экране. Выберите нужное окно.".into());
        }
        Ok(())
    }
}
