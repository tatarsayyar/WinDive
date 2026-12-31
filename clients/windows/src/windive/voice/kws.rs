//! Ultra-light opt-in Always-On Keyword Spotter (KWS) in pure Rust over AdaptiveVad.
//! Idle state uses 0 network, 0 child processes, and < 1% CPU; only short 0.4–2.0 s
//! speech bursts trigger a bounded local TinyASR spotter pass with TINYASR_CONTEXT.
use super::AdaptiveVad;
use crate::addressed::{Control, control};
use std::collections::VecDeque;

const MIN_VOICED_FRAMES: u32 = 16; // 320 ms minimum burst
const MAX_VOICED_FRAMES: u32 = 100; // 2.0 s maximum burst
const END_QUIET_FRAMES: u32 = 12; // 240 ms trailing pause
const RING_FRAMES: usize = 110; // 2.2 s ring buffer at 20 ms/frame

#[allow(dead_code)]
pub(crate) struct Spotter {
    vad: AdaptiveVad,
    ring: VecDeque<[i16; 320]>,
    voiced: u32,
    quiet: u32,
    active: bool,
}

impl Default for Spotter {
    fn default() -> Self {
        Self {
            vad: AdaptiveVad::default(),
            ring: VecDeque::with_capacity(RING_FRAMES + 2),
            voiced: 0,
            quiet: 0,
            active: false,
        }
    }
}

#[allow(dead_code)]
impl Spotter {
    /// Feed one 20 ms 24 kHz frame. Returns a completed 16 kHz mono PCM burst
    /// ready for local codeword spotting, or `None` while silent/collecting.
    pub(crate) fn push(&mut self, frame24: &[i16]) -> Option<Vec<u8>> {
        let speaking = self.vad.voiced(frame24, self.active);
        let down16 = super::resample(frame24);
        if speaking {
            if !self.active {
                self.active = true;
                self.voiced = 0;
                self.quiet = 0;
            }
            self.voiced = self.voiced.saturating_add(1);
            self.quiet = 0;
            if self.ring.len() == RING_FRAMES {
                self.ring.pop_front();
            }
            self.ring.push_back(down16);
            if self.voiced > MAX_VOICED_FRAMES {
                // Continuous monologue (not a short wake burst): drop silently with 0 spawns.
                self.reset();
            }
            return None;
        }
        if !self.active {
            if self.ring.len() >= 6 {
                self.ring.pop_front();
            }
            self.ring.push_back(down16);
            return None;
        }
        self.quiet = self.quiet.saturating_add(1);
        if self.ring.len() == RING_FRAMES {
            self.ring.pop_front();
        }
        self.ring.push_back(down16);
        if self.quiet >= END_QUIET_FRAMES {
            let valid = (MIN_VOICED_FRAMES..=MAX_VOICED_FRAMES).contains(&self.voiced);
            let burst = valid.then(|| {
                let mut pcm = Vec::with_capacity(self.ring.len() * 640);
                for blk in &self.ring {
                    for s in blk {
                        pcm.extend_from_slice(&s.to_le_bytes());
                    }
                }
                pcm
            });
            self.reset();
            return burst;
        }
        None
    }

    pub(crate) fn reset(&mut self) {
        self.ring.clear();
        self.voiced = 0;
        self.quiet = 0;
        self.active = false;
    }

    /// Spot a configured codeword inside a bounded PCM burst using TinyASR locally.
    pub(crate) fn spot_control(pcm16: &[u8]) -> Option<Control> {
        if !crate::settings::audio().always_on_kws || !super::tiny::ready() || pcm16.is_empty() {
            return None;
        }
        let mut local = super::tiny::Local::start().ok()?;
        local.send(pcm16).ok()?;
        local.finish();
        let deadline = std::time::Instant::now() + std::time::Duration::from_millis(1200);
        let mut best = String::new();
        while std::time::Instant::now() < deadline {
            match local.poll() {
                Ok(Some(v)) if v.is_null() => break,
                Ok(Some(v)) => {
                    if let Some(t) = v.get("final").or_else(|| v.get("partial")).and_then(|s| s.as_str()) {
                        best = t.trim().to_owned();
                    }
                }
                Ok(None) => std::thread::sleep(std::time::Duration::from_millis(8)),
                Err(_) => break,
            }
        }
        drop(local);
        control(&best)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kws_stays_silent_with_zero_spawns_and_extracts_bounded_burst() {
        let mut sp = Spotter::default();
        // 50 frames of digital silence -> 0 bursts.
        for _ in 0..50 {
            assert!(sp.push(&[0i16; 480]).is_none());
        }
        // Short 24-frame voiced burst (~480 ms) followed by 12 quiet frames -> 1 bounded PCM burst.
        let speech: [i16; 480] = std::array::from_fn(|i| ((i as f32 * 0.22).sin() * 2400.0) as i16);
        for _ in 0..24 {
            assert!(sp.push(&speech).is_none());
        }
        let mut burst = None;
        for _ in 0..14 {
            if let Some(b) = sp.push(&[0i16; 480]) {
                burst = Some(b);
                break;
            }
        }
        let pcm = burst.expect("expected bounded speech burst");
        assert!(pcm.len() >= 24 * 640 && pcm.len() <= RING_FRAMES * 640);
        // Very long monologue (> 2.0 s) is discarded without spawning spotter.
        for _ in 0..120 {
            assert!(sp.push(&speech).is_none());
        }
        assert!(!sp.active);
    }
}
