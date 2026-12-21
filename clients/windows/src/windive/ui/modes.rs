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
thread_local! { static TAB_ID:Cell<i32>=const{Cell::new(0)}; }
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
            GO => settings::GO_MODELS[0],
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
    if let Some(ms) = crate::brain::last_http_ms(url) {
        format!("{} · {ms} {}", bi("Connected", "Подключён"), bi("ms", "мс"))
    } else {
        bi("Key saved", "Ключ сохранён").to_owned()
    }
}
pub(super) fn select(hwnd: HWND, id: i32) {
    if let Some((_, url, _)) = TABS.iter().find(|t| t.0 == id) {
        if text(child(hwnd, ENDPOINT)) != *url {
            select_provider(hwnd, url);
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
    set(child(hwnd, PREF_MODE), &hotkey::caption());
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
    for (id, url, name) in TABS {
        if cfg.endpoint == url {
            TAB_ID.set(id);
        }
        let saved = !settings::for_endpoint(url).key.is_empty();
        set(child(hwnd, id), &format!("{name}{}", if saved { " ✓" } else { "" }));
    }
    let live = if settings::audio().fast_live { bi("Fast cascade", "Быстрый каскад") } else { Routes::load(&cfg)
        .map(|r| {
            if r.live.protocol == "google-live" {
                "Gemini"
            } else {
                "OpenAI"
            }
        })
        .unwrap_or("—") };
    set(
        child(hwnd, ROUTES),
        &format!("{} · {live}  ▾", bi("Conversation", "Разговор")),
    );
}
pub(super) fn saved(hwnd: HWND) {
    if !offline() && selected_mode() != CUSTOM {
        if let Err(e) = settings::save_ui_route(0) {
            status(hwnd, &e, true);
            return;
        }
        CURRENT.store(0, Ordering::Release);
    }
}
pub(super) fn toggle_offline(hwnd: HWND) {
    let v = if offline() { 0 } else { 4 };
    if let Err(e) = settings::save_ui_route(v) {
        status(hwnd, &e, true);
        return;
    }
    CURRENT.store(v, Ordering::Release);
    CLOUD.set(!offline() && crate::drive::ai_configured(&settings(hwnd)));
    labels(hwnd);
    status(
        hwnd,
        if offline() {
            bi(
                "Offline commands and dictation only.",
                "Работают только локальные команды и диктовка.",
            )
        } else {
            bi(
                "AI enabled for commands. Dictation stays offline.",
                "ИИ разрешён для команд. Диктовка остаётся локальной.",
            )
        },
        false,
    );
}
pub(super) fn conversation(hwnd: HWND) {
    let item = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        for (i, (name, url)) in [("Google Gemini", GOOGLE), ("OpenAI Realtime", OPENAI)]
            .into_iter()
            .enumerate()
        {
            let saved = !settings::for_endpoint(url).key.is_empty();
            let title = format!("{name} · {}", service(url, saved));
            let _ = AppendMenuW(menu, MF_STRING, i + 1, PCWSTR(wide(&title).as_ptr()));
        }
        let title=wide(bi("Fast cascade · GigaAM + AI + GigaEdge","Быстрый каскад · GigaAM + ИИ + GigaEdge"));
        let _ = AppendMenuW(menu, MF_STRING, 3, PCWSTR(title.as_ptr()));
        let mut r = RECT::default();
        let _ = GetWindowRect(child(hwnd, ROUTES), &mut r);
        let n = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, r.left, r.bottom, None, hwnd, None).0;
        let _ = DestroyMenu(menu);
        n
    };
    if !matches!(item, 1..=3) {return;}
    let mut prefs = settings::audio();
    prefs.fast_live = item == 3;
    if item==3 {
        if let Err(e) = settings::save_audio(&prefs){return status(hwnd,&e,true)}
        labels(hwnd);
        status(hwnd,bi("Local speech and your selected AI.", "Речь на компьютере, ответы через выбранную модель ИИ."),false);
        return;
    }
    let google = item == 1;
    if let Err(e) = settings::routes::set_live_provider(google) {
        status(hwnd, &e, true);
        return;
    }
    if let Err(e)=settings::save_audio(&prefs){return status(hwnd,&e,true)}
    labels(hwnd);
    let missing = settings::for_endpoint(if google { GOOGLE } else { OPENAI })
        .key
        .is_empty();
    status(
        hwnd,
        if missing {
            if google {
                bi("Add your Google API key.", "Добавьте ключ на вкладке Google.")
            } else {
                bi("Add your OpenAI API key.", "Добавьте ключ на вкладке OpenAI.")
            }
        } else {
            bi("Conversation provider saved.", "Сервис для живого разговора сохранён.")
        },
        missing,
    );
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
