//! Russian speech input. No microphone access from the WAV test path.
mod capture;
pub(crate) mod cloud;
pub(super) use capture::{session_rdp, microphones};
// Only a pulse crosses the audio boundary, never an unfinished transcript.
pub(crate) static PARTIAL:AtomicU64=AtomicU64::new(0);
pub(crate) fn meaningful(text:&str)->bool {
    text.split(|c:char|!c.is_alphanumeric()).any(|w|{
        let mut chars=w.chars();
        let Some(first)=chars.next() else {return false};
        w.chars().count()>=3 && chars.any(|c|c!=first) && !matches!(w,"компьютер"|"это"|"ээм"|"umm"|"uhm"|"the"|"computer")
    })
}
#[test]
fn speech_pulse_excludes_noise(){
    assert!(!meaningful("  э-э ммм компьютер "));
    assert!(meaningful("открой") && meaningful("find the"));
}
use super::giga::Giga;
#[cfg(any(feature="desktop-lab", test))]
use std::io::Read;
use std::{
    collections::VecDeque,
    path::{Path, PathBuf},
    sync::{
        Arc, Mutex, OnceLock, Weak,
        atomic::{AtomicBool, AtomicU64, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
// Only the speech worker owns ORT sessions. A single dry step primes
// inference before acquiring the microphone, with no transcript or tail.
fn prepared(pack: &Path, enhanced: bool) -> Result<Box<Giga>, String> {
    let mut model = Box::new(Giga::profile(pack, enhanced)?);
    model.prime()?;
    Ok(model)
}

// Both paths receive complete 20 ms blocks; each block is exactly 320 samples
// at the native GigaAM 16 kHz rate. Clean 3-tap anti-aliased linear decimation
// preserves crisp Russian consonants (4-7 kHz) instead of smearing them with boxcar.
pub(crate) fn resample(pcm: &[i16]) -> [i16; 320] {
    let mut output = [0; 320];
    let n = pcm.len();
    if n == 0 {
        return output;
    }
    if n == 320 {
        output.copy_from_slice(pcm);
        return output;
    }
    let step = n as f32 / 320.0;
    let last = n - 1;
    let filtered = |idx: usize| -> f32 {
        let l = f32::from(pcm[idx.saturating_sub(1)]);
        let c = f32::from(pcm[idx]);
        let r = f32::from(pcm[(idx + 1).min(last)]);
        0.25 * l + 0.5 * c + 0.25 * r
    };
    for (i, sample) in output.iter_mut().enumerate() {
        let pos = (i as f32 + 0.5) * step - 0.5;
        let idx = (pos.max(0.0) as usize).min(last);
        let next = (idx + 1).min(last);
        let frac = (pos - idx as f32).clamp(0.0, 1.0);
        let v = filtered(idx) * (1.0 - frac) + filtered(next) * frac;
        *sample = v.round().clamp(-32768.0, 32767.0) as i16;
    }
    output
}
fn accept_frame(decoder: &mut Giga, pcm: &[i16]) -> Result<(), String> {
    if pcm.len() == 320 { decoder.accept(pcm) } else { decoder.accept(&resample(pcm)) }
}
// Gentle soft-limiter gain applied ONLY to frames fed into GigaAM (never to VAD)
// so quiet laptop microphones and trailing syllables retain full intelligibility
// without clipping loud voices.
fn accept_frame_gain(decoder: &mut Giga, pcm: &[i16], gain: f32) -> Result<(), String> {
    if (gain - 1.0).abs() < 0.05 {
        return accept_frame(decoder, pcm);
    }
    let boosted;
    let src = if pcm.len() == 320 {
        pcm
    } else {
        boosted = resample(pcm);
        &boosted[..]
    };
    let mut out = [0i16; 320];
    for (d, &s) in out.iter_mut().zip(src.iter()) {
        let v = f32::from(s) * gain;
        // Soft knee limiter above 24000 so peaks never hard-clip.
        let lim = if v.abs() > 24000.0 {
            v.signum() * (24000.0 + (v.abs() - 24000.0) / (1.0 + (v.abs() - 24000.0) / 8000.0))
        } else {
            v
        };
        *d = lim.clamp(-32767.0, 32767.0) as i16;
    }
    decoder.accept(&out)
}

const RATE: u32 = 24_000;
const FRAME: usize = RATE as usize / 50; // 20 ms
// An undecided endpoint may extend VAD by at most 80 ms for commands, or 320 ms
// for natural mid-sentence dictation pauses (up to 840 ms total when EOU says mid-clause).
const EOU_TAIL_FRAMES: u32 = 4;
const DICTATION_EOU_TAIL: u32 = 16;
const END_FRAMES: u32 = 21; // 420 ms for a command, including short pauses.
const DRAIN_QUIET: u32 = 11; // 220 ms before speculative tail decode
const DICTATION_END: u32 = 34; // 680 ms natural end-of-phrase pause in dictation (1000 ms with mid-clause EOU)
#[test]
fn quiet_tail_overlaps_the_pause_guard() {
    assert!(DRAIN_QUIET * 20 >= 200);
    assert!(DICTATION_END >= 20 && DICTATION_END * 20 <= 700);
    assert!(DICTATION_EOU_TAIL >= EOU_TAIL_FRAMES);
    let flush = DICTATION_END.max(END_FRAMES) + DICTATION_EOU_TAIL.max(EOU_TAIL_FRAMES) + 2;
    assert!(flush > DICTATION_END + DICTATION_EOU_TAIL);
}
// Prevent continuous background noise from holding GigaAM open indefinitely.
const MAX_UTTERANCE_FRAMES: u32 = 750; // 15 s at 20 ms/frame

// One input frame per call. A future signed Silero backend can resample
// and buffer consecutive frames here, without changing the speech gate.
trait VoiceActivity {
    fn voiced(&mut self, frame: &[i16], active: bool) -> bool;
}

// Compute RMS after a 1st-order ~230 Hz high-pass filter (at 24 kHz) so DC bias,
// laptop desk thumps, key clicks, breath puffs, and AGC ramps do not fake speech
// energy, while human speech formants (300-3400 Hz) pass at full strength.
fn speech_band_rms(frame: &[i16], prev_x: &mut f32, prev_y: &mut f32) -> f32 {
    if frame.is_empty() {
        return 0.0;
    }
    const ALPHA: f32 = 0.94;
    let mut sum = 0.0f32;
    let mut px = *prev_x;
    let mut py = *prev_y;
    for &s in frame {
        let x = f32::from(s);
        let y = ALPHA * (py + x - px);
        px = x;
        py = y;
        sum += y * y;
    }
    *prev_x = px;
    *prev_y = py;
    (sum / frame.len() as f32).sqrt()
}

// Fraction of adjacent sample sign changes in [0.0, 1.0]. Broadband hiss / white
// noise sits near ~0.50; voiced human speech (vowels/formants at 24 kHz) is < 0.28.
fn zcr(frame: &[i16]) -> f32 {
    if frame.len() < 2 {
        return 0.0;
    }
    let crossings = frame
        .windows(2)
        .filter(|w| (w[0] >= 0) != (w[1] >= 0))
        .count();
    crossings as f32 / (frame.len() - 1) as f32
}

// GigaAM v4 RNN-T trained on bilingual conversational audio occasionally emits
// short isolated English backchannels ("Okay.", "Mm-hmm.") on brief low-SNR
// breaths/AGC ramps. Reject only isolated ASCII filler tokens on short/weak clips;
// real Russian words or full English sentences pass untouched.
fn rnnt_noise_hallucination(text: &str, voiced_frames: u32, peak_rms: f32, noise_floor: f32) -> bool {
    let clean = text
        .trim()
        .trim_matches(|c: char| !c.is_alphanumeric() && c != '-')
        .to_ascii_lowercase();
    let filler = matches!(
        clean.as_str(),
        "okay" | "ok" | "mm-hmm" | "mmhmm" | "uh-huh" | "uhhuh" | "hmm" | "mmm" | "um" | "uh" | "oh" | "ah"
    );
    filler && (voiced_frames < 32 || peak_rms < (noise_floor * 4.5).max(900.0))
}

#[derive(Default)]
struct AdaptiveVad {
    noise: f32,
    seen: u32,
    hp_x: f32,
    hp_y: f32,
    levels: VecDeque<f32>,
}
impl VoiceActivity for AdaptiveVad {
    fn voiced(&mut self, frame: &[i16], active: bool) -> bool {
        let raw = rms(frame);
        let band = speech_band_rms(frame, &mut self.hp_x, &mut self.hp_y);
        // Use speech-band energy on onset to block low-freq breath/thumps/AGC ramps;
        // once active, allow soft consonant/vowel tails via raw/band max.
        let level = if active { band.max(raw * 0.6) } else { band };
        let rate = zcr(frame);
        self.seen = self.seen.saturating_add(1);
        if self.levels.len() == 40 {
            self.levels.pop_front();
        }
        self.levels.push_back(level);
        let mut sorted = [0.0f32; 40];
        let n = self.levels.len();
        sorted[..n].copy_from_slice(self.levels.make_contiguous());
        sorted[..n].sort_unstable_by(f32::total_cmp);
        let low = sorted[n / 8];
        // Seed the noise floor conservatively on session start and FREEZE it during
        // active speech so continuous steady Russian speech is never absorbed into noise.
        if self.seen == 1 {
            self.noise = level.min(180.0);
        } else if !active {
            if low < self.noise {
                self.noise += 0.3 * (low - self.noise);
            } else if n >= 5 && sorted[n / 2] <= low * 1.45 + 12.0 {
                self.noise += 0.5 * (low - self.noise);
            } else if level <= 220.0 {
                self.noise += 0.15 * (low - self.noise);
            }
        }
        // Only guard the very first 80 ms (4 frames) against hotkey mechanical click
        // while letting normal-volume opening speech trigger immediately without clipping.
        if self.seen < 4 && !active {
            return level > (self.noise * 2.6).max(450.0) && rate < 0.36;
        }
        let threshold = if active {
            (self.noise * 1.35).clamp(45., 1400.)
        } else {
            (self.noise * 2.25).clamp(95., 1600.)
        };
        let above = level > threshold.max(self.noise * if active { 1.12 } else { 1.35 });
        // Reject broadband white hiss (ZCR ~0.50) on onset while letting bright
        // Russian fricatives ("с", "ш", "щ", "ч", "ф", "ц" up to ~0.44) trigger cleanly.
        if !active && rate >= 0.45 {
            return false;
        }
        above
    }
}

fn rms(frame: &[i16]) -> f32 {
    (frame.iter().map(|&x| f32::from(x).powi(2)).sum::<f32>() / frame.len() as f32).sqrt()
}

#[test]
fn voice_detection_respects_pauses_and_silence() {
    let mut detector = AdaptiveVad::default();
    for _ in 0..40 {
        assert!(!detector.voiced(&[2; FRAME], false));
    }
    let speech: [i16; FRAME] = std::array::from_fn(|i| ((i as f32 * 0.22).sin() * 1800.0) as i16);
    assert!(detector.voiced(&speech, false));
    assert!(!detector.voiced(&[0; FRAME], true));
    assert!(END_FRAMES * 20 > 350);
    // Cold-start room noise (~150 RMS) and broadband hiss (high ZCR) must never trigger onset.
    let mut cold = AdaptiveVad::default();
    let mut seed: u32 = 0x1234_5678;
    for _ in 0..30 {
        let mut hiss = [0i16; FRAME];
        for s in &mut hiss {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            let u = ((seed >> 16) as f32 / 32768.0) - 1.0;
            *s = (u * 260.0) as i16;
        }
        assert!(!cold.voiced(&hiss, false));
    }
    assert!(rnnt_noise_hallucination("Okay.", 12, 420.0, 150.0));
    assert!(rnnt_noise_hallucination("Mm-hmm.", 15, 500.0, 150.0));
    assert!(!rnnt_noise_hallucination("Смотри.", 12, 420.0, 150.0));
    assert!(!rnnt_noise_hallucination("Okay, open browser", 45, 1800.0, 150.0));
    // Early cold speech on frame 1 must NOT poison noise floor and clip soft continuation.
    let mut early = AdaptiveVad::default();
    let loud_start: [i16; FRAME] = std::array::from_fn(|i| ((i as f32 * 0.22).sin() * 2000.0) as i16);
    let soft_cont: [i16; FRAME] = std::array::from_fn(|i| ((i as f32 * 0.22).sin() * 480.0) as i16);
    assert!(early.voiced(&loud_start, false));
    assert!(early.voiced(&soft_cont, true));
}

#[derive(Default)]
struct Gate<V = AdaptiveVad> {
    hotkey: bool,
    pending_stop: Option<(String, Instant, super::addressed::Focus)>,
    vad: V,
    addressed: bool,
    wake: Option<super::addressed::Wake>,
    onset: Option<super::addressed::Focus>,
    frames: u32,
    peak_rms: u32,
    voiced_frames: u32,
    pre: VecDeque<Vec<i16>>,
    voiced: u32,
    tonal: u32,
    utt_peak: f32,
    /// Stateful smooth AGC tracker (never jumps 3.2x -> 1.0x mid-word!).
    speech_rms: f32,
    smooth_gain: f32,
    /// Clean 16 kHz utterance buffer for optional cloud live STT refinement (max 15 s).
    utt_pcm16: Vec<i16>,
    quiet: u32,
    last_voice: Option<Instant>,
}
impl Gate {
    fn new(addressed: bool) -> Self {
        Self {
            addressed,
            smooth_gain: 1.0,
            ..Default::default()
        }
    }
}
impl<V: VoiceActivity> Gate<V> {
    fn next_gain(&mut self, level: f32, voiced: bool) -> f32 {
        if self.smooth_gain < 0.5 {
            self.smooth_gain = 1.0;
        }
        if voiced && level > 40.0 {
            if self.speech_rms < 1.0 {
                self.speech_rms = level;
            } else {
                let alpha = if level > self.speech_rms { 0.16 } else { 0.03 };
                self.speech_rms += alpha * (level - self.speech_rms);
            }
        }
        let target = if self.speech_rms > 40.0 && self.speech_rms < 1800.0 {
            (2000.0 / self.speech_rms).clamp(1.0, 2.8)
        } else {
            1.0
        };
        // Max ±0.08 gain slew per 20 ms frame -> smooth envelope, zero log-mel discontinuity.
        self.smooth_gain = (self.smooth_gain + (target - self.smooth_gain).clamp(-0.08, 0.08)).clamp(1.0, 2.8);
        self.smooth_gain
    }
    fn push_utt_pcm(&mut self, frame: &[i16]) {
        if self.utt_pcm16.len() < 16_000 * 15 {
            if frame.len() == 320 {
                self.utt_pcm16.extend_from_slice(frame);
            } else {
                self.utt_pcm16.extend_from_slice(&resample(frame));
            }
        }
    }
    // Only the isolated stop prefix is held. Ordinary prose is never delayed.
    // Join across a brief acoustic boundary, never across a change of focus.
    fn flush_prefix(&mut self) -> Option<(String, Instant)> {
        let (text, end, focus)=self.pending_stop.take()?;
        self.onset=Some(focus);
        Some((text,end))
    }

    fn dictate_segment(&mut self, text:String, end:Instant)->Option<(String,Instant)> {
        let Some(focus)=self.onset else {return Some((text,end));};
        if let Some((first,_,owner))=self.pending_stop.take() && owner==focus {
            return Some((format!("{first} {text}"), end));
        }
        if super::addressed::bare_stop(&text) {
            self.pending_stop=Some((text,end,focus));
            return None;
        }
        Some((text,end))
    }
    // Keep short leading consonants and require a complete utterance before dispatch.
    fn feed(
        &mut self,
        decoder: &mut Giga,
        frame: &[i16],
        at: Instant,
    ) -> Result<Option<(String, Instant)>, String> {
        let level = rms(frame);
        let talking = self.vad.voiced(frame, self.voiced >= 2);
        self.frames += 1;
        self.peak_rms = self.peak_rms.max(level as u32);
        self.voiced_frames += u32::from(talking);
        if self.frames == 50 {
            super::health(format_args!(
                "pcm peak_rms={} voiced_frames={}",
                self.peak_rms, self.voiced_frames
            ));
            self.frames = 0;
            self.voiced_frames = 0;
            self.peak_rms = 0;
        }
        if talking {
            self.last_voice = Some(at);
        }
        if self.voiced < 2 && self.wake.is_some_and(|w| w.expired(at)) {
            self.wake = None;
        }
        if self.voiced < 2 {
            // Preserve leading Russian consonants (560 ms pre-roll) in both dictation and commands.
            let history = 28;
            if self.pre.len() >= history {
                self.pre.pop_front();
            }
            self.pre.push_back(frame.to_vec());
            if !talking {
                self.voiced = 0;
                self.tonal = 0;
                self.utt_peak = 0.0;
                if self.pending_stop.as_ref().is_some_and(|(_, end, _)|at.saturating_duration_since(*end)>=Duration::from_millis(1350)) {
                    return Ok(self.flush_prefix());
                }
                return Ok(None);
            }
            if self.voiced == 0 {
                // Snapshot on speech onset, before the silence timer and ASR.
                // No desktop contents are queried. Capture stays on its own thread.
                self.onset = Some(speech_focus(self.hotkey));
            }
            self.voiced += 1;
            self.utt_peak = self.utt_peak.max(level);
            if zcr(frame) < 0.33 {
                self.tonal = self.tonal.saturating_add(1);
            }
            if self.voiced < 2 {
                return Ok(None);
            }
            let gain = self.next_gain(level, true);
            self.utt_pcm16.clear();
            let pre_frames: Vec<Vec<i16>> = self.pre.drain(..).collect();
            for data in pre_frames {
                if decoder.dictation { self.push_utt_pcm(&data); }
                accept_frame_gain(decoder, &data, gain)?;
            }
        } else {
            // A 240 ms pause split ordinary dictation. Decode the acoustic
            // tail at 200 ms, then keep intervening frames until speech resumes.
            // The final 160 ms cost no extra encoder calls for trailing silence.
            let gain = self.next_gain(level, talking);
            let defer = !talking && self.quiet >= DRAIN_QUIET
                && decoder.dictation;
            if defer {
                self.pre.push_back(frame.to_vec());
            } else {
                let pend: Vec<Vec<i16>> = self.pre.drain(..).collect();
                for pending in pend {
                    if decoder.dictation { self.push_utt_pcm(&pending); }
                    accept_frame_gain(decoder, &pending, gain)?;
                }
                if decoder.dictation { self.push_utt_pcm(frame); }
                accept_frame_gain(decoder, frame, gain)?;
            }
            if talking {
                self.quiet = 0;
                self.voiced = self.voiced.saturating_add(1);
                self.utt_peak = self.utt_peak.max(level);
                if zcr(frame) < 0.33 {
                    self.tonal = self.tonal.saturating_add(1);
                }
            } else {
                self.quiet += 1;
            }
        }
        let end_frames = if decoder.dictation {
            if self.quiet == DRAIN_QUIET { decoder.drain_quiet()?; }
            DICTATION_END
        } else { END_FRAMES };
        // EOU is advisory within a bounded silence window. A missing or
        // invalid model retains the established VAD behavior.
        let endpoint = (self.voiced >= 2).then(||decoder.phrase_ended(frame)).flatten();
        let extra = if decoder.dictation { DICTATION_EOU_TAIL } else { EOU_TAIL_FRAMES };
        let silence_limit = end_frames + if endpoint == Some(false) { extra } else { 0 };
        if self.quiet < silence_limit && self.voiced < MAX_UTTERANCE_FRAMES {
            return Ok(None);
        }
        let voiced_frames = self.voiced;
        let utt_peak = self.utt_peak;
        let keep = voiced_frames >= 5 && self.tonal >= 2;
        let short_reply = voiced_frames <= 60 && self.tonal >= 2 && self.addressed && self.wake.is_some_and(|w| w.current(self.onset));
        let end = self.last_voice.take().unwrap_or(at);
        let quiet_ms = self.quiet.saturating_mul(20);
        // Preserve the last 160 ms (8 frames) of deferred trailing audio so a
        // soft opening consonant ("ч", "ш", "с") spoken right after a pause is
        // never clipped at the start of the next phrase.
        let retain = if decoder.dictation { 8 } else { 0 };
        while self.pre.len() > retain {
            self.pre.pop_front();
        }
        self.voiced = 0;
        self.tonal = 0;
        self.utt_peak = 0.0;
        self.quiet = 0;
        let utt_pcm16 = std::mem::take(&mut self.utt_pcm16);
        // Do not flush an extra neural inference for an impulse that the
        // minimum utterance rule would unconditionally discard.
        if !keep && !short_reply {
            self.wake = None;
            decoder.reset();
            return Ok(None);
        }
        let mut text = decoder.finish_after_quiet(quiet_ms)?;
        // Optional hybrid cloud STT refinement for dictation utterances when online & Google keys configured:
        // uses dedicated `gemini-3.5-transcribe-live` (4-key pool, 2.2s hard budget), falling back
        // instantaneously to local GigaAM if offline, no key, control word, or slow.
        #[cfg(not(test))]
        if decoder.dictation
            && self.hotkey
            && keep
            && utt_pcm16.len() >= 8000
            && !crate::ui::offline_mode()
            && cloud::configured()
            && crate::addressed::control(&text).is_none()
            && !crate::addressed::bare_stop(&text)
        {
            let never_stop = AtomicBool::new(false);
            if let Ok(refined) = cloud::transcribe_pcm16(&utt_pcm16, &never_stop, Duration::from_millis(4500))
                && !refined.is_empty()
                && !rnnt_noise_hallucination(&refined, voiced_frames, utt_peak, 150.0)
            {
                super::health(format_args!("cloud_stt_used len={}", refined.chars().count()));
                text = refined;
            }
        }
        #[cfg(test)]
        let _ = utt_pcm16;
        super::health(format_args!("segment kept={keep} empty={}", text.is_empty()));
        if rnnt_noise_hallucination(&text, voiced_frames, utt_peak, 150.0) {
            return Ok(None);
        }
        // Dictation is literal, including a standalone "Компьютер".
        // Only the mode controller may interpret the explicit stop chord.
        if decoder.dictation {
            if keep && !text.is_empty() && self.hotkey {
                return Ok(self.dictate_segment(text,end));
            }
            return Ok((keep && !text.is_empty()).then_some((text, end)));
        }
        let wake = self.wake.take();
        if keep && self.addressed && super::addressed::name_only(&text) {
            self.wake = self.onset.map(|focus| super::addressed::Wake::new(end, focus));
            super::health(format_args!("wake_only"));
            return Ok(None);
        }
        if short_reply && (super::addressed::stop_word(&text) || super::addressed::stop_request(&text)) {
            return Ok(Some(("Компьютер, стоп".into(), end)));
        }
        if !keep || text.is_empty() {
            return Ok(None);
        }
        if wake.is_some_and(|name| name.current(self.onset)) && super::addressed::addressed(&text).is_none() {
            return Ok(Some((format!("Компьютер, {text}"), end)));
        }
        Ok(Some((text, end)))
    }
}

// Keep speech models warm across an active work session (5 minutes),
// then drop weights cleanly so idle RAM returns to ~15–25 MiB without
// paging out WinDive's own UI pages.
pub(super) const MODEL_IDLE: Duration = Duration::from_secs(300);
const NO_WORKER: &str = "Модуль речи завершил работу. Снова включите голосовое управление.";
/// Guard the small gap between transcription and actual input. The capture
/// generation changes immediately, before the asynchronous pause is delivered.
pub(super) struct Origin {
    pub(super) hotkey: bool,
    // Held through dispatch, not for the lifetime of the editor binding.
    pub(super) delivery: Option<Arc<()>>,
    focus: super::addressed::Focus,
    epoch: Arc<AtomicU64>,
    generation: u64,
}
#[cfg(feature = "desktop-lab")]
pub(super) fn track_for_check(done: &AtomicBool) {
    capture::track_owners(done)
}
impl Origin {
    #[cfg(any(test, feature="desktop-lab"))]
    pub(super) fn current_for_check() -> Self {
        Self {
            hotkey: false,
            delivery: None,
            focus: super::addressed::focus(),
            epoch: Arc::new(AtomicU64::new(0)),
            generation: 0,
        }
    }
    fn matches(&self, now: super::addressed::Focus) -> bool {
        self.epoch.load(Ordering::Acquire) == self.generation && super::addressed::valid_focus(self.focus, now)
    }

    pub(super) fn valid(&self) -> bool {
        self.matches(speech_focus(self.hotkey))
    }

    // Only steering may carry a command through its own typing interrupt.
    // Advance by exactly one, never resnapshot a possibly unrelated event.
    pub(super) fn interrupt_for_steer(&mut self) -> bool {
        if self.hotkey || !self.valid() { return false; }
        crate::platform::win::monitor::interrupt_typing();
        self.focus.1 = self.focus.1.saturating_add(1);
        self.valid()
    }

    pub(super) fn input_valid(&self) -> bool {
        self.epoch.load(Ordering::Acquire) == self.generation
            && self.focus.1 != u64::MAX
            && self.focus.1 == speech_input(self.hotkey)
    }

    pub(super) fn same_window(&self) -> bool {
        self.epoch.load(Ordering::Acquire) == self.generation
            && self.focus.0 != 0
            && self.focus.0 == crate::scene::window()
    }

    /// While hotkey dictation is active, moving the mouse, scrolling, clicking,
    /// or moving focus into another normal application window must not drop the
    /// spoken phrase. Refresh to the current live non-WinDive foreground window
    /// while keeping the audio generation check intact.
    pub(super) fn refresh_for_dictation(&mut self) -> bool {
        self.retarget_dictation(crate::scene::window())
    }

    /// Retarget hotkey dictation to a specific verified non-WinDive, non-shell HWND
    /// (used both for current foreground and after Smart Caret-Lock refocus).
    pub(super) fn retarget_dictation(&mut self, hwnd: isize) -> bool {
        if !self.hotkey || self.epoch.load(Ordering::Acquire) != self.generation {
            return false;
        }
        if hwnd == 0 || crate::duplex::is_desktop_or_shell(hwnd) {
            return false;
        }
        let pid = crate::platform::win::probe::owner_of(crate::platform::win::probe::hwnd(hwnd)).0;
        if pid == 0 || pid == std::process::id() {
            return false;
        }
        let now = speech_input(true);
        if now == u64::MAX {
            return false;
        }
        self.focus.0 = hwnd;
        self.focus.1 = now;
        true
    }

    pub(super) fn retarget(&mut self, window: isize) {
        // Only after an explicit window transition has verified its target.
        // Keep the original physical-input counter and microphone generation.
        self.focus.0 = window;
    }
}
pub(super) fn speech_input(hotkey: bool) -> u64 {
    use crate::platform::win::monitor;
    if hotkey { monitor::dictation_input_count() } else { monitor::user_input_count() }
}

pub(super) fn speech_focus(hotkey: bool) -> super::addressed::Focus {
    let mut focus = super::addressed::focus();
    if hotkey { focus.1 = speech_input(true); }
    focus
}

// A second hotkey press closes this capture at a fixed PCM timestamp. This
// is deliberately separate from Esc/Stop, which MUST discard all pending text.
type Cutoff = OnceLock<Instant>;
pub(crate) fn finishing(at: Instant) -> bool {
    DICTATION_END_REQUEST.lock().ok().and_then(|r|r.upgrade())
        .and_then(|request|request.get().copied()).is_some_and(|end|at<=end)
}
static DICTATION_END_REQUEST: Mutex<Weak<Cutoff>> = Mutex::new(Weak::new());
pub(crate) fn finish_dictation() -> bool {
    let Some(request) = DICTATION_END_REQUEST.lock().ok().and_then(|active| active.upgrade()) else {
        return false;
    };
    request.get_or_init(Instant::now);
    true
}

type VoiceEvent = Result<(u64, String, Instant, Option<super::addressed::Focus>, bool, Option<Arc<()>>), String>;
type Frames = mpsc::Receiver<(u64, Option<(Instant, [i16; FRAME])>)>;
struct Microphone {
    frames: Frames,
    delivery: Weak<()>,
    quit: Arc<AtomicBool>,
    reader: Option<thread::JoinHandle<Result<(), String>>>,
}
impl Drop for Microphone {
    fn drop(&mut self) { self.quit.store(true, Ordering::Release); }
}
impl Microphone {
    // Only explicit listening starts WASAPI. Buffer up to 20s while the
    // decoder loads. On overflow the capture loop invalidates the whole epoch.
    fn start(stop: Arc<AtomicBool>, epoch: Arc<AtomicU64>, events: mpsc::Sender<VoiceEvent>) -> Result<Self,String> {
        static ACTIVE: AtomicBool = AtomicBool::new(false);
        let (send,frames) = mpsc::sync_channel(1000);
        let ticket = Arc::new(());
        let delivery = Arc::downgrade(&ticket);
        let quit = Arc::new(AtomicBool::new(false));
        let done = quit.clone();
        let reader = thread::Builder::new().name("WinDive-Capture".into()).spawn(move || {
            if ACTIVE.swap(true,Ordering::AcqRel) { return Err("Микрофон занят".into()); }
            struct Lease;
            impl Drop for Lease { fn drop(&mut self) { ACTIVE.store(false,Ordering::Release); } }
            let _lease = Lease;
            capture::run_draining(&stop, &done, &epoch, send, &ticket, || {
                let _ = events.send(Ok((epoch.load(Ordering::Acquire),String::new(),Instant::now(),None,false,None)));
            })
        }).map_err(|_| NO_WORKER)?;
        Ok(Self { frames, delivery, quit, reader:Some(reader) })
    }
}

struct Listening {
    mic: Option<Microphone>,
    cutoff: Option<Arc<Cutoff>>,
    dictate: Arc<AtomicBool>,
    wake: Arc<AtomicBool>,
    cancel: Arc<AtomicBool>,
    epoch: Arc<AtomicU64>,
    events: mpsc::Sender<VoiceEvent>,
    #[cfg(any(feature = "desktop-lab", test))]
    playback: Option<(Vec<std::ffi::OsString>, mpsc::Receiver<()>)>,
}
struct Request {
    pack: PathBuf,
    job: Job,
}
enum Job {
    Warm,
    Listen(Listening),
    Segment {
        pcm: Vec<i16>,
        cancel: Arc<AtomicBool>,
        reply: mpsc::Sender<Result<String, String>>,
    },
}

impl Job {
    fn cancelled(&self) -> bool {
        match self {
            Self::Warm => false,
            Self::Listen(l) => l.cancel.load(Ordering::Acquire),
            Self::Segment { cancel, .. } => cancel.load(Ordering::Acquire),
        }
    }
}

// One owner serializes microphone and file inference. A streaming session
// never yields a partially decoded sentence to an unrelated media job.
static LISTENING: AtomicBool = AtomicBool::new(false);
struct MicLease;
impl Drop for MicLease {
    fn drop(&mut self) {
        LISTENING.store(false, Ordering::Release);
    }
}

pub(super) fn transcribe_segment(pack: &Path, pcm: &[i16], stop: &AtomicBool) -> Result<String, String> {
    const BUSY: &str = "Остановите микрофон перед расшифровкой файла.";
    // dsp::segments emits at most 14.4 seconds, mono 16 kHz.
    if pcm.len() > 16_000 * 15 {
        return Err("Слишком длинный фрагмент речи.".into());
    }
    if stop.load(Ordering::Acquire) {
        return Err("Остановлено".into());
    }
    if LISTENING.load(Ordering::Acquire) {
        return Err(BUSY.into());
    }
    let (reply, receiver) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    submit(Request {
        pack: pack.to_owned(),
        job: Job::Segment { pcm: pcm.to_vec(), cancel: cancel.clone(), reply },
    })?;
    loop {
        match receiver.recv_timeout(Duration::from_millis(25)) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(NO_WORKER.into()),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                let busy = LISTENING.load(Ordering::Acquire);
                if busy || stop.load(Ordering::Acquire) {
                    cancel.store(true, Ordering::Release);
                    return Err(if busy { BUSY } else { "Остановлено" }.into());
                }
            }
        }
    }
}

#[test]
fn media_checks_bounds_and_cancellation_before_loading_weights() {
    let missing = Path::new("");
    assert_eq!(transcribe_segment(missing, &[0], &true.into()).unwrap_err(), "Остановлено");
    assert!(transcribe_segment(missing, &vec![0; 240_001], &false.into()).is_err());
    assert_eq!(MODEL_IDLE, Duration::from_secs(300));
}

fn submit(request: Request) -> Result<(), String> {
    static OWNER: Mutex<Option<mpsc::Sender<Request>>> = Mutex::new(None);
    let mut sender = OWNER.lock().map_err(|_| NO_WORKER)?;
    let request = if let Some(tx) = sender.as_ref() {
        match tx.send(request) {
            Ok(()) => return Ok(()),
            Err(e) => e.0,
        }
    } else {
        request
    };
    let (tx, rx) = mpsc::channel();
    thread::Builder::new()
        .name("WinDive-Speech".into())
        .spawn(move || owner(rx))
        .map_err(|_| NO_WORKER)?;
    tx.send(request).map_err(|_| NO_WORKER)?;
    *sender = Some(tx);
    Ok(())
}

// A primed RNN-T can decode commands with the command VAD and punctuation
// rules. The reverse is not true: CTC must not replace enhanced dictation.
fn reusable_model(same_pack: bool, enhanced: bool, want_enhanced: bool) -> bool {
    same_pack && (enhanced || !want_enhanced)
}

#[test]
fn mode_switch_reuses_only_compatible_weights() {
    assert!(reusable_model(true, true, false));
    assert!(reusable_model(true, true, true));
    assert!(!reusable_model(true, false, true));
    assert!(!reusable_model(false, true, false));
}

#[cfg(feature = "desktop-lab")]
#[test]
#[ignore = "requires GigaEdge and GigaAM RNN-T; no device, input or network"]
fn synthesized_named_stops() {
    let _apt = crate::Apartment::new().unwrap();
    let pack = crate::lab::speech_pack(&crate::settings::load()).unwrap();
    let speaker = crate::giga::edge::Edge::new().unwrap();
    let mut weights = prepared(&pack, true).unwrap();
    use crate::addressed::Control::*;
    let mut misses=0;
    for (dictate, words, expected) in [
        (true,"Стоп диктовка.",Some(Stop)), (false,"Стоп управление.",Some(Stop)),
        (true,"Стоп живой.",Some(Stop)), (true,"Управление.",Some(Command)),
        (true,"Включи управление.",Some(Command)), (true,"Живой разговор.",Some(Live)),
        (true,"Напиши стоп диктовка.",None), (true,"Стоп.|Диктовка.",Some(Stop)),
    ] {
        let (got, _) = synthetic_clip(&speaker, &mut weights, dictate, words);
        // Only fixed, in-memory GigaEdge utterances, never microphone input.
        let ok = got.len() == 1 && crate::addressed::control(&got[0]) == expected
            && match expected {
                Some(Stop) => crate::duplex::dictated(&got[0])==Some(crate::duplex::Speech::Command("стоп".into())),
                Some(_) => crate::duplex::dictated(&got[0]).is_none(),
                None => matches!(crate::duplex::dictated(&got[0]), Some(crate::duplex::Speech::Literal(_))),
            };
        println!("synthetic control={words} decoded={got:?} accepted={ok}");
        misses+=usize::from(!ok);
    }
    assert_eq!(misses,0);
}

#[cfg(feature = "desktop-lab")]
#[test]
#[ignore = "regression test for ORT streaming speed and natural 420ms mid-sentence pauses"]
fn bench_asr_speed_and_pauses() {
    let _apt = crate::Apartment::new().unwrap();
    let pack = crate::lab::speech_pack(&crate::settings::load()).unwrap();
    let speaker = crate::giga::edge::Edge::new().unwrap();
    let clauses = [
        "Давай",
        "проверим",
        "что мы можем с этим сделать",
        "чтобы ускорить и улучшить качество.",
    ];
    let mut pcm_paused = Vec::new();
    for (idx, part) in clauses.iter().enumerate() {
        if idx > 0 { pcm_paused.extend(std::iter::repeat_n(0i16, FRAME * 21)); } // 420ms natural pause
        pcm_paused.extend(speaker.render(part).unwrap());
    }
    let t0 = Instant::now();
    let mut g = prepared(&pack, true).unwrap();
    let load_ms = t0.elapsed().as_millis();
    g.dictation = true;
    g.reset();
    let mut gate = Gate::new(true);
    gate.hotkey = true;
    let base = Instant::now();
    let mut got = Vec::new();
    let pad = vec![0i16; FRAME * 40];
    let t1 = Instant::now();
    for (i, chunk) in pad.chunks(FRAME).chain(pcm_paused.chunks(FRAME)).chain(pad.chunks(FRAME)).enumerate() {
        let mut b = [0i16; FRAME];
        b[..chunk.len()].copy_from_slice(chunk);
        if let Some((t, _)) = gate.feed(&mut g, &b, base + Duration::from_millis(20 * i as u64)).unwrap() {
            got.push(t);
        }
    }
    let decode_ms = t1.elapsed().as_millis();
    let joined = got.join(" ").to_lowercase();
    println!("load_ms={load_ms} decode_ms={decode_ms} segments={} PAUSED_420MS -> {got:?}", got.len());
    assert!(got.len() <= 2, "over-split natural 420ms pauses into {} chunks: {got:?}", got.len());
    assert!(joined.contains("чтобы") && joined.contains("ускорить"), "clipped phrase: {got:?}");
}

#[cfg(feature = "desktop-lab")]
#[test]
#[ignore = "diagnostic probe for GigaAM RNN-T hallucinations and pauses"]
fn probe_rnnt_hallucinations() {
    let _apt = crate::Apartment::new().unwrap();
    let pack = crate::lab::speech_pack(&crate::settings::load()).unwrap();
    let speaker = crate::giga::edge::Edge::new().unwrap();
    let mut weights = prepared(&pack, true).unwrap();
    // 1. Test non-speech bursts (clicks, breath, fan hum) through Gate::feed
    let mut seed: u32 = 0x1234_5678;
    let mut next_noise = |amp: f32| -> i16 {
        seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
        let u = ((seed >> 16) as f32 / 32768.0) - 1.0;
        (u * amp) as i16
    };
    for (name, dur_frames, amp) in [
        ("white_120ms_250", 6usize, 250.0f32),
        ("white_200ms_400", 10, 400.0),
        ("white_300ms_600", 15, 600.0),
        ("click_140ms_900", 7, 900.0),
        ("hum_240ms_300", 12, 300.0),
        ("agc_ramp_300ms", 15, 500.0),
        ("low_breath_180ms", 9, 450.0),
    ] {
        weights.dictation = true;
        weights.reset();
        let mut gate = Gate::new(true);
        gate.hotkey = true;
        let t0 = Instant::now();
        let mut out = Vec::new();
        let total = 45 + dur_frames + 45;
        for i in 0..total {
            let mut block = [0i16; FRAME];
            for (k, s) in block.iter_mut().enumerate() {
                if i >= 45 && i < 45 + dur_frames {
                    let sample_idx = (i - 45) * FRAME + k;
                    *s = if name.starts_with("agc") {
                        let env = sample_idx as f32 / (dur_frames * FRAME) as f32;
                        ((sample_idx as f32 * 0.05).sin() * amp * env) as i16
                    } else if name.starts_with("low_breath") {
                        (((sample_idx as f32 * 0.03).sin() * 350.0) + ((sample_idx as f32 * 0.11).sin() * 180.0)) as i16
                    } else if name.starts_with("hum") {
                        (((i * FRAME + k) as f32 * 0.04).sin() * amp) as i16 + next_noise(amp * 0.3)
                    } else {
                        next_noise(amp)
                    };
                } else {
                    *s = next_noise(35.0);
                }
            }
            if let Some((text, _)) = gate.feed(&mut weights, &block, t0 + Duration::from_millis(20 * i as u64)).unwrap() {
                out.push(text);
            }
        }
        println!("NOISE {name} -> {out:?}");
        assert!(out.is_empty(), "hallucination on {name}: {out:?}");
    }
    // 2. Test real Russian phrases with noise floor, trailing silence, and 260ms speculative pause
    for (label, text) in [
        ("smotri_clean", "Смотри, нужно проверить настройки."),
        ("smotri_short", "Смотри."),
        ("smotri_pause", "Смотри|нужно проверить настройки."),
        ("smotri_260ms", "Смотри, я хочу сказать"),
        ("privet_short", "Привет."),
    ] {
        let mut pcm = Vec::new();
        for (idx, part) in text.split('|').enumerate() {
            if idx > 0 { pcm.extend(std::iter::repeat_n(0i16, FRAME * 13)); } // 260ms pause -> triggers drain_quiet + rollback!
            pcm.extend(speaker.render(part).unwrap());
        }
        for noise_amp in [0.0f32, 90.0, 220.0] {
            weights.dictation = true;
            weights.reset();
            let mut gate = Gate::new(true);
            gate.hotkey = true;
            let t0 = Instant::now();
            let mut got = Vec::new();
            let lead = vec![0i16; FRAME * 45];
            let tail = vec![0i16; FRAME * 45];
            let mut full = Vec::with_capacity(lead.len() + pcm.len() + tail.len());
            full.extend_from_slice(&lead);
            full.extend_from_slice(&pcm);
            full.extend_from_slice(&tail);
            if noise_amp > 0.0 {
                for s in &mut full {
                    *s = s.saturating_add(next_noise(noise_amp));
                }
            }
            for (i, chunk) in full.chunks(FRAME).enumerate() {
                let mut block = [0i16; FRAME];
                block[..chunk.len()].copy_from_slice(chunk);
                if let Some((t, _)) = gate.feed(&mut weights, &block, t0 + Duration::from_millis(20 * i as u64)).unwrap() {
                    got.push(t);
                }
            }
            println!("SPEECH {label} noise={noise_amp} -> {got:?}");
            let max_parts = if text.contains('|') { 2 } else { 1 };
            assert!(!got.is_empty() && got.len() <= max_parts, "unexpected utterances for {label} noise={noise_amp}: {got:?}");
            for line in &got {
                let low = line.to_lowercase();
                assert!(!low.contains("okay") && !low.contains("mm-hmm"), "hallucinated filler on {label}: {got:?}");
            }
        }
    }
}

#[cfg(feature = "desktop-lab")]
#[test]
#[ignore = "requires GigaEdge and GigaAM RNN-T; no device, input or network"]
fn warm_command_round_trip() {
    let _apt = crate::Apartment::new().unwrap();
    let pack = crate::lab::speech_pack(&crate::settings::load()).unwrap();
    let speaker = crate::giga::edge::Edge::new().unwrap();
    let mut weights = prepared(&pack, true).unwrap();
    for (dictate, words) in [(true,"Управление"), (false,"Покажи себя"),
        (false,"Стоп"), (true,"Диктовка"), (true,"Сегодня хорошая погода")] {
        let (got, reset_ms) = synthetic_clip(&speaker, &mut weights, dictate, words);
        assert_eq!(got.len(), 1);
        // This ignored fixture contains only the fixed synthetic utterances above.
        assert_eq!(got[0].trim().trim_end_matches(['.', '!', '?']).to_lowercase(), words.to_lowercase());
        println!("dictation={dictate} reset_ms={reset_ms} matched=true");
    }
}

#[cfg(all(test, feature = "desktop-lab"))]
fn synthetic_clip(speaker: &crate::giga::edge::Edge, decoder: &mut Giga, dictate: bool, words: &str) -> (Vec<String>, u128) {
    let mut pcm=Vec::new();
    for part in words.split('|') {
        if !pcm.is_empty() {pcm.extend(std::iter::repeat_n(0,FRAME*27));}
        pcm.extend(speaker.render(part).unwrap());
    }
    let switch = Instant::now();
    decoder.dictation = dictate;
    decoder.reset();
    let mut gate = Gate::new(dictate);
    gate.hotkey = dictate;
    let reset_ms = switch.elapsed().as_millis();
    let mut got = Vec::new();
    let silence = [0i16; FRAME * 34];
    for (i, chunk) in silence.chunks(FRAME).chain(pcm.chunks(FRAME)).chain(silence.chunks(FRAME)).enumerate() {
        let mut block = [0i16; FRAME];
        block[..chunk.len()].copy_from_slice(chunk);
        if let Some((text,_)) = gate.feed(decoder,&block,switch+Duration::from_millis(20*i as u64)).unwrap() {
            got.push(text);
        }
    }
    if let Some((text,_))=gate.flush_prefix(){got.push(text);}
    (got, reset_ms)
}

// Only this thread owns the cached speech model and its native handles.
// Warm-up cannot open a microphone. A cancelled request cannot start a late session.
fn owner(rx: mpsc::Receiver<Request>) {
    let mut cached: Option<(PathBuf, bool, Box<Giga>)> = None;
    loop {
        let req = match rx.recv_timeout(MODEL_IDLE) {
            Ok(r) => r,
            Err(mpsc::RecvTimeoutError::Timeout) => {
                cached = None;
                continue;
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return,
        };
        if req.job.cancelled() {
            continue;
        }
        // Share the same installed RNN-T weights between commands,
        // dictation and media. CTC remains available for light packs.
        let enhanced = req.pack.join("dictation").is_dir();
        if cached.as_ref().is_none_or(|(path, mode,_)| !reusable_model(path == &req.pack, *mode, enhanced)) {
            cached = None;
            // Keep model warm-up at NORMAL priority so an immediately following
            // Ctrl+Win Listen request is never stuck behind a BELOW_NORMAL load.
            #[cfg(any(feature = "desktop-lab", test))]
            let loading = Instant::now();
            let loaded = prepared(&req.pack, enhanced);
            #[cfg(any(feature = "desktop-lab", test))]
            if matches!(&req.job, Job::Listen(l) if l.playback.is_some()) {
                println!("{}", serde_json::json!({"load_ms":loading.elapsed().as_millis()}));
            }
            match loaded {
                Ok(weights) => cached = Some((req.pack,enhanced, weights)),
                Err(error) => {
                    match req.job {
                        Job::Listen(l) => { let _ = l.events.send(Err(error)); }
                        Job::Segment { reply, .. } => { let _ = reply.send(Err(error)); }
                        Job::Warm => {}
                    }
                    continue;
                }
            }
        }
        if req.job.cancelled() {
            continue;
        }
        let Some((_, _, weights)) = cached.as_mut() else { continue };
        let decoder = weights.as_mut();
        let mut live = match req.job {
            Job::Warm => continue,
            Job::Segment { pcm, cancel, reply } => {
                decoder.dictation = true;
                let result = (|| {
                    for chunk in pcm.chunks(6400) {
                        if cancel.load(Ordering::Acquire) {
                            return Err("Остановлено".into());
                        }
                        decoder.accept(chunk)?;
                    }
                    decoder.finish()
                })();
                decoder.reset();
                let _ = reply.send(result);
                continue;
            }
            Job::Listen(live) => live,
        };
        LISTENING.store(true, Ordering::Release);
        let _lease = MicLease;
        decoder.dictation = live.dictate.load(Ordering::Acquire);
        // Keep speech decoding at normal priority so it never preempts Windows
        // Raw Input, RDP rdpinpt, or our high-priority input monitor hook thread.
        let result = listen_with(decoder, &mut live);
        // The model weights are reusable. Never keep speech or recurrent state.
        decoder.reset();
        // Cancellation ends a session, not the lifetime of verified model weights.
        let cancelled = live.cancel.load(Ordering::Acquire);
        if result.is_err() && !cancelled {
            cached = None;
        }
        if let Err(err) = result {
            let _ = live.events.send(Err(err));
        }
    }
}

fn listen_with(decoder: &mut Giga, live: &mut Listening) -> Result<(),String> {
    #[cfg(any(feature = "desktop-lab", test))]
    if let Some((paths, ack)) = &live.playback {
        let addressed = live.wake.load(Ordering::SeqCst);
        return play_frames(
            decoder,
            paths,
            &live.cancel,
            addressed,
            live.dictate.load(Ordering::Acquire),
            |file, text, end, focus| {
                live.events
                    .send(Ok((file as u64, text.to_owned(), end, focus, addressed, None)))
                    .map_err(|_| NO_WORKER)?;
                ack.recv().map_err(|_| NO_WORKER.to_string())
            },
        );
    }
    let mut mic = live.mic.take().ok_or(NO_WORKER)?;
    let result = stream(
        decoder,
        &mic.frames,
        &live.cancel,
        &live.epoch,
        &live.wake,
        &live.dictate,
        live.cutoff.as_deref(),
        |generation, text, end, focus, addressed| {
            let pending = (live.dictate.load(Ordering::Acquire) && !text.trim().is_empty()).then(|| mic.delivery.upgrade()).flatten();
            if live.events.send(Ok((generation, text, end, focus, addressed, pending))).is_err() {
                live.cancel.store(true, Ordering::Release)
            }
        },
    );
    mic.quit.store(true,Ordering::Release);
    let capture = mic.reader.take().ok_or(NO_WORKER)?.join().map_err(|_| "Ошибка потока захвата.")?;
    result.and(capture)
}

pub fn warm(pack: &Path) {
    if pack.join("network/streaming.json").is_file() {
        let _ = submit(Request {
            pack: pack.to_owned(),
            job: Job::Warm,
        });
    }
}

fn forward_event(
    generation: u64,
    text: String,
    end: Instant,
    epoch: &AtomicU64,
    stop: &AtomicBool,
    emit: &mut impl FnMut(String, Instant),
) {
    // A decoded phrase can still be queued when the audio stream breaks or
    // RDP disconnects. Check again on the receiving side before dispatch.
    if !stop.load(Ordering::Acquire) && epoch.load(Ordering::Acquire) == generation {
        emit(text, end)
    }
}

pub(super) fn begin_input_check() -> Result<mpsc::Receiver<Result<(), String>>, String> {
    let (tx, rx) = mpsc::sync_channel(1);
    thread::Builder::new().name("WinDive-MicrophoneCheck".into()).spawn(move || {
        let _ = tx.send(capture::check_input());
    }).map_err(|_| NO_WORKER)?;
    Ok(rx)
}

static LAST_INPUT_OK: Mutex<Option<Instant>> = Mutex::new(None);

pub(super) fn check_input(stop: &AtomicBool) -> Result<(), String> {
    // Skip redundant COM endpoint re-enumeration when switching Choose -> Dictate/Commands
    // within 10 seconds of a confirmed working microphone.
    if LAST_INPUT_OK.lock().ok().and_then(|g| *g).is_some_and(|t| t.elapsed() < Duration::from_secs(10)) {
        return Ok(());
    }
    let res = await_input(stop, begin_input_check()?, Duration::from_secs(4));
    if res.is_ok() && let Ok(mut g) = LAST_INPUT_OK.lock() {
        *g = Some(Instant::now());
    }
    res
}

pub(super) fn await_input(stop: &AtomicBool, rx: mpsc::Receiver<Result<(), String>>, limit: Duration) -> Result<(), String> {
    let start = Instant::now();
    loop {
        if stop.load(Ordering::Acquire) {
            return Err("Остановлено".into());
        }
        match rx.recv_timeout(Duration::from_millis(40).min(limit.saturating_sub(start.elapsed()))) {
            Ok(result) => return result,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Err(NO_WORKER.into()),
            Err(mpsc::RecvTimeoutError::Timeout) if start.elapsed() >= limit => {
                return Err(crate::i18n::bi(
                    "Microphone check timed out. Check the Windows input device.",
                    "Таймаут проверки микрофона. Проверьте устройство ввода в Windows.",
                ).into());
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {}
        }
    }
}

#[test]
fn microphone_status_is_never_a_silent_success() {
    for result in [Ok(()), Err("Нет микрофона".into())] {
        let (tx, rx) = mpsc::channel();
        tx.send(result.clone()).unwrap();
        assert_eq!(await_input(&false.into(), rx, Duration::ZERO), result);
    }
    let (_tx, rx) = mpsc::channel();
    assert!(await_input(&false.into(), rx, Duration::ZERO).is_err());
    let (_tx, rx) = mpsc::channel();
    assert!(await_input(&true.into(), rx, Duration::MAX).is_err());
}

fn bind_origin(addressed: bool, text: &str) -> bool {
    if addressed {
        return true;
    }
    let task = super::drive::spoken(text);
    super::drive::steer::prefix(&task)
        || super::drive::steer::correction(&task).is_some()
        || matches!(
            super::commands::parse(&task),
            Some(super::commands::Intent::Dictate(true))
        )
}

#[test]
fn correction_keeps_the_original_window_input_and_microphone() {
    assert!(bind_origin(false, "Поправка, открой Блокнот"));
    assert!(bind_origin(false, "Поправка…"));
    assert!(!bind_origin(false, "открой блокнот"));
    let epoch = Arc::new(AtomicU64::new(3));
    let origin = Origin { hotkey: false, delivery: None, focus: (7, 19), epoch: epoch.clone(), generation: 3 };
    assert!(origin.matches((7, 19)));
    assert!(!origin.matches((7, 20)));
    assert!(!origin.matches((8, 19)));
    epoch.fetch_add(1, Ordering::SeqCst);
    assert!(!origin.matches((7, 19)));
    // Dictation origin refreshes only for live audio generation (never stale generation).
    let ep2 = Arc::new(AtomicU64::new(5));
    let mut dict_origin = Origin { hotkey: true, delivery: None, focus: (0, 10), epoch: ep2.clone(), generation: 5 };
    ep2.fetch_add(1, Ordering::SeqCst);
    assert!(!dict_origin.refresh_for_dictation()); // stale audio generation rejected
    dict_origin.focus.0 = 42;
    assert!(!dict_origin.same_window()); // stale audio generation rejected
}

pub fn timed_with_wake(
    pack: &Path,
    stop: &AtomicBool,
    wake: Arc<AtomicBool>,
    dictate: Arc<AtomicBool>,
    mut emit: impl FnMut(String, Instant, Option<Origin>),
) -> Result<(), String> {
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    let epoch = Arc::new(AtomicU64::new(0));
    let (events, rx) = mpsc::channel();
    let cancel = Arc::new(AtomicBool::new(false));
    struct Cancel(Arc<AtomicBool>);
    impl Drop for Cancel {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release)
        }
    }
    let guard = Cancel(cancel.clone());
    let cutoff = Some(Arc::new(Cutoff::new()));
    // Register before submitting. The second chord may arrive while the first
    // PCM event is still queued behind a cold decoder or an RDP handoff.
    if let Some(end) = &cutoff {
        *DICTATION_END_REQUEST.lock().map_err(|_| NO_WORKER)? = Arc::downgrade(end);
    }
    submit(Request {
        pack: pack.to_owned(),
        job: Job::Listen(Listening {
            mic: Some(Microphone::start(cancel.clone(),epoch.clone(),events.clone())?),
            dictate: dictate.clone(),
            wake: wake.clone(),
            cutoff: cutoff.clone(),
            #[cfg(any(feature = "desktop-lab", test))]
            playback: None,
            cancel,
            events,
            epoch: epoch.clone(),
        }),
    })?;
    loop {
        if stop.load(Ordering::Acquire) {
            guard.0.store(true, Ordering::Release);
            // A queued warm-up or stalled driver must not block the UI's Stop.
            // The single owner serializes capture and observes this cancel token.
            return Ok(());
        }
        match rx.recv_timeout(Duration::from_millis(12)) {
            Ok(Ok((generation, text, end, focus, addressed, delivery))) => {
                // Never reinterpret a queued dictated sentence as an instruction.
                if !text.trim().is_empty() && addressed != wake.load(Ordering::SeqCst) {
                    continue;
                }
                forward_event(generation, text, end, &epoch, stop, &mut |text, end| {
                    let origin = focus.filter(|_| bind_origin(addressed, &text)).map(|focus| Origin {
                        hotkey: dictate.load(Ordering::Acquire),
                        delivery: delivery.clone(),
                        focus,
                        generation,
                        epoch: epoch.clone(),
                    });
                    emit(text, end, origin)
                });
            }
            Ok(Err(e)) => return Err(e),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return if stop.load(Ordering::Acquire) || cutoff.as_ref().is_some_and(|c| c.get().is_some()) {
                    Ok(())
                } else {
                    Err(NO_WORKER.into())
                };
            }
        }
    }
}

