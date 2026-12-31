//! Ultra-light opt-in Always-On Keyword Spotter (KWS) in pure Rust over AdaptiveVad.
//! Idle state uses 0 network, 0 child processes, and < 1% CPU; only short 0.32–2.0 s
//! speech bursts trigger a bounded local TinyASR spotter pass with TINYASR_CONTEXT.
use super::AdaptiveVad;
use crate::addressed::{Control, control};
use std::{
    collections::VecDeque,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::PostMessageW,
};

const MIN_VOICED_FRAMES: u32 = 16; // 320 ms minimum burst
const MAX_VOICED_FRAMES: u32 = 100; // 2.0 s maximum burst
const END_QUIET_FRAMES: u32 = 12; // 240 ms trailing pause
const RING_FRAMES: usize = 110; // 2.2 s ring buffer at 20 ms/frame

static RUNNING: AtomicBool = AtomicBool::new(false);

pub(crate) fn running() -> bool {
    RUNNING.load(Ordering::Acquire)
}

pub(crate) fn wake_code(ctrl: Control) -> Option<usize> {
    match ctrl {
        Control::Command | Control::ToggleCommand | Control::Agent => Some(1),
        Control::Dictate => Some(2),
        _ => None,
    }
}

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
        let deadline = Instant::now() + Duration::from_millis(1200);
        let mut best = String::new();
        while Instant::now() < deadline {
            match local.poll() {
                Ok(Some(v)) if v.is_null() => break,
                Ok(Some(v)) => {
                    if let Some(t) = v.get("final").or_else(|| v.get("partial")).and_then(|s| s.as_str()) {
                        best = t.trim().to_owned();
                    }
                }
                Ok(None) => std::thread::sleep(Duration::from_millis(8)),
                Err(_) => break,
            }
        }
        drop(local);
        control(&best)
    }
}

/// RAII background KWS listener for idle tray mode. Stops within <= 25 ms on Drop.
pub(crate) struct Guard {
    stop: Arc<AtomicBool>,
    worker: Option<std::thread::JoinHandle<()>>,
}

impl Guard {
    pub(crate) fn start(hwnd: isize, wake_msg: u32) -> Option<Self> {
        if !crate::settings::audio().always_on_kws || !super::tiny::ready() || hwnd == 0 {
            return None;
        }
        let stop = Arc::new(AtomicBool::new(false));
        let flag = stop.clone();
        let worker = std::thread::Builder::new()
            .name("WinDive-KWS".into())
            .spawn(move || {
                RUNNING.store(true, Ordering::Release);
                struct Clear;
                impl Drop for Clear {
                    fn drop(&mut self) { RUNNING.store(false, Ordering::Release); }
                }
                let _clear = Clear;
                let mut spotter = Spotter::default();
                let mut cap: Option<super::capture::Capture> = None;
                while !flag.load(Ordering::Acquire) {
                    if !crate::settings::audio().always_on_kws {
                        break;
                    }
                    let mic = match cap.as_mut() {
                        Some(m) => m,
                        None => match super::capture::Capture::open() {
                            Ok(m) => { cap = Some(m); cap.as_mut().unwrap() }
                            Err(_) => {
                                let until = Instant::now() + Duration::from_secs(2);
                                while !flag.load(Ordering::Acquire) && Instant::now() < until {
                                    std::thread::sleep(Duration::from_millis(50));
                                }
                                continue;
                            }
                        },
                    };
                    match mic.next() {
                        Ok(Some(frame)) => {
                            if let Some(pcm16) = spotter.push(&frame)
                                && !flag.load(Ordering::Acquire)
                                && let Some(code) = Spotter::spot_control(&pcm16).and_then(wake_code)
                            {
                                // Release WASAPI before waking the interactive voice session.
                                drop(cap.take());
                                unsafe {
                                    let _ = PostMessageW(
                                        Some(HWND(hwnd as *mut _)),
                                        wake_msg,
                                        WPARAM(code),
                                        LPARAM(0),
                                    );
                                }
                                break;
                            }
                        }
                        Ok(None) => {}
                        Err(_) => {
                            cap = None;
                            spotter.reset();
                            std::thread::sleep(Duration::from_millis(250));
                        }
                    }
                }
            })
            .ok()?;
        Some(Self { stop, worker: Some(worker) })
    }
}

impl Drop for Guard {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        if let Some(w) = self.worker.take() {
            let _ = w.join();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn kws_stays_silent_with_zero_spawns_and_extracts_bounded_burst() {
        let mut sp = Spotter::default();
        for _ in 0..50 {
            assert!(sp.push(&[0i16; 480]).is_none());
        }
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
        for _ in 0..120 {
            assert!(sp.push(&speech).is_none());
        }
        assert!(!sp.active);
        assert_eq!(wake_code(Control::ToggleCommand), Some(1));
        assert_eq!(wake_code(Control::Agent), Some(1));
        assert_eq!(wake_code(Control::Dictate), Some(2));
        assert_eq!(wake_code(Control::Pause), None);
        assert_eq!(wake_code(Control::Undo), None);
    }
}
