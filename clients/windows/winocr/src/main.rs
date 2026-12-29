// Fast AVX2/SIMD Rust Cyrillic+Latin OCR sidecar for WinDive (oar-ocr + ONNX Runtime).
// Protocol: winocr.exe --bgra WIDTH HEIGHT  (stdin: raw BGRA, stdout: UTF-8 JSONL {"text":...,"rect":[x,y,w,h]})
use image::{Rgb, RgbImage, imageops::FilterType};
use oar_ocr::core::config::OrtSessionConfig;
use oar_ocr::oarocr::OAROCRBuilder;
use oar_ocr::predictors::TextDetectionConfig;
use oar_ocr::processors::LimitType;
use std::io::{self, Read, Write};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() != 4 || args[1] != "--bgra" {
        return Err("usage: winocr --bgra WIDTH HEIGHT".into());
    }
    let w: u32 = args[2].parse()?;
    let h: u32 = args[3].parse()?;
    let expected = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4)).ok_or("size")?;
    let mut bgra = vec![0u8; expected];
    io::stdin().lock().read_exact(&mut bgra)?;

    let mut rgb = RgbImage::new(w, h);
    for (dst, px) in rgb.pixels_mut().zip(bgra.chunks_exact(4)) {
        *dst = Rgb([px[2], px[1], px[0]]);
    }

    let max_dim = 1280u32;
    let (img, sx, sy) = if w > max_dim || h > max_dim {
        let ratio = (max_dim as f64 / w as f64).min(max_dim as f64 / h as f64);
        let nw = ((w as f64 * ratio).round() as u32).max(1);
        let nh = ((h as f64 * ratio).round() as u32).max(1);
        (image::imageops::resize(&rgb, nw, nh, FilterType::Triangle), w as f64 / nw as f64, h as f64 / nh as f64)
    } else {
        (rgb, 1.0, 1.0)
    };

    let threads = std::thread::available_parallelism().map(|n| n.get().clamp(2, 6)).unwrap_or(4);
    let dir = std::env::current_exe()?.parent().ok_or("dir")?.to_owned();
    let det_cfg = TextDetectionConfig {
        max_candidates: 48,
        limit_side_len: Some(1280),
        limit_type: Some(LimitType::Max),
        ..TextDetectionConfig::default()
    };
    let ocr = OAROCRBuilder::new(dir.join("det.onnx"), dir.join("rec.onnx"), dir.join("dict.txt"))
        .ort_session(OrtSessionConfig::new().with_intra_threads(threads).with_inter_threads(1))
        .text_detection_config(det_cfg)
        .region_batch_size(4)
        .build()?;

    let results = ocr.predict(&[img])?;
    let mut out = io::stdout().lock();
    let mut emitted = 0usize;
    for page in results {
        for r in page.text_regions {
            if emitted >= 40 { break; }
            if r.confidence.unwrap_or(0.0) < 0.45 { continue; }
            let Some(t) = r.text else { continue };
            let text = t.trim();
            if text.is_empty() { continue; }
            let (mut min_x, mut min_y, mut max_x, mut max_y) = (f64::MAX, f64::MAX, f64::MIN, f64::MIN);
            for pt in &r.bounding_box.points {
                min_x = min_x.min(pt.x as f64 * sx);
                min_y = min_y.min(pt.y as f64 * sy);
                max_x = max_x.max(pt.x as f64 * sx);
                max_y = max_y.max(pt.y as f64 * sy);
            }
            if !min_x.is_finite() { continue; }
            let x = (min_x.floor() as i32).clamp(0, w as i32 - 1);
            let y = (min_y.floor() as i32).clamp(0, h as i32 - 1);
            let rw = ((max_x.ceil() as i32) - x).clamp(1, w as i32 - x);
            let rh = ((max_y.ceil() as i32) - y).clamp(1, h as i32 - y);

            write!(out, "{{\"text\":\"")?;
            for c in text.chars().filter(|c| !c.is_control()) {
                if matches!(c, '"' | '\\') { write!(out, "\\")?; }
                write!(out, "{c}")?;
            }
            writeln!(out, "\",\"rect\":[{x},{y},{rw},{rh}]}}")?;
            emitted += 1;
        }
    }
    out.flush()?;
    Ok(())
}