// A mode transition can occur while the previous phrase is in ASR or
// while older frames still wait in the bounded capture queue. Never treat
// a trailing fragment as the start of a command, especially on disarm.
#[derive(Default)]
struct ModeSwitch {
    changed: Option<Instant>,
    quiet_needed: u32,
}
impl ModeSwitch {
    fn change(&mut self, in_phrase: bool, at: Instant) {
        self.changed = Some(at);
        if in_phrase {
            self.quiet_needed = END_FRAMES
        }
    }
    fn discard(&mut self, gate: &mut Gate, frame: &[i16], at: Instant) -> bool {
        let Some(limit) = self.changed else { return false };
        if at > limit && self.quiet_needed == 0 {
            self.changed = None;
            return false;
        }
        if gate.vad.voiced(frame, gate.voiced >= 2) {
            self.quiet_needed = END_FRAMES
        } else {
            self.quiet_needed = self.quiet_needed.saturating_sub(1)
        }
        true
    }
}

fn stream(
    decoder: &mut Giga,
    recv: &Frames,
    stop: &AtomicBool,
    epoch: &AtomicU64,
    wake: &AtomicBool,
    dictate: &AtomicBool,
    cutoff: Option<&Cutoff>,
    mut emit: impl FnMut(u64, String, Instant, Option<super::addressed::Focus>, bool),
) -> Result<(), String> {
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    let mut gate = Gate::new(wake.load(Ordering::SeqCst));
    let mut pulse=None::<Instant>;
    let remote = session_rdp();
    let mut muted = false;
    let mut switch = ModeSwitch::default();
    {
        let mut current = None;
        loop {
            if stop.load(Ordering::Acquire) {
                break;
            }
            let (generation, pcm) = match recv.recv_timeout(Duration::from_millis(20)) {
                Ok((_, Some((at, _)))) if cutoff.and_then(Cutoff::get).is_some_and(|end| at > *end) => break,
                Ok(item) => item,
                Err(mpsc::RecvTimeoutError::Timeout) if cutoff.and_then(Cutoff::get).is_some_and(|end| end.elapsed() >= Duration::from_millis(140)) => break,
                Err(mpsc::RecvTimeoutError::Timeout) => continue,
                Err(mpsc::RecvTimeoutError::Disconnected) => break,
            };
            if stop.load(Ordering::Acquire) {
                break;
            }
            if generation != epoch.load(Ordering::Acquire) {
                continue;
            }
            let Some((at, pcm)) = pcm else {
                // A single space signals microphone handoff; no recognized sentence
                // can consist solely of whitespace.
                emit(
                    generation,
                    " ".to_string(),
                    std::time::Instant::now(),
                    None,
                    gate.addressed,
                );
                continue;
            };
            #[cfg(feature = "desktop-lab")]
            super::lab::acoustic::frame(at, &pcm);
            #[cfg(feature = "desktop-lab")]
            if crate::ui::coach::active() { crate::ui::coach::frame(&pcm); }
            if current != Some(generation) {
                if current.is_some() {
                    gate = Gate::new(wake.load(Ordering::SeqCst));
                    switch = ModeSwitch::default();
                    decoder.reset();
                }
                if current.is_some() || generation != 0 {
                    emit(generation, String::new(), at, None, gate.addressed);
                }
                current = Some(generation);
            }
            let required = wake.load(Ordering::SeqCst);
            let hotkey = dictate.load(Ordering::Acquire);
            if required != gate.addressed || hotkey != decoder.dictation {
                decoder.dictation = hotkey;
                switch.change(gate.voiced > 0 || gate.wake.is_some(), Instant::now());
                // Reset only the utterance. Do not recycle the model or microphone.
                gate = Gate::new(required);
                decoder.reset();
            }
            // Drop actual speaker frames before recognition. No microphone
            // restart and no timer running from the start of synthesis.
            if super::feedback::suppress(at, remote, &pcm) {
                if !muted {
                    gate = Gate::new(required);
                    decoder.reset();
                    pulse = None;
                    muted = true;
                }
                continue;
            }
            muted = false;
            if switch.discard(&mut gate, &pcm, at) {
                continue;
            }
            gate.hotkey = hotkey;
            let Some((text, last_voice)) = gate.feed(decoder, &pcm, at)? else {
                if !gate.addressed
                    && pulse.is_none_or(|p|p.elapsed()>=Duration::from_millis(550)) && meaningful(decoder.partial()) {
                    crate::feedback::user_speaking();
                    PARTIAL.fetch_add(1,Ordering::Release);
                    pulse=Some(Instant::now());
                }
                continue;
            };
            pulse=None;
            if generation == epoch.load(Ordering::Acquire) && !stop.load(Ordering::Acquire) {
                if gate.addressed == wake.load(Ordering::SeqCst) {
                    emit(generation, text, last_voice, gate.onset, gate.addressed);
                }
            }
        }
        // Flush only the already-started phrase. Synthetic quiet drives the
        // usual decoder endpoint; no post-toggle speech enters recognition.
        if let Some(end) = cutoff.and_then(Cutoff::get)
            && let Some(generation) = current
        {
            let flush_frames = DICTATION_END.max(END_FRAMES) + DICTATION_EOU_TAIL.max(EOU_TAIL_FRAMES) + 2;
            for _ in 0..flush_frames {
                if gate.voiced < 2 || !can_flush(stop, epoch, generation) { break; }
                if let Some((text, last_voice)) = gate.feed(decoder, &[0; FRAME], *end)? {
                    if can_flush(stop, epoch, generation) {
                        emit(generation, text, last_voice, gate.onset, gate.addressed);
                    }
                    break;
                }
            }
            if can_flush(stop,epoch,generation) && let Some((text,last_voice))=gate.flush_prefix() {
                emit(generation,text,last_voice,gate.onset,gate.addressed);
            }
        }
        Ok(())
    }
}

