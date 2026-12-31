//! Explicit, local-only acceptance tests (`--lab-richedit-test`, `--lab-voice-wav`, `--check-dictation`).
pub(crate) mod richedit;
use crate::platform::win::probe;
use std::{path::Path, process::{Child, Command}, sync::{Arc, atomic::AtomicBool}, thread, time::{Duration, Instant}};
use windows::{Win32::{Foundation::{HWND, LPARAM, WPARAM}, UI::WindowsAndMessaging::*}, core::{PCWSTR, w}};

fn window(child: &Child) -> Option<HWND> {
    probe::raw_windows().into_iter().find(|item| item.pid == child.id() && unsafe { IsWindowVisible(probe::hwnd(item.hwnd)).as_bool() }).map(|w| probe::hwnd(w.hwnd))
}

pub(crate) fn spawn(name: &str) -> Result<(Child, HWND), String> {
    let child = Command::new(std::path::PathBuf::from(std::env::var_os("SystemRoot").ok_or("SystemRoot")?).join("System32").join(name))
        .stdin(std::process::Stdio::null()).stdout(std::process::Stdio::null()).stderr(std::process::Stdio::null()).spawn().map_err(|_| "launch")?;
    for _ in 0..150 {
        if let Some(h) = window(&child) { return Ok((child, h)); }
        thread::sleep(Duration::from_millis(20));
    }
    Err("Нет отдельного тестового окна".into())
}

pub(crate) fn message(h: HWND, id: u32, w: usize, l: isize) -> usize {
    let mut value = 0;
    let ok = unsafe { SendMessageTimeoutW(h, id, WPARAM(w), LPARAM(l), SMTO_ABORTIFHUNG | SMTO_BLOCK, 75, Some(&mut value)) };
    if ok.0 == 0 { usize::MAX } else { value }
}

pub(crate) fn field(h: HWND) -> String {
    let mut buf = [0u16; 1024];
    let n = message(h, WM_GETTEXT, buf.len(), buf.as_mut_ptr() as isize);
    if n == usize::MAX { return String::from("[unavailable]"); }
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}

pub(crate) fn wait(mut ok: impl FnMut() -> bool) -> bool {
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(1300) {
        if ok() { return true; }
        thread::sleep(Duration::from_millis(5));
    }
    false
}

pub fn dictate(clip: &std::ffi::OsString, expected: &str) -> Result<(), String> {
    use super::{duplex, voice};
    if !Path::new(clip).is_file() {
        return Err("Нужен тестовый WAV.".into());
    }
    if expected.trim().is_empty() || expected.len() > 256 || expected.chars().any(char::is_control) {
        return Err("Укажите короткую тестовую фразу.".into());
    }
    let stop = Arc::new(AtomicBool::new(false));
    let mut engine = super::drive::Drive::new(stop.clone())?;
    engine.local_only = true;
    let (note, window) = spawn("notepad.exe")?;
    let edit = unsafe { FindWindowExW(Some(window), None, w!("Edit"), PCWSTR::null()) }
        .map_err(|_| "Нет отдельного классического Блокнота")?;
    let owned = || probe::pid_of(window) == note.id() && probe::pid_of(edit) == note.id();
    let focused = || {
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        owned() && unsafe {
            GetForegroundWindow() == window && GetGUIThreadInfo(0, &mut gui).is_ok() && gui.hwndFocus == edit
        }
    };
    if !owned() || !field(edit).is_empty() {
        return Err("Пустое поле не найдено.".into());
    }
    crate::platform::win::input::activate_window(window);
    if !wait(focused) {
        return Err("Проверьте фокус в Блокноте.".into());
    }
    let mut confirmed = false;
    let mut session = duplex::Session::default();
    let start = Instant::now();
    let result = voice::replay_dictation(std::slice::from_ref(clip), &stop, |_, text, end, origin| {
        let Some(duplex::Speech::Literal(line)) = duplex::dictated(text) else {
            return Err("Ожидалась фраза для диктовки.".into());
        };
        if confirmed { return Err("Повторная вставка запрещена.".into()); }
        if line != expected { return Err("Не совпала распознанная тестовая фраза.".into()); }
        if !focused() || !field(edit).is_empty() { return Err("Сменилось тестовое поле.".into()); }
        if !origin.as_ref().is_some_and(voice::Origin::valid) {
            return Err("Во время распознавания изменились окно или ввод.".into());
        }
        engine.origin = origin;
        session.dictate(&mut engine, &line, end, start)?;
        confirmed = wait(|| focused() && field(edit) == expected);
        println!("dictation_verified={confirmed} elapsed_ms={}", end.elapsed().as_millis());
        if !confirmed { return Err("Тестовая фраза не появилась в Блокноте.".into()); }
        Ok(())
    });
    session.cancel();
    let proof = if confirmed { expected } else { "" };
    if owned() && field(edit) == proof && message(edit, WM_GETTEXTLENGTH, 0, 0) == proof.encode_utf16().count() {
        message(edit, 0xb9, 0, 0);
        unsafe { let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0)); }
    }
    result?;
    if !confirmed { return Err("Фраза не распознана.".into()); }
    Ok(())
}

pub fn voice_wav(clip: &std::ffi::OsString) -> Result<(), String> {
    use super::{duplex, voice};
    if !Path::new(clip).is_file() { return Err("Нужен тестовый WAV.".into()); }
    let stop = Arc::new(AtomicBool::new(false));
    let start = Instant::now();
    let mut segs = Vec::new();
    voice::replay_dictation(std::slice::from_ref(clip), &stop, |_, text, end, _| {
        let (kind, payload) = match duplex::dictated(text) {
            Some(duplex::Speech::Literal(s)) => ("literal", s),
            Some(duplex::Speech::Command(s)) => ("command", s),
            None => ("ignored", text.to_owned()),
        };
        segs.push(serde_json::json!({"text": text, "kind": kind, "payload": payload, "ms": end.saturating_duration_since(start).as_millis()}));
        Ok(())
    })?;
    println!("{}", serde_json::json!({"ok": true, "elapsed_ms": start.elapsed().as_millis(), "segments": segs}));
    Ok(())
}

pub fn tts_wav(voice_name: &str, out_path: &std::ffi::OsString, text: &str) -> Result<(), String> {
    let voice = if voice_name.eq_ignore_ascii_case("male") {
        super::settings::TtsVoice::Male
    } else {
        super::settings::TtsVoice::Female
    };
    let stop = Arc::new(AtomicBool::new(false));
    let start = Instant::now();
    let pcm = super::brain::google_tts(text, voice, &stop)?;
    let data_bytes = (pcm.len() * 2) as u32;
    let mut wav = Vec::with_capacity(44 + data_bytes as usize);
    wav.extend_from_slice(b"RIFF");
    wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    wav.extend_from_slice(b"WAVEfmt ");
    wav.extend_from_slice(&16u32.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&1u16.to_le_bytes());
    wav.extend_from_slice(&24_000u32.to_le_bytes());
    wav.extend_from_slice(&48_000u32.to_le_bytes());
    wav.extend_from_slice(&2u16.to_le_bytes());
    wav.extend_from_slice(&16u16.to_le_bytes());
    wav.extend_from_slice(b"data");
    wav.extend_from_slice(&data_bytes.to_le_bytes());
    for s in &pcm { wav.extend_from_slice(&s.to_le_bytes()); }
    std::fs::write(out_path, wav).map_err(|e| e.to_string())?;
    println!("{}", serde_json::json!({"ok": true, "samples": pcm.len(), "ms": start.elapsed().as_millis()}));
    Ok(())
}
