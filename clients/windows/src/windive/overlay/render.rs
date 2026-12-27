//! Top-down DIB. GDI+ draws directly into the premultiplied pixels consumed by USER32.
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

pub(super) struct Runtime(usize);
impl Runtime {
    pub fn start() -> Option<Self> {
        let mut token = 0;
        let input = gp::GdiplusStartupInput {
            GdiplusVersion: 1,
            SuppressExternalCodecs: true.into(),
            ..Default::default()
        };
        unsafe {
            check(gp::GdiplusStartup(&mut token, &input, null_mut()))?;
        }
        Some(Self(token))
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe { gp::GdiplusShutdown(self.0) }
    }
}
fn check(status: gp::Status) -> Option<()> {
    (status == gp::Ok).then_some(())
}

// Each native allocation gets its destructor before the next fallible call.
macro_rules! resource {
    ($name:ident, $ty:ident, $drop:ident) => {
        pub(super) struct $name(*mut gp::$ty);
        impl Drop for $name {
            fn drop(&mut self) {
                unsafe {
                    gp::$drop(self.0.cast());
                }
            }
        }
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
pub(super) const PANEL_RADIUS: f32 = 19.;
pub(super) const MAX_MESSAGE_WIDTH: f32 = 720.;

pub(super) const FLIGHT_MS:u32=142;
const STROKE_MS: u32 = 192;
pub(super) const REVEAL_MS: u32 = STROKE_MS + 112;

fn label_rect(text:&str, scale:f32, work:RECT, [x,y,w,h]:[i32;4], gap:i32) -> Option<(i32,i32,i32,i32)> {
    if text.is_empty() {return None;}
    let cw=(measure(crate::i18n::hints(),text,13.*scale,work.right as f32-work.left as f32)?.0 + 24.*scale).ceil() as i32;
    let ch=(30.*scale).round() as i32;
    let (l,t,r,b) = (work.left+2,work.top+2,work.right-2-cw,work.bottom-2-ch);
    if r<l || b<t {return None;}
    let cx=(x+(w-cw)/2).clamp(l,r);
    let cy=(y+(h-ch)/2).clamp(t,b);
    [(cx,y-gap-ch),(cx,y+h+gap),(x+w+gap,cy),(x-gap-cw,cy)].into_iter()
        .find(|(u,v)| (l..=r).contains(u)&&(t..=b).contains(v))
        .map(|(u,v)|(u,v,cw,ch))
}

impl Path {
    // Walk along four straight sections and quarter arcs by distance, not by segment.
    fn outline(x:f32,y:f32,w:f32,h:f32,r:f32,progress:f32)->Option<Self>{
        if progress>=1. {return Self::rounded(x,y,w,h,r);}
        let path=Self::new()?;
        let d=(2.*r).min(w).min(h);
        let r=d/2.;
        let arc=r*std::f32::consts::FRAC_PI_2;
        let mut left=progress*(2.*(w+h-2.*d)+4.*arc);
        for (u,v,dx,dy,l,t,angle) in [
            (x+r,y,w-d,0.,x+w-d,y,-90.),
            (x+w,y+r,0.,h-d,x+w-d,y+h-d,0.),
            (x+w-r,y+h,d-w,0.,x,y+h-d,90.),
            (x,y+h-r,0.,d-h,x,y,180.),
        ] {
            let len=dx.abs()+dy.abs();
            if len>0. {
                let portion=(left/len).min(1.);
                unsafe {check(gp::GdipAddPathLine(path.0,u,v,u+dx*portion,v+dy*portion))?;}
                left-=len;
            }
            if left<=0. {break;}
            unsafe {check(gp::GdipAddPathArc(path.0,l,t,d,d,angle,90.*(left/arc).min(1.)))?;}
            left-=arc;
            if left<=0. {break;}
        }
        Some(path)
    }

    fn new() -> Option<Self> {
        let mut p = null_mut();
        unsafe {
            check(gp::GdipCreatePath(gp::FillModeWinding, &mut p))?;
        }
        Some(Self(p))
    }
    fn rounded(x: f32, y: f32, w: f32, h: f32, r: f32) -> Option<Self> {
        let path = Self::new()?;
        let d = (2. * r).min(w).min(h);
        unsafe {
            for (l, t, a) in [
                (x, y, 180.),
                (x + w - d, y, 270.),
                (x + w - d, y + h - d, 0.),
                (x, y + h - d, 90.),
            ] {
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
        unsafe {
            check(gp::GdipCreateSolidFill(color, &mut b))?;
        }
        Some(Self(b))
    }
}
// Use the same GDI+ font, format and physical pixel units for layout and drawing.
fn measure(lang:Lang, text:&str, size:f32, width:f32)->Option<(f32,i32)> {
    if text.is_empty(){return Some((0.,1));}
    let mut result=None;
    Surface::draw(1,1,|g|{
        result=g.typeset(lang,text,gp::RectF{X:0.,Y:0.,Width:width,Height:size*128.},size,None,false);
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
    fn panel(&self, [x,y,w,h]: [f32;4], radius: f32, scale: f32, alpha: f32) -> Option<()> {
        for i in (1..=8).rev() {
            let d = (i as f32 - 0.5) * scale;
            let shadow = Path::rounded(x-d,y-d+1.5*scale,w+2.*d,h+2.*d,radius+d)?;
            let opacity = (22. * alpha * (1. - (i as f32-0.5)/8.).powi(2)).round() as u32;
            self.fill(&shadow, opacity << 24)?;
        }
        let body = Path::rounded(x,y,w,h,radius)?;
        self.fill(&body, ((253.*alpha).round() as u32)<<24 | 0x171619)?;
        self.stroke(&body, ((77.*alpha).round() as u32)<<24 | 0xdfd9da, (0.85*scale).max(1.))
    }
    fn label(&self, lang: Lang, text: &str, area: gp::RectF, size: f32, alpha: u32) -> Option<()> {
        self.typeset(lang,text,area,size,Some(alpha),false).map(|_|())
    }
    fn typeset(&self,lang:Lang,text:&str,area:gp::RectF,size:f32,ink:Option<u32>,start:bool)->Option<(f32,i32)> {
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
                check(gp::GdipCreateFontFamilyFromName(
                    w!("Segoe UI"),
                    null_mut(),
                    &mut family,
                ))?;
            }
            let family = Family(family);
            let mut font = null_mut();
            check(gp::GdipCreateFont(family.0, size, 0, gp::UnitPixel, &mut font))?;
            let font = Font(font);
            let mut fmt = null_mut();
            check(gp::GdipCreateStringFormat(
                gp::StringFormatFlagsLineLimit.0,
                0,
                &mut fmt,
            ))?;
            let fmt = Format(fmt);
            let alignment=if start {gp::StringAlignmentNear} else {gp::StringAlignmentCenter};
            check(gp::GdipSetStringFormatAlign(fmt.0, alignment))?;
            check(gp::GdipSetStringFormatLineAlign(fmt.0, alignment))?;
            check(gp::GdipSetStringFormatTrimming(
                fmt.0,
                gp::StringTrimmingEllipsisCharacter,
            ))?;
            let Some(alpha)=ink else {
                let mut bounds=gp::RectF::default();
                let mut lines=0;
                check(gp::GdipMeasureString(self.0,PCWSTR(text.as_ptr()),text.len() as i32,
                    font.0,&area,fmt.0,&mut bounds,null_mut(),&mut lines))?;
                return Some((bounds.Width.ceil(),lines.max(1)));
            };
            let b = Brush::new((alpha << 24) | 0xfafafa)?;
            check(gp::GdipDrawString(
                self.0,
                PCWSTR(text.as_ptr()),
                text.len() as i32,
                font.0,
                &area,
                fmt.0,
                b.0.cast(),
            ))?;
            Some((area.Width,1))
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
        unsafe {
            SelectObject(self.dc, self.old);
            let _ = DeleteObject(self.bitmap.into());
            let _ = DeleteDC(self.dc);
        }
    }
}
pub(super) mod ribbon;

impl Surface {
    fn draw(width: i32, height: i32, paint: impl FnOnce(&Graphics) -> Option<()>) -> Option<Self> {
        Self::draw_with_pixels(width, height, |_, _, _| {}, paint)
    }
    pub(super) fn draw_with_pixels(
        width: i32,
        height: i32,
        paint_bits: impl FnOnce(&mut [u32], i32, i32),
        paint: impl FnOnce(&Graphics) -> Option<()>,
    ) -> Option<Self> {
        if width <= 0 || height <= 0 || i64::from(width) * i64::from(height) > 16_777_216 {
            return None;
        }
        let info = BITMAPINFO {
            bmiHeader: BITMAPINFOHEADER {
                biSize: size_of::<BITMAPINFOHEADER>() as u32,
                biWidth: width,
                biHeight: -height,
                biPlanes: 1,
                biBitCount: 32,
                biCompression: BI_RGB.0,
                ..Default::default()
            },
            ..Default::default()
        };
        // SAFETY: the DIB outlives both the GDI+ image and its graphics context.
        unsafe {
            let mut bits = null_mut();
            let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).ok()?;
            let dc = CreateCompatibleDC(None);
            let old = SelectObject(dc, bitmap.into());
            let surface = Self {
                dc,
                bitmap,
                old,
                size: SIZE { cx: width, cy: height },
                #[cfg(test)]
                pixels: bits.cast(),
            };
            if bits.is_null() || old.is_invalid() {
                return None;
            }
            let total = (width * height) as usize;
            let slice = std::slice::from_raw_parts_mut(bits.cast::<u32>(), total);
            slice.fill(0);
            paint_bits(slice, width, height);
            let mut image = null_mut();
            const PARGB32: i32 = 0x000e200b;
            check(gp::GdipCreateBitmapFromScan0(
                width,
                height,
                width * 4,
                PARGB32,
                Some(bits.cast()),
                &mut image,
            ))?;
            let image = Image(image);
            let mut graphics = null_mut();
            check(gp::GdipGetImageGraphicsContext(image.0.cast(), &mut graphics))?;
            let g = Graphics(graphics);
            check(gp::GdipSetSmoothingMode(g.0, gp::SmoothingModeHighQuality))?;
            check(gp::GdipSetTextRenderingHint(g.0, gp::TextRenderingHintAntiAlias))?;
            paint(&g)?;
            drop(g);
            drop(image);
            Some(surface)
        }
    }
    // The body is 38 logical pixels across at rest. Padding belongs to the
    // shadow, not the visible bubble. Keep its center on the same pixel grid.
    pub(super) fn grip(width:i32,height:i32)->Option<Self> {
        // A nonzero alpha activates native layered hit testing without
        // putting a visible block in front of the primary label.
        Self::draw(width,height,|g|
            g.fill(&Path::rounded(0.,0.,width as f32,height as f32,0.5)?,0x01000000))
    }

    #[cfg(test)]
    pub(super) fn bubble(text:&str,kind:Kind,lang:Lang,s:f32,max_width:i32,reveal:f32,pulse:f32)->Option<Self>{
        Self::progress_bubble(text,kind,lang,s,max_width,(760.*s).round() as i32,reveal,pulse,"",0.)
    }
    pub(super) fn progress_bubble(
        text: &str,
        kind: Kind,
        lang: Lang,
        s: f32,
        max_width: i32,
        max_height: i32,
        reveal: f32,
        pulse: f32,
        line:&str,fade:f32,
    ) -> Option<Self> {
        let answer = matches!(kind, Kind::Answer | Kind::Coach);
        #[cfg(test)]
        let topic = matches!(kind, Kind::Topic(_));
        #[cfg(not(test))]
        let topic = false;
        let compact = kind.compact();
        let decorated = answer || topic;
        let inset = BUBBLE_INSET * s;
        let side = 14. * s;
        let text_left = if decorated { 43. * s } else { side };
        let cap = if answer { MAX_MESSAGE_WIDTH } else { 420. } * s;
        let avail_h = (max_height as f32).max(220. * s);
        let mut font = if topic { 14. } else { 15.5 } * s;
        let mut line_step = 21. * s;
        let mut body_width = 38. * s;
        let mut lines = 1f32;
        if !compact {
            for (pt, step) in [(if topic { 14. } else { 15.5 }, 21.), (13.5, 18.5), (12., 16.5)] {
                font = pt * s;
                line_step = step * s;
                let extent = measure(lang, text, font, 16384.)?.0;
                body_width = (extent + text_left + side + 7. * s)
                    .clamp(86. * s, cap)
                    .min(max_width as f32 - 2. * inset);
                let layout = (body_width - text_left - side).max(s);
                let measured = if answer { measure(lang, text, font, layout)?.1 } else { 1 };
                lines = measured.max(1) as f32;
                let est_h = (62. + if answer { 4. } else { 0. }) * s + (lines - 1.) * line_step;
                if !answer || est_h <= avail_h {
                    break;
                }
            }
        }
        let max_lines = (((avail_h - 66. * s) / line_step).floor() + 1.).max(4.);
        let lines = lines.min(max_lines);
        let width = ((38. * s + (body_width - 38. * s) * reveal) + 2. * inset).round() as i32;
        let height = ((62. * s + (if answer { 4. * s } else { 0. } + (lines - 1.) * line_step) * reveal)).round() as i32;
        let (w,h) = (width as f32 - 2. * inset, height as f32 - 2. * inset);
        if w < 30. * s {
            return None;
        }
        let progress = !line.is_empty() && fade > 0.;
        let line_w = if progress {
            (measure(lang,line,12.*s,16384.)?.0 + 26.*s).clamp(130.*s,350.*s)
                .min(max_width as f32 - 2. * inset)
        } else { 0. };
        let total_w = width.max((line_w + 2. * inset).ceil() as i32).min(max_width);
        let total_h = height + if progress { (30.*s).ceil() as i32 } else { 0 };
        Self::draw(total_w, total_h, |g| {
            let x = (total_w as f32 - w) / 2.;
            let y = inset;
            g.panel([x,y,w,h],(h/2.).min(PANEL_RADIUS*s),s,1.)?;
            if progress {
                let lx = (total_w as f32 - line_w) / 2.;
                let ly = y + h + 6. * s;
                g.panel([lx,ly,line_w,24.*s],12.*s,s,fade)?;
                g.label(lang,line,gp::RectF{X:lx+7.*s,Y:ly,Width:line_w-14.*s,Height:24.*s},12.*s,(fade*255.) as u32)?;
            }
            let dot = |cx: f32, cy: f32, radius: f32, color: u32| {
                let r = radius * s;
                g.fill(&Path::rounded(cx-r,cy-r,2.*r,2.*r,r)?,color)
            };
            let (cx,cy) = (x+w/2.,y+h/2.);
            let dots = |cx,cy| {
                dot(cx-7.*s,cy,1.8,0xffc3c4c8)?;
                dot(cx,cy,1.9+pulse,0xffff3540)?;
                dot(cx+7.*s,cy,1.8,0xffc3c4c8)
            };
            match kind {
                Kind::Listening => {
                    dot(cx,cy,16.,0x66a6262b)?;
                    return g.waveform(cx/s,cy/s,s,pulse,0.,0xfffffafa);
                }
                Kind::Thinking => return dots(cx,cy),
                Kind::Idle => return dot(cx,cy,3.5,0xffd1d2d4),
                #[cfg(test)]
                Kind::Topic(_) if reveal < 0.20 => return dots(cx,cy),
                _ if reveal < 0.15 => return dot(cx,cy,3.5,0xffd1d2d4),
                _ => (),
            }
            let alpha = (((reveal - 0.15) / 0.45).clamp(0.,1.) * 255.).round() as u32;
            let text_width = (w - text_left - side).max(s);
            if decorated && w > text_left + side {
                let at = x + 22. * s;
                if topic { dots(at,cy)?; }
                else { let icon_scale = 0.78*s;
                    g.waveform(at/icon_scale,(y+22.*s)/icon_scale,icon_scale,0.55,0.6,0xffff4149)?; }
            }
            let text_y = if answer { y + 10.*s } else { y };
            let text_h = (y+h-text_y - if answer {7.*s} else {0.}).max(s);
            g.typeset(lang,text,gp::RectF{X:x+text_left,Y:text_y,Width:text_width,Height:text_h},
                font,Some(alpha),answer)?;
            Some(())
        })
    }
    #[cfg(test)]
    pub fn mark(mark: Mark, s: f32) -> Option<(POINT, Self)> {
        Self::annotated(mark,s,"",Default::default())
    }
    #[cfg(test)]
    pub fn annotated(mark: Mark, s: f32, label: &str, work: RECT) -> Option<(POINT, Self)> {
        Self::animated(mark,s,label,work,REVEAL_MS)
    }

    pub(super) fn flight(from:POINT,to:POINT,s:f32,ms:u32)->Option<(POINT,Self)>{
        let t=(ms as f32/FLIGHT_MS as f32).min(1.);
        let f=t*t*(3.-2.*t);
        let position=|a:i32,b:i32| a+((b-a) as f32*f).round() as i32;
        let x=position(from.x,to.x);
        let y=position(from.y,to.y);
        let r=(12.*s).ceil() as i32;
        let alpha=1.-(2.*t-1.).abs().powi(4);
        let image=Self::draw(2*r,2*r,|g|{
            let dot=|size:f32,opacity:f32,color:u32|{
                let d=size*s;
                let offset=r as f32-d/2.;
                g.fill(&Path::rounded(offset,offset,d,d,d/2.)?,(((alpha*opacity) as u32)<<24)|color)
            };
            dot(23.,34.,0x101114)?;
            dot(15.,224.,0x101114)?;
            dot(11.,255.,0xffffff)?;
            dot(6.,255.,0xfa1622)
        })?;
        Some((POINT{x:x-r,y:y-r},image))
    }

    pub fn animated(mark: Mark, s: f32, label: &str, work: RECT, ms: u32) -> Option<(POINT, Self)> {
        let pad = (10. * s).ceil() as i32;
        let edge = (32. * s).round() as i32;
        let (mut dx, mut dy) = (1., -1.);
        let (left, top, w, h) = match mark {
            Mark::Rect([l, t, r, b]) if r > l && b > t => (l - 3, t - 3, r - l + 6, b - t + 6),
            Mark::Rect(_) => return None,
            Mark::Drag((x,y),(u,v)) => {
                let gap=(14.*s).ceil() as i32;
                (x.min(u)-gap,y.min(v)-gap,(x-u).abs()+2*gap,(y-v).abs()+2*gap)
            }
            Mark::Ring(x, y) => {
                let r = ((if label.is_empty() { 6. } else { 14. }) * s).round() as i32;
                (x - r, y - r, 2 * r, 2 * r)
            }
            Mark::Arrow(x, y) => {
                if work.right > work.left && x + edge + pad > work.right { dx = -1.; }
                if work.bottom > work.top && y - edge - pad < work.top { dy = 1.; }
                (if dx < 0. {x-edge} else {x}, if dy < 0. {y-edge} else {y}, edge, edge)
            }
        };
        let mut pos=POINT{x:left-pad,y:top-pad};
        let (mut right,mut bottom)=(left+w+pad,top+h+pad);
        // Allocate final bounds from the first frame so revealing the label never shifts the stroke.
        let label_box = label_rect(label,s,work,[left,top,w,h],pad);
        if let Some((cx,cy,cw,ch))=label_box {
            pos.x=pos.x.min(cx-2); pos.y=pos.y.min(cy-2);
            right=right.max(cx+cw+2); bottom=bottom.max(cy+ch+2);
        }
        let progress = (ms as f32 / STROKE_MS as f32).clamp(0.,1.);
        let alpha = (ms.saturating_sub(STROKE_MS) as f32 / (REVEAL_MS-STROKE_MS) as f32).min(1.);
        let image = Self::draw(right-pos.x,bottom-pos.y, |g| {
            if alpha > 0. && let Some((cx,cy,cw,ch))=label_box {
                let (x,y,w,h)=((cx-pos.x) as f32,(cy-pos.y) as f32,cw as f32,ch as f32);
                let body=Path::rounded(x,y,w,h,h/2.)?;
                let fade=|v:f32| ((v*alpha).round() as u32)<<24;
                g.fill(&body,fade(250.)|0x17181b)?;
                g.stroke(&body,fade(112.)|0xffffff,s)?;
                g.label(crate::i18n::hints(),label,gp::RectF{X:x+6.*s,Y:y+2.*s,Width:w-12.*s,Height:h-4.*s},13.*s,(255.*alpha) as u32)?;
            }
            if progress == 0. {return Some(());}
            let (p,q,w,h)=((left-pos.x) as f32,(top-pos.y) as f32,w as f32,h as f32);
            let path = match mark {
                Mark::Arrow(x,y) => {
                    let (x,y)=((x-pos.x) as f32,(y-pos.y) as f32);
                    let path = Path::new()?;
                    let stem = 1. - (progress/0.70).min(1.);
                    let tip = ((progress-0.70)/0.30).clamp(0.,1.) * s;
                    unsafe {
                        check(gp::GdipAddPathLine(path.0,x+dx*w,y+dy*h,x+dx*w*stem,y+dy*h*stem))?;
                        if tip>0. {
                            check(gp::GdipAddPathLine(path.0,x,y,x+dx*13.*tip,y+dy*tip))?;
                            check(gp::GdipStartPathFigure(path.0))?;
                            check(gp::GdipAddPathLine(path.0,x,y,x+dx*tip,y+dy*13.*tip))?;
                        }
                    }
                    path
                }
                Mark::Drag((x,y),(u,v))=>{
                    let path=Path::new()?;
                    let (vx,vy)=((u-x) as f32,(v-y) as f32);
                    let len=vx.hypot(vy).max(1.);
                    let (ux,uy)=(vx/len,vy/len);
                    let (sx,sy)=((x-pos.x) as f32,(y-pos.y) as f32);
                    let end=len*progress;
                    let mut t=0.;
                    unsafe {
                        while t<end {
                            let next=(t+7.*s).min(end);
                            check(gp::GdipStartPathFigure(path.0))?;
                            check(gp::GdipAddPathLine(path.0,sx+t*ux,sy+t*uy,sx+next*ux,sy+next*uy))?;
                            t+=12.*s;
                        }
                        let (ex,ey)=(sx+end*ux,sy+end*uy);
                        let d=(11.*s).min(end);
                        for side in [-0.62,0.62] {
                            check(gp::GdipStartPathFigure(path.0))?;
                            check(gp::GdipAddPathLine(path.0,ex,ey,ex-d*(ux+side*uy),ey-d*(uy-side*ux)))?;
                        }
                    }
                    path
                }
                Mark::Rect(_) => Path::outline(p,q,w,h,8.*s,progress)?,
                Mark::Ring(..) => Path::outline(p,q,w,h,w/2.,progress)?,
            };
            let steps = (6. * s).ceil() as u32;
            for i in (1..=steps).rev() {
                let f = i as f32 / steps as f32;
                let opacity = ((1. - f) * 31. / s).round() as u32;
                g.stroke(&path, opacity << 24, (4. + 10. * f) * s)?;
            }
            g.stroke(&path, 0xb0101114, 4. * s)?;
            g.stroke(&path, 0xffffffff, 2. * s)?;
            Some(())
        })?;
        Some((pos, image))
    }
    pub fn upload(&self, h: HWND, pos: POINT, opacity: u8) -> Option<()> {
        let blend = BLENDFUNCTION {
            BlendOp: AC_SRC_OVER as u8,
            BlendFlags: 0,
            SourceConstantAlpha: opacity,
            AlphaFormat: AC_SRC_ALPHA as u8,
        };
        unsafe {
            UpdateLayeredWindow(
                h,
                None,
                Some(&pos),
                Some(&self.size),
                Some(self.dc),
                Some(&POINT::default()),
                Default::default(),
                Some(&blend),
                ULW_ALPHA,
            )
            .ok()
        }
    }
}

#[cfg(test)]
impl Surface {
    pub(super) fn bytes(&self) -> &[u8] {
        unsafe { std::slice::from_raw_parts(self.pixels, (self.size.cx * self.size.cy * 4) as usize) }
    }
    // Only the uniform test backdrop is sampled. Desktop pixels are never written to disk.
    pub(super) fn sample(origin: POINT, width: i32, height: i32) -> Vec<u8> {
        let frame = Self::draw(width, height, |_| Some(())).unwrap();
        unsafe {
            let screen = GetDC(None);
            let result = BitBlt(
                frame.dc,
                0,
                0,
                width,
                height,
                Some(screen),
                origin.x,
                origin.y,
                SRCCOPY | CAPTUREBLT,
            );
            ReleaseDC(None, screen);
            result.unwrap();
            assert!(GdiFlush().as_bool());
        }
        frame.bytes().to_owned()
    }
}

#[cfg(test)]
#[path = "showcase.rs"]
pub(super) mod showcase;
