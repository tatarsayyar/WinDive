//! Compact, non-activating voice overlay and the shared physical-pixel PNG surface.
use crate::{R, Trigger, memory, wide};
use std::{cell::RefCell, ffi::c_void, io, os::windows::ffi::OsStrExt, path::Path, ptr};
use windows::Win32::Graphics::Gdi::HDC;

type Handle = *mut c_void;
#[repr(C)]
#[derive(Clone, Copy, Default, Debug, PartialEq, Eq)]
struct Point {
    x: i32,
    y: i32,
}
#[repr(C)]
#[derive(Clone, Copy, Default, Debug)]
struct Rect {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}
#[repr(C)]
struct BitmapInfo {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bits: u16,
    compression: u32,
    image: u32,
    xppm: i32,
    yppm: i32,
    used: u32,
    important: u32,
    colors: [u32; 3],
}
#[repr(C)]
struct Paint {
    dc: Handle,
    erase: i32,
    rect: Rect,
    restore: i32,
    inc_update: i32,
    reserved: [u8; 32],
}
#[repr(C)]
struct WndClass {
    style: u32,
    proc: Option<unsafe extern "system" fn(Handle, u32, usize, isize) -> isize>,
    cls_extra: i32,
    wnd_extra: i32,
    instance: Handle,
    icon: Handle,
    cursor: Handle,
    background: Handle,
    menu: *const u16,
    class: *const u16,
}
#[repr(C)]
struct MonitorInfo {
    size: u32,
    monitor: Rect,
    work: Rect,
    flags: u32,
}
#[repr(C)]
struct GdiStartup {
    version: u32,
    callback: Handle,
    suppress_background: i32,
    suppress_codecs: i32,
}
#[repr(C)]
struct Guid {
    a: u32,
    b: u16,
    c: u16,
    d: [u8; 8],
}
const PNG_CODEC: Guid = Guid {
    a: 0x557cf406,
    b: 0x1a04,
    c: 0x11d3,
    d: [0x9a, 0x73, 0, 0, 0xf8, 0x1e, 0xf3, 0x2e],
};

