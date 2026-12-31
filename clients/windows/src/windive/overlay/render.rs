//! Top-down premultiplied DIB + GDI+ rendering for Coral Orb, bubbles, and target marks.
use super::{Kind, Mark};
use crate::i18n::Lang;
use std::ptr::null_mut;
use windows::{
    Win32::{
        Foundation::{HWND, POINT, RECT, SIZE},
        Graphics::{Gdi::*, GdiPlus as gp},
        UI::WindowsAndMessaging::*,
    },
    core::{PCWSTR, w},
};

pub(super) mod ribbon;

pub(super) struct Runtime(usize);
impl Runtime {
    pub fn start() -> Option<Self> {
        let mut token = 0;
        let input = gp::GdiplusStartupInput { GdiplusVersion: 1, SuppressExternalCodecs: true.into(), ..Default::default() };
        unsafe { check(gp::GdiplusStartup(&mut token, &input, null_mut()))?; }
        Some(Self(token))
    }
}
impl Drop for Runtime { fn drop(&mut self) { unsafe { gp::GdiplusShutdown(self.0) } } }
fn check(status: gp::Status) -> Option<()> { (status == gp::Ok).then_some(()) }

macro_rules! resource {
    ($name:ident, $ty:ident, $drop:ident) => {
        pub(super) struct $name(*mut gp::$ty);
        impl Drop for $name { fn drop(&mut self) { unsafe { gp::$drop(self.0.cast()); } } }
    };
}
resource!(Image, GpBitmap, GdipDisposeImage);
resource!(Graphics, GpGraphics, GdipDeleteGraphics);
resource!(Path, GpPath, GdipDeletePath);
resource!(Brush, GpSolidFill, GdipDeleteBrush);
resource!(Pen, GpPen, GdipDeletePen);
resource!(Family, GpFontFamily, GdipDeleteFontFamily);
resource!(Font, GpFont, GdipDeleteFont);
resource!(Format, GpStringFormat, GdipDeleteStringFormat);

pub(super) const BUBBLE_INSET: f32 = 12.;
const STROKE_MS: u32 = 192;
pub(super) const REVEAL_MS: u32 = STROKE_MS + 112;

fn label_rect(text: &str, scale: f32, work: RECT, [x, y, w, h]: [i32; 4], gap: i32) -> Option<(i32, i32, i32, i32)> {
    if text.is_empty() { return None; }
    let cw = (measure(crate::i18n::hints(), text, 13. * scale, (work.right - work.left) as f32)?.0 + 24. * scale).ceil() as i32;
    let ch = (30. * scale).round() as i32;
    let (l, t, r, b) = (work.left + 2, work.top + 2, work.right - 2 - cw, work.bottom - 2 - ch);
    if r < l || b < t { return None; }
    let (cx, cy) = ((x + (w - cw) / 2).clamp(l, r), (y + (h - ch) / 2).clamp(t, b));
    [(cx, y - gap - ch), (cx, y + h + gap), (x + w + gap, cy), (x - gap - cw, cy)]
        .into_iter().find(|(u, v)| (l..=r).contains(u) && (t..=b).contains(v)).map(|(u, v)| (u, v, cw, ch))
}

