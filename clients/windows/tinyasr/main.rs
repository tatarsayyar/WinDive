// SPDX-License-Identifier: GPL-3.0-or-later
// Standalone stdin PCM16LE mono 16 kHz -> UTF-8 JSON lines. EOF finalizes the stream.
use std::{io::{self, Read, Write}, time::Instant};
use tinyasr::{Event, Models, Session};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let dir = std::env::current_exe()?.parent().ok_or("path")?.to_owned();
    let model = Models::load_file(dir.join("en-ru-uk.tzf"), dir.join("silero_vad.onnx"))?;
    let start = Instant::now();
    let mut stream = Session::new(&model, "ru", tinyasr::Options {
        clock: Some(Box::new(move || start.elapsed().as_secs_f64())),
        ..Default::default()
    })?;
    if let Ok(term) = std::env::var("TINYASR_CONTEXT") {
        stream.set_context_phrases(&[&term],tinyasr::DEFAULT_CONTEXT_SCORE);
    }
    let mut input = io::stdin().lock();
    let mut out = io::stdout().lock();
    let mut block = [0u8; 640];
    loop {
        let mut n = 0;
        while n < block.len() {
            let size = input.read(&mut block[n..])?;
            if size == 0 { break }
            n += size;
        }
        let events = if n == 0 { stream.finish() } else {
            let mut pcm = [0.; 320];
            for (v, pair) in pcm.iter_mut().zip(block[..n].chunks_exact(2)) {
                *v = i16::from_le_bytes([pair[0], pair[1]]) as f32 / 32768.;
            }
            stream.push(&pcm)
        };
        for event in events {
            let (kind, words) = match event {
                Event::Partial { mut open, tail } => { open.extend(tail); ("partial",open) }
                Event::Commit(w) => ("final",w),
                _ => continue,
            };
            let mut text = String::new();
            for w in words {
                if !w.join && !text.is_empty() { text.push(' '); }
                text.push_str(&w.text);
            }
            if text.is_empty() { continue }
            write!(out, "{{\"{kind}\":\"")?;
            for c in text.chars().filter(|c| !c.is_control()) {
                if matches!(c, '"' | '\\') { write!(out, "\\")?; }
                write!(out, "{c}")?;
            }
            writeln!(out, "\"}}")?;
        }
        out.flush()?;
        if n == 0 { return Ok(()) }
    }
}
