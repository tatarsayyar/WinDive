//! Compact v3.2.2-style non-activating layered voice overlay and shared physical-pixel PNG surface.
use crate::{
    R, Trigger, memory,
    ui::{self, scale},
};
use std::ptr::{self, NonNull};
use std::{cell::RefCell, io, mem, os::windows::ffi::OsStrExt, path::Path};
use windows::Win32::{
    Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, SIZE, WPARAM},
    Graphics::{Gdi::*, GdiPlus as gp},
    System::LibraryLoader::GetModuleHandleW,
    UI::HiDpi::GetDpiForWindow,
    UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture},
    UI::WindowsAndMessaging::*,
};
use windows::core::{GUID, Owned, PCWSTR, w};

const BGRX: i32 = (9 | (32 << 8) | gp::PixelFormatGDI) as i32;

const fn argb(a: u8, r: u8, g: u8, b: u8) -> u32 {
    ((a as u32) << 24) | ((r as u32) << 16) | ((g as u32) << 8) | (b as u32)
}

struct Selection(HDC, HGDIOBJ);
impl Selection {
    fn new(dc: HDC, object: HGDIOBJ) -> Option<Self> {
        if object.is_invalid() {
            return None;
        }
        let previous = unsafe { SelectObject(dc, object) };
        (!previous.is_invalid()).then(|| Self(dc, previous))
    }
}
impl Drop for Selection {
    fn drop(&mut self) {
        let _ = unsafe { SelectObject(self.0, self.1) };
    }
}
struct MemoryDc(HDC);
impl Drop for MemoryDc {
    fn drop(&mut self) {
        if !self.0.is_invalid() {
            let _ = unsafe { DeleteDC(self.0) };
        }
    }
}
struct Surface {
    bitmap: Owned<HBITMAP>,
    bits: NonNull<u32>,
    len: usize,
    w: i32,
    h: i32,
}
impl Surface {
    fn new(width: i32, height: i32, fill_byte: u8) -> R<Self> {
        let area = i64::from(width) * i64::from(height);
        if width <= 0 || height <= 0 || area > 64 * 1024 * 1024 {
            return Err(io::Error::other("invalid PNG dimensions").into());
        }
        let header = BITMAPINFOHEADER {
            biSize: mem::size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        };
        let info = BITMAPINFO {
            bmiHeader: header,
            bmiColors: [RGBQUAD::default()],
        };
        unsafe {
            let mut bits = ptr::null_mut();
            let bitmap = Owned::new(CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0)?);
            let bits = NonNull::<u32>::new(bits.cast()).ok_or_else(|| io::Error::other("missing DIB pixels"))?;
            let len = area as usize;
            bits.as_ptr().write_bytes(fill_byte, len);
            Ok(Self {
                bitmap,
                bits,
                len,
                w: width,
                h: height,
            })
        }
    }
    fn paint(&mut self, paint: impl FnOnce(HDC)) -> R {
        unsafe {
            let dc = MemoryDc(CreateCompatibleDC(None));
            if dc.0.is_invalid() || SelectObject(dc.0, (*self.bitmap).into()).is_invalid() {
                return Err(io::Error::other("cannot select PNG bitmap").into());
            }
            paint(dc.0);
            GdiFlush().ok()?;
        }
        Ok(())
    }
    fn mark_opaque(&mut self, r: RECT) {
        let (x0, x1) = (r.left.clamp(0, self.w), r.right.clamp(0, self.w));
        let (y0, y1) = (r.top.clamp(0, self.h), r.bottom.clamp(0, self.h));
        let pixels = unsafe { std::slice::from_raw_parts_mut(self.bits.as_ptr(), self.len) };
        for y in y0..y1 {
            let row = (y * self.w) as usize;
            for px in &mut pixels[row + x0 as usize..row + x1 as usize] {
                *px |= 0xff00_0000;
            }
        }
    }
}

fn surface(width: i32, height: i32, paint: impl FnOnce(HDC)) -> R<Surface> {
    let mut s = Surface::new(width, height, 0xff)?;
    s.paint(paint)?;
    Ok(s)
}

struct GdiSession(usize);
impl GdiSession {
    fn new() -> R<Self> {
        let mut token = 0;
        let startup = gp::GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        gdi_status(
            unsafe { gp::GdiplusStartup(&mut token, &startup, ptr::null_mut()) },
            "GDI+ startup",
        )?;
        Ok(Self(token))
    }
}
impl Drop for GdiSession {
    fn drop(&mut self) {
        unsafe { gp::GdiplusShutdown(self.0) };
    }
}
struct GdiBitmap(*mut gp::GpBitmap);
impl Drop for GdiBitmap {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe { gp::GdipDisposeImage(self.0.cast()) };
        }
    }
}
fn gdi_status(status: gp::Status, operation: &str) -> R {
    if status == gp::Ok {
        Ok(())
    } else {
        Err(io::Error::other(format!("{operation} failed ({})", status.0)).into())
    }
}

