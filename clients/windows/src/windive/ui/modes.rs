//! API provider tabs, offline toggle, and agent harness / Live selector.
use super::*;
use crate::settings::{self, GO, GOOGLE, OPENAI, ROUTER, routes::Routes};
use std::sync::atomic::AtomicU8;

pub(super) const HOME_MODE: i32 = 153;
pub(super) const PREF_MODE: i32 = 154;
pub(super) const OFFLINE_TOGGLE: i32 = 160;
pub(super) const GO_TAB: i32 = 161;
pub(super) const GOOGLE_TAB: i32 = 162;
pub(super) const OPENAI_TAB: i32 = 163;
pub(super) const ROUTER_TAB: i32 = 164;
const TABS: [(i32, &str, &str); 4] = [(GO_TAB, GO, "OpenCode Go"), (GOOGLE_TAB, GOOGLE, "Google"), (OPENAI_TAB, OPENAI, "OpenAI"), (ROUTER_TAB, ROUTER, "RouterAI")];
const CUSTOM: i32 = 0;
const LOCAL: i32 = 4;

static CURRENT: AtomicU8 = AtomicU8::new(0);
static KEYS_CACHE: std::sync::Mutex<Option<Vec<(i32, bool)>>> = std::sync::Mutex::new(None);
static LIVE_CACHE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
thread_local! { static TAB_ID: Cell<i32> = const { Cell::new(0) }; }

pub(super) fn invalidate_cache() {
    if let Ok(mut g) = KEYS_CACHE.lock() { *g = None; }
    if let Ok(mut g) = LIVE_CACHE.lock() { *g = None; }
}
pub(super) fn prewarm(cfg: &crate::Settings) {
    let keys = TABS.iter().map(|&(id, url, _)| (id, !settings::for_endpoint(url).key.is_empty())).collect();
    if let Ok(mut g) = KEYS_CACHE.lock() { *g = Some(keys); }
    let live = Routes::load(cfg).map(|r| if r.live.protocol == "google-live" { "Gemini".to_owned() } else { "OpenAI".to_owned() }).unwrap_or_else(|_| "—".to_owned());
    if let Ok(mut g) = LIVE_CACHE.lock() { *g = Some(live); }
}
pub(super) fn restore() { CURRENT.store(settings::ui_route(), Ordering::Release); }
fn selected_mode() -> i32 { CURRENT.load(Ordering::Acquire) as i32 }
pub(super) fn selected(id: i32) -> bool { id == TAB_ID.get() }
pub(crate) fn offline() -> bool { selected_mode() == LOCAL }

pub(super) fn config(base: &Settings) -> Result<Settings, String> {
    let id = selected_mode();
    if id == CUSTOM { return Ok(base.clone()); }
    if id == LOCAL {
        let mut cfg = base.clone();
        cfg.endpoint.clear(); cfg.key.clear(); cfg.model.clear();
        return Ok(cfg);
    }
    let endpoints: &[&str] = match id { 1 => &[GO, OPENAI, ROUTER], 2 => &[OPENAI], _ => &[ROUTER] };
    for &ep in endpoints {
        let mut cfg = settings::for_endpoint(ep);
        if cfg.key.trim().is_empty() || cfg.endpoint != ep { continue; }
        cfg.model = match ep { GO => settings::GO_AUTO, OPENAI => "gpt-6.1-terra", _ => settings::DEFAULT_MODEL }.to_owned();
        cfg.speech = base.speech.clone(); cfg.lang = base.lang; cfg.ui_lang = base.ui_lang; cfg.light = base.light;
        return Ok(cfg);
    }
    Err(bi("No saved API key. Add it in Settings and save.", "Нет ключа API. Укажите ключ в настройках и сохраните.").into())
}

pub(super) fn service(url: &str, key: bool) -> String {
    if !key { bi("No key", "Нет ключа").to_owned() }
    else if crate::brain::last_http_ms(url).is_some() { bi("Connected", "Подключён").to_owned() }
    else { bi("Key saved", "Ключ сохранён").to_owned() }
}

