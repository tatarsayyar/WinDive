//! Independent routing settings. URLs are never edited with a hidden, inherited secret.
use super::*;
use crate::settings::routes::{PRESETS, Routes, Slot};
use windows::Win32::UI::Input::KeyboardAndMouse::EnableWindow;
const SAVE_ROUTES: i32 = 500;
const NOTICE: i32 = 501;
const LEVEL: i32 = 502;
const ROUTER: &[&str] = &[
    "off",
    "google-decisions",
    "google-decisions-bearer",
    "openai-router-fallback",
];
const PLAN_MODE: &[&str] = &["openai", "google-rest"];
const LIVE_MODE: &[&str] = &["google-live", "openai-realtime"];

fn control(h: HWND, id: i32, class: PCWSTR, style: u32, value: &str, r: Area) -> windows::core::Result<HWND> {
    let [x, y, width, height] = r;
    unsafe {
        let c = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            PCWSTR(wide(value).as_ptr()),
            WS_CHILD | WS_VISIBLE | WS_TABSTOP | WINDOW_STYLE(style),
            px(x),
            px(y),
            px(width),
            px(height),
            Some(h),
            Some(HMENU(id as isize as *mut _)),
            None,
            None,
        )?;
        SendMessageW(
            c,
            WM_SETFONT,
            Some(WPARAM(THEME.with_borrow(|t| t.fonts[1].0 as usize))),
            None,
        );
        Ok(c)
    }
}
fn combo(
    h: HWND,
    id: i32,
    values: &[&str],
    value: &str,
    [x, y, width]: [i32; 3],
    editable: bool,
) -> windows::core::Result<()> {
    let style = if editable { CBS_DROPDOWN } else { CBS_DROPDOWNLIST };
    let c = control(
        h,
        id,
        w!("COMBOBOX"),
        style as u32 | WS_VSCROLL.0,
        "",
        [x, y, width, 245],
    )?;
    for v in values {
        unsafe {
            SendMessageW(c, CB_ADDSTRING, None, Some(LPARAM(wide(v).as_ptr() as isize)));
        }
    }
    if editable {
        set(c, value)
    } else if let Some(i) = values.iter().position(|v| *v == value) {
        unsafe {
            SendMessageW(c, CB_SETCURSEL, Some(WPARAM(i)), None);
        }
    }
    Ok(())
}
fn fill_rows(h: HWND, cfg: &Settings, r: &Routes) -> windows::core::Result<()> {
    let planner = Slot {
        protocol: PLAN_MODE[usize::from(r.native)].into(),
        url: cfg.endpoint.clone(),
        model: cfg.model.clone(),
        key: cfg.key.clone(),
    };
    for (i, title, s, modes, models) in [
        (
            1,
            bi("1 · Review and route", "1 · Проверка и выбор"),
            &r.router,
            ROUTER,
            &["gemini-decision-2", "gemini-decision-1", "gemini-3.5-flash-lite"][..],
        ),
        (2, bi("2 · Execution", "2 · Исполнение"), &planner, PLAN_MODE, if cfg.endpoint.trim_end_matches('/') == crate::settings::GO { &crate::settings::GO_MODELS[..] } else { PRESETS }),
        (
            3,
            bi("3 · Live WS conversation", "3 · Живой разговор"),
            &r.live,
            LIVE_MODE,
            &["gemini-4-live", "gemini-3.8-live", "gpt-realtime"][..],
        ),
    ] {
        let y = 12 + (i - 1) * 118;
        let n = i * 10;
        control(h, 0, w!("STATIC"), 0, title, [12, y, 211, 26])?;
        combo(h, n, modes, &s.protocol, [225, y, 226], false)?;
        combo(h, n + 1, models, &s.model, [458, y, 248], true)?;
        control(
            h,
            0,
            w!("STATIC"),
            0,
            if i == 3 { "WSS URL" } else { "Base URL" },
            [12, y + 34, 95, 24],
        )?;
        control(
            h,
            n + 2,
            w!("EDIT"),
            WS_BORDER.0 | ES_AUTOHSCROLL as u32,
            &s.url,
            [110, y + 32, 596, 27],
        )?;
        control(h, 0, w!("STATIC"), 0, bi("Key", "Ключ"), [12, y + 66, 95, 25])?;
        control(
            h,
            n + 3,
            w!("EDIT"),
            WS_BORDER.0 | (ES_PASSWORD | ES_AUTOHSCROLL) as u32,
            &s.key,
            [110, y + 64, 596, 27],
        )?;
    }
    control(h, 0, w!("STATIC"), 0, bi("Reasoning effort", "Уровень рассуждения"), [12, 370, 211, 28])?;
    let openai = cfg.endpoint.trim_end_matches('/') == crate::settings::OPENAI;
    let go = cfg.endpoint.trim_end_matches('/') == crate::settings::GO;
    let levels: &[&str] = if go { &["auto"] } else if openai { &["none", "low"] } else { &["minimal", "low"] };
    let selected = if levels.contains(&r.level.as_str()) { r.level.as_str() } else { levels[0] };
    combo(h, LEVEL, levels, selected, [225, 368, 130], false)?;
    control(
        h,
        NOTICE,
        w!("STATIC"),
        0,
        bi("Blank keys in 1 or 3 use key 2 only on the same server. Live WS sends audio, screen images and UI labels.", "Пустой ключ 1 или 3 берётся из блока 2 только для того же сервера. Live передаёт микрофон, экран и названия элементов."),
        [12, 407, 694, 65],
    )?;
    control(
        h,
        SAVE_ROUTES,
        w!("BUTTON"),
        BS_DEFPUSHBUTTON as u32,
        i18n::tr(i18n::ui(), Key::Save),
        [525, 365, 180, 34],
    )?;
    Ok(())
}
fn apply(h: HWND, owner: HWND) -> Result<(), String> {
    let get = |id| text(child(h, id)).trim().to_owned();
    let row = |n: i32| Slot {
        protocol: get(n),
        model: get(n + 1),
        url: get(n + 2),
        key: get(n + 3),
    };
    let mut cfg = settings(owner);
    let planner = row(20);
    cfg.provider = Provider::Api;
    cfg.key = planner.key;
    cfg.model = planner.model;
    cfg.endpoint = planner.url;
    let r = Routes {
        router: row(10),
        native: planner.protocol == "google-rest",
        live: row(30),
        level: if cfg.endpoint.trim_end_matches('/') == crate::settings::GO {
            crate::settings::go_effort(&cfg.model).unwrap_or("low").into()
        } else if get(LEVEL) == "auto" { "low".into() } else { get(LEVEL) },
    };
    crate::settings::validate(&cfg)?;
    if r.native && !cfg.endpoint.starts_with("https://") {
        return Err(bi("Google REST requires HTTPS.", "Google REST требует HTTPS.").into());
    }
    r.save(&cfg)?;
    save(&cfg)?;
    fill(owner, &cfg);
    Ok(())
}
extern "system" fn events(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        if msg == WM_COMMAND {
            let id = (wp.0 & 65535) as i32;
            let code = (wp.0 >> 16) as u32;
            if matches!(id, 12 | 22 | 32) && code == EN_CHANGE {
                set(child(h, id + 1), "");
            }
            if id == SAVE_ROUTES
                && code == BN_CLICKED
                && let Ok(owner) = GetWindow(h, GW_OWNER)
            {
                match apply(h, owner) {
                    Ok(()) => {
                        status(owner, bi("Connections saved on this PC.", "Три контура сохранены на этом компьютере."), false);
                        let _ = DestroyWindow(h);
                    }
                    Err(e) => set(child(h, NOTICE), &e),
                }
            }
            return LRESULT(0);
        }
        if msg == WM_DESTROY
            && let Ok(owner) = GetWindow(h, GW_OWNER)
        {
            let _ = EnableWindow(owner, true);
            let _ = SetForegroundWindow(owner);
        }
        DefWindowProcW(h, msg, wp, lp)
    }
}
pub(super) fn show(owner: HWND) -> Result<(), String> {
    let cfg = settings(owner);
    let r = Routes::load(&cfg)?;
    unsafe {
        let class = w!("WinDiveRoutes");
        let instance = GetModuleHandleW(None).map_err(|_| bi("WinDive module", "Модуль WinDive"))?.into();
        RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(events),
            hInstance: instance,
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            hbrBackground: GetSysColorBrush(COLOR_BTNFACE),
            ..Default::default()
        });
        let h = CreateWindowExW(
            WS_EX_CONTROLPARENT,
            class,
            if i18n::ui() == Lang::Ru { w!("WinDive · Подключения") } else { w!("WinDive · Connections") },
            WS_OVERLAPPED | WS_CAPTION | WS_SYSMENU,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            px(742),
            px(525),
            Some(owner),
            None,
            Some(instance),
            None,
        )
        .map_err(|_| bi("Connections window unavailable", "Окно подключений недоступно"))?;
        if fill_rows(h, &cfg, &r).is_err() {
            let _ = DestroyWindow(h);
            return Err(bi("Settings unavailable", "Поля настроек недоступны").into());
        }
        let _ = EnableWindow(owner, false);
        let _ = ShowWindow(h, SW_SHOW);
    }
    Ok(())
}