/// Paint to an opaque 32-bit, top-down DIB in physical pixels, then encode PNG.
pub fn png(path: &Path, width: i32, height: i32, paint: impl FnOnce(HDC)) -> R {
    const PNG_CODEC: GUID = GUID::from_u128(0x557cf406_1a04_11d3_9a73_0000f81ef32e);
    let mut name: Vec<u16> = path.as_os_str().encode_wide().collect();
    if name.contains(&0) {
        return Err(io::Error::other("invalid PNG path").into());
    }
    name.push(0);
    let surface = surface(width, height, paint)?;
    let _session = GdiSession::new()?;
    unsafe {
        let mut bitmap = GdiBitmap(ptr::null_mut());
        let scan = surface.bits.as_ptr().cast();
        let status = gp::GdipCreateBitmapFromScan0(width, height, width * 4, BGRX, Some(scan), &mut bitmap.0);
        gdi_status(status, "GDI+ bitmap")?;
        if bitmap.0.is_null() {
            return Err(io::Error::other("missing GDI+ bitmap").into());
        }
        let status = gp::GdipSaveImageToFile(bitmap.0.cast(), PCWSTR(name.as_ptr()), &PNG_CODEC, ptr::null());
        gdi_status(status, "PNG save")
    }
}

pub fn pixels(width: i32, height: i32, paint: impl FnOnce(HDC)) -> R<Vec<u32>> {
    let surface = surface(width, height, paint)?;
    Ok(unsafe { std::slice::from_raw_parts(surface.bits.as_ptr(), surface.len) }.to_vec())
}

// --- GDI+ anti-aliased vector primitives for the v3.2.2 capsule & toast ---
struct Canvas(*mut gp::GpGraphics);
impl Canvas {
    fn new(dc: HDC) -> Option<Self> {
        let mut g = ptr::null_mut();
        unsafe {
            if gp::GdipCreateFromHDC(dc, &mut g) != gp::Ok || g.is_null() {
                return None;
            }
            gp::GdipSetSmoothingMode(g, gp::SmoothingModeAntiAlias);
        }
        Some(Self(g))
    }
    fn round_path(r: RECT, radius: f32) -> *mut gp::GpPath {
        let (x, y) = (r.left as f32, r.top as f32);
        let (w, h) = ((r.right - r.left).max(1) as f32, (r.bottom - r.top).max(1) as f32);
        let d = (radius * 2.0).min(w).min(h).max(1.0);
        let mut path = ptr::null_mut();
        unsafe {
            if gp::GdipCreatePath(gp::FillModeAlternate, &mut path) != gp::Ok || path.is_null() {
                return ptr::null_mut();
            }
            gp::GdipAddPathArc(path, x, y, d, d, 180.0, 90.0);
            gp::GdipAddPathArc(path, x + w - d, y, d, d, 270.0, 90.0);
            gp::GdipAddPathArc(path, x + w - d, y + h - d, d, d, 0.0, 90.0);
            gp::GdipAddPathArc(path, x, y + h - d, d, d, 90.0, 90.0);
            gp::GdipClosePathFigure(path);
        }
        path
    }
    fn fill_round(&self, r: RECT, radius: f32, color: u32) {
        let path = Self::round_path(r, radius);
        if path.is_null() {
            return;
        }
        let mut brush = ptr::null_mut();
        unsafe {
            if gp::GdipCreateSolidFill(color, &mut brush) == gp::Ok && !brush.is_null() {
                gp::GdipFillPath(self.0, brush.cast(), path);
                gp::GdipDeleteBrush(brush.cast());
            }
            gp::GdipDeletePath(path);
        }
    }
    fn stroke_round(&self, r: RECT, radius: f32, width: f32, color: u32) {
        let path = Self::round_path(r, radius);
        if path.is_null() {
            return;
        }
        let mut pen = ptr::null_mut();
        unsafe {
            if gp::GdipCreatePen1(color, width, gp::UnitPixel, &mut pen) == gp::Ok && !pen.is_null() {
                gp::GdipDrawPath(self.0, pen, path);
                gp::GdipDeletePen(pen);
            }
            gp::GdipDeletePath(path);
        }
    }
    fn fill_circle(&self, cx: f32, cy: f32, radius: f32, color: u32) {
        let mut brush = ptr::null_mut();
        unsafe {
            if gp::GdipCreateSolidFill(color, &mut brush) == gp::Ok && !brush.is_null() {
                gp::GdipFillEllipse(
                    self.0,
                    brush.cast(),
                    cx - radius,
                    cy - radius,
                    radius * 2.0,
                    radius * 2.0,
                );
                gp::GdipDeleteBrush(brush.cast());
            }
        }
    }
    fn stroke_ellipse(&self, x: f32, y: f32, w: f32, h: f32, width: f32, color: u32) {
        let mut pen = ptr::null_mut();
        unsafe {
            if gp::GdipCreatePen1(color, width, gp::UnitPixel, &mut pen) == gp::Ok && !pen.is_null() {
                gp::GdipDrawEllipse(self.0, pen, x, y, w, h);
                gp::GdipDeletePen(pen);
            }
        }
    }
    fn line(&self, x1: f32, y1: f32, x2: f32, y2: f32, width: f32, color: u32) {
        let mut pen = ptr::null_mut();
        unsafe {
            if gp::GdipCreatePen1(color, width, gp::UnitPixel, &mut pen) == gp::Ok && !pen.is_null() {
                gp::GdipDrawLine(self.0, pen, x1, y1, x2, y2);
                gp::GdipDeletePen(pen);
            }
        }
    }
}
impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe { gp::GdipDeleteGraphics(self.0) };
    }
}