pub(super) fn select(hwnd: HWND, id: i32) {
    if let Some((_, url, _)) = TABS.iter().find(|t| t.0 == id) {
        if text(child(hwnd, ENDPOINT)) != *url { select_provider(hwnd, url); }
        if id == GOOGLE_TAB {
            status(hwnd, bi("Enter 1–4 Google AI Studio keys separated by commas.", "Вставьте 1–4 ключа Google AI Studio через запятую."), false);
        }
        unsafe { let _ = SetFocus(Some(child(hwnd, KEY))); }
    }
}

pub(super) fn update_label(hwnd: HWND) {
    let pending = crate::update::pending_version();
    for id in [UPDATE, HOME_MODE] {
        let title = if crate::STORE { String::from("Microsoft Store") }
            else if let Some(ref v) = pending { format!("{} {v}", bi("Install", "Обновить до")) }
            else if id == UPDATE { bi("Check updates", "Обновления").into() }
            else { bi("Check for updates", "Проверить обновления").into() };
        if text(child(hwnd, id)) != title { set(child(hwnd, id), &title); }
    }
}

pub(super) fn labels(hwnd: HWND) {
    update_label(hwnd);
    if !PREFS.get() { return; }
    set(child(hwnd, OFFLINE_TOGGLE), if offline() { bi("Offline only", "Только офлайн") } else { bi("AI enabled", "ИИ разрешён") });
    let cfg = settings(hwnd);
    TAB_ID.set(0);
    let saved_map = KEYS_CACHE.lock().ok().and_then(|mut g| Some(g.get_or_insert_with(|| TABS.iter().map(|&(id, url, _)| (id, !settings::for_endpoint(url).key.is_empty())).collect()).clone())).unwrap_or_default();
    for (id, url, name) in TABS {
        if cfg.endpoint == url { TAB_ID.set(id); }
        let label = format!("{name}{}", if saved_map.iter().any(|&(k, v)| k == id && v) { " ✓" } else { "" });
        if text(child(hwnd, id)) != label { set(child(hwnd, id), &label); }
    }
    let live = LIVE_CACHE.lock().ok().and_then(|mut g| Some(g.get_or_insert_with(|| Routes::load(&cfg).map(|_| "Gemini".to_owned()).unwrap_or_else(|_| "—".to_owned())).clone())).unwrap_or_else(|| "—".to_owned());
    let audio = settings::audio();
    let name = match audio.active_harness() {
        "" => "API", "antigravity" => "Antigravity", "codex" => "Codex", "claude" => "Claude",
        "opencode" => "OpenCode", "hermes" => "Hermes", "kimi" => "Kimi", "inbox" => "Inbox", other => other,
    };
    let route_text = format!("{} · {name} / {live} ▾", bi("Agent", "Агент"));
    if text(child(hwnd, ROUTES)) != route_text { set(child(hwnd, ROUTES), &route_text); }
}

pub(super) fn saved(_hwnd: HWND) -> Result<(), String> {
    invalidate_cache();
    if !offline() && selected_mode() != CUSTOM { settings::save_ui_route(0)?; CURRENT.store(0, Ordering::Release); }
    Ok(())
}
pub(super) fn toggle_offline(hwnd: HWND) { apply_ui_setting(hwnd, Setting::Offline(!offline())); }
pub(super) fn set_offline(hwnd: HWND, offline_mode: bool) -> Result<&'static str, String> {
    let v = if offline_mode { 4 } else { 0 };
    settings::save_ui_route(v)?; CURRENT.store(v, Ordering::Release);
    CLOUD.set(!offline() && crate::drive::ai_configured(&settings(hwnd)));
    labels(hwnd);
    Ok(if offline() && crate::voice::tiny::ready() { bi("Offline · TinyASR", "Офлайн · TinyASR") }
        else if offline() { bi("Offline text commands only.", "Только локальные текстовые команды.") }
        else { bi("AI enabled.", "ИИ разрешён.") })
}

