//! Animated PARGB cloud. Only the static caption and buttons need GDI+.
use super::{Graphics, Path, Surface, check, gp};
use crate::i18n::Lang;
use std::f32::consts::TAU;

pub(crate) const WIDTH: i32 = 380;
pub(crate) const HEIGHT: i32 = 76;
pub(crate) const STOP: i32 = 278;
pub(crate) const CLOSE: i32 = 320;
const RAYS: usize = 192;

#[derive(Clone, Copy, Default)]
struct Band { radius: f32, width: f32, light: f32 }
struct Pixel { x: u16, y: u16, radius: f32, ray: u16, mix: f32 }

#[derive(Default)]
pub(in crate::overlay) struct Cloud {
    side: usize,
    ring: Vec<Pixel>,
}

impl Cloud {
    // Cache polar coordinates for the current DPI. Trigonometry then scales
    // with the number of rays, independent of the number of physical pixels.
    fn resize(&mut self, side: usize) {
        self.side = side;
        self.ring.clear();
        let scale = HEIGHT as f32 / side as f32;
        for y in 0..side {
            for x in 0..side {
                let dx = (x as f32 + 0.5) * scale - 38.;
                let dy = (y as f32 + 0.5) * scale - 38.;
                let radius = (dx * dx + dy * dy).sqrt();
                if !(11.0..36.0).contains(&radius) { continue }
                let angle = (dy.atan2(dx) / TAU + 0.5) * RAYS as f32;
                self.ring.push(Pixel { x: x as u16, y: y as u16, radius,
                    ray: (angle as usize % RAYS) as u16, mix: angle.fract() });
            }
        }
    }

    pub(in crate::overlay) fn paint(&mut self, frame: &mut Surface, left: bool,
        state: u32, level: f32, t: f32, light: bool) {
        let (stride, side) = (frame.size.cx as usize, frame.size.cy as usize);
        if self.side != side { self.resize(side); }
        // SAFETY: Surface owns the top-down 32-bit DIB. Its GDI+ graphics
        // context has been dropped, and this thread exclusively owns the frame.
        let bits = unsafe { std::slice::from_raw_parts_mut(frame.pixels, stride * side) };
        let start = if left { stride - side } else { 0 };
        let bits = &mut bits[start..];
        let mut rays = [[Band::default(); 4]; RAYS + 1];
        let beat = 0.55 * (1.3*t).sin() + 0.27 * (2.3*t).cos() + 1.55*level;
        for (i, ray) in rays[..RAYS].iter_mut().enumerate() {
            let a = TAU * (i as f32 / RAYS as f32 - 0.5);
            for (j, b) in ray.iter_mut().enumerate() {
                let p = j as f32 * 1.618;
                let turn = a + 0.16 * (2.*a + p + 0.3*t).sin();
                let fold = (3.*turn + p + 0.4*t).sin() + 0.48*(5.*a - 1.6*p - 0.5*t).cos();
                let swell = (2.*turn - 1.6*p - 0.6*t).sin();
                let depth = 0.5 + 0.5*(3.*a - 0.7*t + 2.*p).cos();
                b.radius = 22.7 + (j as f32 - 1.5)*0.91 + 2.15*fold + 1.82*swell + beat;
                b.width = 2.6 + 2.6*depth + level;
                b.light = 0.36 + 0.36*depth + 0.23*(2.*a + 0.6*t + p).cos();
            }
        }
        rays[RAYS] = rays[0];
        // The centre stays visually clear. One unit of alpha keeps it draggable.
        let c = side as f32 * 0.5;
        let s = side as f32 / HEIGHT as f32;
        let middle = (c-11.*s).floor() as usize..(c+11.*s).ceil() as usize;
        for y in middle.clone() { bits[y*stride+middle.start..y*stride+middle.end].fill(0x01000000); }
        for px in &self.ring {
            let (x, y, ray) = (px.x as usize, px.y as usize, px.ray as usize);
            let mut mist = 0.;
            let mut crest = 0.;
            let lerp = |a, b| a + (b-a)*px.mix;
            for (a,b) in rays[ray].iter().zip(&rays[ray+1]) {
                let d = px.radius - lerp(a.radius,b.radius);
                let u = d / lerp(a.width,b.width);
                let energy = lerp(a.light,b.light);
                mist += energy * (1. - 0.48*u*u).max(0.).powi(3);
                let v = d - 0.9;
                crest += energy * (1. - 0.58*v*v).max(0.).powi(2);
            }
            let veil = (1. - ((px.radius - 23.) / 13.).powi(2)).max(0.).powi(3);
            let glow = (0.095*veil + 0.29*mist + 1.02*crest) * (0.96 + 0.14*level);
            let alpha = (255. * (1. - (1. + glow*0.55).powi(-3))) as u32;
            let a = alpha.max(u32::from(px.radius < 26.));
            let heat = (0.65*crest + 0.06*mist).min(1.) * if light { 0.42 } else { 1. };
            let (g,b) = match state {
                2 => (0.05 + 0.4*heat, 0.15 + 0.13*heat),
                3 | 4 | 8 => (0.024 + 0.42*heat, 0.085 + 0.05*heat),
                _ => (0.21 + 0.34*heat, 0.14 + 0.16*heat),
            };
            let red = (a as f32 * (0.96 + 0.04*heat)) as u32;
            let bridge = stride > side && y.abs_diff(side/2) < side/12
                && if left { x < side/2 } else { x > side/2 };
            bits[y*stride + x] = a.max(u32::from(bridge))<<24 | red<<16
                | ((a as f32*g) as u32)<<8 | (a as f32*b) as u32;
        }
        // Antialiased capsule coverage, single ink. Listening follows speech,
        // control pulses from the centre, thinking moves a crest across the bars.
        let ink = if light { 0x01000000 } else { 0x01010101 };
        for (i, base) in [2.0, 4.3, 6.8, 5.1, 2.9, 5.5, 2.3].into_iter().enumerate() {
            let k = i as f32 - 3.;
            let h = match state {
                4 => 1.6 + 5.7*(0.5+0.5*(3.8*t-k*0.95).cos()).powi(2),
                3 | 8 => (7.2 - 1.65*k.abs()) * (0.76 + 0.18*(2.6*t-k.abs()).sin() + level*0.62),
                _ => base * (0.72 + 0.09*(1.9*t+k).sin() + level*(0.6+0.35*(4.*t+k*1.8).sin())),
            } * s;
            let x = c + k*3.55*s;
            let r = 1.1*s + 0.5;
            for py in (c-h-r).floor() as usize..(c+h+r).ceil() as usize {
                let dy = ((py as f32 + 0.5 - c).abs() - h).max(0.);
                for px in (x-r).floor() as usize..(x+r).ceil() as usize {
                    let dx = px as f32 + 0.5 - x;
                    let a = (255. * (r - (dx*dx+dy*dy).sqrt()).clamp(0.,1.)) as u32;
                    if a != 0 { bits[py*stride+px] = ink*a; }
                }
            }
        }
    }
}

