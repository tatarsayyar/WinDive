//! The selected API controls planning. Conversation uses a separate provider.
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
const TABS: [(i32, &str, &str); 4] = [
    (GO_TAB, GO, "OpenCode Go"),
    (GOOGLE_TAB, GOOGLE, "Google"),
    (OPENAI_TAB, OPENAI, "OpenAI"),
    (ROUTER_TAB, ROUTER, "RouterAI"),
];
// Read older preferences until a user explicitly saves an API choice.
const CUSTOM: i32 = 0;
const LOCAL: i32 = 4;
static CURRENT: AtomicU8 = AtomicU8::new(0);
static KEYS_CACHE: std::sync::Mutex<Option<Vec<(i32, bool)>>> = std::sync::Mutex::new(None);
static LIVE_CACHE: std::sync::Mutex<Option<String>> = std::sync::Mutex::new(None);
thread_local! {
    static TAB_ID: Cell<i32> = const { Cell::new(0) };
}
pub(super) fn invalidate_cache() {
    if let Ok(mut g) = KEYS_CACHE.lock() { *g = None; }
    if let Ok(mut g) = LIVE_CACHE.lock() { *g = None; }
}
pub(super) fn prewarm(cfg: &crate::Settings) {
    let keys: Vec<(i32, bool)> = TABS.iter()
        .map(|&(id, url, _)| (id, !settings::for_endpoint(url).key.is_empty()))
        .collect();
    if let Ok(mut g) = KEYS_CACHE.lock() { *g = Some(keys); }
    let live = Routes::load(cfg)
        .map(|r| if r.live.protocol == "google-live" { "Gemini".to_owned() } else { "OpenAI".to_owned() })
        .unwrap_or_else(|_| "—".to_owned());
    if let Ok(mut g) = LIVE_CACHE.lock() { *g = Some(live); }
}
pub(super) fn restore() {
    // Profiles 1..3 were written by the old route picker. Their provider
    // is still resolved once on load, never rewritten merely by opening UI.
    CURRENT.store(settings::ui_route(), Ordering::Release);
}
fn selected_mode() -> i32 {
    CURRENT.load(Ordering::Acquire) as i32
}
pub(super) fn selected(id: i32) -> bool {
    id == TAB_ID.get()
}
pub(super) fn hybrid() -> bool {
    selected_mode() == 1
}
pub(super) fn manual() -> bool {
    matches!(selected_mode(), 2 | 3)
}
pub(super) fn offline() -> bool {
    selected_mode() == LOCAL
}
fn resolve(id: i32, base: &Settings, mut read: impl FnMut(&str) -> Settings) -> Result<Settings, String> {
    if id == CUSTOM {
        return Ok(base.clone());
    }
    if id == LOCAL {
        let mut cfg = base.clone();
        cfg.provider = Provider::Api;
        cfg.endpoint.clear();
        cfg.key.clear();
        cfg.model.clear();
        return Ok(cfg);
    }
    let endpoints: &[&str] = match id {
        1 => &[GO, OPENAI, ROUTER],
        2 => &[OPENAI],
        _ => &[ROUTER],
    };
    for &endpoint in endpoints {
        let mut cfg = read(endpoint);
        if cfg.key.trim().is_empty() || cfg.provider != Provider::Api || cfg.endpoint != endpoint {
            continue;
        }
        cfg.model = match endpoint {
            GO => settings::GO_AUTO,
            OPENAI => "gpt-6.1-terra",
            _ => settings::DEFAULT_MODEL,
        }
        .to_owned();
        cfg.speech = base.speech.clone();
        cfg.lang = base.lang;
        cfg.ui_lang = base.ui_lang;
        cfg.light = base.light;
        return Ok(cfg);
    }
    let service = match id {
        2 => "OpenAI",
        3 => "RouterAI",
        _ => "OpenCode Go / OpenAI / RouterAI",
    };
    Err(format!(
        "{} {service}. {}",
        bi("No key for", "Нет ключа"),
        bi("Add it in Settings and save.", "Укажите ключ в настройках и сохраните.")
    ))
}
pub(super) fn config(base: &Settings) -> Result<Settings, String> {
    resolve(selected_mode(), base, settings::for_endpoint)
}