pub(super) fn conversation(hwnd: HWND) {
    let detected = crate::agent_bridge::harnesses::detect_all();
    let cli_harnesses: Vec<(String, String, bool)> = detected.iter().filter(|d| d.bidirectional()).map(|d| (d.harness.id.clone(), d.harness.name.clone(), d.present())).collect();
    let detected_count = detected.iter().filter(|d| d.present()).count();
    let prefs_now = settings::audio();
    let active_id = prefs_now.active_harness().to_owned();
    let item = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let add = |id: usize, checked: bool, label: &str| { let _ = AppendMenuW(menu, if checked { MF_STRING | MF_CHECKED } else { MF_STRING }, id, PCWSTR(wide(label).as_ptr())); };
        add(10, active_id.is_empty(), bi("Fast API (built-in)", "Быстрый API (встроенный)"));
        for (i, (id, name, present)) in cli_harnesses.iter().enumerate() { add(20 + i, active_id == *id, &if *present { format!("{name} ✓") } else { name.clone() }); }
        add(11, active_id == "inbox", bi("Chat inbox (any IDE/Desktop MCP)", "Передача в открытый чат · inbox"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add(12, prefs_now.mission_isolated, bi("Separate chat per task", "Отдельный чат под каждую задачу"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add(14, false, &if i18n::ui() == Lang::Ru { format!("Подключить все найденные (CLI + Desktop · {detected_count})…") } else { format!("Connect all detected ({detected_count})…") });
        for (i, (_, name, present)) in cli_harnesses.iter().enumerate() { if *present { add(50 + i, false, &format!("{} {name}", bi("Connect MCP:", "Подключить MCP:"))); } }
        add(15, false, bi("Copy universal MCP JSON", "Скопировать MCP-конфиг (JSON)"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add(4, false, bi("Start Gemini Live conversation", "Начать живой разговор Gemini Live"));
        let mut r = RECT::default();
        let _ = GetWindowRect(child(hwnd, ROUTES), &mut r);
        let n = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, r.left, r.bottom, None, hwnd, None).0;
        let _ = DestroyMenu(menu);
        n
    };
    match item {
        4 => command(hwnd, CONVERSE),
        10 | 11 => {
            let mut p = settings::audio(); p.harness_id = if item == 11 { "inbox".into() } else { String::new() }; p.agent_mode = if item == 11 { 3 } else { 0 };
            if let Err(e) = settings::save_audio(&p) { return status(hwnd, &e, true); }
            labels(hwnd); status(hwnd, bi("Agent selected.", "Способ управления сохранён."), false);
        }
        12 => {
            let mut p = settings::audio(); p.mission_isolated = !p.mission_isolated;
            if let Err(e) = settings::save_audio(&p) { return status(hwnd, &e, true); }
            status(hwnd, bi("Chat scope updated.", "Режим чата обновлён."), false);
        }
        14 => {
            let target = hwnd.0 as isize;
            std::thread::spawn(move || {
                let count = crate::agent_bridge::register_all().map(|v| v.len()).unwrap_or(0);
                let _ = unsafe { PostMessageW(Some(HWND(target as *mut _)), WM_APP + 92, WPARAM(count), LPARAM(0)) };
            });
            status(hwnd, bi("Connecting all detected harnesses…", "Подключаю все найденные харнессы…"), false);
        }
        15 => match crate::clipboard::copy_text(&crate::agent_bridge::harnesses::mcp_snippet()) {
            Ok(()) => status(hwnd, bi("MCP JSON copied.", "MCP-конфиг скопирован."), false),
            Err(e) => status(hwnd, &e, true),
        },
        id if (20..50).contains(&id) => if let Some((hid, _, _)) = cli_harnesses.get((id - 20) as usize) {
            let mut p = settings::audio(); p.harness_id = hid.clone(); p.agent_mode = match hid.as_str() { "antigravity" => 1, "codex" => 2, _ => 1 };
            if let Err(e) = settings::save_audio(&p) { return status(hwnd, &e, true); }
            labels(hwnd); status(hwnd, bi("Agent harness selected.", "Агентский харнесс выбран."), false);
        },
        id if id >= 50 => if let Some((hid, _, _)) = cli_harnesses.get((id - 50) as usize) {
            let (hid, target) = (hid.clone(), hwnd.0 as isize);
            std::thread::spawn(move || {
                let ok = usize::from(crate::agent_bridge::register_harness(&hid).is_ok());
                let _ = unsafe { PostMessageW(Some(HWND(target as *mut _)), WM_APP + 92, WPARAM(ok), LPARAM(0)) };
            });
            status(hwnd, bi("Connecting MCP…", "Подключаю MCP…"), false);
        },
        _ => {}
    }
}