impl Graphics {
    fn line(&self, a: (f32, f32), b: (f32, f32), color: u32, weight: f32, s: f32) -> Option<()> {
        let p = Path::new()?;
        // SAFETY: GDI+ copies both points into this locally owned path.
        unsafe {
            check(gp::GdipAddPathLine(p.0, a.0 * s, a.1 * s, b.0 * s, b.1 * s))?;
        }
        self.stroke(&p, color, weight * s)
    }

    pub(super) fn waveform(&self, x: f32, y: f32, s: f32, level: f32, phase: f32, ink: u32) -> Option<()> {
        for (i, base) in [2.2, 5.2, 8.2, 5.8, 3.2, 6.8, 2.6].into_iter().enumerate() {
            let u = i as f32;
            let h = base * (0.64 + level * (0.58 + 0.42 * (phase * 3. + u * 1.8).sin()));
            let cx = x + (u - 3.) * 3.55;
            self.line((cx, y - h), (cx, y + h), ink, 2.2, s)?;
        }
        Some(())
    }
}

impl Surface {
    // The wing is static between transitions. Collapse to a square DIB at rest.
    pub(in crate::overlay) fn wing(state: u32, lang: Lang, s: f32, reveal: f32, hover: bool, left: bool) -> Option<Self> {
        let side = (HEIGHT as f32 * s).ceil() as i32;
        let width = if reveal == 0. { side } else { (WIDTH as f32 * s).ceil() as i32 };
        Self::draw(width, side, |g| {
            if reveal == 0. { return Some(()) }
            let (en, ru) = match state {
                1 => ("Starting…", "Запуск…"),
                2 => ("Dictation", "Диктовка"),
                3 => ("Control", "Управление"),
                8 => ("Live voice", "Живой разговор"),
                4 => ("Working…", "Выполняю…"),
                5 => ("Finishing", "Завершаю"),
                7 => ("Choose mode", "Выбор режима"),
                _ => ("Paused", "Пауза"),
            };
            let fade = |a: f32, rgb: u32| ((a * reveal) as u32) << 24 | rgb;
            let x = |u: f32| if left { WIDTH as f32 - u } else { u };
            let shift = 6. * (1. - reveal);
            let span = if hover { 292. } else { 154. };
            let start = 78. - shift;
            let origin = if left { x(start + span) } else { start };
            // Transparent hit bridge. Never repaint the outer corners of the cloud.
            g.fill(&Path::rounded(x(if left { 86. } else { 56. })*s, 31.*s, 30.*s, 14.*s, s)?, 0x01000000)?;
            let wing = Path::rounded(origin*s, 20.*s, span*s, 36.*s, 18.*s)?;
            g.fill(&wing, fade(200., 0x19181d))?;
            g.stroke(&wing, fade(82., 0xff827e), s)?;
            let label_x = if left { x(start+154.) } else { start };
            g.label(lang, if lang == Lang::Ru { ru } else { en }, gp::RectF {
                X: label_x*s, Y: 20.*s, Width: 154.*s, Height: 36.*s,
            }, 13.0*s, (255. * reveal) as u32)?;
            if hover {
                let (stop, close, plus) = (x(STOP as f32-shift), x(CLOSE as f32-shift), x(352.-shift));
                g.fill(&Path::rounded((stop-6.)*s, 32.*s, 12.*s, 12.*s, 2.*s)?, fade(255., 0xff3946))?;
                let ink = fade(255., 0xffffff);
                for d in [-5., 5.] {
                    g.line((close-5.,38.-d), (close+5.,38.+d), ink, 1.8, s)?;
                }
                g.line((plus-6.,38.), (plus+6.,38.), ink, 1.8, s)?;
                g.line((plus,32.), (plus,44.), ink, 1.8, s)?;
            }
            Some(())
        })
    }

    #[cfg(test)]
    pub(in crate::overlay) fn floating(state: u32, lang: Lang, s: f32, level: u8, phase: f32, reveal: f32, hover: bool, light: bool) -> Option<Self> {
        let mut image = Self::wing(state, lang, s, reveal, hover, false)?;
        Cloud::default().paint(&mut image, false, state, level as f32 / 10., phase, light);
        Some(image)
    }
}
