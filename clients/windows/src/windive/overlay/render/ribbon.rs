// All geometry is logical pixels. The volumetric nebula orb renders directly
// into premultiplied BGRA DIB pixels (inspired by windive.sayyar.space), while
// GDI+ draws only the crisp equalizer bars and hover controls on top.
use super::{Graphics, Path, Surface, check, gp};
use crate::i18n::Lang;

pub(crate) const WIDTH: i32 = 380;
pub(crate) const HEIGHT: i32 = 76;
pub(crate) const STOP: i32 = 278;
pub(crate) const CLOSE: i32 = 320;
pub(crate) const BODY_BOTTOM: f32 = 68.;

#[derive(Clone, Copy)]
enum Palette {
    /// Control ON / Live / Working: fiery crimson-scarlet nebula (like windive.sayyar.space).
    Control,
    /// Dictation (Control OFF): warm, luminous coral-rose cloud — rich & clean on light and dark screens.
    Dictate,
    /// Starting / Paused / Choose: warm soft amber-pearl cloud.
    Standby,
}

impl Palette {
    fn for_state(state: u32) -> Self {
        match state {
            3 | 4 | 8 => Self::Control,
            2 => Self::Dictate,
            _ => Self::Standby,
        }
    }
    #[inline]
    fn rgb(self, heat: f32) -> (f32, f32, f32) {
        let h = heat.clamp(0.0, 1.0);
        match self {
            // Deep crimson halo -> vivid scarlet body -> bright ruby-orange highlight.
            Self::Control => {
                let r = (0.86 + 0.14 * h).min(1.0);
                let g = 0.025 + 0.34 * h * h + 0.08 * h;
                let b = 0.06 + 0.14 * h * h;
                (r, g, b)
            }
            // Lush warm coral nebula: rich coral-rose halo -> bright warm peach-coral body -> luminous cream-coral crest.
            Self::Dictate => {
                let r = (0.94 + 0.06 * h).min(1.0);
                let g = 0.36 + 0.36 * h + 0.14 * h * h;
                let b = 0.28 + 0.32 * h + 0.18 * h * h;
                (r, g, b)
            }
            // Soft warm pearl-amber for transient startup/pause states.
            Self::Standby => {
                let r = 0.88 + 0.12 * h;
                let g = 0.62 + 0.28 * h;
                let b = 0.44 + 0.34 * h;
                (r, g, b)
            }
        }
    }
}