fn can_flush(stop: &AtomicBool, epoch: &AtomicU64, generation: u64) -> bool {
    !stop.load(Ordering::Acquire) && epoch.load(Ordering::Acquire) == generation
}

#[test]
fn hotkey_finish_never_overrides_cancel_or_mic_handoff() {
    let epoch = AtomicU64::new(1);
    let stop = AtomicBool::new(false);
    assert!(can_flush(&stop, &epoch, 1));
    assert!(!can_flush(&stop, &epoch, 0));
    stop.store(true, Ordering::Release);
    assert!(!can_flush(&stop, &epoch, 1));
}

#[cfg(any(feature = "desktop-lab", test))]
fn wave(buf: &[u8]) -> Result<(u32, &[u8]), String> {
    const ERROR: &str = "Нужен WAV PCM 16 бит, один канал, 16–48 кГц.";
    if buf.len() < 12 || &buf[..4] != b"RIFF" || &buf[8..12] != b"WAVE" {
        return Err(ERROR.into());
    }
    let u32le = |s: &[u8]| u32::from_le_bytes(s[..4].try_into().unwrap());
    let mut rate = None;
    let mut body = buf
        .get(8..8 + u32le(&buf[4..]) as usize)
        .ok_or(ERROR)?
        .get(4..)
        .ok_or(ERROR)?;
    while body.len() >= 8 {
        let n = u32le(&body[4..]) as usize;
        let data = body.get(8..8 + n).ok_or(ERROR)?;
        match &body[..4] {
            b"fmt " if n >= 16 && data[..4] == [1, 0, 1, 0] && data[12..16] == [2, 0, 16, 0] => {
                let hz = u32le(&data[4..]);
                if (16_000..=48_000).contains(&hz) && hz % 50 == 0 {
                    rate = Some(hz);
                }
            }
            b"data" if n > 0 && n & 1 == 0 => return Ok((rate.ok_or(ERROR)?, data)),
            _ => {}
        }
        body = body.get(8 + n + n % 2..).ok_or(ERROR)?;
    }
    Err(ERROR.into())
}

