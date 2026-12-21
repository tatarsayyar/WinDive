pub(crate) mod agent;
mod cdp;
pub(crate) use cdp::browser_path;
pub(crate) mod steer;
pub(crate) use cdp::OwnedBrowser;
pub(crate) mod session;
mod window;
mod draft;
pub(crate) fn directed_draft(task: &str) -> bool { draft::parse(task).is_some() }
mod password;
mod goal;
pub(crate) use session::{private_display, private_text};

pub(crate) fn ai_configured(cfg: &Settings) -> bool { validate_planner(cfg).is_ok() }
pub(crate) fn own_command(task: &str) -> bool {
    matches!(window::command(task), Some(window::Action::Show | window::Action::Hide))
}

use super::{Settings, apps, brain, settings};
pub(super) use agent::sensitive;
use crate::platform::{
    backend::Input,
    lines::Button,
    plan::PlannedEvent as E,

};
use crate::platform::{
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
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

// No limit on productive work. Keep only hashes in this rolling window.
#[derive(Default)]
struct Progress {
    recent: std::collections::VecDeque<([u8; 32], [u8; 32])>,
    waiting: usize,
    clicks: agent::ClickGuard,
}
impl Progress {
    fn observe(&mut self, image: [u8; 32], plan: &str, waiting: bool) -> Result<(), String> {
        let item = (image, super::settings::digest(plan.as_bytes())?);
        // A caret, spinner or clock must not reset the wait-only loop guard.
        self.waiting = if waiting { self.waiting + 1 } else { 0 };
        if self.waiting >= 8 || (!waiting && self.recent.iter().filter(|t| **t == item).count() >= 2) {
            return Err("Действия повторяются без результата. Уточните команду.".into());
        }
        if self.recent.len() == 20 {
            self.recent.pop_front();
        }
        self.recent.push_back(item);
        Ok(())
    }
}

#[test]
fn animation_does_not_restart_a_wait_loop() {
    let mut progress = Progress::default();
    for frame in 0..7 { progress.observe([frame;32],"wait",true).unwrap(); }
    assert!(progress.observe([8;32],"wait",true).is_err());
    progress.observe([9;32],"press",false).unwrap();
    progress.observe([10;32],"wait",true).unwrap();
}

fn validate_planner(cfg: &Settings) -> Result<(), String> {
    if cfg.provider != settings::Provider::Api || cfg.key.trim().is_empty() && !cfg.endpoint.starts_with("http://") {
        return Err(crate::i18n::bi(
            "No API key. Open Settings → API key and save your key.",
            "Нет ключа API. Откройте Настройки → Ключ API и сохраните ключ.",
        ).into());
    }
    settings::validate(cfg)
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
            // Explicit formatting commands. Plain dictation keeps its original case.
            if let Some(value) = rest.to_lowercase().strip_prefix("число ")
                && let Some(n) = number(value.trim_end_matches(['.', '!', '?']))
            {
                return format!("напечатай {n}");
            }
            if let Some(value) = rest.strip_prefix("с большой буквы")
                && value.starts_with(sep)
            {
                let text = value
                    .trim_start_matches(sep)
                    .trim_end_matches(['.', '!', '?'])
                    .trim_matches(['«', '»', '"']);
                let mut chars = text.chars();
                if let Some(first) = chars.next()
                    && text.chars().all(char::is_alphabetic)
                {
                    return format!("напечатай слово {}{}", first.to_uppercase(), chars.as_str());
                }
            }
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

pub(crate) fn accessory_name(name: &str) -> Option<&'static str> {
    match name {
        "колкулятор" | "калкулятор" | "калькулятор" | "calculator" | "calc" => {
            Some("калькулятор")
        }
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
    let s = s
        .strip_suffix(", пожалуйста")
        .or_else(|| s.strip_suffix(" пожалуйста"))
        .unwrap_or(s)
        .trim_end();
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

pub(crate) fn package_family(pid: u32) -> Option<String> {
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

pub(crate) fn target_image(target: &str, image: &str, family: impl FnOnce() -> Option<String>) -> bool {
    let Some(file) = std::path::Path::new(image).file_name().and_then(|f| f.to_str()) else {
        return false;
    };
    let expected = match (target, file.to_ascii_lowercase().as_str()) {
        ("браузер", _) => return apps::is_default_browser(image),
        ("блокнот", "notepad.exe") => "Microsoft.WindowsNotepad_8wekyb3d8bbwe",
        ("калькулятор", "win32calc.exe" | "calc.exe" | "calculator.exe" | "calculatorapp.exe") => {
            "Microsoft.WindowsCalculator_8wekyb3d8bbwe"
        }
        ("paint", "mspaint.exe") => "Microsoft.Paint_8wekyb3d8bbwe",
        ("ворд", "winword.exe")
        | ("эксель", "excel.exe")
        | ("хром", "chrome.exe")
        | ("эдж", "msedge.exe")
        | ("телеграм", "telegram.exe") => return true,
        _ => return false,
    };
    if let Some(root) = std::env::var_os("SystemRoot").map(std::path::PathBuf::from)
        && root.is_absolute()
        && (root
            .join("System32")
            .join(file)
            .to_string_lossy()
            .eq_ignore_ascii_case(image)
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
        IsWindowVisible(h).as_bool()
            && !IsIconic(h).as_bool()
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
// Accept a complete, literal web address. Never invent a domain from speech,
// run a shell protocol or treat an ambiguous sentence as navigation.
fn web_address(raw: &str) -> Option<String> {
    let lower = raw.to_lowercase();
    let url = [
        "открой адрес ",
        "открой сайт ",
        "перейди по адресу ",
        "открой ",
        "перейди на ",
    ]
    .iter()
    .find_map(|p| lower.starts_with(p).then(|| raw.get(p.len()..)).flatten())
    .unwrap_or(raw);
    let (scheme, rest) = if let Some(rest) = url.strip_prefix("https://") {
        ("https", rest)
    } else if let Some(rest) = url.strip_prefix("http://") {
        ("http", rest)
    } else if url.len() < raw.len() {
        ("https", url)
    } else {
        return None;
    };
    let host = rest.split(['/', '?', '#']).next()?;
    let domain = if let Some((name, port)) = host.split_once(':') {
        if !port.parse::<u16>().is_ok_and(|n| n > 0) {
            return None;
        }
        name
    } else {
        host
    };
    if scheme == "https"
        && !url.starts_with("https://")
        && !lower.starts_with("открой сайт ")
        && !lower.starts_with("открой адрес ")
        && !lower.starts_with("перейди по адресу ")
        && !matches!(
            domain.rsplit('.').next(),
            Some("ru" | "рф" | "com" | "net" | "org" | "io" | "dev" | "edu" | "gov")
        )
    {
        return None;
    }
    if !domain.contains('.')
        || domain.split('.').any(|part| {
            part.is_empty()
                || part.starts_with('-')
                || part.ends_with('-')
                || !part.chars().all(|c| c.is_alphanumeric() || c == '-')
        })
        || !domain
            .rsplit('.')
            .next()
            .is_some_and(|s| s.chars().count() >= 2 && (s.chars().all(char::is_alphabetic) || s.starts_with("xn--")))
        || domain.to_lowercase().ends_with(".exe")
        || url.contains(['\\', '"', '<', '>'])
        || url.chars().any(|c| c.is_control() || c.is_whitespace())
    {
        return None;
    }
    Some(format!("{scheme}://{rest}"))
}

fn compound_input(text:&str)->bool {
    let t=text.trim();
    // Explicitly quoted literals and dictation are data even when the text
    // contains imperative verbs. Do not split arbitrary prose at punctuation.
    if t.strip_prefix('«').and_then(|s|s.strip_suffix('»')).is_some_and(|s| !s.contains('»'))
        || t.strip_prefix('"').and_then(|s|s.strip_suffix('"')).is_some_and(|s| !s.contains('"')) {return false;}
    let lower=t.to_lowercase();
    [" и сохрани", " затем ", " потом ", ". сохрани", ". затем", ". переключись", " и нажми ", " и прочитай ", " и переключись "]
        .iter().any(|p|lower.contains(p))
        || ["в ","во ","на ","из ","in ","into ","to ","две строки:"].iter().any(|p|lower.starts_with(*p))
        || lower.split(|c:char| !c.is_alphabetic()).any(|w|matches!(w,
            "в"|"во"|"на"|"из"|"into"|"in"|"to"|"from"|"затем"|"после"|"then"|"сохрани"|"save"
            |"powerpoint"|"word"|"excel"|"notepad"|"браузере"|"слайде"|"таблице"|"презентации"))
        || goal::references(&lower)
}
#[test]
fn composed_requests_are_not_blind_dictation() {
    assert!(local("Напечатай в этом Блокноте две строки: лето и зима. Сохрани файл.").is_none());
    assert!(local("Напечатай тест и сохрани файл").is_none());
    assert_eq!(local("Напечатай «Прочитай и сохрани»").unwrap()[0]["value"],"Прочитай и сохрани");
    assert_eq!(local("Напечатай текст открой и сохрани").unwrap()[0]["value"],"открой и сохрани");
    for t in ["Введи итог в Excel","Напиши заголовок на слайде","Запиши две строки в Word",
        "Введи текст в браузере","Набери «тест» в окне «Черновик»","Напиши результат, затем переключись",
        "Напиши текст пример в Word","Введи слово пример на слайде"] {
        assert!(local(t).is_none(),"{t}");
    }
    assert_eq!(local("Введи «Встреча в Москве»").unwrap()[0]["value"],"Встреча в Москве");
}

pub fn local(task: &str) -> Option<Vec<Value>> {
    let raw = task.trim();
    let lower = raw.to_lowercase();
    let s = lower.trim_end_matches(['.', '!', '?']).trim();
    if s.is_empty() {
        return None;
    }
    if let Some(app) = accessory_name(s) {
        return Some(vec![action("open", app)]);
    }
    let key = match s {
        "выдели всё" | "выдели все" | "выделить всё" | "выделить все" => {
            "ctrl+a"
        }
        "скопируй" | "копировать" | "скопируй выделенное" => "ctrl+c",
        "громче" | "сделай громче" | "увеличь громкость" => "volumeup",
        "тише" | "сделай тише" | "уменьши громкость" => "volumedown",
        "переключи звук" => "mute",
        "открой параметры windows" | "открой параметры виндовс" | "открой настройки windows" => {
            "win+i"
        }
        "вставь" | "вставить" => "ctrl+v",
        "сохрани" | "сохранить" => "ctrl+s",
        "отмени действие" | "отмени последнее действие" => "ctrl+z",
        "подтверди ввод" | "нажми ввод" | "нажми энтер" | "энтер" | "ввод" | "новая строка" => {
            "enter"
        }
        "следующее окно" | "переключи окно" | "переключись на другое окно" => {
            "alt+tab"
        }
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
        "закрой окно" => "alt+f4",
        "сверни окно" => "win+down",
        "разверни окно" => "win+up",
        "ctrl+f" | "ctrl + f" | "control+f" | "нажми ctrl+f" | "нажми ctrl + f"
        | "найти" | "поиск" | "найди на странице" | "поиск на странице" | "открой поиск на странице" => {
            "ctrl+f"
        }
        "перейди в адресную строку" | "адресная строка" => "ctrl+l",
        _ => "",
    };
    if !key.is_empty() {
        return Some(press(key));
    }
    if let Some(n) = number(s) {
        return Some(vec![action("type", &n.to_string())]);
    }
    if matches!(
        s,
        "прокрути вниз"
            | "прокрути вверх"
            | "пролистай вниз"
            | "пролистай вверх"
            | "скролл вверх"
            | "скролл вниз"
    ) {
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
            let suffix=raw.get(prefix.len()..)?;
            let literal = prefix.ends_with("текст ") || prefix.ends_with("слово ");
            let directed=||suffix.split_whitespace().any(|p| matches!(p.to_lowercase().as_str(),
                "в"|"во"|"на"|"into"|"in"|"затем"|"потом"|"then"|"переключись"));
            if (!literal || directed()) && compound_input(suffix) {return None}
            let text = raw.get(prefix.len()..)?.trim().trim_matches(['«', '»', '"']);
            if !text.is_empty() {
                return Some(vec![action("type", text)]);
            }
        }
    }
    if let Some(url) = web_address(raw) {
        return Some(vec![action("open_url", &url)]);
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
#[test]
fn text_commands_are_local_without_any_provider() {
    for (task, kind, arg) in [
        ("открой блокнот", "open", "блокнот"),
        ("Открой Калькулятор.", "open", "калькулятор"),
        ("Ctrl+F", "press", "ctrl+f"),
        ("Нажми CTRL + F!", "press", "ctrl+f"),
        ("Поиск на странице", "press", "ctrl+f"),
    ] {
        assert!(crate::commands::parse(task).is_none(), "{task}");
        let plan = local(task).unwrap();
        assert_eq!(plan, [action(kind, arg)]);
        if kind == "press" {
            assert_eq!(events(&plan[0], [0.; 4]).unwrap().len(), 4);
        }
    }
    assert!(local("Ctrl+F и затем отправь отчёт").is_none());
    assert_eq!(local("Напечатай Ctrl+F").unwrap(), [action("type", "Ctrl+F")]);
    let cfg = Settings {
        provider: settings::Provider::Api,
        endpoint: "https://example.invalid/v1".into(),
        model: String::new(),
        key: String::new(),
        speech: String::new(),
        opencode_model: String::new(),
        light: false,
        lang: None,
        ui_lang: None,
    };
    assert!(validate_planner(&cfg).unwrap_err().contains("API"));
    assert!(!ai_configured(&cfg));
    let mut configured = cfg;
    configured.provider = settings::Provider::Codex;
    assert!(!ai_configured(&configured));
    configured.provider = settings::Provider::Api;
    configured.key = "test".into();
    configured.model = "test-model".into();
    assert!(ai_configured(&configured));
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
            if names.len() > 6 || names.is_empty() {
                return Err("Неизвестное сочетание клавиш".into());
            }
            let codes = names
                .iter()
                .map(|s| keys::virtual_key(s))
                .collect::<Result<Vec<_>, _>>()
                .map_err(|_| "Неизвестное сочетание клавиш".to_string())?;
            if keys::forbidden_system_chord(&codes) {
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
#[test]
fn system_chord_guard_checks_key_codes_and_preserves_dictation() {
    for alias in ["win", "Windows", "CMD", "meta", "command"] {
        for combo in [format!("{alias}+R"), format!("L + {alias}"), format!("ctrl+{alias}+r")] {
            assert!(events(&action("press", &combo), [0.; 4]).is_err(), "{combo}");
        }
    }
    for combo in ["ctrl+win", "win+i", "ctrl+l", "ctrl+r"] {
        let chord = events(&action("press", combo), [0.; 4]).unwrap();
        assert_eq!(chord.len(), 4);
    }
    assert!(events(&action("press", "ctrl++r"), [0.; 4]).is_err());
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
        let res = input.post(&ev);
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

// A newer speech event already owns its input snapshot. Explicit cancel,
// microphone handoff and steering interrupt typing at the source. A second
// increment here would invalidate the replacement while it waits in the queue.
fn interruption(stop: bool, takeover: bool, stale: bool) -> Option<(&'static str, bool)> {
    if stop {
        Some(("stop", true))
    } else if takeover {
        Some(("takeover", true))
    } else if stale {
        Some(("superseded", false))
    } else {
        None
    }
}

#[test]
fn supersession_preserves_next_input_but_never_masks_takeover() {
    assert!(!superseded(false, 1, 2, 4, 4));
    for stale in [superseded(true, 1, 2, 4, 4), superseded(false, 1, 1, 4, 5)] {
        assert_eq!(interruption(false, false, stale), Some(("superseded", false)));
        assert_eq!(interruption(false, true, stale), Some(("takeover", true)));
        assert_eq!(interruption(true, true, stale), Some(("stop", true)));
    }
    assert_eq!(interruption(false, false, false), None);
}
pub struct Drive {
    pub stop: Arc<AtomicBool>,
    pub generation: Arc<AtomicU64>,
    pub epoch: u64,
    pub sequence: Arc<AtomicU64>,
    pub current: u64,
    pub verified_note: bool,
    pub sent_text: bool,
    pub(super) origin: Option<super::voice::Origin>,
    pub local_only: bool,
    session_memory: session::Memory,
    pub(crate) redirected:bool,
    edit_risk: Option<isize>,
    browser:cdp::Browser,
    work:goal::Work,
    pub(crate) preview:Option<agent::prefetch::Cache>,
    planned: bool,
    remote: bool,
    input: WinInput,
    monitor: Monitor,
    pub nav: super::navigator::Navigator,
    pub result: Option<String>,
    caption: Option<(isize, String, Option<crate::overlay::Mark>)>,
    pub(crate) annotation: Option<crate::overlay::Mark>,
    pub trace: bool,
    physical: u64,
}
impl Drop for Drive {
    fn drop(&mut self) {
        let _ = self.input.release_all();
        // A worker can outlive its Drive. Keep the COM caches warm within a
        // session, but release them before the next user or window takes over.
        crate::duplex::clear_focus_cache();
        crate::panorama::clear_jpeg();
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
            sent_text: false,
            origin: None,
            local_only: false,
            session_memory: session::Memory::default(),
            redirected:false,
            edit_risk:None,
            browser:Default::default(),
            work:goal::Work::default(),
            preview:None,
            planned: false,
            remote: false,
            input: WinInput::default(),
            monitor: Monitor::start()?,
            nav: Default::default(),
            result: None,
            caption: None,
            annotation: None,
            trace: false,
            physical: 0,
        })
    }
    // The explicit bound-window diagnostic reads actual controller state.
    pub(crate) fn held_count(&self)->usize {self.input.held().len()}
    pub(crate) fn release_for_lab(&mut self) -> Result<usize, String> {
        self.input.release_all()?;
        Ok(self.input.held().len())
    }
    pub fn check(&mut self, busy: bool) -> Result<(), String> {
        let (interrupted, stop) = self.monitor.poll();
        if stop { self.stop.store(true,SeqCst); }
        // A steering interrupt also changes the counter. Hook events and Esc
        // still take priority, even when a newer command has already arrived.
        let input_changed = busy && self.remote
            && (self.physical == u64::MAX || crate::platform::win::monitor::user_input_count() != self.physical);
        let stale = busy && superseded(
            self.remote, self.current, self.sequence.load(SeqCst),
            self.epoch, self.generation.load(SeqCst),
        );
        let takeover = (busy && interrupted) || (input_changed && !stale);
        if let Some((reason, interrupt)) = interruption(self.stop.load(SeqCst), takeover, stale) {
            if interrupt { interrupt_typing(); }
            crate::health(format_args!("interrupted reason={reason}"));
            return Err("Действие прервано".into());
        }
        if busy
            && self.origin.as_ref().is_some_and(|origin| {
                if self.remote {
                    !origin.input_valid()
                } else {
                    !origin.valid()
                }
            })
        {
            crate::health(format_args!("interrupted reason=origin"));
            return Err("Окно, ввод или микрофон изменились. Повторите команду в нужном окне.".into());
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
    pub(super) fn active_calculator() -> bool {
        let hwnd = unsafe { GetForegroundWindow() };
        let pid = crate::platform::win::probe::owner_of(hwnd).0;
        crate::platform::win::probe::image_path(pid).is_some_and(|p| {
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
        use crate::platform::win::{input::activate_window, monitor::user_input_count, probe};
        // Explorer also owns the shell. Browsers must match the full path
        // resolved by the same application registry that launches them.
        if target == "проводник" {
            return Ok(false);
        }
        let before = user_input_count();
        // SAFETY: read-only foreground snapshot, checked again before activation.
        let front = unsafe { GetForegroundWindow() };
        let mut best = None;
        for w in probe::raw_windows()
            .into_iter()
            .filter(|w| w.visible && !w.cloaked && !w.tool)
        {
            if (!w.iconic && !w.on_screen())
                || w.class == "#32770"
                || target == "браузер" && !matches!(w.class.as_str(), "Chrome_WidgetWin_1" | "MozillaWindowClass")
                || target == "блокнот"
                    && !w.class.eq_ignore_ascii_case("Notepad")
                    && w.class != "ApplicationFrameWindow"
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
            let Some(created) = probe::start_time(pid) else {
                continue;
            };
            if best.is_none() || h == front {
                best = Some((h, pid, created));
            }
            if h == front {
                break;
            }
        }
        let Some((h, pid, created)) = best else {
            return Ok(false);
        };
        let valid = || {
            before != u64::MAX
                && before == user_input_count()
                && probe::owner_of(h).0 == pid
                && probe::start_time(pid) == Some(created)
                && probe::image_path(pid).is_some_and(|path| target_image(target, &path, || package_family(pid)))
        };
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
    // A previous step may have moved focus. Never reuse a batch's starting
    // target to authorize Enter or Space on a different control.
    fn check_activation(&mut self,a:&Value,task:&str)->Result<(),String> {
        if a["action"]!="press" || !a["value"].as_str().is_some_and(brain::activation_key) {return Ok(())}
        self.check(true)?;
        let owner=super::scene::window();
        let denied=if let Some(n)=crate::duplex::focused_edit(owner) {
            session::denied(&n.name,task) || private_text(&n.name)
        } else if let Some(label)=crate::duplex::focused_label(owner) {
            session::denied(&label,task) || private_text(&label)
        } else {
            let frame=self.nav.observer().read(650)?;
            let mut focused=frame.nodes.iter().filter(|n|n.focus);
            !frame.valid() || frame.window!=owner ||
                focused.next().is_none_or(|n|!n.enabled || session::denied(&n.name,task) || private_text(&n.name))
                || focused.next().is_some()
        };
        self.check(true)?;
        if denied || owner!=super::scene::window() {
            return Err("Проверьте активную кнопку. Подтверждение отменено.".into());
        }
        Ok(())
    }
    fn execute(&mut self, a: &Value, bounds: [f64; 4]) -> Result<(), String> {
        self.execute_target(a, bounds, false)
    }
    fn execute_target(&mut self, a: &Value, bounds: [f64; 4], address: bool) -> Result<(), String> {
        if matches!(a["action"].as_str(), Some("open" | "switch"))
            && !a["value"].as_str().is_some_and(|name| crate::platform::win::input::system_apps().contains_key(name))
        {
            apps::init()
        }
        self.check(true)?;
        // Never infer that an interrupted write is atomic, even on error.
        if a["action"]=="type" || (a["action"]=="press" &&
            matches!(a["value"].as_str(),Some("ctrl+a"|"ctrl+v"|"ctrl+x"|"delete"|"backspace"))) {
            self.edit_risk=Some(crate::scene::window());
        }
        if !self.remote
            && a["action"] == "press"
            && a["value"] == "ctrl+a"
            && self.input.select_classic_notepad(|| {
                self.stop.load(SeqCst)
                    || self.epoch != self.generation.load(SeqCst)
                    || self.origin.as_ref().is_some_and(|origin| !origin.valid())
            })?
        {
            return Ok(());
        }
        if !self.remote && a["action"] == "open_url" {
            return agent::start_url(a["value"].as_str().ok_or("Неверный адрес")?);
        }
        let text = a["value"].as_str().filter(|_| a["action"] == "type");
        let witness = text.map(|v| super::duplex::TextWitness::begin(v, address)).transpose()?;
        if witness.as_ref().is_some_and(|w| !w.valid()) {
            return Err("Поле ввода изменилось. Повторите команду.".into());
        }
        if let Some(text) = text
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
            self.sent_text = true;
            return Ok(());
        }
        self.check(true)?;
        if witness.as_ref().is_some_and(|w| !w.valid()) {
            return Err("Поле ввода изменилось. Повторите команду.".into());
        }
        if let (Some(value), Some(w)) = (text, witness.as_ref())
            && !self.remote
            && self.origin.is_some()
            && value.chars().count() <= 96
            && !value.chars().any(char::is_control)
            && w.can_batch()
        {
            self.input.type_verified_phrase(value, || {
                w.valid()
                    && !self.stop.load(SeqCst)
                    && self.origin.as_ref().is_some_and(|o| o.valid())
                    && self.epoch == self.generation.load(SeqCst)
            })?;
        } else {
            dispatch(&mut self.input, a, bounds)?;
        }
        if let (Some(value), Some(witness)) = (text, witness) {
            self.sent_text = true;
            self.verified_note = witness.confirmed(value);
            if address && !self.verified_note {
                // Input has already been sent. Never retry or press Enter.
                return Err("Не удалось проверить введённый адрес. Переход отменён.".into());
            }
        }
        Ok(())
    }
    pub(super) fn insert_bound(&mut self, text: &str, field: &super::duplex::TextWitness) -> Result<(), String> {
        self.remote = false;
        self.verified_note = false;
        self.sent_text = false;
        self.result = None;
        self.check(false)?;
        let valid = || self.local_only && !self.stop.load(SeqCst)
            && self.origin.as_ref().is_some_and(|o| o.hotkey && o.valid())
            && self.generation.load(SeqCst) == self.epoch && field.valid();
        if !valid() { return Err("Поле ввода изменилось.".into()); }
        self.edit_risk = Some(crate::scene::window());
        self.input.type_dictation(text, field.can_batch(), valid)?;
        self.sent_text = true;
        self.verified_note = field.confirmed(text);
        Ok(())
    }
    pub fn insert_literal(&mut self, text: &str) -> Result<(), String> {
        self.remote = false;
        self.verified_note = false;
        self.sent_text = false;
        self.result = None;
        if !self.local_only || !self.origin.as_ref().is_some_and(|o| o.valid()) {
            return Err("Диктовка приостановлена".into());
        }
        self.execute(&action("type", text), [0.; 4])
    }
    fn run_once(&mut self, cfg: &Settings, task: &str, emit: &mut impl FnMut(String)) -> Result<(), String> {
        let start = std::time::Instant::now();
        self.caption = None;
        self.annotation = None;
        self.planned = false;
        // Directed composition owns the whole request, including failures.
        // Never feed a draft into a browser planner, session memory or a retry.
        if let Some(request) = draft::parse(task) {
            return self.compose(cfg, task, request, emit);
        }
        if let Some(request) = task.trim().strip_prefix("/cdp ") {
            self.physical = crate::platform::win::monitor::user_input_count();
            self.check(false)?;
            self.result = None;
            self.sent_text = false;
            self.verified_note = false;
            if self.local_only || sensitive(request) || private_text(request)
                || (!cfg.key.is_empty() && request.contains(&cfg.key)) {
                return Err("Проверьте адрес, сетевой режим и отсутствие личных данных.".into());
            }
            emit(crate::i18n::bi("Opening isolated browser…","Открываю изолированный браузер…").into());
            let stop = self.stop.clone();
            let reply = cdp::run(request, cfg, &stop, || self.check(true))?;
            self.result = Some(reply.clone());
            emit(format!("Ответ · {reply}"));
            return Ok(());
        }
        if matches!(task.trim().to_lowercase().as_str(),"повтори последний ответ со страницы"|"repeat last web answer")
            && let Some(reply)=self.browser.previous_answer(){
            self.result=Some(reply.to_owned());
            emit(format!("Ответ · {reply}"));
            return Ok(())
        }
        if !self.local_only && !crate::lab::baseline()
            && let Some(request)=cdp::natural(task,self.browser.active()){
            if private_text(task)||sensitive(task)||(!cfg.key.is_empty()&&task.contains(&cfg.key)){return Err("Защищённое содержимое.".into())}
            self.physical=crate::platform::win::monitor::user_input_count();
            self.check(false)?;
            self.sent_text=false;
            self.verified_note=false;
            self.result=None;
            self.remote=true;
            let stop=self.stop.clone();
            let mut browser=std::mem::take(&mut self.browser);
            let trace=self.trace;
            emit(crate::i18n::bi("Reading page…","Читаю страницу…").into());
            let res=browser.run(request,cfg,&stop,||self.check(true),trace);
            self.remote=false;
            if !self.stop.load(SeqCst){ self.browser=browser; }
            let answer=res?;
            self.result=Some(answer.clone());
            if self.epoch==self.generation.load(SeqCst) {
                self.session_memory.remember("Opened public document",&cfg.key,"read verified web document");
            }
            crate::overlay::answer(crate::scene::window(),&answer,None);
            emit(format!("Ответ · {answer}"));
            return Ok(())
        }
        if session::reset(task) {
            self.browser=Default::default();
            crate::brain::new_go_session();
            self.session_memory = session::Memory::default();
            self.work=goal::Work::default();
            self.preview = None;
            crate::duplex::clear_focus_cache();
            crate::panorama::clear_jpeg();
            self.nav.cancel();
            self.result = Some("Память сеанса очищена.".into());
            self.sent_text = false;
            self.verified_note = false;
            emit(self.result.clone().unwrap());
            return Ok(());
        }
        let result = self.execute_inner(cfg, task, emit);
        if self.epoch==self.generation.load(SeqCst) && (!self.sent_text || self.planned) && password::request(task).is_none() {
            let summary = if result.is_err() {"not completed"} else if self.planned {
                "AI task completed"
            }
                else if let Some(window::Action::Show) = window::command(task) {"WinDive shown"}
                else if own_command(task) {"WinDive minimized"}
                else if let Some(action) = local(task).and_then(|list|list.into_iter().next()) {
                    match action["action"].as_str() {
                        Some("open"|"open_url") => "opened", Some("switch") => "switched window",
                        Some("press") => "shortcut sent", _ => "local action completed"
                    }
                } else {"local action completed"};
            self.session_memory.remember(task, &cfg.key, summary);
        }
        if result.is_ok() && self.physical == crate::platform::win::monitor::user_input_count() {
            if let Some((owner, label, mark)) = self.caption.take() {
                self.annotation = mark;
                crate::overlay::answer(owner, &label, mark);
            } else {
                crate::overlay::finish(crate::scene::window(), start);
            }
        } else if let Err(e) = &result
            && self.origin.is_some()
            && !self.stop.load(SeqCst)
            && self.physical == crate::platform::win::monitor::user_input_count()
            && !e.contains("прервано") {
            // Only fixed local labels. Do not echo provider text or credentials.
            let label = if e.contains("заблокировано") {
                crate::i18n::bi("Action blocked", "Действие заблокировано")
            } else if self.local_only && e.contains("подключите ИИ") {
                crate::i18n::bi("Set up AI in Settings", "Подключите ИИ в настройках")
            } else {
                crate::i18n::bi("Check WinDive for details", "Подробности в окне WinDive")
            };
            crate::overlay::answer(crate::scene::window(),label,None);
        } else {
            crate::overlay::hide();
        }
        result
    }
    fn execute_inner(&mut self, cfg: &Settings, task: &str, emit: &mut impl FnMut(String)) -> Result<(), String> {
        self.physical = crate::platform::win::monitor::user_input_count();
        self.check(false)?;
        self.remote = false;
        self.verified_note = false;
        self.sent_text = false;
        self.result = None;
        if sensitive(task) {
            return Err("Опасное действие заблокировано.".into());
        }
        if let Some(action) = window::command(task) {
            return self.window_action(action);
        }
        let password = password::request(task);
        if password.is_none() && (private_text(task) || (!cfg.key.is_empty() && task.contains(&cfg.key))) {
            return Err("Конфиденциальные данные не отправлены. Для локального ввода выберите поле пароля.".into());
        }
        // Minimize only our own UI, then bind input to the newly verified foreground.
        self.leave_window()?;
        if let Some(value) = password {
            self.password(value)?;
            if let Some(label) = &self.result { emit(label.clone()); }
            return Ok(());
        }
        if let Some(addr) = super::excel::parse(task)
            && super::excel::foreground()
        {
            self.check(true)?;
            let status = super::excel::navigate(&addr?, || {
                !self.stop.load(SeqCst)
                    && self.generation.load(SeqCst) == self.epoch
                    && self.origin.as_ref().is_none_or(|v| v.valid())
            })?;
            self.nav.respond("Выбрано");
            emit(status.clone());
            self.result = Some(status);
            return Ok(());
        }
        if let Some(intent) = super::commands::parse(task) {
            self.check(true)?;
            let guard = super::scene::Guard {
                stop: self.stop.clone(),
                generation: self.generation.clone(),
                epoch: self.epoch,
                physical: crate::platform::win::monitor::user_input_count(),
                window: super::scene::window(),
                view: None,
            };
            use super::commands::Intent;
            let can_plan = !self.local_only
                && matches!(
                    &intent,
                    Intent::See(_) | Intent::Focus(_) | Intent::Set(_, _) | Intent::Press(_)
                )
                && !matches!(&intent,Intent::Press(q) if q.starts_with("номер "));
            match self.nav.run(intent, guard, &mut self.input, task) {
                Ok(result) => {
                    if let Some((window, rect)) = self.nav.hint.take() {
                        self.caption = Some((window, result.clone(), Some(crate::overlay::Mark::Rect(rect))));
                    }
                    emit(result.clone());
                    self.result = Some(result);
                    return Ok(());
                }
                Err(e) if can_plan && matches!(e.as_str(), super::navigator::MISSING | super::scene::BUSY) => (),
                Err(e) => return Err(e),
            }
        }
        if let Some(target) = reopen_target(task)
            && self.reuse_window(target)?
        {
            return Ok(());
        }
        if !agent::guidance(task) && (!self.local_only || crate::excel::foreground() || self.work.token().is_some()) {
            let _motion=crate::platform::win::monitor::watch_motion();
            self.remote=true;
            let result=self.document_goal(task);
            let released=self.input.release_all();
            self.remote=false;
            released?;
            if let Some(status)=result? {
                if self.trace{println!("local_verified=1 held={}",self.input.held().len());}
                if self.origin.is_some(){self.nav.respond(if self.verified_note {"Ввод проверен"}else{"Результат проверен"});}
                self.result=Some(status.clone());
                emit(status);
                return Ok(())
            }
        }
        let mut steps = local(task);
        let foreground = unsafe { GetForegroundWindow() };
        let own = crate::platform::win::probe::pid_of(foreground) == std::process::id();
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
            let pid = crate::platform::win::probe::pid_of(top);
            if top == old
                || !crate::platform::win::probe::image_path(pid)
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
                self.edit_risk = Some(top.0 as isize);
                if unsafe { GetForegroundWindow() } != top
                    || !self.input.type_new_note(&text, top, || {
                        self.stop.load(SeqCst)
                            || self.epoch != self.generation.load(SeqCst)
                            || self.origin.as_ref().is_some_and(|origin| !origin.valid())
                    })?
                {
                    return Err("Новый Блокнот открыт. Выберите пустую строку и повторите диктовку.".into());
                }
                self.verified_note = true;
                self.sent_text = true;
            }
            return Ok(());
        }
        if steps.is_none() && Self::active_calculator() {
            steps = arithmetic(&task.trim().to_lowercase())
        }
        // An offline session never constructs a capture or invokes a planner.
        if steps.is_none() && self.local_only {
            return Err("Для этой команды подключите ИИ в настройках.".into());
        }
        if let Some(steps) = steps {
            // An unresolved app name is safe to replan. Never replay a failed input.
            let mut unresolved = false;
            for a in &steps {
                self.check_activation(a,task)?;
                match self.execute(a, [0.; 4]) {
                    Err(e)
                        if !self.local_only
                            && steps.len() == 1
                            && e.starts_with("open_not_found:")
                            && matches!(a["action"].as_str(), Some("open" | "switch")) =>
                    {
                        unresolved = true
                    }
                    result => result?,
                }
            }
            if !unresolved {
                return Ok(());
            }
        }
        self.check(true)?;
        validate_planner(cfg)?;
        emit(crate::i18n::bi("Connecting to the AI service…", "Подключаюсь к сервису ИИ…").into());
        self.planned = true;
        self.remote = true;
        let _motion = crate::platform::win::monitor::watch_motion();
        let result = self.agent(cfg, task, emit);
        let release = self.input.release_all();
        if self.trace {
            if let Some(us) = crate::platform::win::monitor::takeover_delay_us() {
                println!("takeover_to_release_us={us}");
            }
            println!("release_all={} held={}", release.is_ok(), self.input.held().len());
        }
        self.remote = false;
        result.and(release.map(|_| ()))
    }
}
