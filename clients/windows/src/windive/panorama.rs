//! Physical monitor selection for local commands and cloud planning.
//! Only the initial frame is submitted. Later pixels never leave this thread.
mod local;
pub use local::{Selection, View};

use freefall_client_core::{
    backend::{Capture, Frame},
    privacy::CapturePlan,
    protocol::DisplayInfo,
};
use freefall_windows::win::probe;
use serde_json::Value;
use std::time::{Duration, Instant};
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
    use freefall_windows::{
        frame::{Bgra, downscale},
        win::jpeg::Jpeg,
    };
    let side = frame.width.max(frame.height);
    if side <= 768 {
        return Ok(frame.jpeg.clone());
    }
    let w = (frame.width * 768 / side).max(1);
    let bgr = decode(frame)?;
    let mut pixels = Bgra::black(frame.width, frame.height);
    for (dst, src) in pixels.data.chunks_exact_mut(4).zip(bgr.chunks_exact(3)) {
        dst[..3].copy_from_slice(src);
    }
    let small = downscale(pixels, w);
    if small.width.max(small.height) > 768 {
        return Err(CHANGED.into());
    }
    Jpeg::new()?.encode(&small)
}

struct Changes {
    width: usize,
    height: usize,
    dirty: Vec<bool>,
}
impl Changes {
    fn new(width: usize, height: usize) -> Self {
        Self {
            width,
            height,
            dirty: vec![false; width.div_ceil(TILE) * height.div_ceil(TILE)],
        }
    }
    fn mark(&mut self, a: &[u8], b: &[u8]) {
        let cols = self.width.div_ceil(TILE);
        for (index, flag) in self.dirty.iter_mut().enumerate() {
            if *flag {
                continue;
            }
            let x = index % cols * TILE;
            let y = index / cols * TILE;
            let right = (x + TILE).min(self.width);
            let bottom = (y + TILE).min(self.height);
            // Ignore JPEG noise and a blinking single-pixel caret. A changed
            // control stays dirty even if its old appearance returns later.
            let threshold = ((right - x) * (bottom - y) / 16).max(1);
            let mut count = 0;
            'rows: for row in y..bottom {
                for col in x..right {
                    let n = (row * self.width + col) * 3;
                    if (0..3).any(|j| a[n + j].abs_diff(b[n + j]) > 40) {
                        count += 1;
                        if count >= threshold {
                            *flag = true;
                            break 'rows;
                        }
                    }
                }
            }
        }
    }
    fn changed_at(&self, x: usize, y: usize) -> bool {
        if x >= self.width || y >= self.height {
            return true;
        }
        let cols = self.width.div_ceil(TILE);
        let r = TILE / 2;
        (y.saturating_sub(r) / TILE..=(y + r).min(self.height - 1) / TILE).any(|row| {
            (x.saturating_sub(r) / TILE..=(x + r).min(self.width - 1) / TILE).any(|col| self.dirty[row * cols + col])
        })
    }
    fn replaced(&self) -> bool {
        // A one-pixel edge strip must not count as a full 24-pixel tile.
        let cols = self.width.div_ceil(TILE);
        let mut area = 0;
        for (idx, dirty) in self.dirty.iter().enumerate() {
            if *dirty {
                let w = (self.width - idx % cols * TILE).min(TILE);
                let h = (self.height - idx / cols * TILE).min(TILE);
                area += w * h;
            }
        }
        area * 3 > self.width * self.height
    }
}