#[link(name = "user32")]
unsafe extern "system" {
    fn GetDC(w: Handle) -> Handle;
    fn ReleaseDC(w: Handle, dc: Handle) -> i32;
    fn BeginPaint(w: Handle, ps: *mut Paint) -> Handle;
    fn EndPaint(w: Handle, ps: *const Paint) -> i32;
    fn FillRect(dc: Handle, rect: *const Rect, brush: Handle) -> i32;
    fn DrawTextW(dc: Handle, text: *const u16, count: i32, rect: *mut Rect, format: u32) -> i32;
    fn RegisterClassW(wc: *const WndClass) -> u16;
    fn CreateWindowExW(
        ex: u32,
        class: *const u16,
        title: *const u16,
        style: u32,
        x: i32,
        y: i32,
        width: i32,
        height: i32,
        parent: Handle,
        menu: Handle,
        instance: Handle,
        param: Handle,
    ) -> Handle;
    fn DefWindowProcW(w: Handle, msg: u32, wp: usize, lp: isize) -> isize;
    fn ShowWindow(w: Handle, cmd: i32) -> i32;
    fn SetWindowPos(w: Handle, after: Handle, x: i32, y: i32, cx: i32, cy: i32, flags: u32) -> i32;
    fn SetWindowDisplayAffinity(w: Handle, affinity: u32) -> i32;
    fn SetWindowRgn(w: Handle, region: Handle, redraw: i32) -> i32;
    fn InvalidateRect(w: Handle, rect: *const Rect, erase: i32) -> i32;
    fn GetWindowRect(w: Handle, rect: *mut Rect) -> i32;
    fn GetCursorPos(p: *mut Point) -> i32;
    fn SetCapture(w: Handle) -> Handle;
    fn ReleaseCapture() -> i32;
    fn GetSystemMetrics(index: i32) -> i32;
    fn MonitorFromPoint(p: Point, flags: u32) -> Handle;
    fn GetMonitorInfoW(monitor: Handle, info: *mut MonitorInfo) -> i32;
    fn GetDpiForWindow(w: Handle) -> u32;
    fn LoadCursorW(instance: Handle, name: *const u16) -> Handle;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetModuleHandleW(name: *const u16) -> Handle;
}
#[link(name = "gdi32")]
unsafe extern "system" {
    fn CreateCompatibleDC(dc: Handle) -> Handle;
    fn DeleteDC(dc: Handle) -> i32;
    fn CreateDIBSection(
        dc: Handle,
        info: *const BitmapInfo,
        usage: u32,
        bits: *mut *mut c_void,
        section: Handle,
        offset: u32,
    ) -> Handle;
    fn SelectObject(dc: Handle, object: Handle) -> Handle;
    fn DeleteObject(object: Handle) -> i32;
    fn SaveDC(dc: Handle) -> i32;
    fn RestoreDC(dc: Handle, saved: i32) -> i32;
    fn GdiFlush() -> i32;
    fn CreateSolidBrush(color: u32) -> Handle;
    fn GetStockObject(index: i32) -> Handle;
    fn RoundRect(dc: Handle, left: i32, top: i32, right: i32, bottom: i32, ew: i32, eh: i32) -> i32;
    fn Ellipse(dc: Handle, left: i32, top: i32, right: i32, bottom: i32) -> i32;
    fn CreateFontW(
        height: i32,
        width: i32,
        escapement: i32,
        orientation: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strike: u32,
        charset: u32,
        out: u32,
        clip: u32,
        quality: u32,
        pitch: u32,
        face: *const u16,
    ) -> Handle;
    fn SetTextColor(dc: Handle, color: u32) -> u32;
    fn SetBkMode(dc: Handle, mode: i32) -> i32;
    fn CreateRoundRectRgn(left: i32, top: i32, right: i32, bottom: i32, width: i32, height: i32) -> Handle;
    fn CombineRgn(dest: Handle, a: Handle, b: Handle, mode: i32) -> i32;
}
#[link(name = "gdiplus")]
unsafe extern "system" {
    fn GdiplusStartup(token: *mut usize, input: *const GdiStartup, output: Handle) -> i32;
    fn GdiplusShutdown(token: usize);
    fn GdipCreateBitmapFromHBITMAP(bitmap: Handle, palette: Handle, image: *mut Handle) -> i32;
    fn GdipSaveImageToFile(image: Handle, name: *const u16, codec: *const Guid, params: Handle) -> i32;
    fn GdipDisposeImage(image: Handle) -> i32;
}

fn err(message: &str) -> Box<dyn std::error::Error + Send + Sync> {
    io::Error::other(message.to_owned()).into()
}
fn winerr() -> Box<dyn std::error::Error + Send + Sync> {
    io::Error::last_os_error().into()
}

// Own the selected bitmap and the DC even if the caller's painter unwinds.
struct Surface {
    dc: Handle,
    bitmap: Handle,
    old: Handle,
    saved: i32,
}
impl Drop for Surface {
    fn drop(&mut self) {
        unsafe {
            if self.saved != 0 {
                RestoreDC(self.dc, self.saved);
            }
            if !self.old.is_null() {
                SelectObject(self.dc, self.old);
            }
            if !self.bitmap.is_null() {
                DeleteObject(self.bitmap);
            }
            if !self.dc.is_null() {
                DeleteDC(self.dc);
            }
        }
    }
}
struct GdiPlus(usize);
impl Drop for GdiPlus {
    fn drop(&mut self) {
        unsafe { GdiplusShutdown(self.0) }
    }
}
struct Image(Handle);
impl Drop for Image {
    fn drop(&mut self) {
        unsafe {
            GdipDisposeImage(self.0);
        }
    }
}