const CAPSULE_W: i32 = 384;
const CAPSULE_H: i32 = 52;
const TOAST_MAX_W: i32 = 384;
const SHADOW_PAD: i32 = 12;
const WORD_WRAP: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(DT_WORDBREAK.0 | DT_NOPREFIX.0);

fn rect(left: i32, top: i32, right: i32, bottom: i32) -> RECT {
    RECT {
        left,
        top,
        right,
        bottom,
    }
}
fn point(x: i32, y: i32) -> POINT {
    POINT { x, y }
}
fn origin(r: RECT) -> POINT {
    point(r.left, r.top)
}
fn contains(r: RECT, p: POINT) -> bool {
    p.x >= r.left && p.x < r.right && p.y >= r.top && p.y < r.bottom
}

// The answer may itself contain model names, timestamps or durations.
fn normalized(input: &str, _quiet: bool) -> String {
    input
        .chars()
        .map(|c| {
            if c.is_control() && c != '\n' && c != '\r' {
                ' '
            } else {
                c
            }
        })
        .collect()
}

#[derive(Clone, Copy)]
struct Layout {
    width: i32,
    height: i32,
    capsule: Option<RECT>,
    stop_btn: RECT,
    close_btn: RECT,
    toast: Option<RECT>,
    title_rect: RECT,
    text_rect: RECT,
    mini_icon: RECT,
    text_overflow: i32,
}
fn font(dpi: u32) -> Owned<HFONT> {
    ui::font(dpi, 15, 500)
}
fn draw_text(dc: HDC, text: &str, r: &mut RECT, format: DRAW_TEXT_FORMAT) {
    if text.is_empty() {
        return;
    }
    let mut units: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        let base = if format.0 & DT_SINGLELINE.0 != 0 {
            DT_NOPREFIX
        } else {
            WORD_WRAP
        };
        DrawTextW(dc, &mut units, r, base | format);
    }
}
fn measure(dc: HDC, text: &str, width: i32, single: bool) -> RECT {
    let mut r = rect(0, 0, width, 0);
    let fmt = if single {
        DT_CALCRECT | DT_SINGLELINE
    } else {
        DT_CALCRECT
    };
    draw_text(dc, text, &mut r, fmt);
    r
}

fn layout_scene(dc: HDC, dpi: u32, text: &str) -> Layout {
    let sc = |n| scale(n, dpi);
    let pad = sc(SHADOW_PAD);
    let (header, body) = text.split_once('\n').unwrap_or(("", text));
    let f = font(dpi);
    let _selected = Selection::new(dc, (*f).into());
    let line = (measure(dc, "Ag", sc(TOAST_MAX_W), false).bottom).max(sc(18));

    let has_capsule = !header.is_empty();
    let has_toast = !body.is_empty();

    let cap_w = sc(CAPSULE_W);
    let cap_h = sc(CAPSULE_H);
    let icon_w = sc(20);
    let toast_pad_x = sc(16);
    let toast_pad_y = sc(12);
    let toast_max = sc(TOAST_MAX_W);

    let (toast_w, toast_h, text_h, text_overflow) = if has_toast {
        let max_text_w = toast_max - toast_pad_x * 2 - icon_w - sc(10);
        let one = measure(dc, body, max_text_w, true);
        let text_w = (one.right - one.left).min(max_text_w).max(sc(60));
        let wrapped = measure(dc, body, text_w, false);
        let full_h = (wrapped.bottom - wrapped.top).max(line);
        let th = full_h.min(line * 8);
        let tw = (text_w + toast_pad_x * 2 + icon_w + sc(10)).min(toast_max);
        (tw, th + toast_pad_y * 2, th, full_h - th)
    } else {
        (0, 0, 0, 0)
    };

    let content_w = (if has_capsule { cap_w } else { 0 }).max(toast_w).max(sc(120));
    let width = content_w + pad * 2;
    let mut y = pad;

    let (capsule, stop_btn, close_btn, title_rect) = if has_capsule {
        let cx = (width - cap_w) / 2;
        let cap = rect(cx, y, cx + cap_w, y + cap_h);
        let btn = sc(32);
        let by = cap.top + (cap_h - btn) / 2;
        let close = rect(cap.right - sc(12) - btn, by, cap.right - sc(12), by + btn);
        let stop = rect(close.left - sc(8) - btn, by, close.left - sc(8), by + btn);
        let orb_right = cap.left + sc(56);
        let title = rect(
            orb_right,
            cap.top + (cap_h - line) / 2,
            stop.left - sc(6),
            cap.top + (cap_h + line) / 2,
        );
        y += cap_h;
        (Some(cap), stop, close, title)
    } else {
        (None, RECT::default(), RECT::default(), RECT::default())
    };

    if has_capsule && has_toast {
        y += sc(10);
    }

    let (toast, text_rect, mini_icon) = if has_toast {
        let tx = (width - toast_w) / 2;
        let card = rect(tx, y, tx + toast_w, y + toast_h);
        let icon = rect(
            card.left + toast_pad_x,
            card.top + toast_pad_y,
            card.left + toast_pad_x + icon_w,
            card.top + toast_pad_y + line,
        );
        let tr = rect(
            icon.right + sc(10),
            card.top + toast_pad_y,
            card.right - toast_pad_x,
            card.top + toast_pad_y + text_h,
        );
        y += toast_h;
        (Some(card), tr, icon)
    } else {
        (None, RECT::default(), RECT::default())
    };

    Layout {
        width,
        height: y + pad,
        capsule,
        stop_btn,
        close_btn,
        toast,
        title_rect,
        text_rect,
        mini_icon,
        text_overflow,
    }
}