pub struct Scene {
    pub bounds: [f64; 4],
    pub window: HWND,
    pub display: u32,
    monitor: Selection,
    owner: Anchor,
    reference: Frame,
    initial_pixels: Option<Vec<u8>>,
    previous: Vec<u8>,
    changes: Changes,
    last_check: Instant,
    acted: bool,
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
            window,
            display,
            monitor,
            owner,
            reference: frame.clone(),
            initial_pixels: None,
            previous: Vec::new(),
            changes: Changes::new(frame.width as usize, frame.height as usize),
            last_check: Instant::now(),
            acted: false,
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
            let mut dst = Bgra::black(frame.width, frame.height);
            for y in top..bottom {
                let start = y * width + left;
                let end = y * width + right;
                for (pixel, bgr) in dst.data[start * 4..end * 4]
                    .chunks_exact_mut(4)
                    .zip(src[start * 3..end * 3].chunks_exact(3))
                {
                    pixel[..3].copy_from_slice(bgr);
                }
            }
            frame.jpeg = Jpeg::new()?.encode(&dst)?;
            scene.initial_pixels = Some(src);
        }
        Ok((scene, frame))
    }
    pub fn current(&self) -> bool {
        anchor(self.window).is_ok_and(|a| a == self.owner) && self.monitor.matches_capture(self.bounds)
    }
    fn check(&self, cap: &mut dyn Capture) -> Result<(), String> {
        cap.refresh();
        if self.monitor.number()? != self.display
            || cap.display_bounds(self.display) != Some(self.bounds)
            || anchor(self.window)? != self.owner
        {
            return Err(MOVED.into());
        }
        Ok(())
    }
    fn sample(&mut self, cap: &mut dyn Capture) -> Result<(), String> {
        self.check(cap)?;
        let now = grab(cap, self.display, self.bounds)?;
        if now.width != self.reference.width || now.height != self.reference.height {
            return Err(MOVED.into());
        }
        if now.jpeg != self.reference.jpeg && now.jpeg != self.previous {
            if self.initial_pixels.is_none() {
                self.initial_pixels = Some(decode(&self.reference)?)
            }
            let current = decode(&now)?;
            self.changes
                .mark(self.initial_pixels.as_deref().ok_or(CHANGED)?, &current);
            self.previous = now.jpeg;
        }
        self.last_check = Instant::now();
        if self.changes.replaced() {
            return Err(CHANGED.into());
        }
        self.check(cap)
    }
    pub fn poll(&mut self, cap: &mut dyn Capture) -> Result<(), String> {
        // The cloud worker polls cancellation at 20 ms. Don't encode at that
        // rate: static WGC frames reuse the JPEG, animations are capped here.
        if self.last_check.elapsed() >= Duration::from_millis(320) {
            self.sample(cap)?
        }
        Ok(())
    }
    pub fn validate(&mut self, cap: &mut dyn Capture, a: &Value) -> Result<(), String> {
        let kind = a["action"].as_str().ok_or(CHANGED)?;
        let pointer = matches!(kind, "click" | "double_click" | "right_click" | "move" | "scroll");
        if pointer || (!self.acted && matches!(kind, "done" | "say" | "answer" | "press" | "type")) {
            self.sample(cap)?;
        } else {
            self.check(cap)?
        }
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
                let axis = |key: &str, size: u32| -> Result<usize, String> {
                    let n = a[key].as_u64().filter(|n| *n <= 1000).ok_or(CHANGED)?;
                    Ok(((n * (size as u64 - 1) + 500) / 1000) as usize)
                };
                (axis("x", self.reference.width)?, axis("y", self.reference.height)?)
            };
            // Pixels hidden outside the owner can never be action targets.
            let [left, top, right, bottom] = self.owner.rect;
            let screen_x = x + (px as f64 + 0.5) * w / self.reference.width as f64;
            let screen_y = y + (py as f64 + 0.5) * h / self.reference.height as f64;
            if !(left as f64..right as f64).contains(&screen_x) || !(top as f64..bottom as f64).contains(&screen_y) {
                return Err(CHANGED.into());
            }
            if self.changes.changed_at(px, py) {
                return Err(CHANGED.into());
            }
        } else if matches!(kind, "type" | "press") && overlap(self.bounds, self.owner.rect) <= 0. {
            return Err("Активное окно на другом экране. Выберите нужное окно.".into());
        }
        self.acted = true;
        Ok(())
    }
}
