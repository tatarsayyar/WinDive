// All geometry is logical pixels. The microphone, text and buttons share
// a fixed strip. The halo breathes independently of the microphone.
use super::{Graphics, Path, Surface, check, gp};
use crate::i18n::Lang;
use std::f32::consts::TAU;

pub(crate) const WIDTH: i32 = 344;
pub(crate) const HEIGHT: i32 = 76;
pub(crate) const STOP: i32 = 242;
pub(crate) const CLOSE: i32 = 284;
pub(crate) const BODY_BOTTOM: f32 = 68.;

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
        let halo = if ink & 0x00ff_ffff == 0x00ff_ffff { 0x3c00_0000 } else { 0x44ff_ffff };
        for (i, base) in [2., 5., 8., 5.5, 3., 6.5, 2.5].into_iter().enumerate() {
            let u = i as f32;
            let h = base * (0.67 + level * (0.54 + 0.41 * (phase * 3. + u * 1.8).sin()));
            let cx = x + (u - 3.) * 3.55;
            self.line((cx, y - h), (cx, y + h), halo, 3.6, s)?;
            self.line((cx, y - h), (cx, y + h), ink, 2.15, s)?;
        }
        Some(())
    }

    fn ribbon(&self, s: f32, level: f32, phase: f32, light: bool) -> Option<()> {
        // Lightweight 6-layer organic translucent crimson cloud (288 vertices vs 1500):
        // zero solid disc fill, smooth breathing waves, near-0% GDI+ CPU load.
        const N: usize = 48;
        const LAYERS: usize = 6;
        let (x, y) = (40., 38.);
        // Alpha 1 keeps the transparent center draggable/hoverable on a layered HWND.
        self.fill(&Path::rounded(18.*s,18.*s,44.*s,40.*s,8.*s)?,0x01000000)?;
        let mut points = [gp::PointF::default(); N + 1];
        for layer in 0..LAYERS {
            let t = layer as f32 / (LAYERS - 1) as f32;
            for (i, p) in points.iter_mut().enumerate() {
                let a = TAU * i as f32 / N as f32;
                let outer = (a * 3. + phase).sin() * 2.8 + (a * 5. - phase * 2.).cos() * 1.3;
                let inner = (a * 4. - phase - 0.6).cos() * 3.6 + (a * 2. + phase).sin() * 1.4;
                let breath = (phase * 2.).sin() * (0.85 + level);
                let r = 19.5 + 6.5 * t + (1. - t) * inner + t * outer
                    + (phase + 2. * a + t * 4.).sin() * 1.6 + breath + level * 1.2;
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
            if matches!(layer, 0 | 3 | 5) {
                self.stroke(&path, 0x1aff0414, 5.2 * s)?;
                self.stroke(&path, 0x3cff1525, 2.3 * s)?;
            }
            let color = match layer {
                0 | 5 => 0xd0ff2036,
                1 | 4 => 0x8cff171d,
                3 => 0xaaff6650,
                _ => 0x66ff1a27,
            };
            self.stroke(&path, color, 1.0 * s)?;
        }
        self.waveform(x, y, s, level, phase, if light {0xff101014} else {0xffffffff})
    }
}

impl Surface {
    #[cfg(test)]
    pub(in crate::overlay) fn controls(state: u32, lang: Lang, s: f32) -> Option<Self> {
        Self::meter(state, lang, s, 0, 0.)
    }
    #[cfg(any(test,feature="desktop-lab"))]
    pub(in crate::overlay) fn meter(state: u32, lang: Lang, s: f32, level: u8, phase: f32) -> Option<Self> {
        Self::floating(state, lang, s, level, phase, 1., true, false)
    }
    pub(in crate::overlay) fn floating(state:u32, lang:Lang, s:f32, level:u8, phase:f32, reveal:f32, hover:bool, light:bool) -> Option<Self> {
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
                g.ribbon(s, f32::from(level) / 10., phase, light)?;
                if reveal<=0. {return Some(());}
                let shift=10.*(1.-reveal);
                let fade=|a:f32, rgb:u32| ((a*reveal) as u32)<<24 | rgb;
                // Always bridge the cloud-to-wing gap while visible so moving the pointer
                // onto Stop/Close/+ never drops WM_MOUSELEAVE and flickers the wing shut.
                g.fill(&Path::rounded(40.*s,19.*s,50.*s,38.*s,s)?,0x01000000)?;
                let width=if hover {259.}else{148.};
                let wing=Path::rounded((74.-shift)*s,17.*s,width*s,42.*s,21.*s)?;
                g.fill(&wing,fade(225.,0x201f24))?;
                g.stroke(&wing,fade(60.,0xffffff),0.8*s)?;
                g.label(lang,label,gp::RectF{X:(80.-shift)*s,Y:17.*s,Width:136.*s,Height:42.*s},
                    14.*s,(255.*reveal) as u32)?;
                if hover {
                    let (stop, close, plus)=(STOP as f32-shift,CLOSE as f32-shift,316.-shift);
                    g.fill(&Path::rounded((stop-6.)*s,32.*s,12.*s,12.*s,2.*s)?,fade(255.,0xff3946))?;
                    let ink=fade(255.,0xffffff);
                    for d in [-5.,5.] {
                        g.line((close-5.,38.-d),(close+5.,38.+d),ink,1.8,s)?;
                    }
                    g.line((plus-6.,38.),(plus+6.,38.),ink,1.8,s)?;
                    g.line((plus,32.),(plus,44.),ink,1.8,s)?;
                }
                Some(())
            },
        )
    }
}