fn voice_level(rms: u32) -> f32 {
    (rms.saturating_sub(150).min(5850) as f32 / 5850.0).sqrt()
}

fn draw_orb(c: &Canvas, cx: f32, cy: f32, r: f32, phase: usize, level: f32) {
    // Translucent, slowly shifting strands give the mark depth without a hard neon ring.
    c.fill_circle(cx, cy, r * 1.17, argb(24, 250, 15, 32));
    c.fill_circle(cx, cy, r * 1.05, argb(70, 135, 0, 18));
    let t = phase as f32 * 0.045;
    for strand in 0..6 {
        let offset = strand as f32 * 0.83;
        let points: Vec<gp::PointF> = (0..=96)
            .map(|i| {
                let angle = i as f32 * std::f32::consts::TAU / 96.0;
                let radius = r
                    * (0.84 + 0.10 * (3.0 * angle + offset + t).sin() + 0.045 * (5.0 * angle - offset - t * 0.7).sin());
                gp::PointF {
                    X: cx + radius * angle.cos(),
                    Y: cy + radius * angle.sin() * 0.96,
                }
            })
            .collect();
        for (width, color) in [
            (0.16_f32, argb(28, 255, 18, 34)),
            (0.055_f32, argb(130, 255, 28, 43)),
            (0.022_f32, argb(160, 255, 89, 88)),
        ] {
            let mut pen = ptr::null_mut();
            unsafe {
                if gp::GdipCreatePen1(color, (r * width).max(0.7), gp::UnitPixel, &mut pen) == gp::Ok && !pen.is_null()
                {
                    gp::GdipDrawLines(c.0, pen, points.as_ptr(), points.len() as i32);
                    gp::GdipDeletePen(pen);
                }
            }
        }
    }
    c.fill_circle(cx, cy, r * 0.57, argb(245, 21, 12, 16));
    c.stroke_ellipse(
        cx - r * 0.57,
        cy - r * 0.57,
        r * 1.14,
        r * 1.14,
        (r * 0.035).max(1.0),
        argb(180, 167, 24, 36),
    );

    // At rest the seven bars have the same short height.
    let heights = [0.24_f32, 0.44, 0.68, 0.88, 0.62, 0.42, 0.26];
    let bar_w = (r * 0.105).max(1.4);
    let step = r * 0.185;
    let start_x = cx - step * 3.0;
    for (i, height) in heights.into_iter().enumerate() {
        let h = r * (0.10 + 0.74 * level * height);
        let x = start_x + i as f32 * step;
        c.line(x, cy - h * 0.5, x, cy + h * 0.5, bar_w, argb(245, 255, 255, 255));
    }
}

fn draw_mini_eq(c: &Canvas, r: RECT, phase: usize) {
    let cx = (r.left + r.right) as f32 * 0.5;
    let cy = (r.top + r.bottom) as f32 * 0.5;
    let h_max = ((r.bottom - r.top) as f32 * 0.62).max(8.0);
    let step = ((r.right - r.left) as f32 / 6.0).max(2.2);
    let w = (step * 0.52).max(1.3);
    let pattern = [0.35_f32, 0.72, 1.0, 0.65, 0.38];
    let start_x = cx - step * 2.0;
    for i in 0..5 {
        let h = h_max * pattern[(i + phase) % pattern.len()];
        let x = start_x + i as f32 * step;
        c.line(x, cy - h * 0.5, x, cy + h * 0.5, w, argb(240, 250, 22, 34));
    }
}