/// Lush, volumetric software nebula shader rendered straight into a ~76x76 logical
/// region of the premultiplied BGRA DIB. Zero solid disc, zero wireframe threads,
/// <0.3% CPU at 12-30 FPS adaptive cadence.
fn render_nebula_bits(bits: &mut [u32], width: i32, height: i32, s: f32, level: f32, phase: f32, palette: Palette) {
    let cx = 38.0 * s;
    let cy = 38.0 * s;
    let max_r = 35.0 * s;
    let x0 = ((cx - max_r).floor() as i32).max(0);
    let y0 = ((cy - max_r).floor() as i32).max(0);
    let x1 = ((cx + max_r).ceil() as i32).min(width - 1);
    let y1 = ((cy + max_r).ceil() as i32).min(height - 1);
    let inv_r = 1.0 / (28.5 * s).max(1.0);
    let t = phase;
    let beat_y = level.clamp(0.0, 1.0);
    let beat_z = (t * 2.0).sin() * 0.5 + 0.5;
    let breath = (t * 1.4).sin() * 0.032 + beat_y * 0.075;

    for py in y0..=y1 {
        let dy = (py as f32 + 0.5 - cy) * inv_r;
        let dy2 = dy * dy;
        let row = (py * width) as usize;
        for px in x0..=x1 {
            let dx = (px as f32 + 0.5 - cx) * inv_r;
            let r2 = dx * dx + dy2;
            if r2 > 1.56 {
                continue;
            }
            let r = r2.sqrt();
            let a = dy.atan2(dx);

            // 3 lush flowing golden-ratio nebula bands matching site.js vertex/fragment kinematics,
            // wrapping a clean luminous open center behind the equalizer.
            let mut density = 0.0f32;
            let mut hot = 0.0f32;
            for layer in 0..3 {
                let p = layer as f32 * 1.618;
                let turn = a + 0.16 * (2.0 * a + p + 0.35 * t).sin();
                let fold = (3.0 * turn + p + 0.42 * t).sin() + 0.45 * (5.0 * a - 1.6 * p - 0.55 * t).cos();
                let swell = (2.0 * turn - 1.6 * p - 0.62 * t).sin();
                let center_r = 0.72 + 0.048 * (layer as f32 - 1.0) + 0.058 * fold + 0.046 * swell + breath;
                let band_w = 0.185 + 0.055 * (0.5 + 0.5 * (3.0 * a - 0.7 * t + 2.0 * p).cos()) + 0.045 * beat_y;
                let u = (r - center_r) / band_w;
                let body = (-u * u * 2.4).exp();
                // Silky luminous filament ridge + bright specular crest inside the volumetric mist.
                let ridge = (-(u - 0.16).powi(2) * 14.0).exp();
                let wave = 0.58 + 0.42 * (2.0 * a + 0.7 * t + p + u * 0.9).cos();
                let spec = (0.5 + 0.5 * (3.0 * a - 1.15 * t + p).cos()).powi(4);
                let l_lum = body * wave * (0.62 + 0.78 * ridge + 0.48 * spec);
                density += l_lum;
                hot += l_lum * (0.38 + 0.65 * ridge + 0.55 * spec);
            }

            // Lush volumetric mist bed concentrated in the cloud ring (r=0.45..1.05),
            // leaving the inner equalizer core open and crisp just like windive.sayyar.space.
            let inner_mask = ((r - 0.36) / 0.18).clamp(0.0, 1.0);
            let inner_mask = inner_mask * inner_mask * (3.0 - 2.0 * inner_mask);
            let radial_glow = (-((r - 0.72) / 0.25).powi(2)).exp();
            let outer_fade = (1.0 - ((r - 0.94).max(0.0) / 0.30)).clamp(0.0, 1.0);
            let outer_fade = outer_fade * outer_fade * (3.0 - 2.0 * outer_fade);

            let energy = (density * 0.58 + radial_glow * (0.46 + 0.16 * beat_y + 0.06 * beat_z)) * inner_mask * outer_fade;
            // Keep alpha >= 1 inside the central drag/hover zone so layered hit-testing stays rock solid.
            let alpha = (energy * 0.98).clamp(0.0, 0.98);
            let a_u8 = if r < 0.78 {
                (alpha * 255.0).round().max(1.0) as u32
            } else {
                (alpha * 255.0).round() as u32
            };
            if a_u8 == 0 {
                continue;
            }
            let heat = (hot / (density + 0.45) + 0.18 * beat_y).clamp(0.0, 1.0);
            let (cr, cg, cb) = palette.rgb(heat);
            // Premultiplied BGRA (PARGB32) expected by UpdateLayeredWindow.
            let a_f = a_u8 as f32;
            let r_u8 = (cr * a_f).round().min(255.0) as u32;
            let g_u8 = (cg * a_f).round().min(255.0) as u32;
            let b_u8 = (cb * a_f).round().min(255.0) as u32;
            bits[row + px as usize] = (a_u8 << 24) | (r_u8 << 16) | (g_u8 << 8) | b_u8;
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
        let halo = if ink & 0x00ff_ffff == 0x00ff_ffff { 0x3e00_0000 } else { 0x48ff_ffff };
        for (i, base) in [2.2, 5.2, 8.2, 5.8, 3.2, 6.8, 2.6].into_iter().enumerate() {
            let u = i as f32;
            let h = base * (0.64 + level * (0.58 + 0.42 * (phase * 3. + u * 1.8).sin()));
            let cx = x + (u - 3.) * 3.55;
            self.line((cx, y - h), (cx, y + h), halo, 3.4, s)?;
            self.line((cx, y - h), (cx, y + h), ink, 2.2, s)?;
        }
        Some(())
    }
}

impl Surface {
    #[cfg(test)]
    pub(in crate::overlay) fn controls(state: u32, lang: Lang, s: f32) -> Option<Self> {
        Self::meter(state, lang, s, 0, 0.)
    }
    #[cfg(any(test, feature = "desktop-lab"))]
    pub(in crate::overlay) fn meter(state: u32, lang: Lang, s: f32, level: u8, phase: f32) -> Option<Self> {
        Self::floating(state, lang, s, level, phase, 0., false, false)
    }
    pub(in crate::overlay) fn floating(
        state: u32,
        lang: Lang,
        s: f32,
        level: u8,
        phase: f32,
        reveal: f32,
        hover: bool,
        light: bool,
    ) -> Option<Self> {
        let (en, ru) = match state {
            1 => ("Starting…", "Запуск…"),
            2 => ("Dictation", "Диктовка"),
            3 => ("Control ON", "Управление ВКЛ"),
            8 => ("Live voice ON", "Живой голос ВКЛ"),
            4 => ("Working…", "Выполняю…"),
            5 => ("Finishing", "Завершаю"),
            7 => ("Choose mode", "Выбор режима"),
            _ => ("Paused", "Пауза"),
        };
        let label = if lang == Lang::Ru { ru } else { en };
        let palette = Palette::for_state(state);
        let amp = f32::from(level) / 10.;
        let eq_ink = match palette {
            Palette::Control => 0xffffffff,
            Palette::Dictate => if light { 0xff241014 } else { 0xffffffff },
            Palette::Standby => if light { 0xff1c1917 } else { 0xfffffaf5 },
        };
        Self::draw_with_pixels(
            (WIDTH as f32 * s).ceil() as i32,
            (HEIGHT as f32 * s).ceil() as i32,
            |bits, w, h| render_nebula_bits(bits, w, h, s, amp, phase, palette),
            |g| {
                g.waveform(38., 38., s, amp, phase, eq_ink)?;
                if reveal <= 0.01 {
                    return Some(());
                }
                let shift = 10. * (1. - reveal);
                let fade = |a: f32, rgb: u32| ((a * reveal) as u32) << 24 | rgb;
                // Bridge orb-to-wing gap so moving pointer onto Stop/Close/+ never flickers.
                g.fill(&Path::rounded(40. * s, 20. * s, 50. * s, 36. * s, s)?, 0x01000000)?;
                let width = if hover { 292. } else { 154. };
                let wing = Path::rounded((76. - shift) * s, 20. * s, width * s, 36. * s, 18. * s)?;
                g.fill(&wing, fade(172., 0x1c181b))?;
                let border = match palette {
                    Palette::Control => 0xff3b47,
                    Palette::Dictate => 0xff8a73,
                    Palette::Standby => 0xe6d2b8,
                };
                g.stroke(&wing, fade(115., border), 1.0 * s)?;
                g.label(
                    lang,
                    label,
                    gp::RectF {
                        X: (84. - shift) * s,
                        Y: 20. * s,
                        Width: 142. * s,
                        Height: 36. * s,
                    },
                    13.0 * s,
                    (255. * reveal) as u32,
                )?;
                if hover {
                    let (stop, close, plus) = (STOP as f32 - shift, CLOSE as f32 - shift, 352. - shift);
                    g.fill(&Path::rounded((stop - 6.) * s, 32. * s, 12. * s, 12. * s, 2. * s)?, fade(255., 0xff3946))?;
                    let ink = fade(255., 0xffffff);
                    for d in [-5., 5.] {
                        g.line((close - 5., 38. - d), (close + 5., 38. + d), ink, 1.8, s)?;
                    }
                    g.line((plus - 6., 38.), (plus + 6., 38.), ink, 1.8, s)?;
                    g.line((plus, 32.), (plus, 44.), ink, 1.8, s)?;
                }
                Some(())
            },
        )
    }
}
