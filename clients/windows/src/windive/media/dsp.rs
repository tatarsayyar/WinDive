//! Mono 16 kHz, 20 ms windows. Times are absolute positions in the original.
type R<T> = Result<T, String>;
const INVALID: &str = "Неверный размер окна FFT.";
include!("fft.rs");
use serde_json::{Value, json};
pub(super) struct Timeline {
    pub silence: Vec<(u64, u64)>,
    pub events: Vec<Value>,
    pub bpm: Option<u32>,
    pub peak: f32,
    pub energy: Vec<f32>,
}
fn db(x: f32) -> i32 {
    (20. * x.max(1e-6).log10()).round() as i32
}
fn tempo(onset: &[f32]) -> Option<u32> {
    if onset.len() < 400 {
        return None;
    }
    let corr = |lag: usize| {
        let mut a = 0.;
        let mut b = 0.;
        let mut v = 0.;
        for (&x, &y) in onset.iter().zip(onset.iter().skip(lag)) {
            a += x * x;
            b += y * y;
            v += x * y;
        }
        v / (a * b + 1e-9_f32).sqrt()
    };
    let (lag, r) = (15..=50).map(|l| (l, corr(l))).max_by(|a, b| a.1.total_cmp(&b.1))?;
    if r < 0.15 {
        return None;
    }
    let period = if lag % 2 == 0 && lag >= 32 && corr(lag / 2) > r * 0.92 {
        lag / 2
    } else {
        lag
    };
    Some((3000. / period as f32).round() as u32)
}
pub(super) fn analyze(audio: &[i16]) -> Result<Timeline, String> {
    let mut t = Timeline {
        silence: vec![],
        events: vec![],
        bpm: None,
        peak: 0.,
        energy: vec![],
    };
    let win: [f32; 320] = std::array::from_fn(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / 319.).cos());
    let fft = Fft320::new(&win)?;
    let mut onset = Vec::new();
    let mut start = None;
    let mut prev = [0f32; 3];
    let mut base = 0f32;
    let mut last = 0;
    for (i, row) in audio.chunks_exact(320).enumerate() {
        let ms = i as u64 * 20;
        let mut p = 0_f32;
        let mut sum = 0.;
        for &n in row {
            let s = n as f32 / 32768.;
            p = p.max(s.abs());
            sum += s * s;
        }
        let rms = (sum / 320.).sqrt();
        t.peak = t.peak.max(p);
        t.energy.push(rms);
        if rms < 0.006 {
            start.get_or_insert(ms);
        } else if let Some(s) = start.take()
            && ms - s >= 400
        {
            t.silence.push((s, ms));
        }
        let mut spectrum = [0.; 161];
        fft.power(row, &mut spectrum);
        let bands = [&spectrum[1..6], &spectrum[6..45], &spectrum[45..]].map(|a| a.iter().sum::<f32>().sqrt());
        let flux = bands.iter().zip(prev).map(|(b, a)| (b - a).max(0.)).sum::<f32>();
        let v = (flux - base * 1.7).max(0.);
        onset.push(v.sqrt());
        let event = if p >= 0.999 {
            Some("clip")
        } else if p > 0.88 {
            Some("peak")
        } else if flux > base * 6. && rms > 0.05 {
            Some("transition")
        } else if v > 0.6 && rms > 0.015 {
            Some("onset")
        } else {
            None
        };
        if let Some(kind) = event
            && ms >= last
            && t.events.len() < 20000
        {
            t.events
                .push(json!({"t_ms":ms,"kind":kind,"energy":rms,"db":db(rms),"bands":bands}));
            last = ms + 120;
        }
        base = 0.94 * base + 0.06 * flux;
        prev = bands;
    }
    if let Some(s) = start
        && audio.len() as u64 / 16 >= s + 400
    {
        t.silence.push((s, audio.len() as u64 / 16));
    }
    for &(s, e) in &t.silence {
        t.events.push(json!({"kind":"silence","t_ms":s,"end_ms":e}));
    }
    t.events.sort_by_key(|v| v["t_ms"].as_u64());
    t.bpm = tempo(&onset);
    Ok(t)
}
/// VAD produces acoustic spans, not word alignment. Bound memory per utterance.
pub(super) fn segments(t: &Timeline) -> Vec<(u64, u64)> {
    let mut spans = vec![];
    let mut start = None;
    let mut end = 0;
    for (i, rms) in t.energy.iter().enumerate() {
        let ms = 20 * i as u64;
        if *rms > 0.009 {
            start.get_or_insert(ms.saturating_sub(100));
            end = ms + 20;
        }
        if let Some(s) = start
            && (ms >= end + 440 || ms >= s + 14400)
        {
            spans.push((s, (end + 120).min(ms)));
            start = None;
        }
    }
    if let Some(s) = start {
        spans.push((s, (end + 120).min(20 * t.energy.len() as u64)));
    }
    spans.retain(|(s, e)| e - s >= 220);
    spans
}
#[test]
fn silent_timeline_has_no_fictitious_tempo() {
    let t = analyze(&[0; 16000]).unwrap();
    assert_eq!(t.silence, [(0, 1000)]);
    assert_eq!(t.bpm, None);
    assert!(segments(&t).is_empty());
}
#[test]
fn regular_onsets_recover_tempo() {
    let beats = (0..900).map(|i| if i % 25 == 0 { 1. } else { 0. }).collect::<Vec<_>>();
    assert_eq!(tempo(&beats), Some(120));
}