#[cfg(feature = "desktop-lab")]
pub fn transcribe(pack: &Path, wav: &Path) -> Result<String, String> {
    let mut bytes = Vec::new();
    std::fs::File::open(wav)
        .map_err(|e| e.to_string())?
        .take(128 * 1024 * 1024)
        .read_to_end(&mut bytes)
        .map_err(|e| e.to_string())?;
    let (rate, raw) = wave(&bytes)?;
    let mut decoder = Giga::new(pack)?;
    let mut gate = Gate::new(false);
    let mut text = Vec::new();
    let size = rate as usize / 50;
    let mut frame = vec![0; size];
    for data in raw.chunks(size * 2) {
        frame.fill(0);
        for (sample, pair) in frame.iter_mut().zip(data.chunks_exact(2)) {
            *sample = i16::from_le_bytes([pair[0], pair[1]]);
        }
        if let Some((line, _)) = gate.feed(&mut decoder, &frame, Instant::now())? {
            text.push(line);
        }
    }
    frame.fill(0);
    for _ in 0..END_FRAMES {
        if let Some((line, _)) = gate.feed(&mut decoder, &frame, Instant::now())? {
            text.push(line);
        }
    }
    Ok(text.join("\n"))
}

/// Replay only explicit PCM files at capture cadence. No microphone or actions.
#[cfg(feature = "desktop-lab")]
pub fn benchmark(pack: &Path, paths: &[std::ffi::OsString]) -> Result<(), String> {
    replay_pcm(pack, paths, &AtomicBool::new(false), |_, _, _| Ok(()))
}

