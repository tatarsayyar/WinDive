//! Explicit, local-only acceptance test. Never send keys to an existing document.
pub(crate) mod richedit;
use crate::platform::win::probe;
use std::{
    path::Path,
    process::{Child, Command},
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
    },
    thread,
    time::{Duration, Instant},
};
use windows::Win32::{
    Foundation::{HWND, LPARAM, WPARAM},
    UI::WindowsAndMessaging::*,
};
use windows::core::{PCWSTR, w};
fn front() -> u32 {
    unsafe { probe::pid_of(GetForegroundWindow()) }
}
fn calc_shows(h: HWND) -> bool {
    unsafe {
        let mut next = None;
        while let Ok(child) = FindWindowExW(Some(h), next, PCWSTR::null(), PCWSTR::null()) {
            let text = field(child);
            if text.trim().trim_end_matches(['.', ',']) == "42" || calc_shows(child) {
                return true;
            }
            next = Some(child);
        }
    }
    false
}
fn window(child: &Child) -> Option<HWND> {
    probe::raw_windows()
        .into_iter()
        .find(|item| item.pid == child.id() && unsafe { IsWindowVisible(probe::hwnd(item.hwnd)).as_bool() })
        .map(|w| probe::hwnd(w.hwnd))
}
pub(crate) fn spawn(name: &str) -> Result<(Child, HWND), String> {
    let child = Command::new(
        std::path::PathBuf::from(std::env::var_os("SystemRoot").ok_or("SystemRoot")?)
            .join("System32")
            .join(name),
    )
    // An unexpected document must stay open without keeping the diagnostic
    // process's stdout/stderr pipes alive after it has returned an error.
    .stdin(std::process::Stdio::null())
    .stdout(std::process::Stdio::null())
    .stderr(std::process::Stdio::null())
    .spawn()
    .map_err(|_| "launch")?;
    for _ in 0..150 {
        if let Some(h) = window(&child) {
            return Ok((child, h));
        }
        thread::sleep(Duration::from_millis(20))
    }
    Err("Нет отдельного тестового окна".into())
}
pub(crate) fn message(h: HWND, id: u32, w: usize, l: isize) -> usize {
    let mut value = 0;
    // These test controls belong to separate processes. A hung window must
    // not block the test or turn a timeout into evidence of successful input.
    let ok = unsafe {
        SendMessageTimeoutW(
            h,
            id,
            WPARAM(w),
            LPARAM(l),
            SMTO_ABORTIFHUNG | SMTO_BLOCK,
            75,
            Some(&mut value),
        )
    };
    if ok.0 == 0 { usize::MAX } else { value }
}
pub(crate) fn field(h: HWND) -> String {
    let mut buf = [0u16; 1024];
    let n = message(h, WM_GETTEXT, buf.len(), buf.as_mut_ptr() as isize);
    if n == usize::MAX {
        return String::from("[unavailable]");
    }
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
}
pub(crate) fn wait(mut ok: impl FnMut() -> bool) -> bool {
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(1300) {
        if ok() {
            return true;
        }
        thread::sleep(Duration::from_millis(5))
    }
    false
}
// A single opt-in test of the production dictation path. The WAV cannot
// select a target or execute an action. Only the expected literal may be sent.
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
    // Never discard a user's changes, even if the rest of the check failed.
    let proof = if confirmed { expected } else { "" };
    if owned() && field(edit) == proof && message(edit, WM_GETTEXTLENGTH, 0, 0) == proof.encode_utf16().count() {
        message(edit, 0xb9, 0, 0);
        unsafe {
            let _ = PostMessageW(Some(window), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    result?;
    if !confirmed {
        return Err("Фраза не распознана.".into());
    }
    Ok(())
}


// Opt-in desktop acceptance run. Only allow the five predefined local actions,
// never a plan supplied by a file. Keep windows open for independent inspection.
pub fn fixtures(cfg: super::Settings, stop: Arc<AtomicBool>, emit: &mut impl FnMut(String)) -> Result<(), String> {
    replay(cfg, stop, emit, false)
}

pub fn desktop(cfg: super::Settings, emit: &mut impl FnMut(String)) -> Result<(), String> {
    replay(cfg, Arc::new(AtomicBool::new(false)), emit, true)
}

fn replay(
    mut cfg: super::Settings,
    stop: Arc<AtomicBool>,
    emit: &mut impl FnMut(String),
    close_own: bool,
) -> Result<(), String> {
    let root = std::env::current_exe()
        .map_err(|_| "Нет пути программы")?
        .with_file_name("SpeechTest");
    let paths: Vec<_> = (1..=5)
        .map(|i| root.join(format!("{i}.wav")).into_os_string())
        .collect();
    if paths.iter().any(|p| !Path::new(p).is_file()) {
        return Err("Нужны пять проверочных WAV в папке SpeechTest.".into());
    }
    cfg.key.clear();
    cfg.provider = super::settings::Provider::Api;
    cfg.endpoint.clear();
    let (first, second) = ("проверка", "готово");
    let expected = [
        "напечатай слово проверка",
        "выдели всё",
        "напечатай слово готово",
        "переключись на калькулятор",
        "умножь шесть на семь",
    ];
    super::apps::init();
    let mut engine = super::drive::Drive::new(stop.clone())?;
    engine.local_only = true;
    let (calc, ch) = spawn("win32calc.exe")?;
    let (note, nh) = spawn("notepad.exe")?;
    let edit = unsafe { FindWindowExW(Some(nh), None, w!("Edit"), PCWSTR::null()) }
        .map_err(|_| "Нет классического редактора")?;
    if !field(edit).is_empty() {
        return Err("Поле занято".into());
    }
    crate::platform::win::input::activate_window(nh);
    let mut times = Vec::new();
    let result = super::voice::replay_mode(
        &paths,
        &stop,
        false,
        |index, text, end, origin| {
            let s = super::drive::spoken(text).to_lowercase();
            let plan = |v: &str| super::drive::local(v);
            let step = index + 1;
            if index != times.len() || plan(&s).is_none() || plan(&s) != plan(expected[index]) {
                return Err(format!("Шаг {step} · фраза не совпала с контрольной."));
            }
            let focus = if index == 4 { calc.id() } else { note.id() };
            let unchanged =
                || probe::pid_of(nh) == note.id() && probe::pid_of(edit) == note.id() && probe::pid_of(ch) == calc.id();
            let selected = || message(edit, 0xb0, 0, 0) == (first.encode_utf16().count() << 16);
            if !unchanged()
                || front() != focus
                || stop.load(Ordering::Acquire)
                || field(edit) != ["", first, first, second, second][index]
                || (index == 2 && !selected())
            {
                return Err(format!("Шаг {step} · изменено окно или текст."));
            }
            engine.origin = origin;
            engine.execute_task(&cfg, &s, &mut |_| {})?;
            if !wait(|| {
                unchanged()
                    && match index {
                        0 => front() == note.id() && field(edit) == first,
                        1 => front() == note.id() && field(edit) == first && selected(),
                        2 => front() == note.id() && field(edit) == second,
                        3 => front() == calc.id(),
                        _ => front() == calc.id() && calc_shows(ch),
                    }
            }) {
                return Err(format!("Шаг {step} · нет результата в окне."));
            }
            times.push(end.elapsed().as_millis().to_string());
            emit(format!("WAV · {step}/5 · {} мс", times.join(" / ")));
            Ok(())
        },
    );
    if close_own {
        if probe::pid_of(ch) == calc.id() {
            unsafe {
                let _ = PostMessageW(Some(ch), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        if probe::pid_of(nh) == note.id()
            && probe::pid_of(edit) == note.id()
            && field(edit) == ["", first, first, second, second, second][times.len()]
        {
            message(edit, 0xb9, 0, 0);
            unsafe {
                let _ = PostMessageW(Some(nh), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
    }
    result?;
    if times.len() != 5 {
        return Err("Не все фразы распознаны".into());
    }
    Ok(())
}