/// Paint to an opaque 32-bit, top-down DIB in physical pixels, then encode PNG.
/// The HDC and its selected bitmap are valid only for the duration of `paint`.
pub fn png(path: &Path, width: i32, height: i32, paint: impl FnOnce(HDC)) -> R {
    let (surface, _) = surface(width, height, paint)?;
    unsafe {
        let mut token = 0;
        let startup = GdiStartup {
            version: 1,
            callback: ptr::null_mut(),
            suppress_background: 0,
            suppress_codecs: 0,
        };
        let status = GdiplusStartup(&mut token, &startup, ptr::null_mut());
        if status != 0 {
            return Err(err(&format!("GDI+ startup failed ({status})")));
        }
        let _gdi = GdiPlus(token);
        let mut image = ptr::null_mut();
        let status = GdipCreateBitmapFromHBITMAP(surface.bitmap, ptr::null_mut(), &mut image);
        if status != 0 || image.is_null() {
            return Err(err(&format!("GDI+ bitmap failed ({status})")));
        }
        let _image = Image(image);
        let name: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        if name[..name.len() - 1].contains(&0) {
            return Err(err("invalid PNG path"));
        }
        let status = GdipSaveImageToFile(image, name.as_ptr(), &PNG_CODEC, ptr::null_mut());
        if status != 0 {
            return Err(err(&format!("PNG save failed ({status})")));
        }
        Ok(())
    }
}

pub fn pixels(width: i32, height: i32, paint: impl FnOnce(HDC)) -> R<Vec<u32>> {
    let (_surface, bits) = surface(width, height, paint)?;
    Ok(unsafe { std::slice::from_raw_parts(bits, (width * height) as usize) }.to_vec())
}
fn surface(width: i32, height: i32, paint: impl FnOnce(HDC)) -> R<(Surface, *const u32)> {
    if width <= 0 || height <= 0 || (width as i64) * (height as i64) > 64 * 1024 * 1024 {
        return Err(err("invalid PNG dimensions"));
    }
    unsafe {
        let dc = CreateCompatibleDC(ptr::null_mut());
        if dc.is_null() {
            return Err(winerr());
        }
        let mut surface = Surface {
            dc,
            bitmap: ptr::null_mut(),
            old: ptr::null_mut(),
            saved: 0,
        };
        let info = BitmapInfo {
            size: 40,
            width,
            height: -height,
            planes: 1,
            bits: 32,
            compression: 0,
            image: 0,
            xppm: 0,
            yppm: 0,
            used: 0,
            important: 0,
            colors: [0; 3],
        };
        let mut bits = ptr::null_mut();
        surface.bitmap = CreateDIBSection(dc, &info, 0, &mut bits, ptr::null_mut(), 0);
        if surface.bitmap.is_null() || bits.is_null() {
            return Err(winerr());
        }
        surface.old = SelectObject(dc, surface.bitmap);
        if surface.old.is_null() || surface.old as isize == -1 {
            surface.old = ptr::null_mut();
            return Err(err("cannot select PNG bitmap"));
        }
        // Initialize all pixels, including their unused alpha byte, deterministically.
        ptr::write_bytes(bits, 255, (width as usize) * (height as usize) * 4);
        surface.saved = SaveDC(dc);
        if surface.saved == 0 {
            return Err(err("cannot save PNG drawing state"));
        }
        paint(HDC(dc));
        RestoreDC(dc, surface.saved);
        surface.saved = 0;
        GdiFlush();
        SelectObject(dc, surface.old);
        surface.old = ptr::null_mut();
        Ok((surface, bits.cast()))
    }
}

const CARD_WIDTH: i32 = 392;
const WORD_WRAP: u32 = 0x10 | 0x800; // DT_WORDBREAK | DT_NOPREFIX
fn scale(v: i32, dpi: u32) -> i32 {
    ((v as i64 * dpi as i64 + 48) / 96).clamp(1, i32::MAX as i64) as i32
}
fn px(v: i32, dpi: u32) -> i32 {
    if v == 0 { 0 } else { scale(v, dpi) }
}

