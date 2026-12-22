//! Renderer/upload workload for the hidden private-station EXE fixture.
use super::{Kind, Mark, Surface, render::Runtime};
use crate::i18n::Lang;
use windows::Win32::{
    Foundation::{HWND, POINT, RECT},
    UI::WindowsAndMessaging::GetWindowRect,
};

pub(crate) struct Renderer {
    _runtime: Runtime,
}
impl Renderer {
    pub(crate) fn start() -> Result<Self, String> {
        let runtime = Runtime::start().ok_or("Cannot start overlay GDI+")?;
        Ok(Self { _runtime: runtime })
    }

    pub(crate) fn redraw(&self, h: HWND, anchor: POINT, serial: u32) -> Result<(), String> {
        let step = serial / 3;
        let dpi = [1., 1.25, 1.5, 2.][(step % 4) as usize];
        let phase = (step % 11) as f32 / 10.;
        let centered = |image: Surface| (POINT { x: anchor.x - image.size.cx / 2, y: anchor.y }, image);
        let (pos, image) = match serial % 3 {
            0 => Surface::progress_bubble(
                "The search field is at the top.\nType the application name and press Enter.",
                Kind::Answer, Lang::En, dpi, 1000, (0.7 + 0.3 * phase, 0.), ("", 0.),
            ).map(centered),
            1 => Surface::animated(
                Mark::Arrow(anchor.x, anchor.y), dpi, "", RECT::default(), 16 + step % 289,
            ),
            _ => Surface::meter(2, Lang::En, dpi, (step % 11) as u8, phase).map(centered),
        }.ok_or_else(|| format!("Overlay render failed for frame {serial}"))?;
        // Use the upload used by Popup::present, not its interactive visibility or
        // capture-affinity handling. The fixture is never shown.
        image.upload(h, pos, 224 + (step % 32) as u8)
            .map_err(|e| format!("Overlay upload failed for frame {serial}: {e}"))?;
        let mut rect = RECT::default();
        unsafe { GetWindowRect(h, &mut rect) }.map_err(|e| e.to_string())?;
        if rect != (RECT {
            left: pos.x, top: pos.y, right: pos.x + image.size.cx, bottom: pos.y + image.size.cy,
        }) {
            return Err(format!("Layered window geometry did not update for frame {serial}"));
        }
        Ok(())
    }
}
