//! Explicit, local-only acceptance test. Never send keys to an existing document.
use freefall_windows::win::probe;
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
fn window(child: &Child) -> Option<HWND> {
    probe::raw_windows()
        .into_iter()
        .find(|item| item.pid == child.id() && unsafe { IsWindowVisible(probe::hwnd(item.hwnd)).as_bool() })
        .map(|w| probe::hwnd(w.hwnd))
}
fn spawn(name: &str) -> Result<(Child, HWND), String> {
    let child = Command::new(
        std::path::PathBuf::from(std::env::var_os("SystemRoot").ok_or("SystemRoot")?)
            .join("System32")
            .join(name),
    )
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
fn message(h: HWND, id: u32, w: usize, l: isize) -> usize {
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
fn field(h: HWND) -> String {
    let mut buf = [0u16; 256];
    let n = message(h, WM_GETTEXT, buf.len(), buf.as_mut_ptr() as isize);
    if n == usize::MAX {
        return String::from("[unavailable]");
    }
    String::from_utf16_lossy(&buf[..n.min(buf.len())])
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
fn wait(mut ok: impl FnMut() -> bool) -> bool {
    let t = Instant::now();
    while t.elapsed() < Duration::from_millis(1300) {
        if ok() {
            return true;
        }
        thread::sleep(Duration::from_millis(5))
    }
    false
}
pub fn run() -> Result<(), String> {
    let t = Instant::now();
    let (calc, ch) = spawn("win32calc.exe")?;
    let (note, nh) = spawn("notepad.exe")?;
    let edit = unsafe { FindWindowExW(Some(nh), None, w!("Edit"), PCWSTR::null()) }.map_err(|_| "Нет редактора")?;
    if !field(edit).is_empty() {
        return Err("Поле занято".into());
    }
    freefall_windows::win::input::activate_window(nh);
    let stop = Arc::new(AtomicBool::new(false));
    let quit = stop.clone();
    thread::spawn(move || {
        let path = std::env::current_exe().unwrap().with_file_name("Stop-check.flag");
        while !quit.load(Ordering::Acquire) {
            if path.exists() || t.elapsed() > Duration::from_secs(240) {
                quit.store(true, Ordering::Release);
                break;
            }
            thread::sleep(Duration::from_millis(30));
        }
    });
    let mut engine = super::drive::Drive::new(stop.clone())?;
    let mut cfg = super::load();
    cfg.key.clear();
    super::apps::init();
    let pack = cfg.speech.clone();
    println!(
        "Model={}",
        if Path::new(&pack).join("network").is_dir() {
            "GigaAM"
        } else {
            "Vosk"
        }
    );
    println!(
        "TEST note={} calc={} focused={} elapsed={}",
        note.id(),
        calc.id(),
        front() == note.id(),
        t.elapsed().as_millis()
    );
    let mut paused = None;
    let mut last = String::new();
    let result = super::voice::timed(Path::new(&pack), &stop, |text, end| {
        let log = |s: &str| println!("{} {}", t.elapsed().as_millis(), s);
        let elapsed = end.elapsed().as_millis();
        if text == " " {
            paused = Some(Instant::now());
            log("PAUSED");
            return;
        }
        if text.is_empty() {
            log(&format!(
                "READY focus_note={} pause_ms={}",
                front() == note.id(),
                paused.take().map_or(0, |p| p.elapsed().as_millis())
            ));
            return;
        }
        let s = text.trim().trim_end_matches(['.', '!']).to_lowercase();
        if matches!(s.as_str(), "стоп" | "остановись" | "отмена") {
            stop.store(true, Ordering::Release);
            log("STOP");
            return;
        }
        let Some(plan) = super::drive::local(&s).or_else(|| super::drive::arithmetic(&s)) else {
            let diag = s
                .split_whitespace()
                .map(|w| {
                    if matches!(
                        w,
                        "умножь"
                            | "умножить"
                            | "шесть"
                            | "семь"
                            | "на"
                            | "шестьдесят"
                            | "6"
                            | "7"
                            | "напечатай"
                            | "напечатать"
                            | "введи"
                            | "всё"
                            | "слово"
                            | "тест"
                            | "готово"
                            | "проверка"
                            | "привет"
                            | "выдели"
                            | "калькулятор"
                            | "переключись"
                            | "текст"
                    ) {
                        w
                    } else {
                        "_"
                    }
                })
                .take(10)
                .collect::<Vec<_>>()
                .join(" ");
            log(&format!("UNKNOWN {diag}"));
            return;
        };
        let act = plan[0]["action"].as_str().unwrap_or("");
        let v = plan[0]["value"].as_str().unwrap_or("");
        if probe::pid_of(nh) != note.id() || probe::pid_of(ch) != calc.id() {
            stop.store(true, Ordering::Release);
            return;
        }
        if (act == "type" && matches!(v, "проверка" | "готово" | "тест" | "привет" | "пример" | "мир")
            || act == "press" && v == "ctrl+a")
            && front() != note.id()
        {
            freefall_windows::win::input::activate_window(nh);
        }
        let fg = front();
        if fg != note.id() && fg != calc.id() {
            log("OTHER_FOCUS");
            return;
        }
        let before = field(edit);
        let allowed = match (act, v) {
            ("type", "проверка" | "готово" | "тест" | "привет" | "пример" | "мир") | ("press", "ctrl+a") => {
                fg == note.id()
            }
            ("switch", "калькулятор") => fg == note.id(),
            ("press", "escape") => {
                fg == calc.id()
                    && plan.len() == 5
                    && plan[1]["value"] == "6"
                    && plan[2]["value"] == "multiply"
                    && plan[3]["value"] == "7"
            }
            _ => false,
        };
        if !allowed || front() != fg {
            log(&format!(
                "SKIPPED {act} note={} calc={}",
                fg == note.id(),
                fg == calc.id()
            ));
            return;
        }
        if engine.execute_task(&cfg, &s, &mut |_| {}).is_err() {
            log("DISPATCH_ERROR");
            return;
        }
        let sent = end.elapsed().as_millis();
        let success = wait(|| match (act, v) {
            ("type", _) => front() == note.id() && field(edit) != before && field(edit).contains(v),
            ("press", "ctrl+a") => {
                !before.is_empty()
                    && field(edit) == before
                    && message(edit, 0xb0, 0, 0) == (before.encode_utf16().count() << 16)
            }
            ("switch", _) => front() == calc.id(),
            _ => front() == calc.id() && calc_shows(ch),
        });
        if success && fg == note.id() && act == "type" {
            last = field(edit)
        }
        let ms = end.elapsed().as_millis();
        log(&format!(
            "RESULT {act} {v} recognized_ms={elapsed} sent_ms={sent} result_ms={ms} ok={success}"
        ));
    });
    if probe::pid_of(ch) == calc.id() {
        unsafe {
            let _ = PostMessageW(Some(ch), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    if probe::pid_of(nh) == note.id()
        && field(edit) == last
        && (last.is_empty()
            || matches!(
                last.as_str(),
                "проверка" | "готово" | "тест" | "привет" | "мир" | "пример"
            ))
    {
        message(edit, 0xb9, 0, 0);
        unsafe {
            let _ = PostMessageW(Some(nh), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    result
}

// Opt-in desktop acceptance run. Only allow the five predefined local actions,
// never a plan supplied by a file. Keep windows open for independent inspection.
pub fn fixtures(mut cfg: super::Settings, stop: Arc<AtomicBool>, emit: &mut impl FnMut(String)) -> Result<(), String> {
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
    cfg.codex = false;
    cfg.endpoint.clear();
    let expected = [
        "напечатай слово проверка",
        "выдели всё",
        "напечатай слово готово",
        "переключись на калькулятор",
        "умножь шесть на семь",
    ];
    super::apps::init();
    let mut engine = super::drive::Drive::new(stop.clone())?;
    let (calc, ch) = spawn("win32calc.exe")?;
    let (note, nh) = spawn("notepad.exe")?;
    let edit = unsafe { FindWindowExW(Some(nh), None, w!("Edit"), PCWSTR::null()) }
        .map_err(|_| "Нет классического редактора")?;
    if !field(edit).is_empty() {
        return Err("Поле занято".into());
    }
    freefall_windows::win::input::activate_window(nh);
    let mut times = Vec::new();
    super::voice::replay_pcm(Path::new(&cfg.speech), &paths, &stop, |index, text, end| {
        let s = super::drive::spoken(text).to_lowercase();
        let plan = |v: &str| super::drive::local(v).or_else(|| super::drive::arithmetic(v));
        let step = index + 1;
        if index != times.len() || plan(&s).is_none() || plan(&s) != plan(expected[index]) {
            return Err(format!("Шаг {step} · фраза не совпала с контрольной."));
        }
        let focus = if index == 4 { calc.id() } else { note.id() };
        let unchanged =
            || probe::pid_of(nh) == note.id() && probe::pid_of(edit) == note.id() && probe::pid_of(ch) == calc.id();
        let selected = || message(edit, 0xb0, 0, 0) == ("проверка".encode_utf16().count() << 16);
        if !unchanged()
            || front() != focus
            || stop.load(Ordering::Acquire)
            || field(edit) != ["", "проверка", "проверка", "готово", "готово"][index]
            || (index == 2 && !selected())
        {
            return Err(format!("Шаг {step} · изменено окно или текст."));
        }
        engine.execute_task(&cfg, &s, &mut |_| {})?;
        if !wait(|| {
            unchanged()
                && match index {
                    0 => front() == note.id() && field(edit) == "проверка",
                    1 => front() == note.id() && field(edit) == "проверка" && selected(),
                    2 => front() == note.id() && field(edit) == "готово",
                    3 => front() == calc.id(),
                    _ => front() == calc.id() && calc_shows(ch),
                }
        }) {
            return Err(format!("Шаг {step} · нет результата в окне."));
        }
        times.push(end.elapsed().as_millis().to_string());
        emit(format!("WAV · {step}/5 · {} мс", times.join(" / ")));
        Ok(())
    })?;
    if times.len() != 5 {
        return Err("Не все фразы распознаны".into());
    }
    Ok(())
}