#[cfg(feature = "desktop-lab")]
pub(super) fn trial_audio(
    pack: &Path,
    paths: &[std::ffi::OsString],
    stop: &AtomicBool,
    dictate: bool,
    mut emit: impl FnMut(String, Instant, Option<Origin>),
) -> Result<(), String> {
    monitored_replay(pack, paths, stop, dictate, |index, text, end, origin| {
        println!("sample={}", index + 1);
        emit(text.to_owned(), end, origin);
        Ok(())
    })
}

#[cfg(any(feature = "desktop-lab", test))]
fn monitored_replay(
    pack: &Path,
    paths: &[std::ffi::OsString],
    stop: &AtomicBool,
    dictate: bool,
    accept: impl FnMut(usize, &str, Instant, Option<Origin>) -> Result<(), String>,
) -> Result<(), String> {
    let done = AtomicBool::new(false);
    thread::scope(|s| {
        s.spawn(|| capture::track_owners(&done));
        struct Finish<'a>(&'a AtomicBool);
        impl Drop for Finish<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release)
            }
        }
        let _finish = Finish(&done);
        playback(pack, paths, stop, true, dictate, accept)
    })
}
#[cfg(feature = "desktop-lab")]
pub fn replay_pcm(
    pack: &Path,
    paths: &[std::ffi::OsString],
    stop: &AtomicBool,
    mut accept: impl FnMut(usize, &str, Instant) -> Result<(), String>,
) -> Result<(), String> {
    replay_mode(pack, paths, stop, false, |file, text, end, _| accept(file, text, end))
}

