//! Compact, non-activating voice overlay and the shared physical-pixel PNG surface.
use crate::{
    R, Trigger, memory,
    ui::{self, ACCENT, round, scale},
};
use std::ptr::{self, NonNull};
use std::{cell::RefCell, io, mem, os::windows::ffi::OsStrExt, path::Path};
use windows::Win32::{
    Foundation::{COLORREF, HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
    Graphics::{Gdi::*, GdiPlus as gp},
    System::LibraryLoader::GetModuleHandleW,
    UI::HiDpi::GetDpiForWindow,
    UI::Input::KeyboardAndMouse::{GetCapture, ReleaseCapture, SetCapture},
    UI::WindowsAndMessaging::*,
};
use windows::core::{GUID, Owned, PCWSTR, w};

struct Selection(HDC, HGDIOBJ);
impl Selection {
    fn new(dc: HDC, object: HGDIOBJ) -> Option<Self> {
        if object.is_invalid() {
            return None;
        }
        let previous = unsafe { SelectObject(dc, object) };
        // Lazy: a failed selection must not create and drop a restore guard.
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
    _bitmap: Owned<HBITMAP>,
    bits: NonNull<u32>,
    len: usize,
}
fn surface(width: i32, height: i32, paint: impl FnOnce(HDC)) -> R<Surface> {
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
        // Initialize BGR and the unused high byte before any drawing can be queued.
        bits.as_ptr().write_bytes(0xff, len);
        // The DC drops before the bitmap, including when the caller's painter unwinds.
        let dc = MemoryDc(CreateCompatibleDC(None));
        if dc.0.is_invalid() || SelectObject(dc.0, (*bitmap).into()).is_invalid() {
            return Err(io::Error::other("cannot select PNG bitmap").into());
        }
        paint(dc.0);
        GdiFlush().ok()?;
        Ok(Surface {
            _bitmap: bitmap,
            bits,
            len,
        })
    }
}

struct GdiImage {
    token: usize,
    bitmap: *mut gp::GpBitmap,
}
impl Drop for GdiImage {
    fn drop(&mut self) {
        unsafe {
            if !self.bitmap.is_null() {
                gp::GdipDisposeImage(self.bitmap.cast());
            }
            gp::GdiplusShutdown(self.token);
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
/// The HDC and its selected bitmap are valid only for the duration of `paint`.
pub fn png(path: &Path, width: i32, height: i32, paint: impl FnOnce(HDC)) -> R {
    const PNG_CODEC: GUID = GUID::from_u128(0x557cf406_1a04_11d3_9a73_0000f81ef32e);
    // GDI+'s PixelFormat32bppRGB (BGRX); the high byte must not be treated as alpha.
    const BGRX: i32 = (9 | (32 << 8) | gp::PixelFormatGDI) as i32;
    let mut name: Vec<u16> = path.as_os_str().encode_wide().collect();
    if name.contains(&0) {
        return Err(io::Error::other("invalid PNG path").into());
    }
    name.push(0);
    let surface = surface(width, height, paint)?;
    unsafe {
        let mut token = 0;
        let startup = gp::GdiplusStartupInput {
            GdiplusVersion: 1,
            ..Default::default()
        };
        let status = gp::GdiplusStartup(&mut token, &startup, ptr::null_mut());
        gdi_status(status, "GDI+ startup")?;
        let mut image = GdiImage {
            token,
            bitmap: ptr::null_mut(),
        };
        let scan = surface.bits.as_ptr().cast();
        // Borrow the flushed DIB directly; GDI+ must release it before `surface` drops.
        let status = gp::GdipCreateBitmapFromScan0(width, height, width * 4, BGRX, Some(scan), &mut image.bitmap);
        gdi_status(status, "GDI+ bitmap")?;
        if image.bitmap.is_null() {
            return Err(io::Error::other("missing GDI+ bitmap").into());
        }
        let status = gp::GdipSaveImageToFile(image.bitmap.cast(), PCWSTR(name.as_ptr()), &PNG_CODEC, ptr::null());
        gdi_status(status, "PNG save")
    }
}

pub fn pixels(width: i32, height: i32, paint: impl FnOnce(HDC)) -> R<Vec<u32>> {
    let surface = surface(width, height, paint)?;
    Ok(unsafe { std::slice::from_raw_parts(surface.bits.as_ptr(), surface.len) }.to_vec())
}

const CARD_WIDTH: i32 = 392;
const WORD_WRAP: DRAW_TEXT_FORMAT = DRAW_TEXT_FORMAT(DT_WORDBREAK.0 | DT_NOPREFIX.0);
const PANEL: COLORREF = COLORREF(0x00161313);
const BUBBLE: i32 = 40;
const PILL: i32 = 40;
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

// Remove diagnostic segments and standalone metric/model tokens, not matching prose.
fn clean_text(input: &str, quiet: bool) -> String {
    let segments = input.split(['\n', '\r', '|', '•', '·']).map(str::trim).filter(|s| {
        let lower = s.to_lowercase();
        let Some((label, _)) = lower.split_once([':', '=', ' ']) else {
            return true;
        };
        (!quiet || !matches!(label, "step" | "шаг"))
            && (lower.as_bytes()[label.len()] == b' '
                || !matches!(
                    label,
                    "model" | "модель" | "tokens" | "токены" | "elapsed" | "latency" | "time" | "время"
                ))
    });
    segments
        .flat_map(str::split_whitespace)
        .filter(|word| {
            let w = word.trim_matches(|c: char| ",;()[]".contains(c)).to_lowercase();
            let n = w.trim_end_matches(char::is_alphabetic);
            let metric = n.starts_with(|c: char| c.is_ascii_digit())
                && n.chars().all(|c| c.is_ascii_digit() || ".,".contains(c))
                && matches!(&w[n.len()..], "s" | "sec" | "secs" | "ms" | "с" | "сек" | "мс");
            let clock = w.split_once(':').is_some_and(|(m, s)| {
                s.len() == 2 && !m.is_empty() && m.bytes().chain(s.bytes()).all(|c| c.is_ascii_digit())
            });
            let model = ["gpt-", "gemini-", "deepseek-", "claude-"]
                .iter()
                .any(|p| w.rsplit('/').next().unwrap().starts_with(p));
            !metric && !clock && !model
        })
        .collect::<Vec<_>>()
        .join(" ")
}
fn normalized(input: &str, quiet: bool) -> String {
    let (header, body) = input.split_once('\n').unwrap_or(("", input));
    let s: String = body
        .chars()
        .take(8192)
        .map(|c| if c.is_control() && c != '\n' { ' ' } else { c })
        .collect();
    let body = clean_text(&s, quiet);
    if header.is_empty() {
        body
    } else {
        format!("{header}\n{body}")
    }
}

#[derive(Clone, Copy)]
struct Layout {
    width: i32,
    height: i32,
    bubble: RECT,
    card: RECT,
    text: RECT,
}
fn font(dpi: u32) -> Owned<HFONT> {
    ui::font(dpi, 16, 600)
}
fn draw_text(dc: HDC, text: &str, r: &mut RECT, format: DRAW_TEXT_FORMAT) {
    // Don't pass the dangling buffer pointer of an empty Vec to DrawTextW.
    if text.is_empty() {
        return;
    }
    let mut units: Vec<u16> = text.encode_utf16().collect();
    unsafe {
        DrawTextW(dc, &mut units, r, WORD_WRAP | DT_CENTER | format);
    }
}
fn measure(dc: HDC, text: &str, width: i32) -> i32 {
    let mut r = rect(0, 0, width, 0);
    draw_text(dc, text, &mut r, DT_CALCRECT);
    r.bottom - r.top
}
fn scene(dc: HDC, dpi: u32, text: &str, draw: bool) -> Layout {
    let sc = |n| scale(n, dpi);
    let (width, size) = (sc(CARD_WIDTH), sc(BUBBLE));
    let bubble = rect((width - size) / 2, 0, (width + size) / 2, size);
    let (header, body) = text.split_once('\n').unwrap_or(("", text));
    let font = font(dpi);
    let _selected = Selection::new(dc, (*font).into());
    let pad = sc(20);
    let available = width - 2 * pad;
    let line = measure(dc, "Ag", available).max(sc(16));
    let top = size + sc(8);
    let y = top + sc(10) + if header.is_empty() { 0 } else { line };
    let content = measure(dc, body, available).min(line * 5);
    let height = y + content + sc(10);
    let margin = if body.is_empty() { sc(56) } else { 0 };
    let card = rect(margin, top, width - margin, height);
    let l = Layout {
        width,
        height,
        bubble,
        card,
        text: rect(pad, y, width - pad, y + content),
    };
    if draw {
        wave(dc, bubble, dpi, 0);
        round(dc, card, sc(PILL), PANEL);
        unsafe {
            SetBkMode(dc, TRANSPARENT);
            SetTextColor(dc, COLORREF(0x00ffffff));
        }
        let mut title = rect(pad, top + sc(10), width - pad, y);
        draw_text(dc, header, &mut title, DT_END_ELLIPSIS);
        unsafe {
            SetTextColor(dc, COLORREF(0x00ded8d8));
        }
        draw_text(dc, body, &mut { l.text }, DT_EDITCONTROL | DT_END_ELLIPSIS);
    }
    l
}
fn wave(dc: HDC, b: RECT, dpi: u32, phase: usize) {
    let sc = |v| scale(v, dpi);
    round(dc, b, b.bottom, PANEL);
    let bars = [7, 13, 20, 14, 8, 12, 17, 11];
    for i in 0..5 {
        let x = b.left + sc(9 + i * 5);
        let h = sc(bars[(phase + i as usize) % bars.len()]);
        let y = (b.bottom - h) / 2;
        round(dc, rect(x, y, x + sc(3), y + h), sc(3), ACCENT);
    }
}

/// Generate the same physical-pixel renderer used by the live overlay.
pub fn gallery(dir: &Path) -> R {
    std::fs::create_dir_all(dir)?;
    for percent in [100, 125, 150, 200] {
        let dpi = 96 * percent / 100;
        let (w, h) = (scale(480, dpi), scale(250, dpi));
        png(&dir.join(format!("overlay-{percent}.png")), w, h, |dc| unsafe {
            let bg = Owned::new(CreateSolidBrush(COLORREF(0x00f2f2f2)));
            if !bg.is_invalid() {
                FillRect(dc, &rect(0, 0, w, h), *bg);
            }
            let _ = SetViewportOrgEx(dc, (w - scale(CARD_WIDTH, dpi)) / 2, scale(24, dpi), None);
            let demo = match percent {
                100 => "Управление   ·   Слушаю…\nОткрой следующую вкладку",
                125 => "Диктовка   ·   Слушаю…\nДавайте встретимся в пятницу после обеда.",
                150 => "Быстрый Live   ·   Думаю…\nЧто у меня сегодня в календаре?",
                _ => "Быстрый Live   ·   Говорю…\nБлижайшая встреча — обсуждение дизайна. До неё ещё полчаса.",
            };
            scene(dc, dpi, demo, true);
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
    dpi: u32,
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
        let l = scene(dc, dpi, text, false);
        unsafe { ReleaseDC(Some(w), dc) };
        l
    })
}
fn region(w: HWND, l: Layout, dpi: u32) -> bool {
    let rounded =
        |r: RECT, d| unsafe { Owned::new(CreateRoundRectRgn(r.left, r.top, r.right + 1, r.bottom + 1, d, d)) };
    let r = rounded(l.bubble, scale(BUBBLE, dpi));
    if r.is_invalid() {
        return false;
    }
    unsafe {
        let c = rounded(l.card, scale(PILL, dpi));
        if c.is_invalid() || CombineRgn(Some(*r), Some(*r), Some(*c), RGN_OR) == RGN_ERROR {
            return false;
        }
        if SetWindowRgn(w, Some(*r), true) == 0 {
            return false;
        }
    }
    mem::forget(r); // The window owns the union after SetWindowRgn succeeds.
    true
}
const POSITION_FLAGS: SET_WINDOW_POS_FLAGS = SET_WINDOW_POS_FLAGS(SWP_NOACTIVATE.0 | SWP_NOOWNERZORDER.0);
fn resize(w: HWND, at: Option<POINT>, l: Layout, dpi: u32) -> bool {
    let p = at.unwrap_or_default();
    let flags = if at.is_none() {
        POSITION_FLAGS | SWP_NOMOVE
    } else {
        POSITION_FLAGS
    };
    unsafe {
        region(w, l, dpi)
            && SetWindowPos(w, Some(HWND_TOPMOST), p.x, p.y, l.width, l.height, flags).is_ok()
            && InvalidateRect(Some(w), None, false).as_bool()
    }
}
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
            WS_EX_TOPMOST | WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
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

pub fn pulse() {
    STATE.with_borrow_mut(|s| unsafe {
        if !s.window.is_invalid() && IsWindowVisible(s.window).as_bool() {
            s.phase = s.phase.wrapping_add(1);
            let dc = GetDC(Some(s.window));
            let x = scale(CARD_WIDTH - BUBBLE, s.dpi) / 2;
            let size = scale(BUBBLE, s.dpi);
            wave(dc, rect(x, 0, x + size, size), s.dpi, s.phase / 2);
            ReleaseDC(Some(s.window), dc);
        }
    });
}
/// Called on the UI thread. Empty input hides the overlay; clicks request Stop.
pub fn show(text: &str, quiet: bool) {
    let current = STATE.with_borrow(|s| s.window);
    if text.trim().is_empty() {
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
    let dragging = STATE.with_borrow_mut(|s| {
        s.window = w;
        s.text = text;
        s.dpi = dpi;
        s.drag.is_some()
    });
    let ready = layout.is_some_and(|l| {
        // A timer refresh may resize but must not reposition a window under capture.
        let at = (!dragging).then(|| position(w, fresh, l, dpi));
        resize(w, at, l, dpi)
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
            work.top + scale(24, dpi),
        )
    };
    let center = point(p.x.saturating_add(l.width / 2), p.y.saturating_add(l.height / 2));
    monitor_work(center).map_or(p, |work| clamp_position(p, l.width, l.height, work))
}

unsafe extern "system" fn window_proc(w: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_MOUSEACTIVATE => return LRESULT(MA_NOACTIVATE as isize),
            WM_ERASEBKGND => return LRESULT(1), // Avoid a flickering background erase.
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(w, &mut ps);
                if !dc.is_invalid() {
                    STATE.with_borrow(|s| scene(dc, s.dpi.max(96), &s.text, true));
                }
                let _ = EndPaint(w, &ps);
            }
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
                // Absolute screen coordinates keep the same anchor on either surface, on any monitor.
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
                    crate::trigger(Trigger::Stop);
                } else if let Some(r) = window_rect(w) {
                    let _ = memory::set_position(r.left, r.top);
                }
            }
            WM_CAPTURECHANGED => STATE.with_borrow_mut(|s| s.drag = None),
            WM_DPICHANGED => {
                let dpi = ((wp.0 & 0xffff) as u32).clamp(96, 768);
                let (text, dragging) = STATE.with_borrow_mut(|s| {
                    s.dpi = dpi;
                    (s.text.clone(), s.drag.is_some())
                });
                if lp.0 != 0
                    && let Some(l) = window_layout(w, dpi, &text)
                {
                    // The suggested RECT is valid during this message. Under capture keep the drag anchor.
                    let at = (!dragging).then(|| origin(*(lp.0 as *const RECT)));
                    resize(w, at, l, dpi);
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
    fn quiet_text(s: &str) -> String {
        clean_text(s, true)
    }
    #[test]
    fn quiet_removes_diagnostics_but_keeps_answer() {
        assert_eq!(quiet_text("Готово • 12.4s | model: gpt-4 | шаг 3"), "Готово");
        assert_eq!(quiet_text("Hello • gpt-4 • 42ms"), "Hello");
        assert_eq!(quiet_text("model: deepseek-v4"), "");
        assert_eq!(quiet_text("The model works well"), "The model works well");
    }
    #[test]
    fn clean_answer_keeps_numbers() {
        assert_eq!(quiet_text("Ответ: 42 • 00:18 | google/gemini-4-live 67мс"), "Ответ: 42");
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
        let listening = normalized("Fast Live   ·   Listening…\n", true);
        let headerless = normalized("A partial transcript", true);
        surface(CARD_WIDTH, 160, |dc| {
            for draw in [false, true] {
                let initial = scene(dc, 96, &listening, draw);
                assert_eq!(initial.text.bottom, initial.text.top);
                assert!(initial.text.top > initial.card.top + 10);

                let partial = scene(dc, 96, &headerless, draw);
                assert_eq!(partial.text.top, partial.card.top + 10);
                assert!(partial.text.bottom > partial.text.top);
            }
        })
        .unwrap();
    }
    #[test]
    fn wrapped_text_is_bounded_to_five_lines() {
        let dc = MemoryDc(unsafe { CreateCompatibleDC(None) });
        assert!(!dc.0.is_invalid());
        for dpi in [96, 120, 144, 192] {
            let short = scene(dc.0, dpi, "Hello", false);
            let long = scene(dc.0, dpi, &"A long answer ".repeat(200), false);
            assert!(long.height > short.height);
            let f = font(dpi);
            let _selected = Selection::new(dc.0, (*f).into());
            let line = measure(dc.0, "Ag", scale(CARD_WIDTH - 40, dpi)).max(scale(16, dpi));
            assert!(long.text.bottom - long.text.top <= line * 5);
            assert!(long.bubble.bottom < long.card.top);
        }
    }
}
