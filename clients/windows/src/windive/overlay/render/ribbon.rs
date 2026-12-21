// All geometry is logical pixels. The microphone, text and buttons share
// a fixed strip. Only samples from the microphone advance the ribbon.
use super::{Graphics, Path, Surface, check, gp};
use crate::i18n::Lang;
use std::f32::consts::TAU;

pub(crate) const WIDTH: i32 = 254;
pub(crate) const HEIGHT: i32 = 76;
pub(crate) const STOP: i32 = 184;
pub(crate) const CLOSE: i32 = 226;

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
        let (x, y) = (38., 38.);
        self.fill(&disc(x, y, 35., s)?, 0xff15080c)?;
        for (r, c) in [(34., 0x35a7000d), (30., 0x26ff1325), (21., 0x60a90611)] {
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
                let r = 24.8 + 3.4 * t + (1. - t) * inner + t * outer + level * 1.8;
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
                self.stroke(&path, 0x24ff0414, 5.5 * s)?;
                self.stroke(&path, 0x45ff1525, 2.4 * s)?;
            }
            let color = match layer {
                0 | 14 => 0xe5ff4142,
                1 | 13 => 0x96ff171d,
                7 => 0x99ff6650,
                _ => 0x4cff1a27,
            };
            self.stroke(&path, color, 0.85 * s)?;
        }
        self.fill(&disc(x, y, 17.5, s)?, 0xff240d12)?;
        self.stroke(&disc(x, y, 17.5, s)?, 0xa4d32431, 0.8 * s)?;
        self.waveform(x, y, s, level, phase, 0xfffff6f4)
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
            8 => ("Live", "Живой\nразговор"),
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
                for i in 1..=5 {
                    let d = i as f32;
                    g.fill(
                        &Path::rounded(
                            (8. - d) * s,
                            (13. - d) * s,
                            (240. + 2. * d) * s,
                            (52. + 2. * d) * s,
                            (22. + d) * s,
                        )?,
                        0x16000000,
                    )?;
                }
                let body = Path::rounded(8. * s, 12. * s, 240. * s, 52. * s, 22. * s)?;
                g.fill(&body, 0xfe171619)?;
                g.stroke(&body, 0x52ddd8da, 0.9 * s)?;
                g.ribbon(s, f32::from(level) / 10., phase)?;
                g.label(
                    lang,
                    label,
                    gp::RectF {
                        X: 74. * s,
                        Y: 13. * s,
                        Width: 89. * s,
                        Height: 50. * s,
                    },
                    if matches!(state, 3 | 7 | 8) { 12. * s } else { 14. * s },
                    255,
                )?;
                let (stop, close) = (STOP as f32, CLOSE as f32);
                g.fill(&disc(stop, 38., 18., s)?, 0xff43151c)?;
                g.stroke(&disc(stop, 38., 17.5, s)?, 0xc7f04550, s)?;
                g.fill(
                    &Path::rounded((stop - 6.) * s, 32. * s, 12. * s, 12. * s, 2.6 * s)?,
                    0xffff4952,
                )?;
                g.fill(&disc(close, 38., 17., s)?, 0xff29292c)?;
                g.stroke(&disc(close, 38., 17., s)?, 0x38ffffff, 0.8 * s)?;
                for d in [-5., 5.] {
                    g.line((close - 5., 38. - d), (close + 5., 38. + d), 0xfff6f5f6, 1.85, s)?;
                }
                Some(())
            },
        )
    }
}
