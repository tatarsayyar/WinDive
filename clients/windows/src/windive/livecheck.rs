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
    let mut buf = [0u16; 1024];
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
const WARMING: &str = "WinDive   /   Идёт загрузка. Дождитесь надписи «Слушаю»…";
const GUIDE: &str = concat!(
    "WinDive   /   Слушаю\r\n\r\n",
    "1. Включите Type через Ctrl + Win и отпустите клавиши.\r\n",
    "2. Скажите «Компьютер, напечатай слово маяк».\r\n",
    "3. Когда слово появится внизу, выключите Type через Ctrl + Win.\r\n",
    "4. Через секунду скажите «Компьютер, стоп».\r\n\r\n",
    "Результат\r\n"
);
// Narrowly scoped to the new scratch editor. Never touch a pre-existing
// document or replace text the user added while the model was loading.
fn guide(edit: HWND, pid: u32, expected: &str, text: &str) -> bool {
    if probe::pid_of(edit) != pid || field(edit) != expected {
        return false;
    }
    let value: Vec<u16> = text.encode_utf16().chain([0]).collect();
    if message(edit, WM_SETTEXT, 0, value.as_ptr() as isize) != 1 || field(edit) != text {
        return false;
    }
    let end = value.len() - 1;
    message(edit, 0xb1, end, end as isize);
    message(edit, 0xb7, 0, 0);
    true
}
fn guided_scratch(text: &str, last: &str) -> bool {
    if text == WARMING {
        return true;
    }
    let Some(body) = text.strip_prefix(GUIDE) else { return false };
    if body.is_empty() {
        return true;
    }
    // Type can append the spoken test request on its own. Preserve anything
    // other than the exact check phrase and WinDive's own verified test word.
    if last.strip_prefix(GUIDE) != Some("маяк") {
        return false;
    }
    let Some(tail) = body.strip_prefix("маяк") else { return false };
    let normalized = tail.trim().trim_end_matches(['.', '!', '?']).to_lowercase();
    if normalized.is_empty() {
        return tail.trim().is_empty();
    }
    let Some(word) = normalized.strip_prefix("компьютер, напечатай слово ")
        .or_else(|| normalized.strip_prefix("компьютер напечатай слово ")) else { return false };
    matches!(word, "маяк" | "«маяк»" | "\"маяк\"")
}
#[cfg(test)]
#[test]
fn scratch_note_never_discards_an_unverified_edit() {
    let last = format!("{GUIDE}маяк");
    assert!(guided_scratch(&last, &last));
    assert!(guided_scratch(&format!("{last}Компьютер, напечатай слово маяк."), &last));
    assert!(!guided_scratch(&format!("{last} другие данные"), &last));
    assert!(!guided_scratch(&last, ""));
    assert!(!guided_scratch("маяк", &last));
}
pub fn run(parallel_type: bool) -> Result<(), String> {
    let _health = super::HealthRun::begin();
    let mut cfg = super::load();
    cfg.key.clear();
    cfg.codex = false;
    let pack = cfg.speech.clone();
    let from_type = super::giga::local_asr::installed().as_deref() == Some(Path::new(&pack));
    if parallel_type && !from_type {
        return Err("Выберите «GigaAM из Type» для проверки.".into());
    }
    let t = Instant::now();
    let calc = if parallel_type { None } else { Some(spawn("win32calc.exe")?) };
    let (calc_id, ch) = calc.as_ref().map_or((0, HWND::default()), |(app, h)| (app.id(), *h));
    let (note, nh) = spawn("notepad.exe")?;
    let edit = unsafe { FindWindowExW(Some(nh), None, w!("Edit"), PCWSTR::null()) }.map_err(|_| "Нет редактора")?;
    if !field(edit).is_empty() {
        return Err("Поле занято".into());
    }
    if parallel_type && !guide(edit, note.id(), "", WARMING) {
        return Err("Не удалось подготовить новый Блокнот.".into());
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
    engine.local_only = true;
    super::apps::init();
    println!(
        "Model={}",
        if from_type {
            "GigaAM-Type"
        } else if Path::new(&pack).join("network").is_dir() {
            "GigaAM"
        } else {
            "Vosk"
        }
    );
    println!(
        "TEST note={} calc={} focused={} elapsed={}",
        note.id(),
        calc_id,
        front() == note.id(),
        t.elapsed().as_millis()
    );
    let mut paused = None;
    let mut prompted = false;
    let mut last = String::new();
    let result = super::voice::timed_with_type(Path::new(&pack), &stop, parallel_type, |text, end, origin| {
        let log = |s: &str| {
            println!("{} {}", t.elapsed().as_millis(), s);
            let _ = std::io::Write::flush(&mut std::io::stdout());
        };
        let elapsed = end.elapsed().as_millis();
        if text == " " {
            paused = Some(Instant::now());
            super::health(format_args!("paused"));
            log("PAUSED");
            return;
        }
        if text.is_empty() {
            if parallel_type && !prompted {
                if !guide(edit, note.id(), WARMING, GUIDE) {
                    log("EDITOR_CHANGED");
                    stop.store(true, Ordering::Release);
                    return;
                }
                prompted = true;
            }
            super::health(format_args!("ready"));
            log(&format!(
                "READY focus_note={} pause_ms={}",
                front() == note.id(),
                paused.take().map_or(0, |p| p.elapsed().as_millis())
            ));
            return;
        }
        let Some(task) = super::addressed::command(&text, parallel_type) else {
            log("UNADDRESSED");
            return;
        };
        let s = task.trim().trim_end_matches(['.', '!', '?']).to_lowercase();
        if matches!(s.as_str(), "стоп" | "остановись") || (!parallel_type && s == "отмена") {
            stop.store(true, Ordering::Release);
            super::health(format_args!("voice_stop ms={elapsed}"));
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
        if probe::pid_of(nh) != note.id() || probe::pid_of(edit) != note.id()
            || (calc.is_some() && probe::pid_of(ch) != calc_id)
        {
            log("TEST_WINDOW_CLOSED");
            stop.store(true, Ordering::Release);
            return;
        }
        if (act == "type"
            && matches!(
                v,
                "проверка"
                    | "готово"
                    | "тест"
                    | "привет"
                    | "пример"
                    | "мир"
                    | "маяк"
                    | "ветер"
                    | "река"
            )
            || act == "press" && v == "ctrl+a")
            && front() != note.id()
            && !parallel_type
        {
            freefall_windows::win::input::activate_window(nh);
        }
        let fg = front();
        if fg != note.id() && (calc.is_none() || fg != calc_id) {
            log("OTHER_FOCUS");
            return;
        }
        let before = field(edit);
        let allowed = match (act, v) {
            ("type", "проверка" | "готово" | "тест" | "привет" | "пример" | "мир" | "маяк" | "ветер" | "река")
            | ("press", "ctrl+a") => fg == note.id(),
            ("switch", "калькулятор") => fg == note.id(),
            ("press", "escape") => {
                fg == calc_id
                    && plan.len() == 5
                    && plan[1]["value"] == "6"
                    && plan[2]["value"] == "multiply"
                    && plan[3]["value"] == "7"
            }
            _ => false,
        };
        if !allowed || (parallel_type && (act != "type" || plan.len() != 1)) || front() != fg {
            log(&format!(
                "SKIPPED {act} note={} calc={}",
                fg == note.id(),
                fg == calc_id
            ));
            return;
        }
        if parallel_type && !origin.as_ref().is_some_and(super::voice::Origin::valid) {
            log("CHANGED_ORIGIN");
            return;
        }
        engine.origin = origin;
        if engine.execute_task(&cfg, &s, &mut |_| {}).is_err() {
            log("DISPATCH_ERROR");
            return;
        }
        let sent = end.elapsed().as_millis();
        let success = wait(|| match (act, v) {
            ("type", _) => {
                let current = field(edit);
                front() == note.id()
                    && current != before
                    && current.contains(v)
                    && (!parallel_type || current == format!("{before}{v}"))
            }
            ("press", "ctrl+a") => {
                !before.is_empty()
                    && field(edit) == before
                    && message(edit, 0xb0, 0, 0) == (before.encode_utf16().count() << 16)
            }
            ("switch", _) => front() == calc_id,
            _ => front() == calc_id && calc_shows(ch),
        });
        if success && fg == note.id() && act == "type" {
            last = field(edit)
        }
        let ms = end.elapsed().as_millis();
        super::health(format_args!("result route={act} ms={ms} confirmed={success}"));
        log(&format!(
            "RESULT {act} {v} recognized_ms={elapsed} sent_ms={sent} result_ms={ms} ok={success}"
        ));
    });
    stop.store(true, Ordering::Release);
    if calc.is_some() && probe::pid_of(ch) == calc_id {
        unsafe {
            let _ = PostMessageW(Some(ch), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    let owned = probe::pid_of(nh) == note.id() && probe::pid_of(edit) == note.id();
    let current = if owned { field(edit) } else { String::new() };
    let complete = owned && message(edit, WM_GETTEXTLENGTH, 0, 0) == current.encode_utf16().count();
    let clear = if parallel_type {
        guided_scratch(&current, &last)
    } else {
        current == last && (last.is_empty()
            || matches!(
                last.as_str(),
                "проверка"
                    | "готово"
                    | "тест"
                    | "привет"
                    | "мир"
                    | "пример"
                    | "маяк"
                    | "маякветер"
                    | "маякветеррека"
                    | "ветер"
                    | "река"
            ))
    };
    if complete && clear && field(edit) == current {
        message(edit, 0xb9, 0, 0);
        unsafe {
            let _ = PostMessageW(Some(nh), WM_CLOSE, WPARAM(0), LPARAM(0));
        }
    }
    result
}

// Opt-in desktop acceptance run. Only allow the five predefined local actions,
// never a plan supplied by a file. Keep windows open for independent inspection.
pub fn fixtures(cfg: super::Settings, stop: Arc<AtomicBool>, emit: &mut impl FnMut(String)) -> Result<(), String> {
    replay(cfg, stop, emit, false, false)
}

pub fn desktop(cfg: super::Settings, emit: &mut impl FnMut(String), addressed: bool) -> Result<(), String> {
    replay(cfg, Arc::new(AtomicBool::new(false)), emit, addressed, true)
}

fn replay(
    mut cfg: super::Settings,
    stop: Arc<AtomicBool>,
    emit: &mut impl FnMut(String),
    addressed: bool,
    close_own: bool,
) -> Result<(), String> {
    if addressed && super::giga::local_asr::installed().as_deref() != Some(Path::new(&cfg.speech)) {
        return Err("Для этого прогона выберите GigaAM из Type.".into());
    }
    let root = std::env::current_exe()
        .map_err(|_| "Нет пути программы")?
        .with_file_name(if addressed { "SpeechTestType" } else { "SpeechTest" });
    let paths: Vec<_> = (1..=5)
        .map(|i| root.join(format!("{i}.wav")).into_os_string())
        .collect();
    if paths.iter().any(|p| !Path::new(p).is_file()) {
        return Err("Нужны пять проверочных WAV в папке SpeechTest.".into());
    }
    cfg.key.clear();
    cfg.codex = false;
    cfg.endpoint.clear();
    let (first, second) = if addressed {
        ("маяк", "ветер")
    } else {
        ("проверка", "готово")
    };
    let expected = [
        if addressed {
            "напечатай слово маяк"
        } else {
            "напечатай слово проверка"
        },
        "выдели всё",
        if addressed {
            "напечатай слово ветер"
        } else {
            "напечатай слово готово"
        },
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
    freefall_windows::win::input::activate_window(nh);
    let mut times = Vec::new();
    let result = super::voice::replay_mode(Path::new(&cfg.speech), &paths, &stop, addressed, |index, text, end, origin| {
        let s = super::addressed::command(text, addressed)
            .ok_or_else(|| format!("Шаг {} · нет обращения.", index + 1))?
            .to_lowercase();
        let plan = |v: &str| super::drive::local(v).or_else(|| super::drive::arithmetic(v));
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
        if addressed && !origin.as_ref().is_some_and(super::voice::Origin::valid) {
            return Err(format!("Шаг {step} · изменились окно, ввод или микрофон."));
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
    });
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


// Exercise the same local launch and reactivation paths as Live, without ASR.
// The editor must be a new, empty classic instance and Calculator must not be
// running. Do not send input to, close or inspect text from an existing window.
#[cfg(test)]
#[test]
#[ignore = "interactive Windows desktop with classic Notepad and Calculator"]
fn open_and_reuse_desktop_windows() {
    use windows::Win32::Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromWindow};
    let _apt = super::Apartment::new().unwrap();
    let cfg = super::Settings {
        key: String::new(), endpoint: String::new(), model: String::new(), speech: String::new(),
        codex: false, light: false,
    };
    super::apps::init();
    let mut drive = super::drive::Drive::new(Arc::new(AtomicBool::new(false))).unwrap();
    drive.local_only = true;
    let previous = probe::raw_windows();
    let names = |pid| probe::image_path(pid).unwrap_or_default().to_ascii_lowercase();
    let calc = |pid| ["\\win32calc.exe","\\calculatorapp.exe","\\calc.exe","\\calculator.exe"]
        .iter().any(|n| names(pid).ends_with(n));
    assert!(!previous.iter().any(|w| calc(w.pid)), "Close the test Calculator before starting");
    struct Owned(HWND, u32, u64, Option<HWND>);
    impl Drop for Owned {
        fn drop(&mut self) {
            if probe::pid_of(self.0) == self.1 && probe::start_time(self.1) == Some(self.2)
                && self.3.is_none_or(|e| probe::pid_of(e) == self.1 && message(e, WM_GETTEXTLENGTH, 0, 0) == 0)
            {
                unsafe { let _ = PostMessageW(Some(self.0), WM_CLOSE, WPARAM(0), LPARAM(0)); }
            }
        }
    }
    let mut run = |s: &str| {
        let started = Instant::now();
        drive.execute_task(&cfg, s, &mut |_| {}).unwrap();
        let h = unsafe { GetForegroundWindow() };
        let pid = probe::pid_of(h);
        assert!(pid != 0 && !previous.iter().any(|w| w.pid == pid || w.hwnd == h.0 as isize));
        unsafe {
            assert!(IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool());
            assert!(!MonitorFromWindow(h, MONITOR_DEFAULTTONULL).0.is_null());
        }
        println!("visible {s} {} ms pid={pid}", started.elapsed().as_millis());
        (h, pid)
    };
    let (ch, cp) = run("Открой калькулятор");
    assert!(calc(cp));
    let _c = Owned(ch, cp, probe::start_time(cp).unwrap(), None);
    assert_eq!(run("Открой калькулятор, пожалуйста."), (ch, cp));
    let (nh, np) = run("Открой новый Блокнот");
    assert!(names(np).ends_with("\\notepad.exe"));
    let edit = unsafe { FindWindowExW(Some(nh), None, w!("Edit"), PCWSTR::null()) }.unwrap();
    assert!(probe::pid_of(edit) == np && field(edit).is_empty());
    let _n = Owned(nh, np, probe::start_time(np).unwrap(), Some(edit));
    assert_eq!(run("Открой Блокнот"), (nh, np));
    assert_eq!(run("Открой калькулятор"), (ch, cp));
    assert_eq!(run("Открой Блокнот"), (nh, np));
    assert!(field(edit).is_empty());
}