#[cfg(feature = "desktop-lab")]
pub fn replay_mode(
    pack: &Path,
    paths: &[std::ffi::OsString],
    stop: &AtomicBool,
    addressed: bool,
    accept: impl FnMut(usize, &str, Instant, Option<Origin>) -> Result<(), String>,
) -> Result<(), String> {
    playback(pack, paths, stop, addressed, false, accept)
}

// A single explicit WAV, restricted to an empty, focused Chrome address bar
// in a caller-bound test process. Never synthesize Enter or read back an address.
#[cfg(feature = "desktop-lab")]
pub fn check_address(pack: &Path, clip: &std::ffi::OsString, expected: &str) -> Result<(), String> {
    use crate::{drive, duplex, lab, scene};
    use crate::platform::win::probe;
    const FAILED: &str = "Нужна пустая адресная строка в тестовом Chrome.";
    let pid = lab::bound_pid().filter(|p|*p>0).ok_or(FAILED)?;
    let window = scene::window();
    let birth = probe::start_time(pid).ok_or(FAILED)?;
    if !probe::image_path(pid).is_some_and(|s| s.to_ascii_lowercase().ends_with(r"\chrome.exe"))
        || expected.trim().is_empty() || expected.len()>256 || expected.chars().any(char::is_control) {
        return Err(FAILED.into());
    }
    let focused = || scene::window()==window && probe::pid_of(probe::hwnd(window))==pid
        && probe::start_time(pid)==Some(birth);
    let matches = |value: &str| focused() && duplex::address_matches(pid, window, value) && focused();
    let stop = Arc::new(AtomicBool::new(false));
    let mut engine = drive::Drive::new(stop.clone())?;
    engine.local_only = true;
    if !matches("") {return Err(FAILED.into());}
    let mut confirmed = false;
    let mut session = duplex::Session::default();
    let start = Instant::now();
    let outcome = replay_dictation(pack, std::slice::from_ref(clip), &stop, |_, text, end, origin| {
        let Some(duplex::Speech::Literal(line)) = duplex::dictated(text) else {return Err(FAILED.into());};
        if confirmed || line!=expected || !origin.as_ref().is_some_and(Origin::valid) || !matches("") {
            return Err(FAILED.into());
        }
        engine.origin = origin;
        session.dictate(&mut engine, &line, end, start)?;
        let tick = Instant::now();
        while focused() && tick.elapsed()<Duration::from_millis(450) {
            if matches(expected) {confirmed=true; break;}
            thread::sleep(Duration::from_millis(15));
        }
        println!("dictation_verified={confirmed} elapsed_ms={}", end.elapsed().as_millis());
        if !confirmed {return Err(FAILED.into());}
        Ok(())
    });
    session.cancel();
    outcome?;
    if !confirmed {return Err(FAILED.into());}
    Ok(())
}