impl Path {
    fn new() -> Option<Self> {
        let mut p = null_mut();
        unsafe { check(gp::GdipCreatePath(gp::FillModeWinding, &mut p))?; }
        Some(Self(p))
    }
    fn rounded(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Self> {
        let path = Self::new()?;
        let d = (2. * r).min(w).min(h);
        unsafe {
            for (l, t, a) in [(x, y, 180.), (x + w - d, y, 270.), (x + w - d, y + h - d, 0.), (x, y + h - d, 90.)] {
                check(gp::GdipAddPathArc(path.0, l, t, d, d, a, 90.))?;
            }
            check(gp::GdipClosePathFigure(path.0))?;
        }
        Some(path)
    }
}

impl Brush {
    fn new(color: u32) -> Option<Self> {
        let mut b = null_mut();
        unsafe { check(gp::GdipCreateSolidFill(color, &mut b))?; }
        Some(Self(b))
    }
}

fn measure(lang: Lang, text: &str, size: f32, width: f32) -> Option<(f32, i32)> {
    if text.is_empty() { return Some((0., 1)); }
    let mut result = None;
    Surface::draw(1, 1, |g| {
        result = g.typeset(lang, text, gp::RectF { X: 0., Y: 0., Width: width, Height: size * 128. }, size, None, false);
        Some(())
    })?;
    result
}

impl Graphics {
    fn fill(&self, path: &Path, color: u32) -> Option<()> {
        let b = Brush::new(color)?;
        unsafe { check(gp::GdipFillPath(self.0, b.0.cast(), path.0)) }
    }
    fn stroke(&self, path: &Path, color: u32, width: f32) -> Option<()> {
        let mut p = null_mut();
        unsafe {
            check(gp::GdipCreatePen1(color, width, gp::UnitPixel, &mut p))?;
            let pen = Pen(p);
            check(gp::GdipSetPenLineJoin(pen.0, gp::LineJoinRound))?;
            check(gp::GdipSetPenStartCap(pen.0, gp::LineCapRound))?;
            check(gp::GdipSetPenEndCap(pen.0, gp::LineCapRound))?;
            check(gp::GdipDrawPath(self.0, pen.0, path.0))
        }
    }
    fn panel(&self, [x, y, w, h]: [f32; 4], radius: f32, scale: f32) -> Option<()> {
        for i in (1..=6).rev() {
            let d = (i as f32 - 0.5) * scale;
            let shadow = Path::rounded(x - d, y - d + 1.5 * scale, w + 2. * d, h + 2. * d, radius + d)?;
            let opacity = (20. * (1. - (i as f32 - 0.5) / 6.).powi(2)).round() as u32;
            self.fill(&shadow, opacity << 24)?;
        }
        let body = Path::rounded(x, y, w, h, radius)?;
        self.fill(&body, 0xfd17_1619)?;
        self.stroke(&body, 0x4ddf_d9da, (0.85 * scale).max(1.))
    }
    fn label(&self, lang: Lang, text: &str, area: gp::RectF, size: f32, alpha: u32) -> Option<()> {
        self.typeset(lang, text, area, size, Some(alpha), false).map(|_| ())
    }
    fn typeset(&self, lang: Lang, text: &str, area: gp::RectF, size: f32, ink: Option<u32>, start: bool) -> Option<(f32, i32)> {
        let text: Vec<u16> = text.encode_utf16().collect();
        unsafe {
            let mut family = null_mut();
            let face = match lang {
                Lang::ZhCn => w!("Microsoft YaHei"),
                Lang::Ja => w!("Yu Gothic"),
                Lang::Ko => w!("Malgun Gothic"),
                Lang::Hi => w!("Nirmala UI"),
                _ => w!("Segoe UI Variable"),
            };
            if gp::GdipCreateFontFamilyFromName(face, null_mut(), &mut family) != gp::Ok {
                check(gp::GdipCreateFontFamilyFromName(w!("Segoe UI"), null_mut(), &mut family))?;
            }
            let family = Family(family);
            let mut font = null_mut();
            check(gp::GdipCreateFont(family.0, size, 0, gp::UnitPixel, &mut font))?;
            let font = Font(font);
            let mut fmt = null_mut();
            check(gp::GdipCreateStringFormat(gp::StringFormatFlagsLineLimit.0, 0, &mut fmt))?;
            let fmt = Format(fmt);
            let alignment = if start { gp::StringAlignmentNear } else { gp::StringAlignmentCenter };
            check(gp::GdipSetStringFormatAlign(fmt.0, alignment))?;
            check(gp::GdipSetStringFormatLineAlign(fmt.0, alignment))?;
            check(gp::GdipSetStringFormatTrimming(fmt.0, gp::StringTrimmingEllipsisCharacter))?;
            let Some(alpha) = ink else {
                let (mut bounds, mut lines) = (gp::RectF::default(), 0);
                check(gp::GdipMeasureString(self.0, PCWSTR(text.as_ptr()), text.len() as i32, font.0, &area, fmt.0, &mut bounds, null_mut(), &mut lines))?;
                return Some((bounds.Width.ceil(), lines.max(1)));
            };
            let b = Brush::new((alpha << 24) | 0xfafafa)?;
            check(gp::GdipDrawString(self.0, PCWSTR(text.as_ptr()), text.len() as i32, font.0, &area, fmt.0, b.0.cast()))?;
            Some((area.Width, 1))
        }
    }
}

pub(super) struct Surface {
    dc: HDC,
    bitmap: HBITMAP,
    old: HGDIOBJ,
    pub size: SIZE,
    #[cfg(test)]
    pub pixels: *const u8,
}
impl Drop for Surface {
    fn drop(&mut self) {
        unsafe { SelectObject(self.dc, self.old); let _ = DeleteObject(self.bitmap.into()); let _ = DeleteDC(self.dc); }
    }
}

impl Surface {
    fn draw(width: i32, height: i32, paint: impl FnOnce(&Graphics) -> Option<()>) -> Option<Self> {
        Self::draw_with_pixels(width, height, |_, _, _| {}, paint)
    }
    pub(super) fn draw_with_pixels(width: i32, height: i32, paint_bits: impl FnOnce(&mut [u32], i32, i32), paint: impl FnOnce(&Graphics) -> Option<()>) -> Option<Self> {
        if width <= 0 || height <= 0 || i64::from(width) * i64::from(height) > 16_777_216 { return None; }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32, biWidth: width, biHeight: -height,
                biPlanes: 1, biBitCount: 32, biCompression: BI_RGB.0, ..Default::default()
            },
            ..Default::default()
        };
        unsafe {
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, bitmap.into());
            let surface = Self { dc, bitmap, old, size: SIZE { cx: width, cy: height }, #[cfg(test)] pixels: bits.cast() };
            if bits.is_null() || old.is_invalid() { return None; }
            let slice = std::slice::from_raw_parts_mut(bits.cast::<u32>(), (width * height) as usize);
            slice.fill(0);
            paint_bits(slice, width, height);
            let mut image = null_mut();
            check(gp::GdipCreateBitmapFromScan0(width, height, width * 4, 0x000e200b, Some(bits.cast()), &mut image))?;
            let image = Image(image);
            let mut graphics = null_mut();
            check(gp::GdipGetImageGraphicsContext(image.0.cast(), &mut graphics))?;
            let g = Graphics(graphics);
            check(gp::GdipSetSmoothingMode(g.0, gp::SmoothingModeHighQuality))?;
            check(gp::GdipSetTextRenderingHint(g.0, gp::TextRenderingHintAntiAlias))?;
            paint(&g)?;
            drop(g); drop(image);
            Some(surface)
        }
    }

    pub(super) fn bubble(text: &str, kind: Kind, lang: Lang, s: f32, max_width: i32, max_height: i32) -> Option<Self> {
        let answer = kind == Kind::Answer;
        let inset = BUBBLE_INSET * s;
        let (side, text_left) = (14. * s, if answer { 40. * s } else { 14. * s });
        let cap = if answer { 720. } else { 420. } * s;
        let font = 14.5 * s;
        let line_step = 20. * s;
        let extent = measure(lang, text, font, 16384.)?.0;
        let w = (extent + text_left + side + 8. * s).clamp(86. * s, cap).min(max_width as f32 - 2. * inset);
        let lines = if answer { measure(lang, text, font, (w - text_left - side).max(s))?.1.max(1) as f32 } else { 1. };
        let h = (42. * s + (lines - 1.) * line_step).min(max_height as f32 - 2. * inset);
        let (tw, th) = ((w + 2. * inset).round() as i32, (h + 2. * inset).round() as i32);
        Self::draw(tw, th, |g| {
            g.panel([inset, inset, w, h], (h / 2.).min(19. * s), s)?;
            if answer { g.waveform((inset + 22. * s) / (0.78 * s), (inset + 21. * s) / (0.78 * s), 0.78 * s, 0.55, 0.6, 0xffff4149)?; }
            let ty = if answer { inset + 9. * s } else { inset };
            g.typeset(lang, text, gp::RectF { X: inset + text_left, Y: ty, Width: (w - text_left - side).max(s), Height: (h - if answer { 16. * s } else { 0. }).max(s) }, font, Some(255), answer)?;
            Some(())
        })
    }

    pub fn animated(mark: Mark, s: f32, label: &str, work: RECT, ms: u32) -> Option<(POINT, Self)> {
        let pad = (10. * s).ceil() as i32;
        let edge = (32. * s).round() as i32;
        let (mut dx, mut dy) = (1., -1.);
        let (left, top, w, h) = match mark {
            Mark::Rect([l, t, r, b]) if r > l && b > t => (l - 3, t - 3, r - l + 6, b - t + 6),
            Mark::Rect(_) => return None,
            Mark::Drag((x, y), (u, v)) => { let g = (14. * s).ceil() as i32; (x.min(u) - g, y.min(v) - g, (x - u).abs() + 2 * g, (y - v).abs() + 2 * g) }
            Mark::Ring(x, y) => { let r = ((if label.is_empty() { 6. } else { 14. }) * s).round() as i32; (x - r, y - r, 2 * r, 2 * r) }
            Mark::Arrow(x, y) => {
                if work.right > work.left && x + edge + pad > work.right { dx = -1.; }
                if work.bottom > work.top && y - edge - pad < work.top { dy = 1.; }
                (if dx < 0. { x - edge } else { x }, if dy < 0. { y - edge } else { y }, edge, edge)
            }
        };
        let mut pos = POINT { x: left - pad, y: top - pad };
        let (mut right, mut bottom) = (left + w + pad, top + h + pad);
        let label_box = label_rect(label, s, work, [left, top, w, h], pad);
        if let Some((cx, cy, cw, ch)) = label_box {
            pos.x = pos.x.min(cx - 2); pos.y = pos.y.min(cy - 2);
            right = right.max(cx + cw + 2); bottom = bottom.max(cy + ch + 2);
        }
        let progress = (ms as f32 / STROKE_MS as f32).clamp(0., 1.);
        let alpha = (ms.saturating_sub(STROKE_MS) as f32 / (REVEAL_MS - STROKE_MS) as f32).min(1.);
        let image = Self::draw(right - pos.x, bottom - pos.y, |g| {
            if alpha > 0. && let Some((cx, cy, cw, ch)) = label_box {
                let (x, y, w, h) = ((cx - pos.x) as f32, (cy - pos.y) as f32, cw as f32, ch as f32);
                let body = Path::rounded(x, y, w, h, h / 2.)?;
                let fade = |v: f32| ((v * alpha).round() as u32) << 24;
                g.fill(&body, fade(250.) | 0x17181b)?;
                g.stroke(&body, fade(112.) | 0xffffff, s)?;
                g.label(crate::i18n::hints(), label, gp::RectF { X: x + 6. * s, Y: y + 2. * s, Width: w - 12. * s, Height: h - 4. * s }, 13. * s, (255. * alpha) as u32)?;
            }
            if progress == 0. { return Some(()); }
            let (p, q, w, h) = ((left - pos.x) as f32, (top - pos.y) as f32, w as f32, h as f32);
            let path = match mark {
                Mark::Arrow(x, y) => {
                    let (x, y) = ((x - pos.x) as f32, (y - pos.y) as f32);
                    let path = Path::new()?;
                    unsafe {
                        check(gp::GdipAddPathLine(path.0, x + dx * w, y + dy * h, x, y))?;
                        check(gp::GdipAddPathLine(path.0, x, y, x + dx * 13. * s, y + dy * s))?;
                        check(gp::GdipStartPathFigure(path.0))?;
                        check(gp::GdipAddPathLine(path.0, x, y, x + dx * s, y + dy * 13. * s))?;
                    }
                    path
                }
                Mark::Drag((x, y), (u, v)) => {
                    let path = Path::new()?;
                    unsafe { check(gp::GdipAddPathLine(path.0, (x - pos.x) as f32, (y - pos.y) as f32, (u - pos.x) as f32, (v - pos.y) as f32))?; }
                    path
                }
                Mark::Rect(_) => Path::rounded(p, q, w, h, 8. * s)?,
                Mark::Ring(..) => Path::rounded(p, q, w, h, w / 2.)?,
            };
            g.stroke(&path, 0xb010_1114, 4. * s)?;
            g.stroke(&path, 0xffff_ffff, 2. * s)
        })?;
        Some((pos, image))
    }

    pub fn upload(&self, h: HWND, pos: POINT, opacity: u8) -> Option<()> {
        let blend = BLENDFUNCTION { BlendOp: AC_SRC_OVER as u8, BlendFlags: 0, SourceConstantAlpha: opacity, AlphaFormat: AC_SRC_ALPHA as u8 };
        unsafe { UpdateLayeredWindow(h, None, Some(&pos), Some(&self.size), Some(self.dc), Some(&POINT::default()), Default::default(), Some(&blend), ULW_ALPHA).ok() }
    }

    #[cfg(test)]
    pub(super) fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.pixels, (self.size.cx * self.size.cy * 4) as usize) }
    }
}