// Strip separately-delimited diagnostics, not arbitrary prose containing numbers.
fn quiet_text(input: &str) -> String {
    let mut out = Vec::new();
    for segment in input.split(['\n', '\r', '|', '•', '·']) {
        let s = segment.trim();
        if s.is_empty() {
            continue;
        }
        let lower = s.to_lowercase();
        let technical = [
            "model:",
            "model=",
            "модель:",
            "модель=",
            "step:",
            "step ",
            "шаг:",
            "шаг ",
            "tokens:",
            "tokens=",
            "токены:",
            "elapsed:",
            "latency:",
            "time:",
            "время:",
        ]
        .iter()
        .any(|p| lower.starts_with(p));
        if technical {
            continue;
        }
        let words: Vec<&str> = s
            .split_whitespace()
            .filter(|word| {
                let w = word.trim_matches(|c: char| ",;()[]".contains(c)).to_lowercase();
                let number = w.trim_end_matches(|c: char| c.is_alphabetic() || c == 'с');
                let suffix = &w[number.len()..];
                let metric = !number.is_empty()
                    && number.chars().all(|c| c.is_ascii_digit() || c == '.' || c == ',')
                    && (suffix.is_empty() || ["s", "sec", "secs", "ms", "с", "сек", "мс"].contains(&suffix));
                !metric
                    && !["gpt-", "gemini-", "deepseek-", "claude-"]
                        .iter()
                        .any(|p| w.starts_with(p))
            })
            .collect();
        if !words.is_empty() {
            out.push(words.join(" "));
        }
    }
    out.join(" ")
}
fn normalized(input: &str, quiet: bool) -> String {
    let s: String = input
        .chars()
        .take(8192)
        .map(|c| {
            if c.is_control() && c != '\n' && c != '\r' {
                ' '
            } else {
                c
            }
        })
        .collect();
    if quiet {
        quiet_text(&s)
    } else {
        s.split_whitespace().collect::<Vec<_>>().join(" ")
    }
}

#[derive(Clone, Copy, Debug)]
struct Layout {
    width: i32,
    height: i32,
    bubble: Rect,
    card: Option<Rect>,
    text: Rect,
}
fn layout(dc: Handle, dpi: u32, text: &str) -> Layout {
    unsafe {
        let sc = |n| px(n, dpi);
        let width = sc(CARD_WIDTH);
        let bubble_size = sc(58);
        let bubble = Rect {
            left: (width - bubble_size) / 2,
            top: 0,
            right: (width + bubble_size) / 2,
            bottom: bubble_size,
        };
        let mut result = Layout {
            width,
            height: bubble_size,
            bubble,
            card: None,
            text: Rect::default(),
        };
        if text.is_empty() {
            return result;
        }
        let font = font(dpi);
        let old = if font.is_null() {
            ptr::null_mut()
        } else {
            SelectObject(dc, font)
        };
        let line = measure(dc, "Ag", sc(CARD_WIDTH - 40)).max(sc(16));
        let measured = measure(dc, text, sc(CARD_WIDTH - 40)).max(line);
        if !old.is_null() {
            SelectObject(dc, old);
        }
        if !font.is_null() {
            DeleteObject(font);
        }
        let content = measured.min(line.saturating_mul(5));
        let top = bubble.bottom + sc(10);
        let card = Rect {
            left: 0,
            top,
            right: width,
            bottom: top + content + sc(32),
        };
        result.text = Rect {
            left: sc(20),
            top: top + sc(16),
            right: width - sc(20),
            bottom: top + sc(16) + content,
        };
        result.height = card.bottom;
        result.card = Some(card);
        result
    }
}
unsafe fn measure(dc: Handle, text: &str, width: i32) -> i32 {
    let text: Vec<u16> = text.encode_utf16().collect();
    let mut r = Rect {
        left: 0,
        top: 0,
        right: width,
        bottom: 0,
    };
    unsafe { DrawTextW(dc, text.as_ptr(), text.len() as i32, &mut r, WORD_WRAP | 0x400) };
    r.bottom - r.top
}
unsafe fn font(dpi: u32) -> Handle {
    unsafe {
        CreateFontW(
            -scale(16, dpi),
            0,
            0,
            0,
            400,
            0,
            0,
            0,
            1,
            0,
            0,
            5,
            0,
            wide("Segoe UI").as_ptr(),
        )
    }
}
unsafe fn shape(dc: Handle, r: Rect, radius: i32, color: u32, ellipse: bool) {
    unsafe {
        let brush = CreateSolidBrush(color);
        if brush.is_null() {
            return;
        }
        let prev_brush = SelectObject(dc, brush);
        let prev_pen = SelectObject(dc, GetStockObject(8)); // NULL_PEN
        if ellipse {
            Ellipse(dc, r.left, r.top, r.right, r.bottom);
        } else {
            RoundRect(dc, r.left, r.top, r.right, r.bottom, radius, radius);
        }
        SelectObject(dc, prev_pen);
        SelectObject(dc, prev_brush);
        DeleteObject(brush);
    }
}
unsafe fn render(dc: Handle, dpi: u32, text: &str, l: Layout) {
    unsafe {
        let sc = |n| px(n, dpi);
        shape(dc, l.bubble, sc(58), 0x0019191b, true);
        // A restrained crimson voice mark, wholly inside the bubble.
        let center = (l.bubble.left + l.bubble.right) / 2;
        let cy = (l.bubble.top + l.bubble.bottom) / 2;
        for (i, h) in [10, 18, 24, 15, 9].into_iter().enumerate() {
            let x = center + sc((i as i32) * 5 + 1) - sc(12);
            shape(
                dc,
                Rect {
                    left: x,
                    top: cy - sc(h) / 2,
                    right: x + sc(3),
                    bottom: cy + (sc(h) + 1) / 2,
                },
                sc(3),
                0x002216fa,
                false,
            );
        }
        if let Some(card) = l.card {
            shape(dc, card, sc(24), 0x0019191b, false);
            let f = font(dpi);
            let old = if f.is_null() {
                ptr::null_mut()
            } else {
                SelectObject(dc, f)
            };
            SetBkMode(dc, 1);
            SetTextColor(dc, 0x00f6f6f6);
            let data: Vec<u16> = text.encode_utf16().collect();
            let mut rect = l.text;
            // EDITCONTROL prevents a partially visible sixth line; END_ELLIPSIS marks truncation.
            DrawTextW(
                dc,
                data.as_ptr(),
                data.len() as i32,
                &mut rect,
                WORD_WRAP | 0x2000 | 0x8000,
            );
            if !old.is_null() {
                SelectObject(dc, old);
            }
            if !f.is_null() {
                DeleteObject(f);
            }
        }
    }
}