fn paint_scene(dc: HDC, dpi: u32, text: &str, phase: usize, l: Layout, scroll: i32, level: f32) {
    let sc = |n| scale(n, dpi);
    let (header, body) = text.split_once('\n').unwrap_or(("", text));
    let border = sc(1).max(1) as f32;

    if let Some(c) = Canvas::new(dc) {
        if let Some(cap) = l.capsule {
            let rad = (cap.bottom - cap.top) as f32 * 0.5;
            // Soft drop shadow + dark glossy capsule + crisp 1px rim.
            let sh = rect(cap.left, cap.top + sc(4), cap.right, cap.bottom + sc(4));
            c.fill_round(sh, rad, argb(72, 0, 0, 0));
            c.fill_round(cap, rad, argb(248, 18, 18, 22));
            c.stroke_round(cap, rad, border, argb(220, 56, 56, 66));

            let orb_r = (cap.bottom - cap.top) as f32 * 0.42;
            draw_orb(
                &c,
                cap.left as f32 + sc(26) as f32,
                (cap.top + cap.bottom) as f32 * 0.5,
                orb_r,
                phase,
                level,
            );

            // Stop button (crimson circle with rounded red square).
            let sr = (l.stop_btn.right - l.stop_btn.left) as f32 * 0.5;
            let scx = (l.stop_btn.left + l.stop_btn.right) as f32 * 0.5;
            let scy = (l.stop_btn.top + l.stop_btn.bottom) as f32 * 0.5;
            c.fill_circle(scx, scy, sr, argb(235, 64, 16, 22));
            c.stroke_ellipse(
                l.stop_btn.left as f32,
                l.stop_btn.top as f32,
                (l.stop_btn.right - l.stop_btn.left) as f32,
                (l.stop_btn.bottom - l.stop_btn.top) as f32,
                border,
                argb(235, 250, 22, 34),
            );
            let sq = sc(5);
            c.fill_round(
                rect(scx as i32 - sq, scy as i32 - sq, scx as i32 + sq, scy as i32 + sq),
                sc(2) as f32,
                argb(255, 250, 22, 34),
            );

            // Close button (dark circle with crisp X).
            let cr = (l.close_btn.right - l.close_btn.left) as f32 * 0.5;
            let ccx = (l.close_btn.left + l.close_btn.right) as f32 * 0.5;
            let ccy = (l.close_btn.top + l.close_btn.bottom) as f32 * 0.5;
            c.fill_circle(ccx, ccy, cr, argb(235, 30, 30, 36));
            c.stroke_ellipse(
                l.close_btn.left as f32,
                l.close_btn.top as f32,
                (l.close_btn.right - l.close_btn.left) as f32,
                (l.close_btn.bottom - l.close_btn.top) as f32,
                border,
                argb(220, 68, 68, 78),
            );
            let d = cr * 0.36;
            let xw = (border * 1.4).max(1.4);
            c.line(ccx - d, ccy - d, ccx + d, ccy + d, xw, argb(240, 235, 235, 240));
            c.line(ccx + d, ccy - d, ccx - d, ccy + d, xw, argb(240, 235, 235, 240));
        }
        if let Some(card) = l.toast {
            let rad = (sc(18) as f32).min((card.bottom - card.top) as f32 * 0.5);
            let sh = rect(card.left, card.top + sc(4), card.right, card.bottom + sc(4));
            c.fill_round(sh, rad, argb(64, 0, 0, 0));
            c.fill_round(card, rad, argb(248, 20, 20, 24));
            c.stroke_round(card, rad, border, argb(215, 58, 58, 68));
            draw_mini_eq(&c, l.mini_icon, phase);
        }
    }

    let f = font(dpi);
    let _selected = Selection::new(dc, (*f).into());
    unsafe {
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, COLORREF(0x00f4f4f8));
    }
    if l.capsule.is_some() {
        draw_text(
            dc,
            header,
            &mut { l.title_rect },
            DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_END_ELLIPSIS,
        );
    }
    if l.toast.is_some() {
        unsafe { SetTextColor(dc, COLORREF(0x00ebebef)) };
        // Clip rather than ellipsize so the wheel can reveal the whole answer.
        let saved = unsafe { SaveDC(dc) };
        unsafe {
            IntersectClipRect(
                dc,
                l.text_rect.left,
                l.text_rect.top,
                l.text_rect.right,
                l.text_rect.bottom,
            );
        }
        let mut text_rect = l.text_rect;
        text_rect.top -= scroll.clamp(0, l.text_overflow);
        text_rect.bottom = text_rect.top + (l.text_rect.bottom - l.text_rect.top) + l.text_overflow;
        draw_text(dc, body, &mut text_rect, DT_LEFT | DT_EDITCONTROL);
        if saved != 0 {
            let _ = unsafe { RestoreDC(dc, saved) };
        }
        if l.text_overflow > 0 {
            let mut hint = rect(
                l.mini_icon.left,
                l.text_rect.bottom - sc(18),
                l.mini_icon.right,
                l.text_rect.bottom,
            );
            unsafe {
                SetTextColor(dc, COLORREF(0x009999a5));
            }
            draw_text(dc, "↕", &mut hint, DT_RIGHT | DT_SINGLELINE);
        }
    }
}

