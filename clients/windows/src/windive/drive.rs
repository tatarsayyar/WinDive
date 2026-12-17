use super::{Settings, apps, brain, settings};
use freefall_client_core::{
    backend::{Capture, Input},
    lines::Button,
    plan::PlannedEvent as E,
    privacy::CapturePlan,
    protocol::Mode,
    safety::{Decision, InputArbiter, UserEventKind},
};
use freefall_windows::{
    keys,
    win::{
        capture::WinCapture,
        input::WinInput,
        monitor::{Monitor, interrupt_typing},
    },
};
use serde_json::{Value, json};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
        mpsc,
    },
    thread,
    time::Duration,
};
use windows::Win32::UI::WindowsAndMessaging::{GetForegroundWindow, SW_MINIMIZE, ShowWindowAsync};

// No limit on productive work. Keep only hashes in this rolling window.
#[derive(Default)]
struct Progress {
    recent: std::collections::VecDeque<([u8; 32], [u8; 32])>,
    waiting: usize,
}
impl Progress {
    fn observe(&mut self, image: [u8; 32], plan: &str, waiting: bool) -> Result<(), String> {
        let item = (image, super::settings::digest(plan.as_bytes())?);
        self.waiting = if !waiting {
            0
        } else if self.recent.back().is_some_and(|last| last.0 == image) {
            self.waiting + 1
        } else {
            1
        };
        if self.waiting >= 8 || (!waiting && self.recent.iter().filter(|t| **t == item).count() >= 2) {
            return Err("Действия повторяются без результата. Уточните команду.".into());
        }
        if self.recent.len() == 12 {
            self.recent.pop_front();
        }
        self.recent.push_back(item);
        Ok(())
    }
}

fn action(a: &str, v: &str) -> Value {
    json!({"action":a,"value":v})
}
fn press(key: &str) -> Vec<Value> {
    vec![action("press", key)]
}
fn number(word: &str) -> Option<u64> {
    match word {
        "ноль" => Some(0),
        "один" | "одна" => Some(1),
        "два" | "две" => Some(2),
        "три" => Some(3),
        "четыре" => Some(4),
        "пять" => Some(5),
        "шесть" => Some(6),
        "семь" => Some(7),
        "восемь" => Some(8),
        "девять" => Some(9),
        "десять" => Some(10),
        _ => word.parse().ok(),
    }
}
pub fn arithmetic(s: &str) -> Option<Vec<Value>> {
    let normalized = s
        .trim()
        .trim_end_matches(['.', '?', '!'])
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase();
    let s = normalized.as_str();
    let s = s
        .strip_prefix("вычисли ")
        .or_else(|| s.strip_prefix("посчитай "))
        .unwrap_or(s);
    let s = s
        .strip_prefix("умножь ")
        .or_else(|| s.strip_prefix("умножить "))
        .or_else(|| s.strip_prefix("умнож "))
        .map(|v| v.replace(" на ", " умножить на "))
        .unwrap_or(s.into());
    for (sep, key) in [
        (" умножить на ", "multiply"),
        (" умножь на ", "multiply"),
        (" плюс ", "add"),
        (" минус ", "subtract"),
        (" разделить на ", "divide"),
    ] {
        if let Some((lhs, rhs)) = s.split_once(sep) {
            let mut steps = press("escape");
            for k in number(lhs)?.to_string().chars() {
                steps.extend(press(&k.to_string()))
            }
            steps.extend(press(key));
            for k in number(rhs)?.to_string().chars() {
                steps.extend(press(&k.to_string()))
            }
            steps.extend(press("enter"));
            return Some(steps);
        }
    }
    None
}
// Normalize command words, never the case or punctuation inside dictated text.
pub fn spoken(raw: &str) -> String {
    let mut s = raw.trim();
    let sep = |c: char| c.is_whitespace() || matches!(c, ',' | ':' | '—');
    for _ in 0..2 {
        if let Some((word, rest)) = s.split_once(sep)
            && matches!(
                word.to_lowercase().as_str(),
                "пожалуйста" | "виндайв" | "windive" | "виндайф"
            )
        {
            s = rest.trim_start_matches(sep);
        } else {
            break;
        }
    }
    // A pause after the verb can end the first speech segment. Use the
    // same canonical prefix as in uninterrupted dictation so the existing
    // focus, input, generation and timeout checks apply to its continuation.
    if is_dictation(
        &s.trim_end_matches(['.', ',', '!', '?', ':', '…', '—'])
            .trim_end()
            .to_lowercase(),
    ) {
        return "напечатай".into();
    }
    if let Some((word, rest)) = s.split_once(sep) {
        let verb = word.to_lowercase();
        if is_dictation(&verb) {
            let rest = rest.trim_start_matches(sep);
            if let Some((word, body)) = rest.split_once(sep)
                && matches!(word.to_lowercase().as_str(), "слово" | "текст")
            {
                let body = body.trim_start_matches(sep);
                let body = if word.to_lowercase() == "слово" {
                    let bare = body.trim_end_matches(['.', '!', '?', '…']).trim_end();
                    // End-to-end ASR often wraps a dictated word in quotes
                    // and places sentence punctuation outside the quoted part.
                    [('"', '"'), ('«', '»'), ('“', '”'), ('„', '“')]
                        .into_iter()
                        .find_map(|(a, b)| bare.strip_prefix(a)?.strip_suffix(b))
                        .filter(|word| !word.trim().is_empty())
                        .unwrap_or(body)
                } else {
                    body
                };
                return format!("напечатай {} {}", word.to_lowercase(), body);
            }
            return format!("напечатай {rest}");
        }
    }
    if s.trim_end_matches(['.', '!', '?']).to_lowercase() == "выдели всю" {
        return "выдели всё".into();
    }
    s.to_owned()
}
fn is_dictation(verb: &str) -> bool {
    matches!(
        verb,
        "напечатай"
            | "напечатать"
            | "напечатайте"
            | "напишите"
            | "напиши"
            | "введи"
            | "введите"
            | "набери"
            | "запиши"
            | "печатай"
    )
}
pub fn partial(task: &str) -> bool {
    let control = task.trim().trim_end_matches(['.', ',', '!', '?', ':']).to_lowercase();
    if let Some((verb, rest)) = control.split_once(' ')
        && matches!(verb, "умножь" | "умножить" | "умнож")
        && number(rest.strip_suffix(" на").unwrap_or(rest)).is_some()
    {
        return true;
    }
    matches!(
        control.as_str(),
        "напечатай"
            | "напечатай слово"
            | "напечатай текст"
            | "открой"
            | "открыть"
            | "запусти"
            | "переключись на"
            | "умножь"
            | "умножить"
            | "умнож"
            | "открой блокнот и"
            | "открой блокнот и напечатай"
            | "открой блокнот и напечатай слово"
    )
}
// A number can itself be a local command. Only consume it as a continuation
// when the completed expression parses, or the user explicitly dictated text.
pub fn continuation(prefix: &str, tail: &str) -> bool {
    let head = prefix.trim().to_lowercase();
    if matches!(head.split_whitespace().next(), Some("умножь" | "умножить" | "умнож")) {
        return arithmetic(&format!("{head} {tail}")).is_some();
    }
    if number(&tail.trim().to_lowercase()).is_some()
        && matches!(
            head.as_str(),
            "напечатай" | "напечатай слово" | "напечатай текст" | "открой блокнот и напечатай слово"
        )
    {
        return true;
    }
    local(tail).is_none() && note_request(tail).is_none() && !partial(tail)
}