/// Generate the same physical-pixel renderer used by the live overlay.
pub fn gallery(dir: &Path) -> R {
    std::fs::create_dir_all(dir)?;
    for percent in [100, 125, 150, 200] {
        let dpi = 96 * percent / 100;
        let w = scale(480, dpi);
        let h = scale(250, dpi);
        let text = "Готова помочь. Скажите, что нужно сделать.";
        png(&dir.join(format!("overlay-{percent}.png")), w, h, |dc| unsafe {
            let bg = CreateSolidBrush(0x00f2f2f2);
            if !bg.is_null() {
                FillRect(
                    dc.0,
                    &Rect {
                        left: 0,
                        top: 0,
                        right: w,
                        bottom: h,
                    },
                    bg,
                );
                DeleteObject(bg);
            }
            let saved = SaveDC(dc.0);
            // Translate by using a viewport; the surface itself remains physical pixels.
            SetViewportOrgEx(dc.0, (w - scale(CARD_WIDTH, dpi)) / 2, scale(24, dpi), ptr::null_mut());
            let l = layout(dc.0, dpi, text);
            render(dc.0, dpi, text, l);
            if saved != 0 {
                RestoreDC(dc.0, saved);
            }
        })?;
    }
    Ok(())
}
#[link(name = "gdi32")]
unsafe extern "system" {
    fn SetViewportOrgEx(dc: Handle, x: i32, y: i32, previous: *mut Point) -> i32;
}