/// Generate the same physical-pixel v3.2.2 renderer used by the live overlay.
pub fn gallery(dir: &Path) -> R {
    std::fs::create_dir_all(dir)?;
    let _session = GdiSession::new()?;
    for percent in [100, 125, 150, 200] {
        let dpi = 96 * percent / 100;
        let (w, h) = (scale(480, dpi), scale(250, dpi));
        png(&dir.join(format!("overlay-{percent}.png")), w, h, |dc| unsafe {
            let bg = Owned::new(CreateSolidBrush(COLORREF(if percent % 50 == 0 {
                0x003e3836
            } else {
                0x00eceef2
            })));
            if !bg.is_invalid() {
                FillRect(dc, &rect(0, 0, w, h), *bg);
            }
            let demo = match percent {
                100 => "Управление   ·   Слушаю…\nОткрой следующую вкладку",
                125 => "Диктовка   ·   Слушаю…\nДавайте встретимся в пятницу после обеда.",
                150 => "Живой разговор   ·   Думаю…\nПроверил расписание.",
                _ => "Живой разговор   ·   Говорю…\nБлижайшая встреча — обсуждение дизайна. До неё ещё полчаса.",
            };
            let l = layout_scene(dc, dpi, demo);
            let _ = SetViewportOrgEx(dc, (w - l.width) / 2, (h - l.height) / 2, None);
            paint_scene(dc, dpi, demo, 2, l, 0, if percent <= 125 { 0.8 } else { 0.0 });
        })?;
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct Drag {
    cursor: POINT,
    origin: POINT,
    moved: bool,
}
impl Drag {
    fn new(cursor: POINT, origin: POINT) -> Self {
        Self {
            cursor,
            origin,
            moved: false,
        }
    }
    fn position(&mut self, cursor: POINT, threshold: POINT) -> Option<POINT> {
        let dx = cursor.x.saturating_sub(self.cursor.x);
        let dy = cursor.y.saturating_sub(self.cursor.y);
        self.moved |= dx.unsigned_abs() >= threshold.x.max(1) as u32 || dy.unsigned_abs() >= threshold.y.max(1) as u32;
        self.moved
            .then(|| point(self.origin.x.saturating_add(dx), self.origin.y.saturating_add(dy)))
    }
}
#[derive(Default)]
struct State {
    window: HWND,
    text: String,
    drag: Option<Drag>,
    phase: usize,
    rendered_rms: u32,
    scroll: i32,
    dpi: u32,
    layout: Option<Layout>,
    gdi: Option<GdiSession>,
}
thread_local! { static STATE: RefCell<State> = RefCell::new(State::default()); }

fn monitor_work(p: POINT) -> Option<RECT> {
    let mut info = MONITORINFO {
        cbSize: mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    let monitor = unsafe { MonitorFromPoint(p, MONITOR_DEFAULTTONEAREST) };
    let ok = unsafe { GetMonitorInfoW(monitor, &mut info) };
    ok.as_bool().then_some(info.rcWork)
}
fn clamp_position(p: POINT, w: i32, h: i32, work: RECT) -> POINT {
    point(
        p.x.clamp(work.left, (work.right - w).max(work.left)),
        p.y.clamp(work.top, (work.bottom - h).max(work.top)),
    )
}
fn cursor_pos() -> Option<POINT> {
    let mut p = POINT::default();
    unsafe { GetCursorPos(&mut p) }.ok().map(|()| p)
}
fn window_rect(w: HWND) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(w, &mut r) }.ok().map(|()| r)
}
fn window_layout(w: HWND, dpi: u32, text: &str) -> Option<Layout> {
    let dc = unsafe { GetDC(Some(w)) };
    (!dc.is_invalid()).then(|| {
        let l = layout_scene(dc, dpi, text);
        unsafe { ReleaseDC(Some(w), dc) };
        l
    })
}
fn render_layered(
    w: HWND,
    at: Option<POINT>,
    l: Layout,
    dpi: u32,
    text: &str,
    (phase, rms): (usize, u32),
    scroll: i32,
) -> bool {
    let Ok(mut surf) = Surface::new(l.width, l.height, 0x00) else {
        return false;
    };
    if surf
        .paint(|dc| paint_scene(dc, dpi, text, phase, l, scroll, voice_level(rms)))
        .is_err()
    {
        return false;
    }
    // Restore opaque alpha on GDI ClearType text regions inside opaque dark pills.
    if l.capsule.is_some() {
        surf.mark_opaque(l.title_rect);
    }
    if l.toast.is_some() {
        surf.mark_opaque(l.text_rect);
        if l.text_overflow > 0 {
            surf.mark_opaque(rect(
                l.mini_icon.left,
                l.text_rect.bottom - scale(18, dpi),
                l.mini_icon.right,
                l.text_rect.bottom,
            ));
        }
    }
    let dc = MemoryDc(unsafe { CreateCompatibleDC(None) });
    if dc.0.is_invalid() {
        return false;
    }
    let _sel = Selection::new(dc.0, (*surf.bitmap).into());
    let size = SIZE {
        cx: l.width,
        cy: l.height,
    };
    let src = POINT::default();
    let dst = at.or_else(|| window_rect(w).map(origin)).unwrap_or_default();
    let blend = BLENDFUNCTION {
        BlendOp: AC_SRC_OVER as u8,
        BlendFlags: 0,
        SourceConstantAlpha: 255,
        AlphaFormat: AC_SRC_ALPHA as u8,
    };
    unsafe {
        UpdateLayeredWindow(
            w,
            None,
            Some(&dst),
            Some(&size),
            Some(dc.0),
            Some(&src),
            COLORREF(0),
            Some(&blend),
            ULW_ALPHA,
        )
        .is_ok()
    }
}

const POSITION_FLAGS: SET_WINDOW_POS_FLAGS = SET_WINDOW_POS_FLAGS(SWP_NOACTIVATE.0 | SWP_NOOWNERZORDER.0);
fn make_window() -> windows::core::Result<HWND> {
    unsafe {
        let class = w!("WinDive5Overlay");
        let instance = GetModuleHandleW(PCWSTR::null())?.into();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            lpszClassName: class,
            ..Default::default()
        });
        let w = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE | WS_EX_LAYERED,
            class,
            w!(""),
            WS_POPUP,
            0,
            0,
            1,
            1,
            None,
            None,
            Some(instance),
            None,
        )?;
        if let Err(e) = SetWindowDisplayAffinity(w, WDA_EXCLUDEFROMCAPTURE) {
            let _ = DestroyWindow(w); // Never show an overlay that could be captured.
            return Err(e);
        }
        Ok(w)
    }
}

pub fn pulse(active: bool) {
    STATE.with_borrow_mut(|s| unsafe {
        if !s.window.is_invalid()
            && IsWindowVisible(s.window).as_bool()
            && let Some(l) = s.layout
        {
            let rms = crate::mic_rms();
            if active {
                s.phase = s.phase.wrapping_add(1);
            }
            if (rms != s.rendered_rms || (active && s.phase.is_multiple_of(2)))
                && render_layered(s.window, None, l, s.dpi.max(96), &s.text, (s.phase / 2, rms), s.scroll)
            {
                s.rendered_rms = rms;
            }
        }
    });
}