pub(super) fn service(url: &str, key: bool) -> String {
    if !key {
        return bi("No key", "Нет ключа").to_owned();
    }
    if crate::brain::last_http_ms(url).is_some() {
        bi("Connected", "Подключён").to_owned()
    } else {
        bi("Key saved", "Ключ сохранён").to_owned()
    }
}
pub(super) fn select(hwnd: HWND, id: i32) {
    if let Some((_, url, _)) = TABS.iter().find(|t| t.0 == id) {
        if text(child(hwnd, ENDPOINT)) != *url {
            select_provider(hwnd, url);
        }
        if text(child(hwnd,KEY)).is_empty() && text(child(hwnd,ENDPOINT)) == *url
            && let Some(key) = settings::portable_key(url) {
            clear_key(hwnd);
            set(child(hwnd,KEY),&key);
            status(hwnd,bi("Found the key from WinDive 5.1. Test and save it.","Нашёл ключ из WinDive 5.1. Проверьте подключение и сохраните."),false);
        } else if id == GOOGLE_TAB {
            status(
                hwnd,
                bi(
                    "Enter 1–4 Google AI Studio keys separated by commas. Model quotas depend on your account.",
                    "Вставьте 1–4 ключа Google AI Studio через запятую. Лимиты моделей зависят от аккаунта.",
                ),
                false,
            );
        }
        unsafe {
            let _ = SetFocus(Some(child(hwnd, KEY)));
        }
    }
}
pub(super) fn update_label(hwnd: HWND) {
    let pending = crate::update::pending_version();
    for id in [UPDATE, HOME_MODE] {
        let title = if crate::STORE {
            String::from("Microsoft Store")
        } else if let Some(ref v) = pending {
            format!("{} {v}", bi("Install", "Обновить до"))
        } else if id == UPDATE {
            bi("Check updates", "Обновления").into()
        } else {
            bi("Check for updates", "Проверить обновления").into()
        };
        if text(child(hwnd, id)) != title {
            set(child(hwnd, id), &title);
        }
    }
}
pub(super) fn labels(hwnd: HWND) {
    update_label(hwnd);
    if !PREFS.get() { return; }
    set(
        child(hwnd, OFFLINE_TOGGLE),
        if offline() {
            bi("Offline only", "Только офлайн")
        } else {
            bi("AI enabled", "ИИ разрешён")
        },
    );
    let cfg = settings(hwnd);
    TAB_ID.set(0);
    let saved_map = KEYS_CACHE
        .lock()
        .ok()
        .and_then(|mut g| {
            Some(
                g.get_or_insert_with(|| {
                    TABS.iter()
                        .map(|&(id, url, _)| (id, !settings::for_endpoint(url).key.is_empty()))
                        .collect()
                })
                .clone(),
            )
        })
        .unwrap_or_default();
    for (id, url, name) in TABS {
        if cfg.endpoint == url {
            TAB_ID.set(id);
        }
        let saved = saved_map.iter().any(|&(k, v)| k == id && v);
        let label = format!("{name}{}", if saved { " ✓" } else { "" });
        if text(child(hwnd, id)) != label {
            set(child(hwnd, id), &label);
        }
    }
    let live = if settings::audio().fast_live {
        bi("Fast cascade", "Быстрый каскад").to_owned()
    } else {
        LIVE_CACHE
            .lock()
            .ok()
            .and_then(|mut g| {
                Some(
                    g.get_or_insert_with(|| {
                        Routes::load(&cfg)
                            .map(|r| {
                                if r.live.protocol == "google-live" {
                                    "Gemini".to_owned()
                                } else {
                                    "OpenAI".to_owned()
                                }
                            })
                            .unwrap_or_else(|_| "—".to_owned())
                    })
                    .clone(),
                )
            })
            .unwrap_or_else(|| "—".to_owned())
    };
    let audio = settings::audio();
    let active = audio.active_harness();
    let name = match active {
        "" => "API",
        "antigravity" => "Antigravity",
        "codex" => "Codex",
        "claude" => "Claude",
        "opencode" => "OpenCode",
        "hermes" => "Hermes",
        "kimi" => "Kimi",
        "inbox" => "Inbox",
        other => other,
    };
    let route_text = format!("{} · {name} / {live} ▾", bi("Agent", "Агент"));
    if text(child(hwnd, ROUTES)) != route_text {
        set(child(hwnd, ROUTES), &route_text);
    }
}
pub(super) fn saved(_hwnd: HWND) -> Result<(), String> {
    invalidate_cache();
    if !offline() && selected_mode() != CUSTOM {
        settings::save_ui_route(0)?;
        CURRENT.store(0, Ordering::Release);
    }
    Ok(())
}
pub(super) fn toggle_offline(hwnd: HWND) {
    apply_ui_setting(hwnd, Setting::Offline(!offline()));
}
pub(super) fn set_offline(hwnd: HWND, offline_mode: bool) -> Result<&'static str, String> {
    let v = if offline_mode { 4 } else { 0 };
    settings::save_ui_route(v)?;
    CURRENT.store(v, Ordering::Release);
    CLOUD.set(!offline() && crate::drive::ai_configured(&settings(hwnd)));
    labels(hwnd);
    Ok(if offline() && crate::voice::tiny::ready(){
        bi("Offline · TinyASR", "Офлайн · TinyASR")
    }else if offline() {
            bi(
                "Offline text commands only.",
                "Только локальные текстовые команды. Микрофон отключён.",
            )
        } else if MODE.get() == Mode::Live && OFFLINE.get() {
            bi("AI enabled for the next session.", "ИИ разрешён для следующего сеанса.")
        } else {
            bi(
                "AI enabled for commands. Google speech is available.",
                "ИИ разрешён для команд. Доступна речь через Google.",
            )
        })
}
pub(super) fn conversation(hwnd: HWND) {
    let detected = crate::agent_bridge::harnesses::detect_all();
    let cli_harnesses: Vec<(String, String, bool)> = detected
        .iter()
        .filter(|d| d.bidirectional())
        .map(|d| (d.harness.id.clone(), d.harness.name.clone(), d.present()))
        .collect();
    let detected_count = detected.iter().filter(|d| d.present()).count();
    let prefs_now = settings::audio();
    let active_id = prefs_now.active_harness().to_owned();
    let item = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let add = |id: usize, checked: bool, label: &str| {
            let flags = if checked { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, flags, id, PCWSTR(wide(label).as_ptr()));
        };
        add(10, active_id.is_empty(), bi("Fast API (built-in)", "Быстрый API (встроенный)"));
        for (i, (id, name, present)) in cli_harnesses.iter().enumerate() {
            let label = if *present { format!("{name} ✓") } else { name.clone() };
            add(20 + i, active_id == *id, &label);
        }
        add(11, active_id == "inbox", bi("Chat inbox (any IDE/Desktop MCP)", "Передача в открытый чат · inbox"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add(
            12,
            prefs_now.mission_isolated,
            bi("Separate chat per task (fresh mission)", "Отдельный чат под каждую задачу"),
        );
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let connect_all = if i18n::ui() == Lang::Ru {
            format!("Подключить все найденные (CLI + Desktop · {detected_count})…")
        } else {
            format!("Connect all detected (CLI + Desktop · {detected_count})…")
        };
        add(14, false, &connect_all);
        for (i, (id, name, present)) in cli_harnesses.iter().enumerate() {
            if *present {
                let lbl = format!("{} {name}", bi("Connect MCP:", "Подключить MCP:"));
                let _ = id;
                add(50 + i, false, &lbl);
            }
        }
        add(15, false, bi("Copy universal MCP JSON (any CLI/IDE)", "Скопировать MCP-конфиг (для любого харнесса)"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let start = wide(bi("Start live conversation", "Начать живой разговор"));
        let _ = AppendMenuW(menu, MF_STRING, 4, PCWSTR(start.as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        for (i, (name, url)) in [("Google Gemini", GOOGLE), ("OpenAI Realtime", OPENAI)]
            .into_iter()
            .enumerate()
        {
            let saved = !settings::for_endpoint(url).key.is_empty();
            let title = format!("{name} · {}", service(url, saved));
            let _ = AppendMenuW(menu, MF_STRING, i + 1, PCWSTR(wide(&title).as_ptr()));
        }
        let title=wide(bi("Fast cascade · speech + AI","Быстрый каскад · речь + ИИ"));
        let _ = AppendMenuW(menu, MF_STRING, 3, PCWSTR(title.as_ptr()));
        let mut r = RECT::default();
        let _ = GetWindowRect(child(hwnd, ROUTES), &mut r);
        let n = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, r.left, r.bottom, None, hwnd, None).0;
        let _ = DestroyMenu(menu);
        n
    };
    use crate::settings_cmd::Conversation::{Fast, Gemini, OpenAi};
    let route = match item {
        1 => Gemini, 2 => OpenAi, 3 => Fast,
        4 => return command(hwnd, CONVERSE),
        10 | 11 => {
            let mut prefs = settings::audio();
            prefs.harness_id = if item == 11 { "inbox".into() } else { String::new() };
            prefs.agent_mode = if item == 11 { 3 } else { 0 };
            if let Err(e) = settings::save_audio(&prefs) { return status(hwnd, &e, true); }
            labels(hwnd);
            return status(hwnd, bi("Agent selected.", "Способ управления сохранён."), false);
        }
        12 => {
            let mut prefs = settings::audio();
            prefs.mission_isolated = !prefs.mission_isolated;
            if let Err(e) = settings::save_audio(&prefs) { return status(hwnd, &e, true); }
            return status(
                hwnd,
                if prefs.mission_isolated {
                    bi("Each task will start a fresh agent chat.", "Каждая задача будет открывать отдельный чат агента.")
                } else {
                    bi("Tasks will continue the shared WinDive chat.", "Задачи будут продолжать общий чат WinDive.")
                },
                false,
            );
        }
        14 => {
            let target = hwnd.0 as isize;
            std::thread::spawn(move || {
                let count = crate::agent_bridge::register_all().map(|v| v.len()).unwrap_or(0);
                let _ = unsafe { PostMessageW(Some(HWND(target as *mut _)), WM_APP + 92, WPARAM(count), LPARAM(0)) };
            });
            return status(hwnd, bi("Connecting all detected harnesses…", "Подключаю все найденные харнессы…"), false);
        }
        15 => {
            let snippet = crate::agent_bridge::harnesses::mcp_snippet();
            return match crate::clipboard::copy_text(&snippet) {
                Ok(()) => status(hwnd, bi("MCP JSON copied to clipboard.", "MCP-конфиг скопирован в буфер обмена."), false),
                Err(e) => status(hwnd, &e, true),
            };
        }
        id if (20..50).contains(&id) => {
            if let Some((hid, _, _)) = cli_harnesses.get((id - 20) as usize) {
                let mut prefs = settings::audio();
                prefs.harness_id = hid.clone();
                prefs.agent_mode = match hid.as_str() { "antigravity" => 1, "codex" => 2, _ => 1 };
                if let Err(e) = settings::save_audio(&prefs) { return status(hwnd, &e, true); }
                labels(hwnd);
                return status(hwnd, bi("Agent harness selected.", "Агентский харнесс выбран."), false);
            }
            return;
        }
        id if id >= 50 => {
            if let Some((hid, _, _)) = cli_harnesses.get((id - 50) as usize) {
                let hid = hid.clone();
                let target = hwnd.0 as isize;
                std::thread::spawn(move || {
                    let ok = usize::from(crate::agent_bridge::register_harness(&hid).is_ok());
                    let _ = unsafe { PostMessageW(Some(HWND(target as *mut _)), WM_APP + 92, WPARAM(ok), LPARAM(0)) };
                });
                return status(hwnd, bi("Connecting MCP…", "Подключаю MCP…"), false);
            }
            return;
        }
        _ => return,
    };
    apply_ui_setting(hwnd, Setting::Conversation(route));
}

#[test]
fn routes_do_not_mutate_profiles_or_fall_back_to_cloud_in_offline_mode() {
    let base = Settings {
        model: "manual".into(),
        endpoint: String::new(),
        key: String::new(),
        speech: String::new(),
        provider: Provider::Api,
        opencode_model: String::new(),
        light: false,
        lang: None,
        ui_lang: None,
    };
    let fake = |endpoint: &str| Settings {
        endpoint: endpoint.into(),
        key: "test".into(),
        provider: Provider::Api,
        ..base.clone()
    };
    for (mode, endpoint) in [(1, GO), (2, OPENAI), (3, ROUTER)] {
        assert_eq!(resolve(mode, &base, fake).unwrap().endpoint, endpoint);
    }
    assert!(resolve(LOCAL, &base, |_| panic!()).unwrap().endpoint.is_empty());
    assert_eq!(resolve(CUSTOM, &base, |_| panic!()).unwrap().model, "manual");
    assert!(resolve(2, &base, |_| base.clone()).is_err());
}

#[test]
fn mode_buttons_fit_work_area_at_fractional_dpi() {
    SETUP.set(false);
    let home = DPI.get();
    for dpi in [96, 120, 144, 192] {
        DPI.set(dpi);
        let mut shown = Vec::<RECT>::new();
        for &(id, _, area) in CONTROLS {
            if !visible(id, true) {
                continue;
            }
            let [x, y, w, h] = control_bounds(id, area);
            // Secondary monitor to the left and above the primary monitor.
            let (l, t) = (px(x) - px(WIDTH), px(y) - px(HEIGHT));
            let bounds = RECT {
                left: l,
                top: t,
                right: l + px(w),
                bottom: t + px(h),
            };
            assert!(l >= -px(WIDTH) && t >= -px(HEIGHT) && bounds.right <= 0 && bounds.bottom <= 0);
            assert!(
                shown
                    .iter()
                    .all(|b| bounds.right <= b.left || l >= b.right || bounds.bottom <= b.top || t >= b.bottom)
            );
            shown.push(bounds);
        }
        assert_eq!(
            shown.len(),
            CONTROLS.iter().filter(|(id, _, _)| visible(*id, true)).count()
        );
        assert!(shown.len() >= 18);
    }
    DPI.set(home);
}
