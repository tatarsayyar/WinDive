// Fast AVX2/SIMD Rust Cyrillic+Latin OCR sidecar for WinDive (oar-ocr + ONNX Runtime).
// One-shot: winocr.exe --bgra WIDTH HEIGHT  (stdin: raw BGRA, stdout: JSONL {"text":...,"rect":[x,y,w,h]})
// Daemon:   winocr.exe --daemon             (stdout "READY\n", stdin frames [u32 flags][u32 w][u32 h][BGRA], 60s idle TTL)
use image::{Rgb, RgbImage, imageops::FilterType};
use oar_ocr::core::config::OrtSessionConfig;
use oar_ocr::oarocr::{OAROCR, OAROCRBuilder};
use oar_ocr::predictors::TextDetectionConfig;
use oar_ocr::processors::LimitType;
use std::io::{self, Read, Write};
use std::sync::mpsc;
use std::time::Duration;

fn build_ocr() -> Result<OAROCR, Box<dyn std::error::Error>> {
    let threads = std::thread::available_parallelism().map(|n| n.get().clamp(2, 6)).unwrap_or(4);
    let dir = std::env::current_exe()?.parent().ok_or("dir")?.to_owned();
    let det_cfg = TextDetectionConfig {
        max_candidates: 128,
        limit_side_len: Some(1600),
        limit_type: Some(LimitType::Max),
        ..TextDetectionConfig::default()
    };
    Ok(OAROCRBuilder::new(dir.join("det.onnx"), dir.join("rec.onnx"), dir.join("dict.txt"))
        .ort_session(OrtSessionConfig::new().with_intra_threads(threads).with_inter_threads(1))
        .text_detection_config(det_cfg)
        .region_batch_size(4)
        .build()?)
}

fn recognize(ocr: &OAROCR, w: u32, h: u32, bgra: &[u8]) -> Result<Vec<(String, [i32; 4])>, Box<dyn std::error::Error>> {
    let mut rgb = RgbImage::new(w, h);
    for (dst, px) in rgb.pixels_mut().zip(bgra.chunks_exact(4)) {
        *dst = Rgb([px[2], px[1], px[0]]);
    }
    let max_dim = 1600u32;
    let (img, sx, sy) = if w > max_dim || h > max_dim {
        let ratio = (max_dim as f64 / w as f64).min(max_dim as f64 / h as f64);
        let nw = ((w as f64 * ratio).round() as u32).max(1);
        let nh = ((h as f64 * ratio).round() as u32).max(1);
        (image::imageops::resize(&rgb, nw, nh, FilterType::Triangle), w as f64 / nw as f64, h as f64 / nh as f64)
    } else {
        (rgb, 1.0, 1.0)
    };
    let mut lines = Vec::new();
    for page in ocr.predict(&[img])? {
        for r in page.text_regions {
            if lines.len() >= 80 { break; }
            if r.confidence.unwrap_or(0.0) < 0.35 { continue; }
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
            lines.push((text.chars().filter(|c| !c.is_control()).collect(), [x, y, rw, rh]));
        }
    }
    Ok(lines)
}

fn write_json_item(out: &mut impl Write, text: &str, [x, y, rw, rh]: [i32; 4]) -> io::Result<()> {
    write!(out, "{{\"text\":\"")?;
    for c in text.chars() {
        if matches!(c, '"' | '\\') { write!(out, "\\")?; }
        write!(out, "{c}")?;
    }
    write!(out, "\",\"rect\":[{x},{y},{rw},{rh}]}}")
}

fn run_daemon() -> Result<(), Box<dyn std::error::Error>> {
    let ocr = build_ocr()?;
    let (tx, rx) = mpsc::sync_channel::<Option<(u32, u32, Vec<u8>)>>(1);
    std::thread::spawn(move || {
        let mut stdin = io::stdin().lock();
        let mut hdr = [0u8; 12];
        while stdin.read_exact(&mut hdr).is_ok() {
            let _flags = u32::from_le_bytes(hdr[0..4].try_into().unwrap());
            let w = u32::from_le_bytes(hdr[4..8].try_into().unwrap());
            let h = u32::from_le_bytes(hdr[8..12].try_into().unwrap());
            if w == 0 || h == 0 {
                let _ = tx.send(None);
                break;
            }
            let Some(bytes) = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4)) else { break };
            if bytes > 64 * 1024 * 1024 { break; }
            let mut bgra = vec![0u8; bytes];
            if stdin.read_exact(&mut bgra).is_err() { break; }
            if tx.send(Some((w, h, bgra))).is_err() { break; }
        }
        let _ = tx.send(None);
    });
    let mut out = io::stdout().lock();
    writeln!(out, "READY")?;
    out.flush()?;
    while let Ok(Some((w, h, bgra))) = rx.recv_timeout(Duration::from_secs(60)) {
        let lines = recognize(&ocr, w, h, &bgra).unwrap_or_default();
        write!(out, "[")?;
        for (i, (text, rect)) in lines.iter().enumerate() {
            if i > 0 { write!(out, ",")?; }
            write_json_item(&mut out, text, *rect)?;
        }
        writeln!(out, "]")?;
        out.flush()?;
    }
    Ok(())
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().collect();
    if args.len() == 2 && args[1] == "--daemon" {
        return run_daemon();
    }
    if args.len() != 4 || args[1] != "--bgra" {
        return Err("usage: winocr --bgra WIDTH HEIGHT | --daemon".into());
    }
    let w: u32 = args[2].parse()?;
    let h: u32 = args[3].parse()?;
    let expected = (w as usize).checked_mul(h as usize).and_then(|n| n.checked_mul(4)).ok_or("size")?;
    let mut bgra = vec![0u8; expected];
    io::stdin().lock().read_exact(&mut bgra)?;
    let ocr = build_ocr()?;
    let lines = recognize(&ocr, w, h, &bgra)?;
    let mut out = io::stdout().lock();
    for (text, rect) in lines {
        write_json_item(&mut out, &text, rect)?;
        writeln!(out)?;
    }
    out.flush()?;
    Ok(())
}
