//! Draw on a private copy of the already masked planner image, never the desktop.
use super::*;
use freefall_windows::{
    frame::{Bgra, downscale},
    win::jpeg::Jpeg,
};

fn paint(img: &mut Bgra, ui: &[Value]) -> usize {
    // Three by five digits at 2x. Last glyph is @.
    const GLYPHS: [[u8; 5]; 11] = [
        [7, 5, 5, 5, 7],
        [2, 6, 2, 2, 7],
        [7, 1, 7, 4, 7],
        [7, 1, 7, 1, 7],
        [5, 5, 7, 1, 1],
        [7, 4, 7, 1, 7],
        [7, 4, 7, 5, 7],
        [7, 1, 2, 2, 2],
        [7, 5, 7, 5, 7],
        [7, 5, 7, 1, 7],
        [14, 17, 23, 20, 15],
    ];
    let (w, h) = (img.width as usize, img.height as usize);
    let mut labels = Vec::new();
    for (i, node) in ui.iter().enumerate().take(96) {
        let b = &node["bounds"];
        let at = |i: usize, side: usize| b[i].as_u64().unwrap_or(0).min(1000) as usize * side / 1000;
        let (x, y, r, b) = (at(0, w), at(1, h), at(2, w), at(3, h));
        if r <= x || b <= y {
            continue;
        }
        let mut glyphs = vec![10];
        if i >= 9 {
            glyphs.push((i + 1) / 10)
        }
        glyphs.push((i + 1) % 10);
        let width = 8 * glyphs.len() + 6;
        let height = 14;
        if w < width || h < height {
            continue;
        }
        let candidates = [
            (x.saturating_sub(width), y),
            (x, y.saturating_sub(height)),
            (x, y),
            (r.saturating_sub(width), y),
        ];
        let Some((l, t)) = candidates.into_iter().find(|&(l, t)| {
            l + width <= w
                && t + height <= h
                && labels
                    .iter()
                    .all(|&(a, b, c, d)| l >= c || t >= d || l + width <= a || t + height <= b)
        }) else {
            continue;
        };
        labels.push((l, t, l + width, t + height));
        let mut pixel = |x, y, color: [u8; 4]| {
            let pos: usize = ((t + y) * w + l + x) * 4;
            img.data[pos..pos + 4].copy_from_slice(&color);
        };
        for j in 0..height {
            for k in 0..width {
                pixel(k, j, [45, 24, 12, 255]);
            }
        }
        let mut left = 2;
        for g in glyphs {
            let cols = if g == 10 { 5 } else { 3 };
            for y in 0..10 {
                for x in 0..cols * 2 {
                    if GLYPHS[g][y / 2] & (1 << (cols - 1 - x / 2)) != 0 {
                        pixel(left + x, y + 2, [80, 231, 255, 255]);
                    }
                }
            }
            left += cols * 2 + 2;
        }
    }
    labels.len()
}
impl Scene {
    pub(crate) fn marked(&self, frame: &Frame, limit: u32, ui: &[Value]) -> Result<(Vec<u8>, usize), String> {
        let mut copy = Bgra::black(frame.width, frame.height);
        if let Some(mask) = &self.masked {
            copy.data.clone_from(&mask.data)
        } else {
            for (dst, src) in copy.data.chunks_exact_mut(4).zip(self.pixels()?.chunks_exact(3)) {
                dst[..3].copy_from_slice(src);
            }
        }
        let width = (frame.width * limit / frame.width.max(frame.height)).max(1);
        let mut small = downscale(copy, width);
        let count = paint(&mut small, ui);
        Ok((Jpeg::new()?.encode(&small)?, count))
    }
}
#[test]
fn crowded_marks_never_stack() {
    let mut copy = Bgra::black(120, 60);
    let nodes = vec![serde_json::json!({"bounds":[350,400,500,700]}); 20];
    let count = paint(&mut copy, &nodes);
    assert!((1..=4).contains(&count));
    assert!(copy.data.contains(&231));
}
