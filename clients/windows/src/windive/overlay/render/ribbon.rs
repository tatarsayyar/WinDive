// All geometry is logical pixels. The microphone, text and buttons share
// a fixed strip. Only samples from the microphone advance the ribbon.
use super::{Graphics, Path, Surface, PANEL_RADIUS, check, gp};
use crate::i18n::Lang;
use std::f32::consts::TAU;

pub(crate) const WIDTH: i32 = 312;
pub(crate) const HEIGHT: i32 = 76;
pub(crate) const STOP: i32 = 242;
pub(crate) const CLOSE: i32 = 284;
pub(crate) const BODY_BOTTOM: f32 = 68.;

fn disc(x: f32, y: f32, r: f32, s: f32) -> Option<Path> {
    Path::rounded((x - r) * s, (y - r) * s, 2. * r * s, 2. * r * s, r * s)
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
        for (i, base) in [2., 5., 8., 5.5, 3., 6.5, 2.5].into_iter().enumerate() {
            let u = i as f32;
            let h = base * (0.67 + level * (0.54 + 0.41 * (phase * 3. + u * 1.8).sin()));
            let cx = x + (u - 3.) * 3.55;
            self.line((cx, y - h), (cx, y + h), ink, 2.15, s)?;
        }
        Some(())
    }

    fn ribbon(&self, s: f32, level: f32, phase: f32) -> Option<()> {
        const N: usize = 100;
        let (x, y) = (40., 38.);
        self.fill(&disc(x, y, 30., s)?, 0xff151515)?;
        for (r, c) in [(29., 0x35fa1622), (26., 0x26fa1622), (19., 0x60fa1622)] {
            self.fill(&disc(x, y, r, s)?, c)?;
        }
        // Sweep a pair of translucent ribbons around the same core. Their
        // changing width and crossings come from the polar curves, not a GIF.
        let mut points = [gp::PointF::default(); N + 1];
        for layer in 0..=14 {
            let t = layer as f32 / 14.;
            for (i, p) in points.iter_mut().enumerate() {
                let a = TAU * i as f32 / N as f32;
                let outer = (a * 3. + phase).sin() * 2.7 + (a * 5. - phase * 2.).cos() * 1.3;
                let inner = (a * 4. - phase - 0.6).cos() * 3.8 + (a * 2. + phase).sin() * 1.4;
                let r = 21.8 + 3.0 * t + (1. - t) * inner + t * outer + level * 1.8;
                let (sn, cs) = a.sin_cos();
                *p = gp::PointF {
                    X: (x + r * cs) * s,
                    Y: (y + r * sn) * s,
                };
            }
            let path = Path::new()?;
            // SAFETY: the array stays alive throughout the copying call.
            unsafe {
                check(gp::GdipAddPathLine2(path.0, points.as_ptr(), points.len() as i32))?;
            }
            if matches!(layer, 0 | 7 | 14) {
                self.stroke(&path, 0x24fa1622, 5.5 * s)?;
                self.stroke(&path, 0x45fa1622, 2.4 * s)?;
            }
            let color = match layer {
                0 | 14 => 0xe5fa1622,
                1 | 13 => 0x96fa1622,
                7 => 0x99fa1622,
                _ => 0x4cfa1622,
            };
            self.stroke(&path, color, 0.85 * s)?;
        }
        self.fill(&disc(x, y, 17.5, s)?, 0xff242424)?;
        self.stroke(&disc(x, y, 17.5, s)?, 0xa4fa1622, 0.8 * s)?;
        self.waveform(x, y, s, level, phase, 0xfffafafa)
    }
}

impl Surface {
    pub(in crate::overlay) fn controls(state: u32, lang: Lang, s: f32) -> Option<Self> {
        Self::meter(state, lang, s, 0, 0.)
    }
    pub(in crate::overlay) fn meter(state: u32, lang: Lang, s: f32, level: u8, phase: f32) -> Option<Self> {
        let (en, ru) = match state {
            1 => ("Starting…", "Запуск…"),
            2 => ("Dictation", "Диктовка"),
            3 => ("Voice control", "Управление"),
            8 => ("Live conversation", "Живой разговор"),
            4 => ("Working", "Выполняю"),
            5 => ("Finishing", "Завершаю"),
            7 => ("Choose mode", "Выбор режима"),
            _ => ("Paused", "Пауза"),
        };
        let label = if lang == Lang::Ru { ru } else { en };
        Self::draw(
            (WIDTH as f32 * s).ceil() as i32,
            (HEIGHT as f32 * s).ceil() as i32,
            |g| {
                let body = [8.*s,8.*s,(WIDTH as f32-16.)*s,(BODY_BOTTOM-8.)*s];
                g.panel(body,PANEL_RADIUS*s,s,1.)?;
                g.ribbon(s, f32::from(level) / 10., phase)?;
                g.label(
                    lang,
                    label,
                    gp::RectF {
                        X: 76. * s,
                        Y: 13. * s,
                        Width: 140. * s,
                        Height: 50. * s,
                    },
                    14. * s,
                    255,
                )?;
                let (stop, close) = (STOP as f32, CLOSE as f32);
                g.fill(&disc(stop, 38., 18., s)?, 0xff292929)?;
                g.fill(&disc(stop, 38., 18., s)?, 0x30fa1622)?;
                g.stroke(&disc(stop, 38., 17.5, s)?, 0xc7fa1622, s)?;
                g.fill(
                    &Path::rounded((stop - 6.) * s, 32. * s, 12. * s, 12. * s, 2.6 * s)?,
                    0xfffa1622,
                )?;
                g.fill(&disc(close, 38., 17., s)?, 0xff292929)?;
                g.stroke(&disc(close, 38., 17., s)?, 0x38ffffff, 0.8 * s)?;
                for d in [-5., 5.] {
                    g.line((close - 5., 38. - d), (close + 5., 38. + d), 0xfffafafa, 1.85, s)?;
                }
                Some(())
            },
        )
    }
}
