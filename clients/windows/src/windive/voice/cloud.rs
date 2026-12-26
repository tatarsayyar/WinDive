//! Optional cloud STT refinement via Google `gemini-3.5-transcribe` (4-key DPAPI pool).
//! Sends a single HTTPS WAV request (zero WebSocket idle timeout) and always falls back
//! silently to local GigaAM when offline, unconfigured, or slow.
use crate::{
    brain::{google, key_pool},
    settings::{self, routes::REST},
};
use data_encoding::BASE64;
use std::{
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

const MODELS: &[&str] = &["gemini-3.5-transcribe", "gemini-3.5-flash-lite"];

pub(crate) fn configured() -> bool {
    let g = settings::for_endpoint(settings::GOOGLE);
    !key_pool::split_keys(&g.key).is_empty()
}

fn encode_wav_16k(pcm16: &[i16]) -> String {
    let data_bytes = (pcm16.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36u32 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes()); // PCM fmt chunk size
    wav.extend_from_slice(&1u16.to_le_bytes()); // PCM format
    wav.extend_from_slice(&1u16.to_le_bytes()); // mono
    wav.extend_from_slice(&16_000u32.to_le_bytes()); // 16 kHz
    wav.extend_from_slice(&32_000u32.to_le_bytes()); // byte rate
    wav.extend_from_slice(&2u16.to_le_bytes()); // block align
    wav.extend_from_slice(&16u16.to_le_bytes()); // bits per sample
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for &s in pcm16 {
        wav.extend_from_slice(&s.to_le_bytes());
    }
    BASE64.encode(&wav)
}

/// Transcribe a completed 16 kHz mono i16 utterance via Google REST `gemini-3.5-transcribe`
/// with automatic 4-key rotation and model-wide 5xx failover.
pub(crate) fn transcribe_pcm16(pcm16: &[i16], stop: &AtomicBool, budget: Duration) -> Result<String, String> {
    if pcm16.len() < 1600 || stop.load(Ordering::Acquire) {
        return Err("short_or_stopped".into());
    }
    let g = settings::for_endpoint(settings::GOOGLE);
    let keys = key_pool::split_keys(&g.key);
    if keys.is_empty() {
        return Err("no_google_key".into());
    }
    let wav_b64 = encode_wav_16k(pcm16);
    let deadline = Instant::now() + budget;
    let mut last_err = String::from("cloud_stt_unavailable");
    for &model in MODELS {
        for key in &keys {
            if stop.load(Ordering::Acquire) || Instant::now() >= deadline {
                return Err(last_err);
            }
            if !key_pool::available(REST, key, model) {
                continue;
            }
            match google::transcribe_wav(key, model, &wav_b64, stop) {
                Ok(text) if !text.is_empty() => {
                    key_pool::record(REST, key, model, None);
                    return Ok(text);
                }
                Ok(_) => last_err = "cloud_stt_empty".into(),
                Err(e) => {
                    key_pool::record(REST, key, model, Some(&e));
                    let model_wide = e.contains("HTTP 5") || e.contains("WinHTTP") || e.starts_with("Истекло время");
                    last_err = e;
                    if model_wide {
                        break;
                    }
                }
            }
        }
    }
    Err(last_err)
}