fn accessory_name(name: &str) -> Option<&'static str> {
    match name {
        "колкулятор" | "калкулятор" | "калькулятор" | "calculator" | "calc" => Some("калькулятор"),
        "блокнот" | "блок нот" | "блок-нот" | "блог нот" | "блогнот" | "блакнот" | "блок нод" | "notepad" => {
            Some("блокнот")
        }
        "ворд" | "word" | "winword" | "microsoft word" => Some("ворд"),
        "эксель" | "excel" | "microsoft excel" => Some("эксель"),
        "пейнт" | "рисование" | "paint" | "mspaint" => Some("paint"),
        "браузер" | "браузере" | "браузёр" | "browser" => Some("браузер"),
        "хром" | "гугл хром" | "хроме" | "chrome" => Some("хром"),
        "эдж" | "эджи" | "edge" => Some("эдж"),
        "проводник" | "проводнике" | "explorer" => Some("проводник"),
        "телеграм" | "телеграмм" | "телеграме" | "telegram" => Some("телеграм"),
        _ => None,
    }
}

// Strip conversational fillers only if the entire remaining name is known.
// Never reinterpret literal dictation, an arbitrary path or a compound task.
fn named_app(raw: &str) -> Option<&'static str> {
    let s = raw.trim();
    let s = s.strip_prefix("мне ").unwrap_or(s).trim_start();
    let s = s.strip_prefix("приложение ").unwrap_or(s).trim_start();
    let s = s.strip_suffix(", пожалуйста")
        .or_else(|| s.strip_suffix(" пожалуйста"))
        .unwrap_or(s).trim_end();
    accessory_name(s)
}

// Reuse is deliberate only for a plain "open <app>". Explicit launches,
// "new", document creation and compound dictation keep the original path.
fn reopen_target(task: &str) -> Option<&'static str> {
    let lower = task.trim().to_lowercase();
    let s = lower.trim_end_matches(['.', '!', '?']).trim_end();
    ["открой ", "откройте ", "открыть "]
        .into_iter()
        .find_map(|prefix| s.strip_prefix(prefix).and_then(named_app))
}

fn package_family(pid: u32) -> Option<String> {
    use windows::Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetPackageFamilyName(process: HANDLE, length: *mut u32, name: *mut u16) -> i32;
    }
    let mut name = [0u16; 128];
    let mut length = name.len() as u32;
    // SAFETY: read-only query on the owning process. Windows supplies the
    // installed package identity independently of the user's install drive.
    let result = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let result = GetPackageFamilyName(process, &mut length, name.as_mut_ptr());
        let _ = CloseHandle(process);
        result
    };
    if result != 0 {
        return None;
    }
    String::from_utf16(&name[..name.iter().position(|&c| c == 0)?]).ok()
}

fn target_image(target: &str, image: &str, family: impl FnOnce() -> Option<String>) -> bool {
    let Some(file) = std::path::Path::new(image).file_name().and_then(|f| f.to_str()) else { return false };
    let expected = match (target, file.to_ascii_lowercase().as_str()) {
        ("блокнот", "notepad.exe") => "Microsoft.WindowsNotepad_8wekyb3d8bbwe",
        ("калькулятор", "win32calc.exe" | "calc.exe" | "calculator.exe" | "calculatorapp.exe") => {
            "Microsoft.WindowsCalculator_8wekyb3d8bbwe"
        }
        ("paint", "mspaint.exe") => "Microsoft.Paint_8wekyb3d8bbwe",
        ("ворд", "winword.exe") | ("эксель", "excel.exe") | ("хром", "chrome.exe")
        | ("эдж", "msedge.exe") | ("телеграм", "telegram.exe") => return true,
        _ => return false,
    };
    if let Some(root) = std::env::var_os("SystemRoot").map(std::path::PathBuf::from)
        && root.is_absolute()
        && (root.join("System32").join(file).to_string_lossy().eq_ignore_ascii_case(image)
            || target == "блокнот" && root.join(file).to_string_lossy().eq_ignore_ascii_case(image))
    {
        return true;
    }
    family().is_some_and(|actual| actual.eq_ignore_ascii_case(expected))
}

