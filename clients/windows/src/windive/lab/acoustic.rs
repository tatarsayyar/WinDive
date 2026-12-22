//! In-memory acoustic check for --check-voice only. Uses the existing 24 kHz
//! input, with no new microphone client. Never writes input PCM to disk.
use std::sync::{Mutex, OnceLock};
use std::time::{Duration, Instant};
static PROBE: OnceLock<Mutex<Probe>> = OnceLock::new();
struct Probe {
    reference: Vec<f32>,
    offset: Duration,
    measurement: Option<Reading>,
}
struct Reading {
    end: Instant,
    first: Option<Instant>,
    input: Vec<f32>,
}
fn reduce(pcm: &[i16]) -> Vec<f32> {
    pcm.as_chunks::<4>().0.iter()
        .map(|x| x.iter().map(|&v| v as f32).sum::<f32>() * 0.25)
        .collect()
}
pub(super) fn init(pcm: &[i16]) {
    let i = pcm
        .chunks(72)
        .position(|a| a.iter().map(|&v| (v as f32).powi(2)).sum::<f32>() > 72.0 * 196.0 * 196.0)
        .unwrap_or(0);
    let _ = PROBE.set(Mutex::new(Probe {
        reference: reduce(&pcm[..pcm.len().min(9600)]),
        offset: Duration::from_millis(3 * i as u64),
        measurement: None,
    }));
}
pub(super) fn begin(end: Instant) {
    if let Some(probe) = PROBE.get()
        && let Ok(mut p) = probe.lock()
    {
        p.measurement = Some(Reading {
            end,
            first: None,
            input: Vec::with_capacity(10560),
        });
    }
}
fn locate(input: &[f32], r: &[f32]) -> Option<(usize, f32)> {
    if r.len() < 600 || input.len() < r.len() {
        return None;
    }
    let norm = r.iter().map(|x| x * x).sum::<f32>();
    if norm < 1.0 {
        return None;
    }
    let mut power = input[..r.len()].iter().map(|&v| (v as f64).powi(2)).sum::<f64>();
    let mut best = (0, 0f32);
    for (i, win) in input.windows(r.len()).enumerate() {
        if i > 0 {
            power += (win[r.len() - 1] as f64).powi(2) - (input[i - 1] as f64).powi(2)
        }
        if power < r.len() as f64 * 4.0 {
            continue;
        }
        let cross = win.iter().zip(r).map(|(a, b)| a * b).sum::<f32>();
        let coeff = cross.abs() / (power as f32 * norm).sqrt();
        if coeff > best.1 {
            best = (i, coeff)
        }
    }
    Some(best)
}
pub(crate) fn frame(at: Instant, pcm: &[i16]) {
    let Some(probe) = PROBE.get() else { return };
    let Ok(mut p) = probe.lock() else { return };
    let Some(m) = p.measurement.as_mut() else { return };
    if at < m.end {
        return;
    }
    let first = *m.first.get_or_insert(at);
    m.input.extend(reduce(pcm));
    if at.duration_since(m.end) < Duration::from_millis(1730) && m.input.len() < 10440 {
        return;
    }
    let Some(data) = p.measurement.take() else { return };
    let drift = (at.saturating_duration_since(first).as_millis() as i64 + 20) - (data.input.len() as i64 / 6);
    let (pos, score) = locate(&data.input, &p.reference).unwrap_or_default();
    let ms = (first.saturating_duration_since(data.end) + Duration::from_micros(pos as u64 * 1000 / 6) + p.offset)
        .as_millis()
        .saturating_sub(20);
    let accepted = score >= 0.17 && drift.abs() <= 40;
    println!(
        "acoustic_ms={} corr={:.3} drift={drift}",
        if accepted { ms as i64 } else { -1 },
        score
    );
}