/// Called on the UI thread. Empty input hides the overlay; clicks on Stop/Close request Stop.
pub fn show(text: &str, quiet: bool) {
    let current = STATE.with_borrow(|s| s.window);
    if text.trim().is_empty() {
        STATE.with_borrow_mut(|s| {
            s.text.clear();
            s.layout = None;
            s.scroll = 0;
            s.rendered_rms = 0;
        });
        if !current.is_invalid() {
            let _ = unsafe { ShowWindow(current, SW_HIDE) };
        }
        return;
    }
    let fresh = current.is_invalid();
    let Ok(w) = (if fresh { make_window() } else { Ok(current) }) else {
        return;
    };
    let text = normalized(text, quiet);
    let dpi = unsafe { GetDpiForWindow(w) }.clamp(96, 768);
    let layout = window_layout(w, dpi, &text);
    let (dragging, phase, scroll) = STATE.with_borrow_mut(|s| {
        if s.gdi.is_none() {
            s.gdi = GdiSession::new().ok();
        }
        s.window = w;
        if s.text != text {
            s.scroll = 0;
        }
        s.text = text.clone();
        s.dpi = dpi;
        s.layout = layout;
        (s.drag.is_some(), s.phase / 2, s.scroll)
    });
    let ready = layout.is_some_and(|l| {
        let at = (!dragging).then(|| position(w, fresh, l, dpi));
        let rms = crate::mic_rms();
        let ready = render_layered(w, at, l, dpi, &text, (phase, rms), scroll);
        if ready {
            STATE.with_borrow_mut(|s| s.rendered_rms = rms);
        }
        ready
    });
    let _ = unsafe { ShowWindow(w, if ready { SW_SHOWNOACTIVATE } else { SW_HIDE }) };
}
fn position(w: HWND, fresh: bool, l: Layout, dpi: u32) -> POINT {
    let p = if !fresh {
        window_rect(w).map_or_else(POINT::default, origin)
    } else if let Some((x, y)) = memory::position() {
        point(x, y)
    } else {
        let work = monitor_work(POINT::default()).unwrap_or(rect(0, 0, 1920, 1080));
        point(
            work.left + (work.right - work.left - l.width) / 2,
            work.top + scale(20, dpi),
        )
    };
    let center = point(p.x.saturating_add(l.width / 2), p.y.saturating_add(l.height / 2));
    monitor_work(center).map_or(p, |work| clamp_position(p, l.width, l.height, work))
}