#[derive(Clone, Copy)]
struct Drag {
    cursor: Point,
    origin: Point,
    moved: bool,
}
#[derive(Default)]
struct State {
    window: Handle,
    text: String,
    drag: Option<Drag>,
    dpi: u32,
}
thread_local! { static STATE: RefCell<State> = RefCell::new(State::default()); }
const CLASS: &str = "WinDive5Overlay";
const TOPMOST: Handle = -1isize as Handle;
const SWP_NOACTIVATE: u32 = 0x10;
const SWP_NOOWNERZORDER: u32 = 0x200;
fn monitor_work(p: Point) -> Option<Rect> {
    unsafe {
        let monitor = MonitorFromPoint(p, 2);
        let mut info = MonitorInfo {
            size: std::mem::size_of::<MonitorInfo>() as u32,
            monitor: Rect::default(),
            work: Rect::default(),
            flags: 0,
        };
        if !monitor.is_null() && GetMonitorInfoW(monitor, &mut info) != 0 {
            Some(info.work)
        } else {
            None
        }
    }
}
fn clamp_position(p: Point, w: i32, h: i32, work: Rect) -> Point {
    Point {
        x: p.x.clamp(work.left, (work.right - w).max(work.left)),
        y: p.y.clamp(work.top, (work.bottom - h).max(work.top)),
    }
}
unsafe fn region(w: Handle, l: Layout, dpi: u32) -> bool {
    unsafe {
        let b = l.bubble;
        let r = CreateRoundRectRgn(b.left, b.top, b.right + 1, b.bottom + 1, px(58, dpi), px(58, dpi));
        if r.is_null() {
            return false;
        }
        if let Some(c) = l.card {
            let cr = CreateRoundRectRgn(c.left, c.top, c.right + 1, c.bottom + 1, px(24, dpi), px(24, dpi));
            if cr.is_null() {
                DeleteObject(r);
                return false;
            }
            let ok = CombineRgn(r, r, cr, 2); // RGN_OR
            DeleteObject(cr);
            if ok == 0 {
                DeleteObject(r);
                return false;
            }
        }
        if SetWindowRgn(w, r, 1) == 0 {
            DeleteObject(r);
            false
        } else {
            true
        } // ownership transferred
    }
}
unsafe fn make_window() -> Handle {
    unsafe {
        let class = wide(CLASS);
        let instance = GetModuleHandleW(ptr::null());
        let wc = WndClass {
            style: 0,
            proc: Some(window_proc),
            cls_extra: 0,
            wnd_extra: 0,
            instance,
            icon: ptr::null_mut(),
            cursor: LoadCursorW(ptr::null_mut(), 32512usize as *const u16),
            background: ptr::null_mut(),
            menu: ptr::null(),
            class: class.as_ptr(),
        };
        RegisterClassW(&wc); // It may already have been registered on this process.
        let w = CreateWindowExW(
            0x00000008 | 0x00000080 | 0x08000000,
            class.as_ptr(),
            wide("").as_ptr(),
            0x80000000,
            0,
            0,
            1,
            1,
            ptr::null_mut(),
            ptr::null_mut(),
            instance,
            ptr::null_mut(),
        );
        if !w.is_null() && SetWindowDisplayAffinity(w, 0x11) == 0 {
            // Never show an overlay that could be captured.
            DestroyWindow(w);
            return ptr::null_mut();
        }
        w
    }
}
#[link(name = "user32")]
unsafe extern "system" {
    fn DestroyWindow(w: Handle) -> i32;
}

