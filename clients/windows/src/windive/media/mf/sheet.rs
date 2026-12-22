use super::*;
use crate::platform::{frame::Bgra, win::jpeg::Jpeg};

// The reader negotiates NV12, so thumbnails can be sampled directly from
// the Y and interleaved UV planes without a full-sized RGB allocation.
pub(super) fn thumbnail(src: &Source, raw: &[u8], ms: u64) -> M<Frame> {
    let width = src.width as usize;
    let height = src.height as usize;
    let view = Nv12::planes(raw, width, height, src.stride)?;
    let pitch = view.pitch;
    let w = W.min(H * width / height).max(1);
    let h = H.min(W * height / width).max(1);
    let mut bgra = vec![0; W * H * 4];
    for y in 0..h {
        let row = y * height / h;
        for x in 0..w {
            let col = x * width / w;
            let c = view.y[row * pitch + col] as i32 - 16;
            let chroma = (row / 2) * pitch + (col & !1);
            let d = view.uv[chroma] as i32 - 128;
            let e = view.uv[chroma + 1] as i32 - 128;
            let clamp = |v: i32| ((298 * c + v + 128) >> 8).clamp(0, 255) as u8;
            let i = (((H - h) / 2 + y) * W + (W - w) / 2 + x) * 4;
            bgra[i..i + 4].copy_from_slice(&[clamp(516 * d), clamp(-100 * d - 208 * e), clamp(409 * e), 255]);
        }
    }
    Ok(Frame { ms, bgra })
}

const DIGITS: [[u8; 5]; 11] = [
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
    [0, 2, 0, 2, 0],
];
fn tile(img: &mut Bgra, frame: &Frame, x: usize, y: usize) {
    let stride = img.width as usize;
    for (row, line) in frame.bgra.as_chunks::<{ W * 4 }>().0.iter().enumerate() {
        let offset = ((y + row) * stride + x) * 4;
        img.data[offset..offset + W * 4].copy_from_slice(line);
    }
    let time = (frame.ms / 1000).min(5999) as usize;
    let digits = [time / 600, time / 60 % 10, 10, time % 60 / 10, time % 10];
    // Mark the copy only. Timestamps are independent of font packs and DPI.
    for row in 0..16 {
        for col in 0..44 {
            let i = ((y + H - 16 + row) * stride + x + col) * 4;
            let lit = (3..13).contains(&row)
                && (3..43).contains(&col)
                && (col - 3) % 8 < 6
                && DIGITS[digits[(col - 3) / 8]][(row - 3) / 2] & (4 >> ((col - 3) % 8 / 2)) != 0;
            let value = if lit { 255 } else { 16 };
            img.data[i..i + 4].copy_from_slice(&[value, value, value, 255]);
        }
    }
}

pub(crate) fn contact_sheet(frames: &[Frame]) -> Result<Vec<u8>, String> {
    if frames.is_empty() || frames.len() > 16 || frames.iter().any(|f| f.bgra.len() != W * H * 4) {
        return Err("Не удалось получить ключевые кадры.".into());
    }
    let _com = native::Apartment::init().map_err(error)?;
    let cols = if frames.len() <= 9 { 3 } else { 4 };
    let mut img = Bgra {
        width: (W * cols) as u32,
        height: (H * cols) as u32,
        data: vec![0; W * H * cols * cols * 4],
    };
    for (n, f) in frames.iter().enumerate() {
        tile(&mut img, f, (n % cols) * W, (n / cols) * H);
    }
    Jpeg::new()?.encode_quality(&img, 0.76)
}

#[test]
fn timecode_is_burned_only_into_the_copy() {
    let mut img = Bgra {
        width: W as u32,
        height: H as u32,
        data: vec![0; W * H * 4],
    };
    let mut frame = Frame {
        ms: 0,
        bgra: vec![0; W * H * 4],
    };
    tile(&mut img, &frame, 0, 0);
    let first = img.data.clone();
    frame.ms = 654_000;
    tile(&mut img, &frame, 0, 0);
    assert_ne!(first, img.data);
    assert!(frame.bgra.iter().all(|p| *p == 0));
}
