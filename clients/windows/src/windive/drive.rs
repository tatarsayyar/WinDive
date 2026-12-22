pub(crate) mod agent;
mod cdp;
pub(crate) use cdp::browser_path;
pub(crate) mod steer;
#[cfg(feature = "desktop-lab")]
pub(crate) use cdp::OwnedBrowser;
pub(crate) mod session;
mod window;
mod draft;
mod password;
pub(crate) use session::{private_display, private_text};

pub(crate) fn ai_configured(cfg: &Settings) -> bool { validate_planner(cfg).is_ok() }
pub(crate) fn own_command(task: &str) -> bool {
    crate::settings_cmd::parse(task).is_some()
        || agent::browsing::local_relative_tab(task)
        || matches!(window::command(task), Some(window::Action::Show | window::Action::Hide))
}

use super::{Settings, apps, brain, settings};
pub(super) use agent::sensitive;
use crate::platform::{
    backend::Input,
    keys,
    lines::Button,
    plan::PlannedEvent as E,
    win::{
        capture::WinCapture,
        input::WinInput,
        monitor::{self, Monitor, interrupt_typing},
    },
};
use serde_json::{Value, json};
use std::{
    borrow::Cow,
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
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
pub fn spoken(raw: &str) -> String { raw.trim().to_owned() }

/// Only standalone key gestures belong here. Free-form tasks have one planner.
pub fn local(task: &str) -> Option<Vec<Value>> {
    local_key(task).map(|key| press(&key))
}

fn local_key(task: &str) -> Option<Cow<'static, str>> {
    let lower = task.trim().to_lowercase();
    let s = lower.trim_end_matches(['.', '!', '?']).trim();
    if s.contains('+') {
        let parts: Vec<_> = s.split('+').map(str::trim).collect();
        let valid = (2..=4).contains(&parts.len())
            && parts[..parts.len() - 1].iter().all(|k| matches!(*k, "ctrl" | "alt" | "shift" | "win"))
            && parts.iter().all(|k| keys::virtual_key(k).is_ok());
        return valid.then(|| Cow::Owned(parts.join("+")));
    }
    Some(Cow::Borrowed(match s {
        "выдели всё" | "выдели все" | "выделить всё" | "выделить все" => "ctrl+a",
        "скопируй" | "копировать" | "скопируй выделенное" => "ctrl+c",
        "громче" | "сделай громче" | "увеличь громкость" => "volumeup",
        "тише" | "сделай тише" | "уменьши громкость" => "volumedown",
        "переключи звук" => "mute",
        "открой параметры windows" | "открой параметры виндовс" | "открой настройки windows" => "win+i",
        "вставь" | "вставить" => "ctrl+v",
        "сохрани" | "сохранить" => "ctrl+s",
        "отмени действие" | "отмени последнее действие" => "ctrl+z",
        "подтверди ввод" | "нажми ввод" | "нажми энтер" | "энтер" | "ввод" | "новая строка" => "enter",
        "следующее окно" | "переключи окно" | "переключись на другое окно" => "alt+tab",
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
        "вперёд" | "вперед" | "страница вперёд" | "страница вперед" => "alt+right",
        "закрой окно" => "alt+f4",
        "сверни окно" => "win+down",
        "разверни окно" => "win+up",
        "найти" | "поиск" | "найди на странице" | "поиск на странице" | "открой поиск на странице" => "ctrl+f",
        "перейди в адресную строку" | "адресная строка" => "ctrl+l",
        _ => return None,
    }))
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
    match kind {
        "type" if !v.is_empty() && !v.contains('\0') => Ok(vec![E::Unicode { text: v.into() }]),
        "press" => {
            let combo = v.to_ascii_lowercase();
            let names: Vec<_> = combo
                .split('+')
                .map(|key| match key.trim() {
                    "delete" => "forwarddelete",
                    "control" => "ctrl",
                    "windows" => "win",
                    key => key,
                })
                .collect();
            if names.len() > 6 {
                return Err("Неизвестное сочетание клавиш".into());
            }
            let codes = names.iter().map(|name| keys::virtual_key(name))
                .collect::<Result<Vec<_>, _>>().map_err(|_| "Неизвестное сочетание клавиш")?;
            if keys::forbidden_system_chord(&codes) {
                return Err("Системное сочетание недоступно".into());
            }
            let down = names.iter().map(|&key| E::KeyDown { key: key.into() });
            let up = names.iter().rev().map(|&key| E::KeyUp { key: key.into() });
            Ok(down.chain(up).collect())
        }
        "scroll" => {
            let dy = v.parse::<i64>().ok().filter(|n| (-30..=30).contains(n)).ok_or("Прокрутка")?;
            Ok(vec![E::Scroll { dx: 0, dy }])
        }
        "click" | "move" | "right_click" | "double_click" => {
            let axis = |k: &str, i: usize| -> Result<f64, &str> {
                let n = a[k].as_u64().filter(|n| *n <= 1000).ok_or("Координата за границей экрана")?;
                Ok(bounds[i] + (n as f64 * (bounds[i + 2] - 1.) / 1000.).round())
            };
            let mut out = vec![E::MouseMove { x: axis("x", 0)?, y: axis("y", 1)? }];
            let (button, clicks) = match kind {
                "move" => (Button::Left, 0),
                "right_click" => (Button::Right, 1),
                "double_click" => (Button::Left, 2),
                _ => (Button::Left, 1),
            };
            for _ in 0..clicks {
                out.extend([E::MouseDown { button }, E::MouseUp { button }]);
            }
            Ok(out)
        }
        _ => Err("Неизвестное действие".into()),
    }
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
    if !matches!(kind, "open" | "switch") {
        let posted = input.post(&events(a, bounds)?);
        return posted.and(input.release_all());
    }
    if v.trim().is_empty() || v.to_lowercase().starts_with("switch to ") || v.contains(['\\', '/', ':', '"']) {
        return Err("Нужно имя программы".into());
    }
    let target = if kind == "switch" { Cow::Owned(format!("Switch to {v}")) } else { Cow::Borrowed(v) };
    input.open_app(&target).map(|_| ())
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
fn clear_capture_caches() {
    crate::duplex::clear_focus_cache();
    crate::panorama::clear_jpeg();
}

// A missing input counter cannot authorize a remote step or a bound edit.
fn input_unchanged(snapshot: u64) -> bool {
    snapshot != u64::MAX && monitor::user_input_count() == snapshot
}

fn confidential(text: &str, cfg: &Settings) -> bool {
    private_text(text) || (!cfg.key.is_empty() && text.contains(&cfg.key))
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
    pub(crate) session_memory: crate::memory::Memory,
    memory_generation: u64,
    pub(crate) redirected:bool,
    edit_risk: Option<isize>,
    browser:cdp::Browser,
    pub text_proof: Option<bool>,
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
        clear_capture_caches();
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
            session_memory: crate::memory::Memory::default(),
            memory_generation: crate::memory::generation(),
            redirected:false,
            edit_risk:None,
            browser:Default::default(),
            text_proof: None,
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
        Ok(self.held_count())
    }
    pub fn check(&mut self, busy: bool) -> Result<(), String> {
        if busy && self.memory_generation != crate::memory::generation() {
            return Err("Память сброшена. Повторите команду.".into());
        }
        let (interrupted, stop) = self.monitor.poll();
        if stop { self.stop.store(true,SeqCst); }
        // A steering interrupt also changes the counter. Hook events and Esc
        // still take priority, even when a newer command has already arrived.
        let input_changed = busy && self.remote && !input_unchanged(self.physical);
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
        let until = Instant::now() + Duration::from_millis(ms.min(5000));
        while Instant::now() < until {
            self.check(true)?;
            thread::sleep(Duration::from_millis(10))
        }
        Ok(())
    }
    #[cfg(feature = "desktop-lab")]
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
        let label=if let Some(n)=crate::duplex::focused_edit(owner) {
            Some(n.name)
        } else if let Some(label)=crate::duplex::focused_label(owner) {
            Some(label)
        } else {
            let frame=self.nav.observer().read(650)?;
            let mut focused=frame.nodes.iter().filter(|n|n.focus);
            let first=focused.next();
            if !frame.valid() || frame.window!=owner || focused.next().is_some() || first.is_none_or(|n|!n.enabled) {
                return Err("Проверьте активную кнопку. Подтверждение отменено.".into());
            }
            first.map(|n|n.name.clone())
        };
        let denied=label.as_deref().is_none_or(|s| session::denied(s,task) || private_text(s));
        agent::check_button_law(owner, label.as_deref())?;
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
        self.clear_outcome();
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
        self.clear_outcome();
        if !self.local_only || !self.origin.as_ref().is_some_and(|o| o.valid()) {
            return Err("Диктовка приостановлена".into());
        }
        self.execute(&action("type", text), [0.; 4])
    }
    fn clear_outcome(&mut self) {
        self.verified_note = false;
        self.sent_text = false;
        self.result = None;
    }

    fn report(&mut self, label: impl Into<String>, emit: &mut impl FnMut(String)) {
        let label = label.into();
        self.result = Some(label.clone());
        emit(label);
    }

    fn clear_session(&mut self) {
        self.session_memory = crate::memory::Memory::default();
        self.browser = Default::default();
        self.preview = None;
        crate::brain::new_go_session();
        clear_capture_caches();
        self.nav.cancel();
    }
    pub(crate) fn refresh_memory(&mut self) {
        let generation = crate::memory::generation();
        if self.memory_generation != generation {
            self.memory_generation = generation;
            self.clear_session();
        }
    }
    fn run_once(&mut self, cfg: &Settings, task: &str, emit: &mut impl FnMut(String)) -> Result<(), String> {
        let start = Instant::now();
        self.refresh_memory();
        self.caption = None;
        self.annotation = None;
        self.planned = false;
        self.text_proof = None;
        let setting = crate::settings_cmd::parse(task);
        let cdp_request = task.trim().strip_prefix("/cdp ");
        if setting.is_none() && cdp_request.is_none() && self.clear_requested(task) {
            self.clear_session();
            self.clear_outcome();
            self.report("Память сеанса очищена.", emit);
            return Ok(());
        }

        self.physical = monitor::user_input_count();
        // The ordinary path still finalizes a failed initial check.
        let ready = self.check(false).map(|()| self.clear_outcome());
        if let Some(action) = setting {
            ready?;
            self.remote = false;
            if sensitive(task) || confidential(task, cfg) {
                return Err("Конфиденциальные данные не переданы.".into());
            }
            let label = crate::ui::request_setting(action)?;
            self.nav.restore_speech();
            crate::overlay::answer(crate::scene::window(), &label, None);
            self.report(label, emit);
            return Ok(());
        }
        if let Some(request) = cdp_request {
            ready?;
            if self.local_only || sensitive(request) || confidential(request, cfg) {
                return Err("Проверьте адрес, сетевой режим и отсутствие личных данных.".into());
            }
            emit(crate::i18n::bi("Opening isolated browser…", "Открываю изолированный браузер…").into());
            let stop = self.stop.clone();
            let reply = cdp::run(request, cfg, &stop, || self.check(true))?;
            self.result = Some(reply.clone());
            emit(format!("Ответ · {reply}"));
            return Ok(());
        }
        let result = ready.and_then(|()| self.execute_inner(cfg, task, emit));
        if self.epoch == self.generation.load(SeqCst)
            && self.memory_generation == crate::memory::generation()
            && password::request(task).is_none()
        {
            let summary = match self.result.as_deref() {
                _ if result.is_err() => "not completed",
                Some(label) => label,
                None if self.planned => "AI task completed",
                None if window::command(task) == Some(window::Action::Show) => "WinDive shown",
                None if own_command(task) => "WinDive minimized",
                None if local_key(task).is_some() => "shortcut sent",
                None => "local action completed",
            };
            self.session_memory.remember(task, &cfg.key, summary);
        }
        if result.is_ok() && self.physical == monitor::user_input_count() {
            if let Some((owner, label, mark)) = self.caption.take() {
                self.annotation = mark;
                crate::overlay::answer(owner, &label, mark);
            } else {
                crate::overlay::finish(crate::scene::window(), start);
            }
        } else if let Err(e) = &result
            && self.origin.is_some()
            && !self.stop.load(SeqCst)
            && self.physical == monitor::user_input_count()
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
        self.remote = false;
        if sensitive(task) {
            return Err("Опасное действие заблокировано.".into());
        }
        if let Some(action) = window::command(task) {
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
        if password.is_none() && confidential(task, cfg) {
            return Err("Конфиденциальные данные не отправлены. Для локального ввода выберите поле пароля.".into());
        }
        // Minimize only our own UI, then bind input to the newly verified foreground.
        self.leave_window()?;
        if let Some(value) = password {
            self.password(value)?;
        } else if let Some(label) = agent::browsing::relative_tab_task(self, task)? {
            self.caption = Some((crate::scene::window(), label.into(), None));
            self.result = Some(label.into());
        } else if let Some((action, app)) = window::registry::explicit(task) {
            let _motion = monitor::watch_motion();
            let registry = window::registry::WindowRegistry::read();
            self.window_tool(&registry, action, app, task)?;
            self.report(crate::i18n::bi("Window state verified.", "Состояние окна подтверждено."), emit);
            return Ok(());
        } else if crate::excel::foreground() && let Some((cell, number)) = crate::excel::number_edit(task) {
            let physical = self.physical;
            crate::excel::write_number(&cell, number, || {
                !self.stop.load(SeqCst) && self.epoch == self.generation.load(SeqCst) && input_unchanged(physical)
            })?;
            self.result = Some(format!("Excel {cell} · {number}"));
        } else if let Some(literal) = find_literal(task) && window::registry::is_browser(crate::scene::window()) {
            self.find_in_browser(literal)?;
        } else if let Some(key) = local_key(task) {
            let step = action("press", &key);
            self.check_activation(&step, task)?;
            return self.execute(&step, [0.; 4]);
        } else {
            let use_local = self.local_only || settings::ui_route() == 4 || cfg.key.trim().is_empty() || !ai_configured(cfg);
            if !use_local || !self.local_uia(task)? {
                return self.execute_remote(cfg, task, emit);
            }
        }
        if let Some(label) = &self.result {
            emit(label.clone());
        }
        Ok(())
    }

    fn execute_remote(&mut self, cfg: &Settings, task: &str, emit: &mut impl FnMut(String)) -> Result<(), String> {
        if self.local_only || settings::ui_route() == 4 {
            return Err("Для этой команды подключите ИИ в настройках.".into());
        }
        self.check(true)?;
        validate_planner(cfg)?;
        emit(crate::i18n::bi("Connecting to the AI service…", "Подключаюсь к сервису ИИ…").into());
        self.planned = true;
        self.remote = true;
        let _motion = monitor::watch_motion();
        let result = self.agent(cfg, task, emit);
        let release = self.input.release_all();
        if self.trace {
            if let Some(us) = monitor::takeover_delay_us() {
                println!("takeover_to_release_us={us}");
            }
            println!("release_all={} held={}", release.is_ok(), self.held_count());
        }
        self.remote = false;
        result.and(release.map(|_| ()))
    }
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
        let _motion=monitor::watch_motion();
        let physical=self.physical;
        self.execute(&action("press","ctrl+f"),[0.;4])?;
        let started=Instant::now();
        let field=loop {
            self.check(false)?;
            if crate::scene::window()!=owner {return Err("Окно браузера изменилось.".into());}
            if let Some(f)=crate::duplex::BrowserFind::focused(owner) {break f;}
            if started.elapsed()>Duration::from_millis(450) {
                return Err("Строка Ctrl+F не подтверждена. Текст не введён.".into());
            }
            thread::sleep(Duration::from_millis(20));
        };
        let stable = || input_unchanged(physical) && field.current(owner);
        if !stable() {return Err("Строка поиска больше не активна.".into());}
        self.execute(&action("press","ctrl+a"),[0.;4])?;
        let stop=&self.stop;
        self.input.type_dictation(literal,true,||!stop.load(SeqCst) && stable())?;
        let start=Instant::now();
        while stable() && start.elapsed()<Duration::from_millis(600) {
            if field.matched(literal) && stable() {
                self.result=Some("Совпадение на странице подтверждено.".into());
                return Ok(());
            }
            thread::sleep(Duration::from_millis(20));
        }
        Err("Поиск выполнен, совпадение не подтверждено.".into())
    }

    pub(crate) fn clear_requested(&self, task: &str) -> bool { session::reset(task) }
}