fn window_visible(h: windows::Win32::Foundation::HWND) -> bool {
    use windows::Win32::{
        Graphics::Gdi::{MONITOR_DEFAULTTONULL, MonitorFromWindow},
        UI::WindowsAndMessaging::{IsIconic, IsWindowVisible},
    };
    // SAFETY: query placement only. A positive rectangle alone is insufficient
    // after the RDP desktop has shrunk. Do not relocate an existing document.
    unsafe {
        IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool()
            && !MonitorFromWindow(h, MONITOR_DEFAULTTONULL).0.is_null()
    }
}
// Strict local shortcuts: multi-intent phrases go to the planner as a single task.
// Compound dictation is permitted only after verifying the NEW Notepad window.
pub fn note_request(raw: &str) -> Option<String> {
    let raw = raw.trim();
    let raw = raw.trim_start_matches(|c: char| !c.is_alphanumeric());
    let lower = raw.to_lowercase();
    let lower = lower.replace([',', ':', ';'], " ");
    let phrase = lower.trim_end_matches(['.', '!', '?']);
    let phrase = phrase
        .strip_prefix("пожалуйста ")
        .or_else(|| phrase.strip_prefix("виндайв "))
        .unwrap_or(phrase)
        .trim_start();
    for verb in [
        "открой",
        "откройте",
        "запусти",
        "открыть",
        "запустить",
        "открывай",
        "создай",
    ] {
        let Some(rest) = phrase.strip_prefix(verb).map(str::trim_start) else {
            continue;
        };
        for target in [
            "блокнот",
            "блок нот",
            "блок-нот",
            "блог нот",
            "блокнотик",
            "блогнот",
            "блок ноту",
            "блокноте",
            "блокнота",
            "мне блокнот",
            "новый блокнот",
            "приложение блокнот",
            "блакнот",
            "блок нод",
        ] {
            let Some(rest) = rest.strip_prefix(target) else {
                continue;
            };
            let tail = rest.trim_start_matches([' ', ',']);
            if tail.is_empty() || tail == "пожалуйста" {
                return Some(String::new());
            }
            let tail = tail.strip_prefix("и ").unwrap_or(tail).trim_start();
            let tail = tail.strip_prefix("там ").unwrap_or(tail).trim_start();
            if ![
                "напечатай ",
                "напиши ",
                "введи ",
                "набери ",
                "напечатать ",
                "напечатайте ",
                "напиши мне ",
                "запиши ",
            ]
            .iter()
            .any(|p| tail.starts_with(p))
            {
                continue;
            }
            let offset = lower.trim_end_matches(['.', '!', '?']).chars().count() - tail.chars().count();
            let suffix = raw.trim().chars().skip(offset).collect::<String>();
            let plan = local(&spoken(&suffix))?;
            if plan.len() == 1 && plan[0]["action"] == "type" {
                return plan[0]["value"].as_str().map(str::to_owned);
            }
        }
    }
    None
}
pub fn local(task: &str) -> Option<Vec<Value>> {
    let raw = task.trim();
    let lower = raw.to_lowercase();
    let s = lower.trim_end_matches(['.', '!', '?']).trim();
    if s.is_empty() {
        return None;
    }
    let key = match s {
        "выдели всё" | "выдели все" | "выделить всё" | "выделить все" => {
            "ctrl+a"
        }
        "скопируй" | "копировать" => "ctrl+c",
        "вставь" | "вставить" => "ctrl+v",
        "сохрани" | "сохранить" => "ctrl+s",
        "отмени действие" | "отмени последнее действие" => "ctrl+z",
        "нажми ввод" | "нажми энтер" | "энтер" | "ввод" | "новая строка" => {
            "enter"
        }
        "следующее окно" | "переключи окно" | "переключись на другое окно" => {
            "alt+tab"
        }
        "закрой окно" => "alt+f4",
        "закрой вкладку" => "ctrl+w",
        "новая вкладка" | "открой новую вкладку" => "ctrl+t",
        "вправо" | "стрелка вправо" => "right",
        "влево" | "стрелка влево" => "left",
        "вверх" => "up",
        "вниз" => "down",
        "пробел" => "space",
        "удали символ" | "бекспейс" => "backspace",
        "удали выделенное" => "forwarddelete",
        "эскейп" => "escape",
        "в начало строки" => "home",
        "в конец строки" => "end",
        "в начало документа" => "ctrl+home",
        "в конец документа" => "ctrl+end",
        "обнови" | "обнови страницу" | "обновить страницу" => "f5",
        "назад" | "страница назад" => "alt+left",
        "вперёд" | "вперед" | "страница вперёд" | "страница вперед" => {
            "alt+right"
        }
        "сверни окно" => "win+down",
        "разверни окно" => "win+up",
        "найти" => "ctrl+f",
        "перейди в адресную строку" | "адресная строка" => "ctrl+l",
        _ => "",
    };
    if !key.is_empty() {
        return Some(press(key));
    }
    if let Some(n) = number(s) {
        return Some(vec![action("type", &n.to_string())]);
    }
    if s == "прокрути вниз" || s == "прокрути вверх" {
        return Some(vec![action("scroll", if s.ends_with("вниз") { "-5" } else { "5" })]);
    }
    for prefix in [
        "напечатай слово ",
        "напечатать слово ",
        "введи слово ",
        "напиши слово ",
        "замени на слово ",
        "напечатай текст ",
        "напиши текст ",
        "напечатать текст ",
        "набери слово ",
        "напишите слово ",
        "напечатайте слово ",
        "напечатайте ",
        "запиши слово ",
        "запиши ",
        "напиши ",
        "набери ",
        "напечатай ",
        "напечатать ",
        "введи текст ",
        "набери текст ",
        "введи ",
        "замени на ",
    ] {
        if lower.starts_with(prefix) {
            let text = raw.get(prefix.len()..)?.trim().trim_matches(['«', '»', '"']);
            if !text.is_empty() {
                return Some(vec![action("type", text)]);
            }
        }
    }
    if s.contains(" и ") || s.contains(" затем ") || s.contains(" потом ") {
        return None;
    }
    for prefix in ["переключись в ", "переключи на ", "переключиться на ", "перейди на "]
    {
        if let Some(target) = s.strip_prefix(prefix).and_then(named_app) {
            return Some(vec![action("switch", target)]);
        }
    }
    for (prefix, kind) in [
        ("переключись на ", "switch"),
        ("перейди в ", "switch"),
        ("запусти ", "open"),
        ("открой ", "open"),
        ("открыть ", "open"),
        ("откройте ", "open"),
        ("запустить ", "open"),
    ] {
        let Some(name) = s.strip_prefix(prefix) else { continue };
        if let Some(known) = named_app(name) {
            return Some(vec![action(kind, known)]);
        }
        if !name.is_empty()
            && name.chars().all(|c| c.is_alphanumeric() || " _-.".contains(c))
            && !name.contains(" в ")
            && !name.contains(" на ")
            && !name.contains(".ру")
            && !name.contains(".com")
        {
            return Some(vec![action(kind, name)]);
        }
    }
    None
}
fn events(a: &Value, bounds: [f64; 4]) -> Result<Vec<E>, String> {
    let kind = a["action"].as_str().ok_or("Нет действия")?;
    let v = a["value"].as_str().unwrap_or("");
    let mut out = Vec::new();
    match kind {
        "type" if !v.is_empty() && !v.contains('\0') => out.push(E::Unicode { text: v.into() }),
        "press" => {
            let combo = v.to_ascii_lowercase();
            let names = combo
                .split('+')
                .map(|k| match k.trim() {
                    "delete" => "forwarddelete",
                    "control" => "ctrl",
                    "windows" => "win",
                    x => x,
                })
                .collect::<Vec<_>>();
            if names.len() > 6
                || names.is_empty()
                || names.iter().any(|s| s.is_empty() || keys::virtual_key(s).is_err())
            {
                return Err("Неизвестное сочетание клавиш".into());
            }
            if names.contains(&"win") && (names.contains(&"r") || names.contains(&"l")) {
                return Err("Системное сочетание недоступно".into());
            }
            for name in &names {
                out.push(E::KeyDown { key: name.to_string() })
            }
            for name in names.iter().rev() {
                out.push(E::KeyUp { key: name.to_string() })
            }
        }
        "scroll" => {
            let n = v
                .parse::<i64>()
                .ok()
                .filter(|v| (-30..=30).contains(v))
                .ok_or("Прокрутка")?;
            out.push(E::Scroll { dx: 0, dy: n })
        }
        "click" | "move" | "right_click" | "double_click" => {
            let axis = |k: &str, i: usize| -> Result<f64, String> {
                let n = a[k]
                    .as_u64()
                    .filter(|n| *n <= 1000)
                    .ok_or("Координата за границей экрана")?;
                Ok(bounds[i] + (n as f64 * (bounds[i + 2] - 1.) / 1000.).round())
            };
            out.push(E::MouseMove {
                x: axis("x", 0)?,
                y: axis("y", 1)?,
            });
            let button = if kind == "right_click" {
                Button::Right
            } else {
                Button::Left
            };
            if kind != "move" {
                for _ in 0..if kind == "double_click" { 2 } else { 1 } {
                    out.push(E::MouseDown { button });
                    out.push(E::MouseUp { button })
                }
            }
        }
        _ => return Err("Неизвестное действие".into()),
    }
    Ok(out)
}
pub fn dispatch(input: &mut dyn Input, a: &Value, bounds: [f64; 4]) -> Result<(), String> {
    let kind = a["action"].as_str().ok_or("Нет команды")?;
    let v = a["value"].as_str().unwrap_or("");
    if matches!(kind, "open" | "switch") {
        if v.trim().is_empty() || v.to_lowercase().starts_with("switch to ") || v.contains(['\\', '/', ':', '"']) {
            return Err("Нужно имя программы".into());
        }
        input.open_app(&if kind == "switch" {
            format!("Switch to {v}")
        } else {
            v.into()
        })?;
    } else {
        let ev = events(a, bounds)?;
        let res = input.post(&ev, Mode::Drive, None);
        let released = input.release_all();
        res?;
        released?;
    }
    Ok(())
}
// Local utterances run in order. A correction invalidates an in-flight cloud
// plan. Explicit cancellation or dictation handoff invalidates both queues.
fn superseded(remote: bool, id: u64, latest: u64, epoch: u64, active: u64) -> bool {
    epoch != active || (remote && id != latest)
}
pub struct Drive {
    pub stop: Arc<AtomicBool>,
    pub generation: Arc<AtomicU64>,
    pub epoch: u64,
    pub sequence: Arc<AtomicU64>,
    pub current: u64,
    pub verified_note: bool,
    pub(super) origin: Option<super::voice::Origin>,
    pub local_only: bool,
    remote: bool,
    input: WinInput,
    monitor: Monitor,
    arbiter: InputArbiter,
}
impl Drop for Drive {
    fn drop(&mut self) {
        let _ = self.input.release_all();
    }
}
impl Drive {
    pub fn new(stop: Arc<AtomicBool>) -> Result<Self, String> {
        Ok(Self {
            stop,
            generation: Arc::new(AtomicU64::new(0)),
            epoch: 0,
            sequence: Arc::new(AtomicU64::new(0)),
            current: 0,
            verified_note: false,
            origin: None,
            local_only: false,
            remote: false,
            input: WinInput::default(),
            monitor: Monitor::start()?,
            arbiter: InputArbiter::new(),
        })
    }
    pub fn check(&mut self, busy: bool) -> Result<(), String> {
        self.check_internal(busy, false)
    }
    fn check_waiting(&mut self) -> Result<(), String> {
        // While awaiting a cloud reply, ignore stray RDP pointer jitter so the
        // turn is not needlessly aborted; clicks, keys, scrolls, Esc x2 and
        // voice "стоп"/"отмена" still interrupt immediately.
        self.check_internal(true, true)
    }
    fn check_internal(&mut self, busy: bool, ignore_mouse_move: bool) -> Result<(), String> {
        let mut interrupted = false;
        for event in self.monitor.drain() {
            if ignore_mouse_move && matches!(event.kind, UserEventKind::MouseMove) {
                continue;
            }
            match self.arbiter.observe(event, busy) {
                Decision::KillAll => self.stop.store(true, SeqCst),
                Decision::Interrupt => interrupted = true,
                _ => (),
            }
        }
        if busy && self.origin.as_ref().is_some_and(|origin| !origin.valid()) {
            return Err("Окно, ввод или микрофон изменились. Повторите команду в нужном окне.".into());
        }
        if self.stop.load(SeqCst)
            || busy
                && (interrupted
                    || superseded(
                        self.remote,
                        self.current,
                        self.sequence.load(SeqCst),
                        self.epoch,
                        self.generation.load(SeqCst),
                    ))
        {
            interrupt_typing();
            return Err("Действие прервано".into());
        }
        Ok(())
    }
    fn wait(&mut self, ms: u64) -> Result<(), String> {
        let until = std::time::Instant::now() + Duration::from_millis(ms.min(5000));
        while std::time::Instant::now() < until {
            self.check(true)?;
            thread::sleep(Duration::from_millis(10))
        }
        Ok(())
    }
    fn active_calculator() -> bool {
        let hwnd = unsafe { GetForegroundWindow() };
        let pid = freefall_windows::win::probe::owner_of(hwnd).0;
        freefall_windows::win::probe::image_path(pid).is_some_and(|p| {
            [
                "\\calculatorapp.exe",
                "\\calculator.exe",
                "\\win32calc.exe",
                "\\calc.exe",
            ]
            .iter()
            .any(|s| p.to_lowercase().ends_with(s))
        })
    }
    fn reuse_window(&mut self, target: &str) -> Result<bool, String> {
        use freefall_windows::win::{input::activate_window, monitor::user_input_count, probe};
        // Explorer also owns the shell. The generic browser depends on the
        // registered default. Let Windows resolve both via the normal launcher.
        if matches!(target, "проводник" | "браузер") {
            return Ok(false);
        }
        let before = user_input_count();
        // SAFETY: read-only foreground snapshot, checked again before activation.
        let front = unsafe { GetForegroundWindow() };
        let mut best = None;
        for w in probe::raw_windows().into_iter().filter(|w| w.visible && !w.cloaked && !w.tool) {
            if (!w.iconic && !w.on_screen()) || w.class == "#32770"
                || target == "блокнот" && !w.class.eq_ignore_ascii_case("Notepad") && w.class != "ApplicationFrameWindow"
            {
                continue;
            }
            let h = probe::hwnd(w.hwnd);
            let pid = probe::owner_of(h).0;
            if !probe::image_path(pid).is_some_and(|path| target_image(target, &path, || package_family(pid)))
                || !w.iconic && !window_visible(h)
            {
                continue;
            }
            let Some(created) = probe::start_time(pid) else { continue };
            if best.is_none() || h == front {
                best = Some((h, pid, created));
            }
            if h == front {
                break;
            }
        }
        let Some((h, pid, created)) = best else { return Ok(false) };
        let valid = || before != u64::MAX && before == user_input_count()
            && probe::owner_of(h).0 == pid && probe::start_time(pid) == Some(created)
            && probe::image_path(pid).is_some_and(|path| target_image(target, &path, || package_family(pid)));
        self.check(true)?;
        if !valid() || unsafe { GetForegroundWindow() } != front {
            return Err("Окно или ввод изменились. Повторите команду.".into());
        }
        if front == h && window_visible(h) {
            return Ok(true);
        }
        // One activation, no title matching, Alt+Tab or launch on failure.
        activate_window(h);
        let until = std::time::Instant::now() + Duration::from_millis(220);
        while std::time::Instant::now() < until && (unsafe { GetForegroundWindow() } != h || !window_visible(h)) {
            if self.stop.load(SeqCst) || before != user_input_count() {
                return Err("Действие прервано".into());
            }
            thread::sleep(Duration::from_millis(10));
        }
        if unsafe { GetForegroundWindow() } != h || !window_visible(h) || !valid() {
            return Err("Не удалось подтвердить переход в открытое окно.".into());
        }
        Ok(true)
    }
    fn execute(&mut self, a: &Value, bounds: [f64; 4]) -> Result<(), String> {
        if matches!(a["action"].as_str(), Some("open" | "switch")) {
            apps::init()
        }
        self.check(true)?;
        if !self.remote
            && a["action"] == "press"
            && a["value"] == "ctrl+a"
            && self
                .input
                .select_classic_notepad(|| self.stop.load(SeqCst) || self.epoch != self.generation.load(SeqCst)
                    || self.origin.as_ref().is_some_and(|origin| !origin.valid()))?
        {
            return Ok(());
        }
        if a["action"] == "type"
            && let Some(text) = a["value"].as_str()
            && self.input.type_classic_notepad(text, || {
                self.stop.load(SeqCst)
                    || self.origin.as_ref().is_some_and(|origin| !origin.valid())
                    || superseded(
                        self.remote,
                        self.current,
                        self.sequence.load(SeqCst),
                        self.epoch,
                        self.generation.load(SeqCst),
                    )
            })?
        {
            self.verified_note = true;
            return Ok(());
        }
        dispatch(&mut self.input, a, bounds)
    }
    pub fn execute_task(&mut self, cfg: &Settings, task: &str, emit: &mut impl FnMut(String)) -> Result<(), String> {
        self.check(false)?;
        self.remote = false;
        self.verified_note = false;
        if let Some(target) = reopen_target(task)
            && self.reuse_window(target)?
        {
            return Ok(());
        }
        let mut steps = local(task);
        let foreground = unsafe { GetForegroundWindow() };
        let own = freefall_windows::win::probe::pid_of(foreground) == std::process::id();
        let self_dictation = own
            && steps.as_ref().is_some_and(|p| p.len() == 1 && p[0]["action"] == "type")
            && ["напечат", "напиш", "введи ", "набери ", "запиши "]
                .iter()
                .any(|v| task.trim().to_lowercase().starts_with(v));
        let note = note_request(task).or_else(|| {
            if self_dictation {
                steps.as_ref()?[0]["value"].as_str().map(str::to_owned)
            } else {
                None
            }
        });
        if let Some(text) = note {
            let old = unsafe { GetForegroundWindow() };
            self.execute(&action("open", "блокнот"), [0.; 4])?;
            let top = unsafe { GetForegroundWindow() };
            let pid = freefall_windows::win::probe::pid_of(top);
            if top == old
                || !freefall_windows::win::probe::image_path(pid)
                    .is_some_and(|p| p.to_lowercase().ends_with(r"\notepad.exe"))
            {
                return Err("Не удалось подтвердить новое окно Блокнота. Ввод остановлен.".into());
            }
            if !text.is_empty() {
                // Require an empty, newly opened classic Edit. Never fall back to typing into another app.
                if let Some(origin) = self.origin.as_mut() {
                    origin.retarget(top.0 as isize);
                }
                self.check(true)?;
                if unsafe { GetForegroundWindow() } != top
                    || !self.input.type_new_note(&text, top, || {
                        self.stop.load(SeqCst) || self.epoch != self.generation.load(SeqCst)
                            || self.origin.as_ref().is_some_and(|origin| !origin.valid())
                    })?
                {
                    return Err("Новый Блокнот открыт. Выберите пустую строку и повторите диктовку.".into());
                }
                self.verified_note = true;
            }
            return Ok(());
        }
        if steps.is_none() && Self::active_calculator() {
            steps = arithmetic(&task.trim().to_lowercase())
        }
        // Reject before minimizing or constructing a screen capture. This session
        // cannot invoke either the saved API provider or the Codex subscription.
        if steps.is_none() && self.local_only {
            return Err("Локальная команда не распознана. Повторите или уточните.".into());
        }
        // Never send local blind hotkeys or typing into WinDive's own controls.
        // For cloud Computer Use tasks (`steps.is_none()`), minimize WinDive so
        // the underlying desktop/browser becomes visible and actionable immediately.
        let own_now = freefall_windows::win::probe::pid_of(unsafe { GetForegroundWindow() }) == std::process::id();
        if own_now {
            if let Some(ref list) = steps {
                if !list
                    .iter()
                    .all(|a| matches!(a["action"].as_str(), Some("open" | "switch")))
                {
                    return Err("Выберите окно приложения и повторите команду.".into());
                }
            } else {
                let fg = unsafe { GetForegroundWindow() };
                unsafe {
                    let _ = ShowWindowAsync(fg, SW_MINIMIZE);
                }
                self.wait(150)?;
            }
        }
        if let Some(steps) = steps {
            for a in steps {
                self.execute(&a, [0.; 4])?
            }
            return Ok(());
        }
        self.remote = true;
        self.check(true)?;
        settings::validate(cfg)?;
        if !cfg.codex && cfg.key.is_empty() && !cfg.endpoint.starts_with("http://") {
            return Err("Для этой команды нужен ключ модели с изображениями".into());
        }
        // Own WinCapture locally for the duration of this cloud task so it is
        // automatically dropped on return/error, leaving DWM/WARP 100% idle over RDP.
        let mut cap = WinCapture::new(None)?;
        let mut history = Vec::<String>::new();
        let mut progress = Progress::default();
        loop {
            self.check_waiting()?;
            cap.refresh();
            cap.discard_pending();
            let bounds = cap.display_bounds(1).ok_or("Экран недоступен")?;
            // A reply only applies to the foreground in which the image was taken.
            let observed = unsafe { GetForegroundWindow() };
            let frame = cap.grab(
                1,
                &CapturePlan {
                    region: bounds,
                    keep: None,
                    windows: None,
                },
            )?;
            let (tx, rx) = mpsc::sync_channel(1);
            let mut c = cfg.clone();
            if c.codex {
                c.key.clear();
            }
            // Cancellation of this command must also cancel its Codex/HTTP worker.
            struct CancelOnDrop(Arc<AtomicBool>);
            impl Drop for CancelOnDrop {
                fn drop(&mut self) {
                    self.0.store(true, SeqCst)
                }
            }
            let guard = CancelOnDrop(Arc::new(AtomicBool::new(false)));
            let canceled = guard.0.clone();
            let task = task.to_owned();
            let recent = history.join("\n");
            emit("Анализирую экран…".into());
            self.check_waiting()?;
            let frame_hash = super::settings::digest(&frame.jpeg)?;
            thread::spawn(move || {
                let _ = tx.send(brain::plan_steps(&c, &task, &recent, &frame.jpeg, &canceled));
            });
            let actions = loop {
                self.check_waiting()?;
                match rx.recv_timeout(Duration::from_millis(20)) {
                    Ok(r) => break r?,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    Err(_) => return Err("Прерван запрос к модели".into()),
                }
            };
            self.check_waiting()?;
            let mut executed = 0;
            let serialized = serde_json::to_string(&actions).map_err(|_| "Некорректный план")?;
            progress.observe(frame_hash, &serialized, actions.iter().all(|a| a["action"] == "wait"))?;
            if unsafe { GetForegroundWindow() } != observed {
                return Err("Во время ответа модели сменилось окно. Повторите команду в нужном окне.".into());
            }
            // Validate all shortcuts and pointer events before sending the first.
            for a in &actions {
                if !matches!(
                    a["action"].as_str(),
                    Some("wait" | "done" | "error" | "open" | "switch")
                ) {
                    events(a, bounds)?;
                }
            }
            for a in &actions {
                if unsafe { GetForegroundWindow() } != observed {
                    break;
                }
                executed += 1;
                let kind = a["action"].as_str().unwrap_or_default();
                let value = a["value"].as_str().unwrap_or_default();
                match kind {
                    "done" => {
                        emit(if value.is_empty() {
                            "Готово.".into()
                        } else {
                            value.to_owned()
                        });
                        return Ok(());
                    }
                    "error" => return Err(value.to_owned()),
                    "wait" => self.wait(value.parse().unwrap_or(400))?,
                    _ => {
                        // Never execute blind input into WinDive's own window.
                        if !matches!(kind, "open" | "switch")
                            && freefall_windows::win::probe::pid_of(unsafe { GetForegroundWindow() })
                                == std::process::id()
                        {
                            return Err("Фокус вернулся на WinDive. Команда остановлена".into());
                        }
                        self.execute(a, bounds)?;
                        self.wait(if matches!(kind, "open" | "switch") {
                            450
                        } else if actions.len() > 1 {
                            90
                        } else {
                            140
                        })?;
                    }
                }
            }
            if history.len() == 12 {
                history.remove(0);
            }
            if executed == 0 {
                return Err("Фокус окна изменился.".into());
            }
            // Never report actions skipped after a window transition as completed.
            let performed = serde_json::to_string(&actions[..executed]).map_err(|_| "Некорректная история")?;
            history.push(performed.chars().take(320).collect());
        }
    }
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn open_gently_normalizes_only_recognized_targets() {
        for (phrase, kind, name) in [
            ("Открой мне браузер", "open", "браузер"),
            ("Открой калькулятор, пожалуйста.", "open", "калькулятор"),
            ("Переключи на Эксель", "switch", "эксель"),
            ("Перейди на Word", "switch", "ворд"),
            ("Переключись в Microsoft Excel", "switch", "эксель"),
            ("Открой приложение Paint", "open", "paint"),
        ] {
            assert_eq!(local(phrase), Some(vec![action(kind, name)]), "{phrase}");
        }
        for phrase in ["Открой калькулятор и Проводник", "Открой мне cmd, пожалуйста", "Перейди на настройки сети"] {
            assert!(local(phrase).is_none(), "{phrase}");
        }
    }
    #[test]
    fn reopen_is_never_used_for_creation_or_dictation() {
        assert_eq!(reopen_target("Открой блокнот."), Some("блокнот"));
        assert_eq!(reopen_target("Откройте мне Калькулятор, пожалуйста!"), Some("калькулятор"));
        for phrase in [
            "Запусти Блокнот", "Создай Блокнот", "Открой новый Блокнот",
            "Открой блокнот и напечатай слово Маяк", "Напечатай текст открой блокнот",
            "Открой Блокнот и закрой окно", "Открой какой-то Блокнот",
        ] {
            assert!(reopen_target(phrase).is_none(), "{phrase}");
        }
    }
    #[test]
    fn reuse_matches_exact_images_not_substrings() {
        let root = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join("System32");
        for (app, exe) in [("блокнот", "NOTEPAD.EXE"), ("калькулятор", "win32calc.exe"), ("paint", "mspaint.exe")] {
            assert!(target_image(app, &root.join(exe).to_string_lossy(), || None));
            assert!(!target_image(app, &format!(r"C:\Temp\{exe}"), || None));
        }
        assert!(!target_image("калькулятор", r"C:\Apps\OtherCalculatorApp.exe", || None));
        assert!(!target_image("блокнот", r"C:\Apps\notepad.exe.bak", || None));
        assert!(!target_image("браузер", r"C:\Apps\chrome.exe", || None));
    }
    #[test]
    fn store_accessories_need_the_expected_windows_identity() {
        let calc = || Some("Microsoft.WindowsCalculator_8wekyb3d8bbwe".to_owned());
        let note = || Some("Microsoft.WindowsNotepad_8wekyb3d8bbwe".to_owned());
        let image = r"D:\WindowsApps\Package\CalculatorApp.exe";
        assert!(target_image("калькулятор", image, calc));
        assert!(!target_image("калькулятор", image, note));
        assert!(!target_image("калькулятор", image, || None));
        assert!(target_image("блокнот", r"D:\WindowsApps\Package\Notepad.exe", note));
        assert!(!target_image("блокнот", r"D:\WindowsApps\Package\Notepad.exe", calc));
    }
    #[test]
    fn select_does_not_change_content() {
        let s = local("Выдели всё").unwrap();
        let ev = events(&s[0], [0.; 4]).unwrap();
        assert_eq!(ev.len(), 4);
        assert!(ev.iter().all(|e| matches!(e, E::KeyDown { .. } | E::KeyUp { .. })));
    }
    #[test]
    fn note_commands_require_a_real_target() {
        assert_eq!(note_request("Открой блокнот").as_deref(), Some(""));
        assert_eq!(
            note_request("Открой новый блокнот и напечатай слово Маяк").as_deref(),
            Some("Маяк")
        );
        assert_eq!(
            note_request("Пожалуйста, открой блок-нот и напиши слово Маяк").as_deref(),
            Some("Маяк")
        );
        assert!(note_request("Открой блокнот и закрой окно").is_none());
        assert!(note_request("Введи в Word").is_none());
    }
    #[test]
    fn spoken_prefixes_keep_payload() {
        assert_eq!(spoken("Напиши слово «Встреча»."), "напечатай слово Встреча");
        assert_eq!(spoken(r#"Напечатай слово "проверка"."#), "напечатай слово проверка");
        assert_eq!(spoken("Напечатай слово «да!»."), "напечатай слово да!");
        assert_eq!(spoken("Напечатай текст Вы готовы?"), "напечатай текст Вы готовы?");
        assert_eq!(spoken("Выдели всю."), "выдели всё");
        assert_eq!(spoken("Напечатай выдели всю"), "напечатай выдели всю");
        assert_eq!(spoken("Выдели всю строку"), "Выдели всю строку");
        assert_eq!(
            spoken("Виндайв, пожалуйста, напечатай: Март и Май!"),
            "напечатай Март и Май!"
        );
        assert_eq!(spoken("Напечатайте слово: Маяк"), "напечатай слово Маяк");
        assert!(partial(&spoken("Введи слово")));
        assert!(!partial(&spoken("Печатай слово один")));
    }
    #[test]
    fn split_dictation_uses_the_same_prefix_as_a_single_phrase() {
        for verb in [
            "Напиши",
            "Введи.",
            "Напечатайте!",
            "Печатай",
            "Набери…",
            "Виндайв, пожалуйста, запиши",
            "Напечатать",
            "Напишите",
            "Введите:",
        ] {
            let head = spoken(verb);
            assert_eq!(head, "напечатай");
            assert!(partial(&head));
            assert!(local(&head).is_none());
            let tail = spoken("слово Маяк");
            assert!(continuation(&head, &tail));
            assert_eq!(local(&format!("{head} {tail}")), Some(vec![action("type", "Маяк")]));
            assert!(continuation(&head, "один"));
            assert!(!continuation(&head, "открой калькулятор"));
            assert!(!continuation(&head, "закрой окно"));
        }
    }
    #[test]
    fn split_dictation_preserves_payload_across_three_segments() {
        let head = spoken("Введи");
        assert!(continuation(&head, "текст"));
        let prefix = format!("{head} текст");
        assert!(partial(&prefix));
        assert!(continuation(&prefix, "Май и Июнь!"));
        assert_eq!(
            local(&format!("{prefix} Май и Июнь!")),
            Some(vec![action("type", "Май и Июнь!")])
        );
        assert_eq!(spoken("Напиши слово Введи!"), "напечатай слово Введи!");
    }
    #[test]
    fn queue_keeps_local_commands() {
        assert!(!superseded(false, 1, 2, 0, 0));
        assert!(superseded(true, 1, 2, 0, 0));
        assert!(superseded(false, 1, 1, 0, 1));
        assert!(superseded(true, 2, 2, 0, 1));
    }
    #[test]
    fn dictation_stays_local() {
        for s in ["Напиши текст май и июнь", "Набери май и июнь", "Напечатай май и июнь"]
        {
            assert_eq!(local(s).unwrap()[0]["value"], "май и июнь");
        }
        assert_eq!(local("Открыть блокнот").unwrap()[0]["action"], "open");
    }
    #[test]
    fn utf8() {
        assert_eq!(local("Напечатай слово Проверка").unwrap()[0]["value"], "Проверка");
        assert!(local("Открой Блокнот и введи тест").is_none())
    }
    #[test]
    fn edges() {
        let mut a = json!({"action":"click","x":1000,"y":0});
        assert_eq!(
            events(&a, [-1920., 0., 1920., 1080.]).unwrap()[0],
            E::MouseMove { x: -1., y: 0. }
        );
        a["x"] = 1001.into();
        assert!(events(&a, [0.; 4]).is_err())
    }
    #[test]
    fn calc() {
        let r = arithmetic("умножь шесть на семь").unwrap();
        assert_eq!(r[1]["value"], "6");
        assert_eq!(r[2]["value"], "multiply");
        assert_eq!(r[3]["value"], "7");
    }
    #[test]
    fn split_number_stays_with_its_command() {
        for (head, tail) in [
            ("умножь шесть", "на семь"),
            ("умножь шесть на", "семь"),
            ("умножить 6 на", "7"),
        ] {
            assert!(partial(head) && continuation(head, tail));
            assert_eq!(
                arithmetic(&format!("{head} {tail}")),
                arithmetic("умножь шесть на семь")
            );
        }
        assert!(continuation("напечатай слово", "один"));
        assert!(!continuation("напечатай слово", "открой блокнот"));
        assert!(!continuation("умножь шесть на", "семь и закрой окно"));
        assert!(!continuation("открой", "семь"));
    }
    #[test]
    fn accessory_switches_use_canonical_names() {
        for command in ["Переключись на блок-нот", "Перейди в блог нот", "Переключись в Блокнот"]
        {
            assert_eq!(local(command), Some(vec![action("switch", "блокнот")]));
        }
        assert_eq!(
            local("Переключи на калькулятор"),
            Some(vec![action("switch", "калькулятор")])
        );
        assert_eq!(local("Переключи на браузер"), Some(vec![action("switch", "браузер")]));
        assert_eq!(local("Открой браузер"), Some(vec![action("open", "браузер")]));
        assert!(local("Переключи на настройки сети").is_none());
        assert!(local("Перейди на Блокнот и закрой окно").is_none());
    }
}

#[test]
fn long_work_is_not_a_loop() {
    let mut p = Progress::default();
    for n in 0..100u8 {
        p.observe([n; 32], "same action", false).unwrap();
    }
    for _ in 0..2 {
        p.observe([1; 32], "a", false).unwrap();
        p.observe([2; 32], "b", false).unwrap();
    }
    assert!(p.observe([1; 32], "a", false).is_err());
    let mut p = Progress::default();
    for n in 0..50u8 {
        p.observe([n; 32], "wait", true).unwrap();
    }
    for _ in 0..7 {
        p.observe([7; 32], "wait", true).unwrap();
    }
    assert!(p.observe([7; 32], "wait", true).is_err());
}