unsafe extern "system" fn window_proc(w: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_ERASEBKGND => return LRESULT(1),
            WM_LBUTTONDOWN => {
                let (Some(cursor), Some(r)) = (cursor_pos(), window_rect(w)) else {
                    return LRESULT(0);
                };
                SetCapture(w);
                if GetCapture() == w {
                    STATE.with_borrow_mut(|s| s.drag = Some(Drag::new(cursor, origin(r))));
                }
            }
            WM_MOUSEMOVE => {
                if let Some(cursor) = cursor_pos() {
                    let threshold = point(GetSystemMetrics(SM_CXDRAG), GetSystemMetrics(SM_CYDRAG));
                    let at = STATE.with_borrow_mut(|s| s.drag.as_mut()?.position(cursor, threshold));
                    if let Some(p) = at {
                        let _ = SetWindowPos(w, Some(HWND_TOPMOST), p.x, p.y, 0, 0, POSITION_FLAGS | SWP_NOSIZE);
                    }
                }
            }
            WM_LBUTTONUP => {
                let Some(d) = STATE.with_borrow_mut(|s| s.drag.take()) else {
                    return LRESULT(0);
                };
                let _ = ReleaseCapture();
                if !d.moved {
                    // A button activates only when both press and release are inside it.
                    let start = point(d.cursor.x - d.origin.x, d.cursor.y - d.origin.y);
                    let local = cursor_pos()
                        .zip(window_rect(w))
                        .map(|(c, r)| point(c.x - r.left, c.y - r.top));
                    let (stop, close) = STATE.with_borrow(|s| {
                        s.layout.zip(local).map_or((false, false), |(l, p)| {
                            (
                                contains(l.stop_btn, start) && contains(l.stop_btn, p),
                                contains(l.close_btn, start) && contains(l.close_btn, p),
                            )
                        })
                    });
                    if stop || close {
                        crate::trigger(Trigger::Stop);
                    }
                    if close {
                        let _ = ShowWindow(w, SW_HIDE);
                    }
                } else if let Some(r) = window_rect(w) {
                    let _ = memory::set_position(r.left, r.top);
                }
            }
            WM_MOUSEWHEEL => {
                STATE.with_borrow_mut(|s| {
                    if let Some(l) = s.layout {
                        let delta = (wp.0 >> 16) as i16 as i32;
                        s.scroll = (s.scroll - delta * scale(54, s.dpi.max(96)) / 120).clamp(0, l.text_overflow);
                        let rms = crate::mic_rms();
                        if render_layered(w, None, l, s.dpi.max(96), &s.text, (s.phase / 2, rms), s.scroll) {
                            s.rendered_rms = rms;
                        }
                    }
                });
            }
            WM_CAPTURECHANGED => STATE.with_borrow_mut(|s| s.drag = None),
            WM_DPICHANGED => {
                let dpi = ((wp.0 & 0xffff) as u32).clamp(96, 768);
                let (text, dragging, phase, scroll) = STATE.with_borrow_mut(|s| {
                    s.dpi = dpi;
                    (s.text.clone(), s.drag.is_some(), s.phase / 2, s.scroll)
                });
                if lp.0 != 0
                    && let Some(l) = window_layout(w, dpi, &text)
                {
                    STATE.with_borrow_mut(|s| s.layout = Some(l));
                    let at = (!dragging).then(|| origin(*(lp.0 as *const RECT)));
                    let rms = crate::mic_rms();
                    if render_layered(w, at, l, dpi, &text, (phase, rms), scroll) {
                        STATE.with_borrow_mut(|s| s.rendered_rms = rms);
                    }
                }
            }
            WM_NCDESTROY => {
                STATE.with_borrow_mut(|s| *s = State::default());
                return DefWindowProcW(w, msg, wp, lp);
            }
            _ => return DefWindowProcW(w, msg, wp, lp),
        }
    }
    LRESULT(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn waveform_is_flat_at_silence_and_bounded_at_full_scale() {
        assert_eq!(voice_level(0), 0.0);
        assert_eq!(voice_level(150), 0.0);
        assert!(voice_level(450) > 0.0);
        assert!(voice_level(3000) > voice_level(450));
        assert_eq!(voice_level(32768), 1.0);
    }
    #[test]
    fn capsule_keeps_room_for_mode_and_status() {
        let dc = MemoryDc(unsafe { CreateCompatibleDC(None) });
        assert!(!dc.0.is_invalid());
        for dpi in [96, 120, 144, 192] {
            let header = "Живой разговор · Думаю…";
            let l = layout_scene(dc.0, dpi, &format!("{header}\nОтвет"));
            let f = font(dpi);
            let _selected = Selection::new(dc.0, (*f).into());
            let measured = measure(dc.0, header, scale(CAPSULE_W, dpi), true);
            assert!(measured.right - measured.left <= l.title_rect.right - l.title_rect.left);
            assert!(l.title_rect.right <= l.stop_btn.left && l.stop_btn.right < l.close_btn.left);
        }
    }
    #[test]
    fn answer_preserves_model_names_times_and_line_breaks() {
        let answer = "Live\nВстреча в 10:30; модель gpt-4.\nВремя: 42ms";
        assert_eq!(normalized(answer, true), answer);
    }
    #[test]
    fn monitor_clamping_handles_negative_origins() {
        let work = rect(-1920, -100, 0, 980);
        assert_eq!(clamp_position(point(-1900, 30), 400, 200, work), point(-1900, 30));
        assert_eq!(clamp_position(point(-50, 900), 400, 200, work), point(-400, 780));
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
    fn pixels_are_initialized_and_top_down() {
        let rows = pixels(1, 2, |dc| unsafe {
            assert!(SetPixelV(dc, 0, 0, COLORREF(0x000000ff)).as_bool());
        })
        .unwrap();
        assert_eq!(rows[0] & 0x00ffffff, 0x00ff0000);
        assert_eq!(rows[1], 0xffffffff);
    }
    #[test]
    fn drag_keeps_original_screen_anchor_after_crossing_threshold() {
        let mut drag = Drag::new(point(-20, 40), point(-50, 10));
        let threshold = point(4, 4);
        assert_eq!(drag.position(point(-22, 41), threshold), None);
        assert_eq!(drag.position(point(30, 43), threshold), Some(point(0, 13)));
        assert_eq!(drag.position(point(-20, 40), threshold), Some(point(-50, 10)));
    }
    #[test]
    fn scene_accepts_empty_body_or_header_on_real_dc() {
        let _session = GdiSession::new().unwrap();
        let listening = normalized("Fast Live   ·   Listening…\n", true);
        let headerless = normalized("A partial transcript", true);
        surface(420, 180, |dc| {
            let initial = layout_scene(dc, 96, &listening);
            assert!(initial.capsule.is_some() && initial.toast.is_none());
            paint_scene(dc, 96, &listening, 0, initial, 0, 0.5);

            let partial = layout_scene(dc, 96, &headerless);
            assert!(partial.capsule.is_none() && partial.toast.is_some());
            paint_scene(dc, 96, &headerless, 1, partial, 0, 0.0);
        })
        .unwrap();
    }
    #[test]
    fn wrapped_text_can_scroll_beyond_visible_lines() {
        let dc = MemoryDc(unsafe { CreateCompatibleDC(None) });
        assert!(!dc.0.is_invalid());
        for dpi in [96, 120, 144, 192] {
            let short = layout_scene(dc.0, dpi, "Live\nHello");
            let long = layout_scene(dc.0, dpi, &format!("Live\n{}", "A long answer ".repeat(200)));
            assert!(long.height > short.height);
            let f = font(dpi);
            let _selected = Selection::new(dc.0, (*f).into());
            let line = measure(dc.0, "Ag", scale(TOAST_MAX_W, dpi), false)
                .bottom
                .max(scale(18, dpi));
            assert!(long.text_rect.bottom - long.text_rect.top <= line * 8);
            assert!(long.text_overflow > 0);
            assert_eq!(short.text_overflow, 0);
            assert!(long.capsule.unwrap().bottom < long.toast.unwrap().top);
        }
    }
}