#[cfg(any(feature = "desktop-lab", test))]
pub fn replay_dictation(
    pack: &Path,
    paths: &[std::ffi::OsString],
    stop: &AtomicBool,
    accept: impl FnMut(usize, &str, Instant, Option<Origin>) -> Result<(), String>,
) -> Result<(), String> {
    monitored_replay(pack, paths, stop, true, accept)
}

#[cfg(any(feature = "desktop-lab", test))]
fn playback(
    pack: &Path,
    paths: &[std::ffi::OsString],
    stop: &AtomicBool,
    addressed: bool,
    dictate: bool,
    mut accept: impl FnMut(usize, &str, Instant, Option<Origin>) -> Result<(), String>,
) -> Result<(), String> {
    if paths.is_empty() {
        return Err("Укажите хотя бы один WAV.".into());
    }
    // Reuse the Live owner's model. Wait for dispatch to finish before
    // replaying the next independent clip. No audio capture or cloud path.
    let (events, rx) = mpsc::channel();
    let (ack, acks) = mpsc::channel();
    let epoch = Arc::new(AtomicU64::new(0));
    let cancel = Arc::new(AtomicBool::new(false));
    struct Cancel(Arc<AtomicBool>);
    impl Drop for Cancel {
        fn drop(&mut self) {
            self.0.store(true, Ordering::Release)
        }
    }
    let _guard = Cancel(cancel.clone());
    submit(Request {
        pack: pack.to_owned(),
        job: Job::Listen(Listening {
            mic: None,
            dictate: Arc::new(AtomicBool::new(dictate)),
            wake: Arc::new(AtomicBool::new(addressed)),
            cutoff: None,
            cancel,
            epoch: epoch.clone(),
            events,
            playback: Some((paths.to_vec(), acks)),
        }),
    })?;
    loop {
        if stop.load(Ordering::Acquire) {
            return Err("Остановлено".into());
        }
        match rx.recv_timeout(Duration::from_millis(20)) {
            Ok(Ok((file, text, end, focus, _, _))) => {
                let origin = focus.map(|focus| Origin {
                    hotkey: dictate,
                    delivery: None,
                    focus,
                    generation: 0,
                    epoch: epoch.clone(),
                });
                accept(file as usize, &text, end, origin)?;
                ack.send(()).map_err(|_| NO_WORKER)?;
            }
            Ok(Err(e)) => return Err(e),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(mpsc::RecvTimeoutError::Disconnected) => return Ok(()),
        }
    }
}
#[cfg(any(feature = "desktop-lab", test))]
fn play_frames(
    decoder: &mut Giga,
    paths: &[std::ffi::OsString],
    stop: &AtomicBool,
    addressed: bool,
    dictate: bool,
    mut accept: impl FnMut(usize, &str, Instant, Option<super::addressed::Focus>) -> Result<(), String>,
) -> Result<(), String> {
    use serde_json::json;
    for (file, path) in paths.iter().enumerate() {
        let mut bytes = Vec::new();
        std::fs::File::open(Path::new(path))
            .map_err(|e| e.to_string())?
            .take(128 * 1024 * 1024)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        let (rate, raw) = wave(&bytes)?;
        if rate != RATE {
            return Err("Для замера нужен WAV PCM 24 кГц, моно, 16 бит.".into());
        }
        decoder.reset();
        let mut gate = Gate::new(addressed);
        gate.hotkey = dictate;
        let mut count = 0usize;
        let start = Instant::now();
        let frames = raw
            .chunks(FRAME * 2)
            .chain(std::iter::repeat_n(&[][..], (DICTATION_END.max(END_FRAMES) + DICTATION_EOU_TAIL.max(EOU_TAIL_FRAMES) + 2) as usize));
        for (index, data) in frames.enumerate() {
            if stop.load(Ordering::Acquire) {
                return Err("Остановлено".into());
            }
            let mut frame = [0i16; FRAME];
            for (sample, pair) in frame.iter_mut().zip(data.chunks_exact(2)) {
                *sample = i16::from_le_bytes([pair[0], pair[1]]);
            }
            // Anchor to a fixed clock so a slow decode cannot hide queue delay.
            let at = start + Duration::from_millis((index as u64 + 1) * 20);
            if let Some(wait) = at.checked_duration_since(Instant::now()) {
                thread::sleep(wait);
            }
            if let Some((text, end)) = gate.feed(decoder, &frame, at)? {
                let elapsed_ms = end.elapsed().as_millis();
                if dictate && let Some(control) = crate::addressed::control(&text) {
                    println!("mode_control={control:?}");
                }
                accept(file, &text, end, gate.onset)?;
                count += 1;
                println!(
                    "{}",
                    json!({
                        "file": file + 1, "segment": count, "text": text, "elapsed_ms": elapsed_ms
                    })
                );
            }
        }
        if let Some((text,end))=gate.flush_prefix() {
            accept(file,&text,end,gate.onset)?;
            count+=1;
        }
        if count == 0 {
            println!(
                "{}",
                json!({"file": file + 1, "segment": 0, "text": "", "elapsed_ms": null})
            );
        }
    }
    Ok(())
}

