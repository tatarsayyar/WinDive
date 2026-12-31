pub(crate) mod agent;
mod cdp;
pub(crate) use cdp::browser_path;
pub(crate) mod steer;
#[cfg(feature="desktop-lab")]
pub(crate) use cdp::OwnedBrowser;
pub(crate) mod session;
mod window;
mod draft;
mod password;
pub(crate) mod bridge;
pub(crate) use session::{private_display, private_text};

pub(crate) fn ai_configured(cfg: &Settings) -> bool { validate_planner(cfg).is_ok() }
pub(crate) fn local_delivery(task: &str) -> bool {
    draft::request(task).is_some() || password::request(task).is_some()
}
pub(crate) fn guidance_only(task: &str) -> bool {
    let task = task.trim_start();
    task.starts_with("Покажи, не нажимая:") || task.starts_with("Show me without clicking:")
}
pub(crate) fn own_command(task: &str) -> bool {
    !guidance_only(task) && !local_delivery(task) && (crate::settings_cmd::parse(task).is_some()
        || agent::browsing::local_relative_tab(task)
        || matches!(window::command(task), Some(window::Action::Show | window::Action::Hide)))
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
pub fn spoken(raw: &str) -> String { raw.trim().to_owned() }

/// Only standalone key gestures belong here. Free-form tasks have one planner.
pub fn local(task: &str) -> Option<Vec<Value>> {
    let lower = task.trim().to_lowercase();
    let s = lower.trim_end_matches(['.', '!', '?']).trim();
    if s.contains('+') {
        let parts = s.split('+').map(str::trim).collect::<Vec<_>>();
        if (2..=4).contains(&parts.len()) && parts[..parts.len()-1].iter()
            .all(|k|matches!(*k,"ctrl"|"alt"|"shift"|"win"))
            && parts.iter().all(|k|keys::virtual_key(k).is_ok()) {
            return Some(press(&parts.join("+")));
        }
        return None;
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
        "сверни все программы" | "сверни все окна" | "свернуть все программы" | "свернуть все окна"
        | "сверни всё" | "сверни все" | "minimize all" | "minimize all windows" => "win+m",
        "верни все окна" | "верни все программы" | "разверни все окна" | "восстанови все окна"
        | "restore all" | "restore all windows" => "win+shift+m",
        "покажи рабочий стол" | "показать рабочий стол" | "на рабочий стол" | "show desktop" => "win+d",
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
    None
}
/// Single-app launch commands handled locally without an API key or cloud latency.
fn quick_open_app(task: &str) -> Option<&'static str> {
    let mut clean = task.trim().to_lowercase();
    for polite in [", пожалуйста,", ", пожалуйста", "пожалуйста,", ", please,", ", please", "please,"] {
        clean = clean.replace(polite, " ");
    }
    let clean = clean.trim_end_matches(['.', '!', '?']).trim();
    if [",", " и ", " and ", "затем", "then", "напиши", "найди", "введи", "http", "://", "сайт"]
        .iter()
        .any(|w| clean.contains(w))
    {
        return None;
    }
    let mut rest = ["открой ", "открыть ", "запусти ", "запустить ", "включить ", "включи ", "open ", "launch "]
        .iter()
        .find_map(|p| clean.strip_prefix(p))?
        .trim();
    loop {
        let stripped = [
            "пожалуйста ", "для меня ", "мне ", "нам ", "сейчас ",
            "программу ", "программа ", "приложение ", "окно ", "please ", "for me ", "the ",
        ]
            .iter()
            .find_map(|p| rest.strip_prefix(p));
        match stripped {
            Some(next) => rest = next.trim(),
            None => break,
        }
    }
    let rest = rest.trim_end_matches(" пожалуйста").trim_end_matches(" please").trim();
    if matches!(rest, "браузер" | "браузеры" | "интернет" | "browser" | "web browser") {
        return Some("браузер");
    }
    crate::apps::alias(rest)
}

/// Optional voice/text prefix routing long-horizon missions ("агент, ...", "кодекс, ...", "антигравити, ...")
/// directly to an installed bidirectional external harness without disabling fast OpenCode Go for daily commands.
fn split_agent_prefix(task: &str) -> (Option<String>, &str) {
    let trimmed = task.trim();
    let lower = trimmed.to_lowercase();
    for (prefix, preferred) in [
        ("антигравити", Some("antigravity")),
        ("antigravity", Some("antigravity")),
        ("опенкод", Some("opencode")),
        ("opencode", Some("opencode")),
        ("кодекс", Some("codex")),
        ("codex", Some("codex")),
        ("агент", None),
        ("agent", None),
    ] {
        let Some(after) = lower.strip_prefix(prefix) else { continue };
        let sep = after.chars().next();
        if !matches!(sep, Some(' ' | ',' | ':' | '—' | '-')) {
            continue;
        }
        let byte_start = trimmed.len().saturating_sub(after.len());
        let body = trimmed[byte_start..].trim_start_matches([' ', ',', ':', '—', '-']).trim();
        if body.is_empty() {
            continue;
        }
        let detected = crate::agent_bridge::harnesses::detect_all();
        let chosen = preferred
            .and_then(|id| detected.iter().find(|d| d.harness.id == id && d.bidirectional()))
            .or_else(|| detected.iter().find(|d| d.bidirectional()))
            .map(|d| d.harness.id.clone());
        if chosen.is_some() {
            return (chosen, body);
        }
    }
    (None, trimmed)
}

/// Generic complexity classifier for Free Google Auto mode:
/// Fast single-window / editor / Q&A tasks stay on the 1.3s free Google 4-key pool;
/// long-horizon multi-tab research, full games, or multi-element creative missions auto-route
/// to an installed persistent companion chat (Codex / Antigravity) via MCP.
fn auto_long_horizon_harness(cfg: &Settings, task: &str) -> Option<String> {
    #[cfg(feature = "desktop-lab")]
    if crate::lab::MEASURE.get().is_some() {
        return None;
    }
    if !cfg.endpoint.trim_end_matches('/').starts_with("https://generativelanguage.googleapis.com") {
        return None;
    }
    let lower = task.to_lowercase();
    let long_horizon = [
        "вкладках", "отдельных вкладках", "разные статьи", "две статьи", "несколько статей",
        "two articles", "separate tabs", "multiple tabs",
        "победи", "выиграй", "сыграй партию", "сыграй со мной", "play a full game", "win the game",
        "нарисуй", "рисунок", "draw ", "paint ",
    ]
    .iter()
    .any(|kw| lower.contains(kw));
    if !long_horizon || guidance_only(task) {
        return None;
    }
    let detected = crate::agent_bridge::harnesses::detect_all();
    // In Free Google Auto mode ($0), prioritize no-subscription free harnesses (OpenCode Free DeepSeek/Muse,
    // Antigravity Free) before paid CLI subscriptions.
    ["opencode", "antigravity", "codex", "claude"]
        .into_iter()
        .find_map(|id| detected.iter().find(|d| d.harness.id == id && d.bidirectional()).map(|d| d.harness.id.clone()))
}

#[test]
fn quick_open_app_handles_single_launches_only() {
    assert_eq!(quick_open_app("Открой браузер"), Some("браузер"));
    assert_eq!(quick_open_app("Открой для меня браузер"), Some("браузер"));
    assert_eq!(quick_open_app("Запусти, пожалуйста, Блокнот"), Some("notepad.exe"));
    for verb in ["открыть", "запустить", "включить"] {
        assert_eq!(quick_open_app(&format!("{verb} браузер")),Some("браузер"));
    }
    assert_eq!(quick_open_app("open browser!"), Some("браузер"));
    assert_eq!(quick_open_app("Открой Chrome"), Some("chrome.exe"));
    assert_eq!(quick_open_app("Открой блокнот"), Some("notepad.exe"));
    assert_eq!(quick_open_app("Открой калькулятор"), Some("calc.exe"));
    assert!(quick_open_app("Открой браузер и найди погоду").is_none());
    assert!(quick_open_app("Открой сайт example.org").is_none());
    assert!(quick_open_app("Открой PowerShell").is_none());
}

#[test]
fn explicit_hotkeys_only() {
    assert_eq!(local("Ctrl + F").unwrap(),press("ctrl+f"));
    for task in ["впечатай Ctrl+F","Ctrl+F и затем отправь отчёт","сверни кодекс","открой Chrome","напиши в Блокнот привет"] {
        assert!(local(task).is_none());
    }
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
            let combo = v.trim().to_ascii_lowercase();
            let sep = if combo.contains('+') {
                '+'
            } else if ["ctrl-", "control-", "alt-", "shift-", "win-", "windows-", "cmd-", "meta-"]
                .iter()
                .any(|p| combo.starts_with(p))
            {
                '-'
            } else {
                '+'
            };
            let names = combo
                .split(sep)
                .map(|k| match k.trim() {
                    "delete" => "forwarddelete",
                    "control" => "ctrl",
                    "windows" | "super" => "win",
                    "arrowleft" => "left",
                    "arrowright" => "right",
                    "arrowup" => "up",
                    "arrowdown" => "down",
                    "page_up" | "page up" => "pageup",
                    "page_down" | "page down" => "pagedown",
                    "bksp" | "back" => "backspace",
                    "ret" | "cr" => "enter",
                    "spc" | "spacebar" => "space",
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
    pub text_proof: Option<bool>,
    visual_edit: bool,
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
            stop: stop.clone(),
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
            text_proof: None,
            visual_edit:false,
            preview:None,
            planned: false,
            remote: false,
            input: WinInput::default(),
            monitor: Monitor::start(stop)?,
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
    #[cfg(feature="desktop-lab")]
    pub(super) fn active_calculator() -> bool {
        let hwnd = unsafe { GetForegroundWindow() };
        let pid = crate::platform::win::probe::owner_of(hwnd).0;
        crate::platform::win::probe::image_path(pid).is_some_and(|p|crate::apps::is_calc_exe(&p))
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
        } else if let Ok(frame) = self.nav.observer().read(300) {
            frame.valid() && frame.window == owner && frame.nodes.iter().filter(|n| n.focus).any(|n| {
                !n.enabled || session::denied(&n.name, task) || private_text(&n.name)
            })
        } else {
            false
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
        if let Some(text)=text { return self.type_text(text,address); }
        dispatch(&mut self.input, a, bounds)
    }
    pub(super) fn insert_bound(&mut self, text: &str, field: &super::duplex::TextWitness) -> Result<(), String> {
        self.remote = false;
        self.verified_note = false;
        self.sent_text = false;
        self.result = None;
        self.check(false)?;
        let preflight = self.local_only && !self.stop.load(SeqCst)
            && self.origin.as_ref().is_some_and(|o| o.hotkey && o.same_window())
            && self.generation.load(SeqCst) == self.epoch && field.fast_valid();
        if !preflight { return Err("Поле ввода изменилось.".into()); }
        let valid = || self.local_only && !self.stop.load(SeqCst)
            && self.generation.load(SeqCst) == self.epoch && field.fast_valid();
        self.edit_risk = Some(crate::scene::window());
        self.input.type_dictation(text, field.dictation_mode(), valid)?;
        self.sent_text = true;
        self.verified_note = field.confirmed(text);
        Ok(())
    }
    pub(super) fn backspace_bound(&mut self, count: usize, field: &super::duplex::TextWitness) -> Result<(), String> {
        self.remote = false;
        self.check(false)?;
        let valid = || self.local_only && !self.stop.load(SeqCst)
            && self.generation.load(SeqCst) == self.epoch && field.fast_valid();
        if !valid() { return Err("Поле ввода изменилось.".into()); }
        self.edit_risk = Some(crate::scene::window());
        self.input.backspace_dictation(count, field.dictation_mode(), valid)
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
        self.text_proof=None;
        if !guidance_only(task) && !local_delivery(task) && let Some(action) = crate::settings_cmd::parse(task) {
            self.physical = crate::platform::win::monitor::user_input_count();
            self.check(false)?;
            self.remote = false;
            self.verified_note = false;
            self.sent_text = false;
            self.result = None;
            if sensitive(task) || private_text(task) || (!cfg.key.is_empty() && task.contains(&cfg.key)) {
                return Err("Конфиденциальные данные не переданы.".into());
            }
            let label = crate::ui::request_setting(action)?;
            self.nav.restore_speech();
            crate::overlay::answer(crate::scene::window(), &label, None);
            self.result = Some(label.clone());
            emit(label);
            return Ok(());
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
        if session::reset(task) {
            self.browser=Default::default();
            crate::brain::new_go_session();
            self.session_memory = session::Memory::default();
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
        if self.epoch==self.generation.load(SeqCst) && !local_delivery(task) {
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
            let result=if result.is_ok(){self.result.as_deref().unwrap_or(summary)}else{summary};
            self.session_memory.remember(task, &cfg.key, result);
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
            let label = crate::ui::command_error(e);
            crate::overlay::answer(crate::scene::window(), &label, None);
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
        if !guidance_only(task) && !local_delivery(task) && let Some(action) = window::command(task) {
            let shown = matches!(action, window::Action::Show);
            self.window_action(action)?;
            let label = if shown { crate::i18n::bi("WinDive shown.", "WinDive открыт.") }
                else { crate::i18n::bi("WinDive minimized.", "WinDive свёрнут.") };
            self.caption=Some((crate::scene::window(),label.into(),None));
            self.result=Some(crate::settings_cmd::confirm(label, settings::audio().spoken)?);
            emit(label.into());
            return Ok(());
        }
        let password = password::request(task);
        if (password.is_none() && private_text(task)) || (!cfg.key.is_empty() && task.contains(&cfg.key)) {
            return Err("Конфиденциальные данные не отправлены. Для локального ввода выберите поле пароля.".into());
        }
        let audio = settings::audio();
        let (explicit_harness, routed_task) = split_agent_prefix(task);
        let resolved_harness = explicit_harness
            .or_else(|| (!audio.active_harness().is_empty()).then(|| audio.active_harness().to_owned()))
            .or_else(|| auto_long_horizon_harness(cfg, routed_task));
        if let Some(harness) = resolved_harness.as_deref()
            && password.is_none()
            && !own_command(routed_task)
        {
            if self.trace {
                println!("auto_route_harness={harness}");
            }
            let _ = self.leave_window();
            let result = crate::agent_bridge::route(self, harness, routed_task)?;
            crate::overlay::answer(crate::scene::window(), &result, None);
            self.result = Some(result.clone());
            emit(result);
            return Ok(());
        }
        // Minimize only our own UI, then bind input to the newly verified foreground.
        self.leave_window()?;
        // A quoted step in a guidance request is data, never a local gesture.
        if guidance_only(task) {
            return self.run_agent(cfg, task, emit);
        }
        if let Some(value) = password {
            self.password(value)?;
            if let Some(label) = &self.result { emit(label.clone()); }
            return Ok(());
        }
        if let Some(text) = draft::request(task) {
            self.draft(text)?;
            if let Some(label) = &self.result { emit(label.clone()); }
            return Ok(());
        }
        if let Some(label) = agent::browsing::relative_tab_task(self, task)? {
            self.caption=Some((crate::scene::window(),label.into(),None));
            self.result=Some(label.into());
            emit(label.into());
            return Ok(());
        }
        if crate::excel::foreground() && let Some(Ok(target))=crate::excel::parse(task) {
            let _motion=crate::platform::win::monitor::watch_motion();
            self.check(true)?;
            let label=crate::excel::navigate(&target, || !self.stop.load(SeqCst)
                && self.epoch==self.generation.load(SeqCst)
                && self.physical!=u64::MAX && self.physical==crate::platform::win::monitor::user_input_count()
                && self.origin.as_ref().is_none_or(|o|o.valid()))?;
            self.check(true)?;
            self.result=Some(label.clone());
            emit(label);
            return Ok(());
        }
        if let Some((action, app)) = window::registry::explicit(task) {
            let _motion = crate::platform::win::monitor::watch_motion();
            let registry = window::registry::WindowRegistry::read();
            self.window_tool(&registry, action, app, task)?;
            let status = crate::i18n::bi("Window state verified.", "Состояние окна подтверждено.");
            self.result = Some(status.into());
            emit(status.into());
            return Ok(());
        }
        if crate::excel::foreground() && let Some((cell, number)) = crate::excel::number_edit(task) {
            let physical = self.physical;
            crate::excel::write_number(&cell, number, || !self.stop.load(SeqCst)
                && self.epoch == self.generation.load(SeqCst)
                && physical != u64::MAX && physical == crate::platform::win::monitor::user_input_count())?;
            let status = format!("Excel {cell} · {number}");
            self.result = Some(status.clone());
            emit(status);
            return Ok(());
        }
        if let Some(literal) = find_literal(task)
            && window::registry::is_browser(crate::scene::window()) {
            self.find_in_browser(literal)?;
            if let Some(status) = self.result.as_ref() {emit(status.clone());}
            return Ok(());
        }
        if let Some(target) = quick_open_app(task) {
            crate::apps::init();
            let opened = match self.input.open_app(target) {
                Ok(opened) => opened,
                // Only failures before dispatch are safe to delegate.
                Err(e) if matches!(e.as_str(), "Приложение не найдено" | "Не найден исполняемый файл" | "Не удалось открыть приложение") =>
                    return self.run_agent(cfg, task, emit),
                Err(e) => return Err(e),
            };
            let label = if crate::i18n::ui() == crate::i18n::Lang::Ru {
                format!("Открыто: {opened}.")
            } else {
                format!("Opened: {opened}.")
            };
            self.caption = Some((crate::scene::window(), label.clone(), None));
            self.result = Some(label.clone());
            emit(label);
            return Ok(());
        }
        if let Some(steps)=local(task) {
            for a in steps {
                self.check_activation(&a,task)?;
                let before_win = crate::scene::window();
                self.execute(&a,[0.;4])?;
                let val = a["value"].as_str().unwrap_or("");
                if matches!(val, "alt+tab" | "ctrl+w" | "alt+f4" | "win+m" | "win+d" | "win+shift+m") {
                    // Wait briefly for Windows/browser to finish tab close or focus switch
                    // so rapid back-to-back commands never fire into mid-transition air.
                    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(120);
                    while std::time::Instant::now() < deadline {
                        if val == "alt+tab" && crate::scene::window() != before_win {
                            std::thread::sleep(Duration::from_millis(25));
                            break;
                        }
                        std::thread::sleep(Duration::from_millis(15));
                    }
                } else if matches!(val, "ctrl+a" | "ctrl+c" | "ctrl+v" | "ctrl+s") {
                    std::thread::sleep(Duration::from_millis(30));
                }
            }
            return Ok(());
        }
        self.run_agent(cfg, task, emit)
    }
    fn run_agent(&mut self, cfg: &Settings, task: &str, emit: &mut impl FnMut(String)) -> Result<(), String> {
        if self.local_only || settings::ui_route() == 4 { return Err("Для этой команды подключите ИИ или агента в настройках.".into()); }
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

#[test]
fn local_delivery_and_read_only_intent() {
    assert_eq!(draft::request("Черновик: Hello, мир!"), Some("Hello, мир!"));
    assert_eq!(draft::request("draft Switch windows"), Some("Switch windows"));
    assert!(!local_delivery("напиши слово черновик"));
    assert!(matches!(password::request("Покажи автозаполнение."), Some(password::Request::Suggestions)));
    assert!(matches!(password::request("autofill: extra"), Some(password::Request::Invalid)));
    assert!(!local_delivery("what is autofill?"));
    for task in ["Покажи, не нажимая: перейди", "Show me without clicking: next tab"] {
        assert!(guidance_only(task));
        assert!(!own_command(task));
        assert!(!local_delivery(task));
    }
    assert!(!guidance_only("Черновик: Покажи, не нажимая: перейди"));
}

fn find_literal(task: &str) -> Option<&str> {
    let request = task.trim().trim_end_matches(['.','!']);
    let (verb, tail) = request.split_once(' ')?;
    if !matches!(verb.to_lowercase().as_str(),"найди"|"find") {return None;}
    let tail = tail.strip_prefix("слово ").unwrap_or(tail);
    let (start,end) = if tail.starts_with('«') {('«','»')} else {('"','"')};
    let (literal, rest) = tail.strip_prefix(start)?.split_once(end)?;
    matches!(rest.trim().to_ascii_lowercase().as_str(),"через ctrl+f"|"using ctrl+f"|"with ctrl+f")
        .then_some(literal).filter(|q|!q.is_empty() && q.chars().count()<=120 && !q.chars().any(char::is_control))
}

impl Drive {
    fn find_in_browser(&mut self, literal:&str) -> Result<(),String> {
        let owner=crate::scene::window();
        let _motion=crate::platform::win::monitor::watch_motion();
        let physical=self.physical;
        self.execute(&action("press","ctrl+f"),[0.;4])?;
        let started=std::time::Instant::now();
        let field=loop {
            self.check(false)?;
            if crate::scene::window()!=owner {return Err("Окно браузера изменилось.".into());}
            if let Some(f)=crate::duplex::BrowserFind::focused(owner) {break f;}
            if started.elapsed()>std::time::Duration::from_millis(450) {
                return Err("Строка Ctrl+F не подтверждена. Текст не введён.".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        };
        let stable=||physical!=u64::MAX && crate::platform::win::monitor::user_input_count()==physical && field.current(owner);
        if !stable() {return Err("Строка поиска больше не активна.".into());}
        self.execute(&action("press","ctrl+a"),[0.;4])?;
        let stop=&self.stop;
        self.input.type_dictation(literal, crate::platform::win::input::TypingMode::VerifiedEdit, ||!stop.load(SeqCst) && stable())?;
        let start=std::time::Instant::now();
        while stable() && start.elapsed()<std::time::Duration::from_millis(600) {
            if field.matched(literal) && stable() {
                self.result=Some("Совпадение на странице подтверждено.".into());
                return Ok(());
            }
            std::thread::sleep(std::time::Duration::from_millis(20));
        }
        Err("Поиск выполнен, совпадение не подтверждено.".into())
    }
}

impl Drive {
    pub(crate) fn clear_requested(&self, task: &str) -> bool { session::reset(task) }
    pub(crate) fn recent_facts(&self) -> Vec<serde_json::Value> {
        self.session_memory.snapshot()
    }
    pub(crate) fn remember_reply(&mut self, task: &str, cfg: &Settings, answer: &str) {
        self.session_memory.remember(task, &cfg.key, answer);
    }
}