/// Called on the UI thread. Empty input hides the overlay; clicks request Stop.
pub fn show(text: &str, quiet: bool) {
    let mut w = STATE.with(|s| s.borrow().window);
    if text.trim().is_empty() {
        if !w.is_null() {
            unsafe {
                ShowWindow(w, 0);
            }
        }
        return;
    }
    let fresh = w.is_null();
    if fresh {
        w = unsafe { make_window() };
        if w.is_null() {
            return;
        }
        STATE.with(|s| s.borrow_mut().window = w);
    }
    let value = normalized(text, quiet);
    let dpi = unsafe { GetDpiForWindow(w) }.clamp(96, 768);
    STATE.with(|s| {
        let mut s = s.borrow_mut();
        s.text = value.clone();
        s.dpi = dpi;
    });
    unsafe {
        let dc = GetDC(w);
        if dc.is_null() {
            ShowWindow(w, 0);
            return;
        }
        let l = layout(dc, dpi, &value);
        ReleaseDC(w, dc);
        if !region(w, l, dpi) {
            ShowWindow(w, 0);
            return;
        }
        let mut current = Rect::default();
        GetWindowRect(w, &mut current);
        let mut p = if fresh {
            if let Some((x, y)) = memory::position() {
                Point { x, y }
            } else {
                let work = monitor_work(Point { x: 0, y: 0 }).unwrap_or(Rect {
                    left: 0,
                    top: 0,
                    right: 1920,
                    bottom: 1080,
                });
                Point {
                    x: work.left + (work.right - work.left - l.width) / 2,
                    y: work.top + px(24, dpi),
                }
            }
        } else {
            Point {
                x: current.left,
                y: current.top,
            }
        };
        // Do not fight the pointer when the UI timer updates us mid-drag.
        let dragging = STATE.with(|s| s.borrow().drag.is_some());
        if !dragging
            && let Some(work) = monitor_work(Point {
                x: p.x.saturating_add(l.width / 2),
                y: p.y.saturating_add(l.height / 2),
            })
        {
            p = clamp_position(p, l.width, l.height, work);
        }
        SetWindowPos(
            w,
            TOPMOST,
            p.x,
            p.y,
            l.width,
            l.height,
            SWP_NOACTIVATE | SWP_NOOWNERZORDER,
        );
        InvalidateRect(w, ptr::null(), 0);
        ShowWindow(w, 4); // SW_SHOWNOACTIVATE
    }
}

