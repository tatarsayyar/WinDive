//! A single Live session. Only final verbatim segments reach the input controller.
use super::*;
use crate::{
    brain::{key_pool, socket::Socket},
    settings::{
        self,
        routes::{Slot, WS},
    },
};
use data_encoding::BASE64;
use serde_json::json;
const MODEL: &str = "gemini-transcribe-live-1";
const LOST: &str = "Связь с Google прервалась. Проверьте последний фрагмент.";
fn open() -> Result<Socket, String> {
    let keys = keys()?;
    let mut denied = false;
    for key in keys {
        if !key_pool::available(WS, &key, MODEL) {
            continue;
        }
        let result = connect(key.clone());
        key_pool::record(WS, &key, MODEL, result.as_ref().err().map(String::as_str));
        match result {
            Err(e) if e.contains("401") || e.contains("403") => denied = true,
            Err(e) if key_pool::is_quota_error(&e) => {
                return Err("Лимит речи Google. Проверьте квоту в AI Studio.".into());
            }
            other => return other,
        }
    }
    Err(if denied {
        "Google отклонил ключ. Проверьте доступ в AI Studio."
    } else {
        "Для речи нужен доступный ключ Google API."
    }
    .into())
}
fn keys() -> Result<Vec<String>, String> {
    if settings::ui_route() == 4 {
        return Err("Включён офлайн-режим.".into());
    }
    #[cfg(feature = "desktop-lab")]
    let fixture = std::env::args_os().nth(1).is_some_and(|a| a == "--test-google-wav");
    #[cfg(feature = "desktop-lab")]
    if fixture {
        static KEY: OnceLock<String> = OnceLock::new();
        let k = KEY.get_or_init(|| {
            let mut s = String::new();
            let _ = std::io::stdin().read_line(&mut s);
            s
        });
        return Ok(key_pool::split_keys(k));
    }
    settings::require_speech()?;
    Ok(key_pool::split_keys(&settings::for_endpoint(settings::GOOGLE).key))
}
fn connect(key: String) -> Result<Socket, String> {
    let ws = Socket::connect(&Slot {
        key,
        protocol: "google-live".into(),
        url: WS.into(),
        model: MODEL.into(),
    })?;
    ws.send(json!({"setup":{"model":format!("models/{MODEL}"),"generationConfig":{"responseModalities":["TEXT"]},"inputAudioTranscription":{"languageCodes":["ru-RU"]}}}))?;
    let reply = ws.recv(Duration::from_secs(6)).map_err(|_| LOST)??;
    if !reply["setupComplete"].is_object() {
        return Err(LOST.into());
    }
    Ok(ws)
}
fn audio(ws: &Socket, packet: &mut Vec<u8>) -> Result<(), String> {
    if !packet.is_empty() {
        ws.send(json!({"realtimeInput":{"audio":{"mimeType":"audio/pcm;rate=16000","data":BASE64.encode(packet)}}}))?;
        packet.clear();
    }
    Ok(())
}

