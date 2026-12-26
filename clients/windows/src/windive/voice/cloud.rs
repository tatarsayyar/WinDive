//! Optional cloud live STT via Google `gemini-3.5-transcribe-live` (4-key DPAPI pool).
//! Always falls back silently to local GigaAM when offline, unconfigured, or slow.
use crate::{
    brain::{key_pool, socket::Socket},
    settings::{self, routes::{REST, Slot, WS}},
};
use data_encoding::BASE64;
use serde_json::{Value, json};
use std::{
    sync::{atomic::{AtomicBool, Ordering}, mpsc},
    time::{Duration, Instant},
};

const MODELS: &[&str] = &["gemini-3.5-transcribe-live", "gemini-transcribe-live-1"];

pub(crate) fn configured() -> bool {
    let g = settings::for_endpoint(settings::GOOGLE);
    !key_pool::split_keys(&g.key).is_empty()
}

/// Transcribe a completed 16 kHz mono i16 Russian/multilingual utterance using
/// Google's dedicated live transcription WebSocket with automatic 4-key rotation.
pub(crate) fn transcribe_pcm16(pcm16: &[i16], stop: &AtomicBool, budget: Duration) -> Result<String, String> {
    if pcm16.len() < 1600 || stop.load(Ordering::Acquire) {
        return Err("short_or_stopped".into());
    }
    let g = settings::for_endpoint(settings::GOOGLE);
    let keys = key_pool::split_keys(&g.key);
    if keys.is_empty() {
        return Err("no_google_key".into());
    }
    let deadline = Instant::now() + budget;
    let lang_code = match settings::load().lang.unwrap_or_else(crate::i18n::ui) {
        crate::i18n::Lang::Ru => "ru-RU",
        crate::i18n::Lang::En => "en-US",
        crate::i18n::Lang::De => "de-DE",
        crate::i18n::Lang::Fr => "fr-FR",
        crate::i18n::Lang::Es => "es-ES",
        _ => "ru-RU",
    };
    let mut last_err = String::from("cloud_stt_unavailable");
    for &model in MODELS {
        for key in &keys {
            if stop.load(Ordering::Acquire) || Instant::now() >= deadline {
                return Err(last_err);
            }
            if !key_pool::available(REST, key, model) {
                continue;
            }
            let slot = Slot {
                protocol: "google-live".into(),
                url: WS.into(),
                key: key.clone(),
                model: model.into(),
            };
            match run_once(&slot, pcm16, lang_code, stop, deadline) {
                Ok(text) if !text.trim().is_empty() => {
                    key_pool::record(REST, key, model, None);
                    return Ok(text.trim().to_owned());
                }
                Ok(_) => {
                    last_err = "cloud_stt_empty".into();
                }
                Err(e) => {
                    key_pool::record(REST, key, model, Some(&e));
                    last_err = e;
                }
            }
        }
    }
    Err(last_err)
}

fn run_once(slot: &Slot, pcm16: &[i16], lang_code: &str, stop: &AtomicBool, deadline: Instant) -> Result<String, String> {
    let socket = Socket::connect(slot)?;
    socket.send(json!({
        "setup": {
            "model": format!("models/{}", slot.model),
            "generationConfig": { "responseModalities": ["TEXT"] },
            "inputAudioTranscription": { "languageCodes": [lang_code] }
        }
    }))?;
    while !stop.load(Ordering::Acquire) && Instant::now() < deadline {
        match socket.recv(Duration::from_millis(35)) {
            Ok(Ok(msg)) => {
                if let Some(err) = extract_error(&msg) {
                    return Err(err);
                }
                if msg.get("setupComplete").is_some() {
                    break;
                }
            }
            Ok(Err(e)) => return Err(e),
            Err(mpsc::RecvTimeoutError::Timeout) => continue,
            Err(_) => return Err("ws_closed".into()),
        }
    }
    if Instant::now() >= deadline || stop.load(Ordering::Acquire) {
        return Err("setup_timeout".into());
    }
    // Stream 16 kHz mono PCM in 3200-sample (200 ms) chunks, then signal audioStreamEnd.
    for chunk in pcm16.chunks(3200) {
        if stop.load(Ordering::Acquire) || Instant::now() >= deadline {
            return Err("timeout".into());
        }
        let raw: Vec<u8> = chunk.iter().flat_map(|n| n.to_le_bytes()).collect();
        let data = BASE64.encode(&raw);
        socket.send(json!({
            "realtimeInput": {
                "audio": { "data": data, "mimeType": "audio/pcm;rate=16000" }
            }
        }))?;
    }
    socket.send(json!({ "realtimeInput": { "audioStreamEnd": true } }))?;

    let mut input_text = String::new();
    let mut model_text = String::new();
    let mut last_delta = Instant::now();
    while !stop.load(Ordering::Acquire) && Instant::now() < deadline {
        match socket.recv(Duration::from_millis(35)) {
            Ok(Ok(msg)) => {
                if let Some(err) = extract_error(&msg) {
                    return Err(err);
                }
                let content = &msg["serverContent"];
                if let Some(t) = content["inputTranscription"]["text"].as_str() {
                    input_text.push_str(t);
                    last_delta = Instant::now();
                }
                for part in content["modelTurn"]["parts"].as_array().into_iter().flatten() {
                    if let Some(t) = part["text"].as_str() {
                        model_text.push_str(t);
                        last_delta = Instant::now();
                    }
                }
                if content["turnComplete"] == true || content["inputTranscription"]["finished"] == true {
                    break;
                }
            }
            Ok(Err(e)) => return Err(e),
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if (!input_text.is_empty() || !model_text.is_empty())
                    && last_delta.elapsed() >= Duration::from_millis(280)
                {
                    break;
                }
            }
            Err(_) => break,
        }
    }
    let out = if !input_text.trim().is_empty() { input_text } else { model_text };
    Ok(out.split_whitespace().collect::<Vec<_>>().join(" "))
}

fn extract_error(msg: &Value) -> Option<String> {
    let e = msg.get("error").filter(|v| !v.is_null())?;
    let code = e["code"].as_u64().unwrap_or_default();
    let status = e["status"].as_str().unwrap_or("error");
    Some(format!("HTTP {code} {status}"))
}