unsafe extern "system" fn window_proc(w: Handle, msg: u32, wp: usize, lp: isize) -> isize {
    unsafe {
        match msg {
            0x0021 => return 3, // WM_MOUSEACTIVATE / MA_NOACTIVATE
            0x0014 => return 1, // no flickering background erase
            0x000f => {
                // WM_PAINT
                let mut ps: Paint = std::mem::zeroed();
                let dc = BeginPaint(w, &mut ps);
                if !dc.is_null() {
                    let (text, dpi) = STATE.with(|s| {
                        let s = s.borrow();
                        (s.text.clone(), s.dpi.max(96))
                    });
                    let l = layout(dc, dpi, &text);
                    render(dc, dpi, &text, l);
                }
                EndPaint(w, &ps);
                return 0;
            }
            0x0201 => {
                // WM_LBUTTONDOWN
                let mut cursor = Point::default();
                let mut rect = Rect::default();
                if GetCursorPos(&mut cursor) != 0 && GetWindowRect(w, &mut rect) != 0 {
                    STATE.with(|s| {
                        s.borrow_mut().drag = Some(Drag {
                            cursor,
                            origin: Point {
                                x: rect.left,
                                y: rect.top,
                            },
                            moved: false,
                        })
                    });
                    SetCapture(w);
                }
                return 0;
            }
            0x0200 => {
                // WM_MOUSEMOVE: use absolute screen coordinates, including negative monitor origins
                let mut cursor = Point::default();
                if GetCursorPos(&mut cursor) != 0 {
                    let update = STATE.with(|s| {
                        let mut s = s.borrow_mut();
                        let d = s.drag.as_mut()?;
                        let dx = cursor.x.saturating_sub(d.cursor.x);
                        let dy = cursor.y.saturating_sub(d.cursor.y);
                        if dx.unsigned_abs() >= GetSystemMetrics(68).max(1) as u32
                            || dy.unsigned_abs() >= GetSystemMetrics(69).max(1) as u32
                        {
                            d.moved = true;
                        }
                        if d.moved {
                            Some(Point {
                                x: d.origin.x.saturating_add(dx),
                                y: d.origin.y.saturating_add(dy),
                            })
                        } else {
                            None
                        }
                    });
                    if let Some(p) = update {
                        SetWindowPos(w, TOPMOST, p.x, p.y, 0, 0, 0x0001 | SWP_NOACTIVATE | SWP_NOOWNERZORDER);
                    }
                }
                return 0;
            }
            0x0202 => {
                // WM_LBUTTONUP
                let drag = STATE.with(|s| s.borrow_mut().drag.take());
                if let Some(d) = drag {
                    ReleaseCapture();
                    if d.moved {
                        let mut r = Rect::default();
                        if GetWindowRect(w, &mut r) != 0 {
                            let _ = memory::set_position(r.left, r.top);
                        }
                    } else {
                        crate::trigger(Trigger::Stop);
                    }
                }
                return 0;
            }
            0x0215 => {
                STATE.with(|s| s.borrow_mut().drag = None);
                return 0;
            } // WM_CAPTURECHANGED
            0x02e0 => {
                // WM_DPICHANGED, use the OS-provided position and rebuild at new DPI.
                let dpi = (wp & 0xffff) as u32;
                let text = STATE.with(|s| {
                    let mut s = s.borrow_mut();
                    s.dpi = dpi.clamp(96, 768);
                    s.text.clone()
                });
                let dc = GetDC(w);
                if !dc.is_null() {
                    let l = layout(dc, dpi.clamp(96, 768), &text);
                    ReleaseDC(w, dc);
                    if region(w, l, dpi.clamp(96, 768)) && lp != 0 {
                        let suggested = *(lp as *const Rect);
                        SetWindowPos(
                            w,
                            TOPMOST,
                            suggested.left,
                            suggested.top,
                            l.width,
                            l.height,
                            SWP_NOACTIVATE | SWP_NOOWNERZORDER,
                        );
                        InvalidateRect(w, ptr::null(), 0);
                    }
                }
                return 0;
            }
            0x0082 => {
                STATE.with(|s| {
                    let mut s = s.borrow_mut();
                    s.window = ptr::null_mut();
                    s.drag = None;
                });
            }
            _ => {}
        }
        DefWindowProcW(w, msg, wp, lp)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn quiet_removes_diagnostics_but_keeps_answer() {
        assert_eq!(quiet_text("Готово • 12.4s | model: gpt-4 | шаг 3"), "Готово");
        assert_eq!(quiet_text("Hello • gpt-4 • 42ms"), "Hello");
        assert_eq!(quiet_text("model: deepseek-v4"), "");
        assert_eq!(quiet_text("The model works well"), "The model works well");
    }
    #[test]
    fn monitor_clamping_handles_negative_origins() {
        let work = Rect {
            left: -1920,
            top: -100,
            right: 0,
            bottom: 980,
        };
        assert_eq!(
            clamp_position(Point { x: -1900, y: 30 }, 400, 200, work),
            Point { x: -1900, y: 30 }
        );
        assert_eq!(
            clamp_position(Point { x: -50, y: 900 }, 400, 200, work),
            Point { x: -400, y: 780 }
        );
    }
    #[test]
    fn gallery_and_png_dimensions() {
        let dir = std::env::temp_dir().join(format!("windive-overlay-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        gallery(&dir).unwrap();
        for percent in [100, 125, 150, 200] {
            let bytes = std::fs::read(dir.join(format!("overlay-{percent}.png"))).unwrap();
            assert_eq!(&bytes[..8], b"\x89PNG\r\n\x1a\n");
            assert_eq!(
                u32::from_be_bytes(bytes[16..20].try_into().unwrap()),
                480 * percent / 100
            );
            assert_eq!(
                u32::from_be_bytes(bytes[20..24].try_into().unwrap()),
                scale(250, 96 * percent / 100) as u32
            );
        }
        assert!(png(&dir.join("bad.png"), 0, 1, |_| {}).is_err());
        assert!(png(&dir.join("bad.png"), i32::MAX, i32::MAX, |_| {}).is_err());
        std::fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn wrapped_text_is_bounded_to_five_lines() {
        unsafe {
            let dc = CreateCompatibleDC(ptr::null_mut());
            assert!(!dc.is_null());
            for dpi in [96, 120, 144, 192] {
                let short = layout(dc, dpi, "Hello");
                let long = layout(dc, dpi, &"A long answer ".repeat(200));
                assert!(long.height > short.height);
                let f = font(dpi);
                let old = SelectObject(dc, f);
                let line = measure(dc, "Ag", scale(CARD_WIDTH - 40, dpi)).max(scale(16, dpi));
                SelectObject(dc, old);
                DeleteObject(f);
                assert!(long.text.bottom - long.text.top <= line * 5);
                assert!(long.bubble.bottom < long.card.unwrap().top);
            }
            DeleteDC(dc);
        }
    }
}