pub(super) fn stream(
    l: &Listening,
    rx: &Frames,
    mut emit: impl FnMut(u64, String, Instant, Option<crate::addressed::Focus>, bool),
) -> Result<(), String> {
    let start = Instant::now();
    let mut ws = open()?;
    let mut opened = Instant::now();
    let generation = l.epoch.load(Ordering::Acquire);
    crate::health(format_args!("google_asr_open_ms={}", start.elapsed().as_millis()));
    let remote = session_rdp();
    let mode = || (l.dictate.load(Ordering::Acquire), l.wake.load(Ordering::Acquire));
    let (mut dictate, mut addressed) = mode();
    let mut gate = Gate::new(addressed);
    gate.hotkey = dictate;
    let mut packet = Vec::with_capacity(1280);
    let mut flushing = None::<Instant>;
    let mut pending = false;
    let mut last = Instant::now();
    let mut prompted = false;
    let mut tail = 0u32;
    let mut peak = 0f32;
    let mut ending = false;
    let mut final_text = String::new();
    let mut renew = false;
    let mut recovered = false;
    let mut quiet = 0u32;
    // Recover very low digital levels before both endpoint detection and
    // transmission. A loud frame reduces gain immediately, even mid-word.
    let mut envelope = 0.0_f32;
    loop {
        if l.cancel.load(Ordering::Acquire) {
            return Ok(());
        }
        if l.epoch.load(Ordering::Acquire) != generation {
            return Err(LOST.into());
        }
        if mode() != (dictate, addressed) {
            // Old packets may still produce text. Drop that stream before arming a new mode.
            if flushing.is_some() {
                return Ok(());
            }
            (dictate, addressed) = mode();
            gate = Gate::new(addressed);
            gate.hotkey = dictate;
            tail = 0;
            peak = 0.;
            envelope = 0.;
            packet.clear();
            final_text.clear();
            quiet = 0;
            renew = false;
            pending = false;
            prompted = false;
            drop(ws);
            ws = open()?;
            opened = Instant::now();
        }
        loop {
            let v = match ws.recv(Duration::ZERO) {
                Ok(Ok(v)) => v,
                Err(mpsc::RecvTimeoutError::Timeout) => break,
                Ok(Err(e)) if key_pool::is_quota_error(&e) => {
                    return Err("Лимит речи Google. Проверьте квоту в AI Studio.".into());
                }
                _ if !recovered && !pending && final_text.is_empty() && gate.voiced == 0 && flushing.is_none() => {
                    renew = true;
                    recovered = true;
                    break;
                }
                _ => return Err(LOST.into()),
            };
            if v.get("goAway").is_some() {
                renew = true;
            }
            if v.get("error").is_some() {
                return Err(LOST.into());
            }
            let c = &v["serverContent"];
            if c["interimInputTranscription"]["text"].as_str().is_some_and(meaningful) {
                if !pending {
                    crate::feedback::user_speaking();
                }
                pending = true;
                PARTIAL.fetch_add(1, Ordering::Release);
            }
            if let Some(t) = c["inputTranscription"]["text"]
                .as_str()
                .map(str::trim)
                .filter(|s| !s.is_empty())
            {
                if !can_flush(&l.cancel, &l.epoch, generation) || mode() != (dictate, addressed) {
                    return Ok(());
                }
                if !final_text.is_empty() && !t.starts_with(['.', ',', '!', '?', ':', ';']) {
                    final_text.push(' ')
                }
                if final_text.len() + t.len() > 32768 {
                    return Err("Слишком длинная фраза.".into());
                }
                final_text.push_str(t);
                pending = false;
                last = Instant::now();
            }
        }
        // Provider finals are pieces, not permission to type. Keep them together
        // across short breaths and let only a settled utterance reach dispatch.
        let unfinished = dictate && !final_text.ends_with(['.', '!', '?', '…']);
        let pause = if unfinished { 52 } else { END_FRAMES };
        let settled = quiet >= pause || (flushing.is_some() && last.elapsed() >= Duration::from_millis(120));
        if !final_text.is_empty()
            && !pending
            && (settled || gate.voiced == 0 && last.elapsed() >= Duration::from_millis(if unfinished { 1040 } else { 600 }))
        {
            if mode() != (dictate, addressed) || !can_flush(&l.cancel, &l.epoch, generation) {
                return Ok(());
            }
            let end = gate.last_voice.take().unwrap_or(last);
            let text = std::mem::take(&mut final_text);
            let reply = if dictate {
                gate.dictate_segment(text, end)
            } else {
                gate.recognized(text, end, true, false, false)
            };
            if let Some((text, at)) = reply {
                emit(generation, text, at, gate.onset, addressed)
            }
            gate.onset = None;
            gate.voiced = 0;
            prompted = false;
            recovered = false;
        }
        // Live transcription has a ten-minute connection ceiling. Hand off
        // in a quiet gap. Queued PCM is sent only once to the successor.
        if opened.elapsed() >= Duration::from_secs(510) && quiet >= 24 && packet.is_empty() {
            renew = true
        }
        if renew && gate.voiced == 0 && !pending && final_text.is_empty() && flushing.is_none() {
            drop(ws);
            ws = open()?;
            #[cfg(feature = "desktop-lab")]
            if l.mic.is_none() {
                println!("renew_ms={}", start.elapsed().as_millis());
            }
            opened = Instant::now();
            renew = false;
        }
        if gate
            .pending_stop
            .as_ref()
            .is_some_and(|(_, end, _)| end.elapsed() > Duration::from_millis(1350))
            && let Some((t, at)) = gate.flush_prefix()
        {
            emit(generation, t, at, gate.onset, addressed)
        }
        if let Some(flush) = flushing {
            if flush.elapsed() >= Duration::from_millis(2400) {
                return Err(LOST.into());
            }
            if !pending
                && final_text.is_empty()
                && gate.voiced < 2
                && flush.elapsed() >= Duration::from_millis(450)
                && last.elapsed() > Duration::from_millis(180)
            {
                if let Some((t, at)) = gate.flush_prefix() {
                    emit(generation, t, at, gate.onset, addressed)
                }
                return Ok(());
            }
            thread::sleep(Duration::from_millis(8));
            continue;
        }
        let cut = l.cutoff.as_ref().and_then(|c| c.get());
        match rx.recv_timeout(Duration::from_millis(12)) {
            Ok((g, Some((at, mut pcm)))) if cut.is_none_or(|t| at <= *t) => {
                if g != generation || l.cancel.load(Ordering::Acquire) {
                    return Ok(());
                }
                let muted = crate::feedback::suppress(at, remote, &pcm);
                if gate.voiced < 2 && gate.wake.is_some_and(|w| w.expired(at)) {
                    gate.wake = None;
                }
                let raw = rms(&pcm);
                envelope = raw.max(envelope * 0.94);
                if !muted && raw > 0. && envelope < 180. && gate.vad.noise < 18. {
                    let max = pcm.iter().map(|x| x.unsigned_abs()).max().unwrap_or(0);
                    let gain = (180. / envelope).min(8.).min(32000. / f32::from(max));
                    if gain > 1. {
                        for sample in &mut pcm {
                            *sample = (f32::from(*sample) * gain) as i16;
                        }
                    }
                }
                let speaking = !muted && gate.vad.voiced(&pcm, gate.voiced > 1);
                quiet = if speaking { 0 } else { quiet.saturating_add(1) };
                if speaking {
                    if gate.onset.is_none() {
                        gate.onset = Some(speech_focus(dictate))
                    }
                    gate.voiced = gate.voiced.saturating_add(1);
                    gate.last_voice = Some(at);
                    prompted = false;
                }
                // Noise estimation can rise during continuous speech. A falling
                // detector alone is not evidence of a pause. Require a quiet tail too.
                let level = rms(&pcm);
                if gate.voiced == 0 {
                    tail = 0;
                    peak = 0.;
                }
                peak = peak.max(level);
                tail = if !muted && level < (peak * 0.025).clamp(4., 55.) {
                    tail.saturating_add(1)
                } else {
                    0
                };
                let block = if muted { [0; 320] } else { resample(&pcm) };
                packet.extend(block.into_iter().flat_map(i16::to_le_bytes));
                if packet.len() >= 1280 {
                    audio(&ws, &mut packet)?;
                }
                // Google Hybrid VAD: preserve server onset and only accelerate an
                // established phrase. Never insert interim text or replay audio.
                if dictate
                    && tail >= 13
                    && !prompted
                    && gate.voiced >= 6
                    && gate
                        .last_voice
                        .is_some_and(|end| at.saturating_duration_since(end) >= Duration::from_millis(280))
                {
                    audio(&ws, &mut packet)?;
                    ws.send(json!({"realtimeInput":{"audioStreamEnd":true}}))?;
                    prompted = true;
                }
            }
            Ok((_, None)) => return Err(LOST.into()),
            Err(mpsc::RecvTimeoutError::Timeout) if cut.is_none_or(|t| t.elapsed() < Duration::from_millis(140)) => {
                continue;
            }
            _ => ending = true,
        }
        if ending {
            audio(&ws, &mut packet)?;
            if !prompted {
                ws.send(json!({"realtimeInput":{"audioStreamEnd":true}}))?;
            }
            flushing = Some(Instant::now());
        }
    }
}
#[cfg(feature = "desktop-lab")]
pub(crate) fn bench(paths: &[std::ffi::OsString]) -> Result<(), String> {
    let (tx, frames) = mpsc::sync_channel(1000);
    let (events, _) = mpsc::channel();
    let l = Listening {
        mic: None,
        cutoff: None,
        dictate: Arc::new(true.into()),
        wake: Arc::new(false.into()),
        cancel: Arc::new(false.into()),
        events,
        epoch: Arc::new(0.into()),
        playback: None,
    };
    let files = paths.to_vec();
    let number = Arc::new(AtomicU64::new(0));
    let id = number.clone();
    let begin = Instant::now();
    let input = thread::spawn(move || -> Result<(), String> {
        for (i, file) in files.iter().enumerate() {
            let data = std::fs::read(file).map_err(|_| "wav")?;
            let (rate, raw) = wave(&data)?;
            if rate != RATE {
                return Err("rate".into());
            }
            id.store(i as u64 + 1, Ordering::Release);
            let start = Instant::now();
            let pad = if i + 1 == files.len() { 0 } else { 75 };
            for (j, row) in raw
                .chunks(2 * FRAME)
                .chain(std::iter::repeat_n(&[][..], pad))
                .enumerate()
            {
                let mut pcm = [0; FRAME];
                for (v, x) in pcm.iter_mut().zip(row.chunks_exact(2)) {
                    *v = i16::from_le_bytes([x[0], x[1]]);
                }
                let at = start + Duration::from_millis((j + 1) as u64 * 20);
                thread::sleep(at.saturating_duration_since(Instant::now()));
                tx.send((0, Some((at, pcm)))).map_err(|_| "capture")?;
            }
        }
        Ok(())
    });
    let r = stream(&l, &frames, |_, text, at, _, _| {
        println!(
            "{}",
            json!({"file":number.load(Ordering::Acquire),"text":text,"elapsed_ms":at.elapsed().as_millis(),"at":begin.elapsed().as_millis()})
        )
    });
    drop(frames);
    let sent = input.join().map_err(|_| "input")?;
    r.and(sent)
}
