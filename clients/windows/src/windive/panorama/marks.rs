//! Draw on a private copy of the already masked planner image, never the desktop.
use super::*;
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

fn draw_badge(img: &mut Bgra, l: usize, t: usize, glyphs: &[usize]) {
    let (w, h) = (img.width as usize, img.height as usize);
    let width = 8 * glyphs.len() + 4;
    let height = 14;
    if l + width > w || t + height > h {
        return;
    }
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
    for &g in glyphs {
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

fn paint_grid(img: &mut Bgra) {
    let (w, h) = (img.width as usize, img.height as usize);
    if w < 120 || h < 120 {
        return;
    }
    // Blend subtle dotted 0..1000 reference lines at 200/400/600/800 so vision models
    // on low-UIA canvases (3D/CAD/editors) anchor directly to normalized 0..1000 space
    // without obscuring fine wires, pixels, or small toolbar icons.
    let blend = |img: &mut Bgra, x: usize, y: usize| {
        let pos = (y * w + x) * 4;
        for (c, tint) in [0usize, 1, 2].into_iter().zip([210u16, 170, 50]) {
            img.data[pos + c] = ((u16::from(img.data[pos + c]) * 3 + tint) / 4) as u8;
        }
    };
    for tick in [200usize, 400, 600, 800] {
        let x = (tick * (w - 1)) / 1000;
        let y = (tick * (h - 1)) / 1000;
        for py in (0..h).step_by(8) {
            blend(img, x, py);
        }
        for px in (0..w).step_by(8) {
            blend(img, px, y);
        }
        let digits = [tick / 100, 0, 0];
        draw_badge(img, x.saturating_sub(14).min(w.saturating_sub(28)), 2, &digits);
        draw_badge(img, 2, y.saturating_sub(7).min(h.saturating_sub(14)), &digits);
    }
}

fn paint(img: &mut Bgra, ui: &[Value]) -> usize {
    // Three by five digits at 2x. Last glyph is @.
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
        draw_badge(img, l, t, &glyphs);
    }
    labels.len()
}
// Resample any viewport to exact 1000x1000 pixels so both pixel-coordinate VLMs
// (e.g. DeepSeek V4.1) and 0..1000-normalized VLMs produce identical 1:1 coordinates.
fn resize_1000(src: &Bgra) -> Bgra {
    const N: usize = 1000;
    let sw = src.width as usize;
    let sh = src.height as usize;
    if sw == 0 || sh == 0 {
        return Bgra::black(N as u32, N as u32);
    }
    if sw == N && sh == N {
        return Bgra {
            width: src.width,
            height: src.height,
            data: src.data.clone(),
        };
    }
    let mut out = Bgra::black(N as u32, N as u32);
    let x_map: Vec<(usize, usize, u32)> = (0..N)
        .map(|x| {
            let fx = (x as f64 + 0.5) * (sw as f64) / (N as f64) - 0.5;
            let fx = fx.clamp(0.0, (sw - 1) as f64);
            let x0 = fx.floor() as usize;
            let x1 = (x0 + 1).min(sw - 1);
            let wx = ((fx - x0 as f64) * 256.0).round() as u32;
            (x0 * 4, x1 * 4, wx)
        })
        .collect();
    for y in 0..N {
        let fy = (y as f64 + 0.5) * (sh as f64) / (N as f64) - 0.5;
        let fy = fy.clamp(0.0, (sh - 1) as f64);
        let y0 = fy.floor() as usize;
        let y1 = (y0 + 1).min(sh - 1);
        let wy = ((fy - y0 as f64) * 256.0).round() as u32;
        let inv_y = 256 - wy;
        let row0 = y0 * sw * 4;
        let row1 = y1 * sw * 4;
        let dst_row = y * N * 4;
        for (x, &(o0, o1, wx)) in x_map.iter().enumerate() {
            let inv_x = 256 - wx;
            let d = dst_row + x * 4;
            for c in 0..3 {
                let top = u32::from(src.data[row0 + o0 + c]) * inv_x + u32::from(src.data[row0 + o1 + c]) * wx;
                let bot = u32::from(src.data[row1 + o0 + c]) * inv_x + u32::from(src.data[row1 + o1 + c]) * wx;
                out.data[d + c] = ((top * inv_y + bot * wy + 32768) >> 16) as u8;
            }
            out.data[d + 3] = 255;
        }
    }
    out
}

impl Scene {
    pub(crate) fn marked(&self, _frame: &Frame, limit: u32, ui: &[Value]) -> Result<(Vec<u8>, usize), String> {
        let base = self.reduced(limit.max(1440))?;
        let mut small = resize_1000(&base);
        let count = paint(&mut small, ui);
        Ok((encode_planner(&small, 1440, true)?, count))
    }
    pub(crate) fn gridded(&self, limit: u32) -> Result<Vec<u8>, String> {
        let base = self.reduced(limit.max(1440))?;
        let mut small = resize_1000(&base);
        paint_grid(&mut small);
        encode_planner(&small, 1440, true)
    }
}
#[test]
fn crowded_marks_never_stack() {
    let mut copy = Bgra::black(120, 60);
    let nodes = vec![serde_json::json!({"bounds":[350,400,500,700]}); 20];
    let count = paint(&mut copy, &nodes);
    assert!((1..=4).contains(&count));
    assert!(copy.data.contains(&231));
    let mut grid = Bgra::black(200, 160);
    paint_grid(&mut grid);
    assert!(grid.data.contains(&231));
    let sq = resize_1000(&grid);
    assert_eq!((sq.width, sq.height), (1000, 1000));
}