pub(crate) type LiveAudio = (u64, Option<(Instant, [i16; FRAME])>);
// Explicit local check. No transcription, network or retained audio.
#[cfg(feature = "desktop-lab")]
pub(super) fn check_stream()->Result<(),String> {
    let stop=AtomicBool::new(false);
    let quit=AtomicBool::new(false);
    let epoch=AtomicU64::new(0);
    let (tx,rx)=mpsc::sync_channel(16);
    thread::scope(|s| {
        let worker=s.spawn(||capture::run(&stop,&quit,&epoch,tx));
        let start=Instant::now();
        let mut frames=0;
        let mut signal=0;
        while start.elapsed()<Duration::from_secs(3) {
            match rx.recv_timeout(Duration::from_millis(60)) {
                Ok((_,Some((_,samples))))=>{
                    frames+=1;
                    if samples.iter().any(|x|x.unsigned_abs()>256) { signal+=1; }
                }
                Err(mpsc::RecvTimeoutError::Disconnected)=>break,
                _=>()
            }
        }
        quit.store(true,Ordering::Release);
        drop(rx);
        let result=worker.join().map_err(|_|"Сбой потока")?;
        println!("rdp={} frames={frames} signal_frames={signal} ms={}",session_rdp(),start.elapsed().as_millis());
        result?;
        if frames==0 {return Err("Нет кадров микрофона".into())}
        Ok(())
    })
}

pub(crate) fn live_audio(
    stop: &AtomicBool,
    quit: &AtomicBool,
    epoch: &AtomicU64,
    tx: mpsc::SyncSender<LiveAudio>,
) -> Result<(), String> {
    #[cfg(feature = "desktop-lab")]
    if let Some(path) = crate::lab::LIVE_WAV.get() {
        let data = std::fs::read(path).map_err(|_| "Нет тестового WAV")?;
        let (rate, pcm) = wave(&data)?;
        if rate != RATE || pcm.len() > RATE as usize * 2 * 90 {
            return Err("Нужен тестовый WAV 24 кГц до 90 с.".into());
        }
        let start = Instant::now();
        for (i, chunk) in pcm.chunks_exact(FRAME * 2).enumerate() {
            if stop.load(Ordering::Acquire) || quit.load(Ordering::Acquire) {
                return Ok(());
            }
            let frame = std::array::from_fn(|n| i16::from_le_bytes([chunk[n * 2], chunk[n * 2 + 1]]));
            if tx
                .send((epoch.load(Ordering::Acquire), Some((Instant::now(), frame))))
                .is_err()
            {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(20 * (i + 1) as u64).saturating_sub(start.elapsed()));
        }
        return Ok(());
    }
    capture::run(stop, quit, epoch, tx)
}

// Explicit offline fixtures only. Never called by microphone capture.
#[cfg(feature = "desktop-lab")]
pub fn compare_asr(pack:&Path,paths:&[std::ffi::OsString])->Result<(),String>{
    for (name,mode) in [("raw_ctc",0),("e2e",1),("rnnt",2)] {
        if mode==2&&!pack.join("dictation").is_dir(){continue;}
        if mode==1&&!pack.join("network/e2e.f32").is_file(){continue;}
        let mut g=Giga::profile(pack,mode==2)?;
        g.dictation=mode!=0;
        for (i,path) in paths.iter().enumerate(){
            let mut bytes=Vec::new();
            std::fs::File::open(path).map_err(|_|"WAV")?.take(128*1024*1024).read_to_end(&mut bytes).map_err(|_|"WAV")?;
            let (rate,raw)=wave(&bytes)?;
            for previous in [true,false]{
            if previous && mode==2 { continue; }
            let t=Instant::now();
            let mut block=vec![0i16;rate as usize/50];
            for data in raw.chunks(block.len()*2){
                block.fill(0);
                for (dst,b) in block.iter_mut().zip(data.chunks_exact(2)){*dst=i16::from_le_bytes([b[0],b[1]]);}
                g.accept(&resample(&block))?;
            }
            let text=if previous{g.reference_tail()?}else{g.finish()?};
            println!("{}",serde_json::json!({"head":name,"previous_tail":previous,"sample":i+1,"text":text,"ms":t.elapsed().as_millis()}));
            }
        }
    }
    Ok(())
}

#[test]
fn dictation_joins_only_isolated_stop_at_same_focus(){
    let mut gate=Gate::new(true);
    gate.onset=Some((5,12));
    let now=Instant::now();
    assert!(gate.dictate_segment("Стоп.".into(),now).is_none());
    let (joined,_)=gate.dictate_segment("Диктовка.".into(),now+Duration::from_millis(800)).unwrap();
    assert_eq!(crate::addressed::control(&joined),Some(crate::addressed::Control::Stop));
    assert!(gate.dictate_segment("стоп".into(),now).is_none());
    assert_eq!(gate.flush_prefix().unwrap().0,"стоп");
    assert!(gate.dictate_segment("стоп".into(),now).is_none());
    gate.onset=Some((6,12));
    assert_eq!(gate.dictate_segment("другой текст".into(),now).unwrap().0,"другой текст");
}
