//! Native WinDive window. The UI thread owns every HWND. Workers exchange
//! status strings and cancellation flags, never handles or borrowed UI state.
mod mark;
mod setup;
mod tray;
pub(crate) use tray::tray_status;
use super::{Settings, load, save, work};
use std::{
    cell::{Cell, RefCell},
    ffi::c_void,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
};
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::{
            Dwm::{DWMWA_USE_IMMERSIVE_DARK_MODE, DwmSetWindowAttribute},
            Gdi::*,
        },
        System::{
            Com::CoTaskMemFree,
            LibraryLoader::GetModuleHandleW,
            Ole::{OleInitialize, OleUninitialize},
        },
        UI::{HiDpi::*, Input::KeyboardAndMouse::*, WindowsAndMessaging::*},
    },
    core::{PCWSTR, w},
};

const WIDTH: i32 = 598;
const HEIGHT: i32 = 590;
const API: i32 = 115;
const PLAN: i32 = 116;
const CHOOSE: i32 = 117;
const LOGIN: i32 = 118;
const THEME_BTN: i32 = 119;
const LIVE: i32 = 101;
const LOCAL_LIVE: i32 = 120;
const SETUP_BTN: i32 = 121;
const INSTALL: i32 = 122;
const OPEN_HOME: i32 = 123;
const DOWNLOAD: i32 = 124;
const SPEECH_DIR: i32 = 125;
const TRAY_SETTINGS: i32 = 126;
const QUIT: i32 = 127;
const HOME_DOWNLOAD: i32 = 128;
const HOME_TYPE: i32 = 129;
const TYPE_LIVE: i32 = 130;
const RUN: i32 = 102;
const TASK: i32 = 103;
const ENDPOINT: i32 = 104;
const KEY: i32 = 105;
const MODEL: i32 = 106;
const SPEECH: i32 = 107;
const BROWSE: i32 = 108;
const PROBE: i32 = 109;
const SAVE: i32 = 110;
const UPDATE: i32 = 111;
const TAB: i32 = 112;
const GIGA: i32 = 113;
const HOTKEY: i32 = 0x5744;
const EM_SETLIMITTEXT: u32 = 0x00c5;
const EM_EMPTYUNDOBUFFER: u32 = 0x00cd;
const EM_SETREADONLY: u32 = 0x00cf;
const ODS_SELECTED: u32 = 1;
const ODS_DISABLED: u32 = 4;
const ODS_FOCUS: u32 = 16;

type Area = [i32; 4];
const CONTROLS: &[(i32, &str, Area)] = &[
    (SETUP_BTN, "Установка и трей", [254, 19, 154, 38]),
    (THEME_BTN, "◐", [416, 19, 41, 38]),
    (TAB, "Настройки", [465, 19, 101, 38]),
    (HOME_TYPE, "GigaAM из Type", [32, 89, 259, 46]),
    (HOME_DOWNLOAD, "Скачать GigaAM · 486 МБ", [303, 89, 263, 46]),
    (LIVE, "Начать Live", [32, 153, 162, 58]),
    (LOCAL_LIVE, "Live без облака", [206, 153, 186, 58]),
    (TYPE_LIVE, "Live с Type", [404, 153, 162, 58]),
    (TASK, "", [32, 295, 388, 46]),
    (RUN, "Выполнить", [432, 295, 134, 46]),
    (API, "API-ключи", [32, 82, 256, 40]),
    (PLAN, "Подписка ChatGPT", [300, 82, 266, 40]),
    (CHOOSE, "Провайдер и ключ   ▾", [32, 136, 534, 36]),
    (ENDPOINT, "", [32, 198, 534, 36]),
    (KEY, "", [32, 262, 534, 36]),
    (MODEL, "", [32, 326, 534, 36]),
    (LOGIN, "Войти через Codex", [52, 260, 260, 44]),
    (SPEECH, "", [32, 394, 246, 38]),
    (BROWSE, "Папка…", [286, 394, 89, 38]),
    (GIGA, "GigaAM v4", [383, 394, 183, 38]),
    (PROBE, "Проверить модель", [32, 456, 191, 43]),
    (UPDATE, "Обновления", [234, 456, 150, 43]),
    (SAVE, "Сохранить", [395, 456, 171, 43]),
    (INSTALL, "Установить для меня", [32, 151, 263, 43]),
    (OPEN_HOME, "Продолжить без установки", [305, 151, 261, 43]),
    (DOWNLOAD, "Скачать GigaAM · 486 МБ", [32, 292, 263, 43]),
    (SPEECH_DIR, "Выбрать папку речи…", [305, 292, 261, 43]),
    (TRAY_SETTINGS, "Открыть настройки панели задач", [32, 442, 344, 43]),
    (QUIT, "Выйти", [386, 442, 180, 43]),
];
#[derive(Clone, Copy)]
struct Palette {
    bg: u32,
    panel: u32,
    input: u32,
    btn: u32,
    ink: u32,
    muted: u32,
    red: u32,
    warn: u32,
    edge: u32,
    active_tint: u32,
    stop_bg: u32,
    on_red: u32,
}

const DARK: Palette = Palette {
    bg: 0x000000,
    panel: 0x101010,
    input: 0x0b0b0b,
    btn: 0x181818,
    ink: 0xfafafa,
    muted: 0xaaaaaa,
    red: 0xfa1622,
    warn: 0xff747a,
    edge: 0x303030,
    active_tint: 0x39080b,
    stop_bg: 0x5c151c,
    on_red: 0xffffff,
};

const LIGHT: Palette = Palette {
    bg: 0xfafafa,
    panel: 0xf0f0f2,
    input: 0xffffff,
    btn: 0xeeeeef,
    ink: 0x0b0b0c,
    muted: 0x5c5c62,
    red: 0xfa1622,
    warn: 0xc9000c,
    edge: 0xd6d6da,
    active_tint: 0xfde8ea,
    stop_bg: 0xd0121d,
    on_red: 0xffffff,
};

fn palette() -> Palette {
    if LIGHT_MODE.get() { LIGHT } else { DARK }
}
#[derive(PartialEq, Clone, Copy, Default)]
enum Mode {
    #[default]
    Idle,
    Live,
    Task,
    Probe,
    Login,
    Update,
    Download,
    Stopping,
}

impl Mode {
    fn controls_desktop(self) -> bool {
        matches!(self, Self::Live | Self::Task)
    }
    fn caption(self) -> &'static str {
        match self {
            Self::Idle => "Начать Live",
            Self::Stopping => "Останавливаю…",
            _ => "Остановить",
        }
    }
}

enum Event {
    Status(String),
    Finished(Result<(), String>),
}
struct Job {
    stop: Arc<AtomicBool>,
    rx: mpsc::Receiver<Event>,
    key: String,
    hotkey: bool,
    downloading: bool,
}

thread_local! {
    static DPI: Cell<i32> = const { Cell::new(96) };
    static RESTART_UPDATED: Cell<bool> = const { Cell::new(false) };
    static EXIT_AFTER_CLEANUP: Cell<bool> = const { Cell::new(false) };
    static CHECK_TYPE: Cell<bool> = const { Cell::new(false) };
    static SHARED_ACTIVE: Cell<bool> = const { Cell::new(false) };
    static SETUP: Cell<bool> = const { Cell::new(false) };
    static PREFS: Cell<bool> = const { Cell::new(false) };
    static BACKUP: Cell<bool> = const { Cell::new(false) };
    static CODEX: Cell<bool> = const { Cell::new(false) };
    static CLOUD: Cell<bool> = const { Cell::new(false) };
    static LIGHT_MODE: Cell<bool> = const { Cell::new(false) };
    static MODE: Cell<Mode> = const { Cell::new(Mode::Idle) };
    static STATUS: RefCell<(String,bool)> = const { RefCell::new((String::new(),false)) };
    static JOB: RefCell<Option<Job>> = const { RefCell::new(None) };
    static THEME: RefCell<Theme> = RefCell::new(Theme::new(DARK));
}

fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
fn px(n: i32) -> i32 {
    (n * DPI.get() + 48) / 96
}
fn rect([x, y, w, h]: Area) -> RECT {
    RECT {
        left: px(x),
        top: px(y),
        right: px(x + w),
        bottom: px(y + h),
    }
}
fn color(rgb: u32) -> COLORREF {
    COLORREF(rgb.swap_bytes() >> 8)
}
fn visible(id: i32, settings: bool) -> bool {
    if matches!(id, SETUP_BTN | TAB | THEME_BTN) {
        return true;
    }
    if SETUP.get() {
        return matches!(id, INSTALL | OPEN_HOME | DOWNLOAD | SPEECH_DIR | TRAY_SETTINGS | QUIT);
    }
    if matches!(id, HOME_TYPE | TYPE_LIVE) {
        return !settings && setup::has_type();
    }
    if id == HOME_DOWNLOAD {
        return !settings;
    }
    if id >= INSTALL {
        return false;
    }
    if !settings {
        matches!(id, LIVE | TASK | RUN | LOCAL_LIVE)
    } else {
        match id {
            LOCAL_LIVE => false,
            LOGIN => CODEX.get(),
            ENDPOINT | MODEL | KEY | CHOOSE => !CODEX.get(),
            _ => id >= ENDPOINT && id != THEME_BTN,
        }
    }
}
fn is_edit(id: i32) -> bool {
    matches!(id, TASK | ENDPOINT | KEY | MODEL | SPEECH)
}

struct Theme {
    bg: HBRUSH,
    edit: HBRUSH,
    fonts: [HFONT; 4],
}
impl Theme {
    fn new(p: Palette) -> Self {
        // SAFETY: owned objects live until this thread's message loop terminates.
        unsafe {
            let font = |height, weight| {
                CreateFontW(
                    -px(height),
                    0,
                    0,
                    0,
                    weight,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    0,
                    w!("Segoe UI"),
                )
            };
            Self {
                bg: CreateSolidBrush(color(p.bg)),
                edit: CreateSolidBrush(color(p.input)),
                fonts: [font(14, 400), font(16, 400), font(16, 600), font(29, 750)],
            }
        }
    }
    fn set_palette(&mut self, p: Palette) {
        unsafe {
            let _ = DeleteObject(self.bg.into());
            let _ = DeleteObject(self.edit.into());
            self.bg = CreateSolidBrush(color(p.bg));
            self.edit = CreateSolidBrush(color(p.input));
        }
    }
}
impl Drop for Theme {
    fn drop(&mut self) {
        // SAFETY: all child controls and paint DCs are gone at thread exit.
        unsafe {
            for f in self.fonts {
                let _ = DeleteObject(f.into());
            }
            let _ = DeleteObject(self.edit.into());
            let _ = DeleteObject(self.bg.into());
        }
    }
}

// DRAWITEMSTRUCT from winuser.h. No dependency on a separate widget toolkit.
#[repr(C)]
struct DrawItem {
    kind: u32,
    id: u32,
    item: u32,
    action: u32,
    state: u32,
    hwnd: HWND,
    dc: HDC,
    bounds: RECT,
    data: usize,
}

fn rounded(dc: HDC, r: RECT, radius: i32, fill: u32) {
    // SAFETY: dc is owned by the current paint call. Restore every GDI selection.
    unsafe {
        let brush = CreateSolidBrush(color(fill));
        let old = SelectObject(dc, brush.into());
        let pen = SelectObject(dc, GetStockObject(NULL_PEN));
        let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, px(radius * 2), px(radius * 2));
        SelectObject(dc, pen);
        SelectObject(dc, old);
        let _ = DeleteObject(brush.into());
    }
}

fn label(dc: HDC, mut r: RECT, text: &str, font: usize, fg: u32, format: DRAW_TEXT_FORMAT) {
    let mut letters: Vec<u16> = text.encode_utf16().collect();
    if letters.is_empty() {
        return;
    }
    // SAFETY: letters is writable and the selected font outlives the drawing call.
    unsafe {
        let old = SelectObject(dc, THEME.with_borrow(|t| t.fonts[font]).into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, color(fg));
        DrawTextW(dc, &mut letters, &mut r, format | DT_NOPREFIX | DT_END_ELLIPSIS);
        SelectObject(dc, old);
    }
}

fn apply_theme(hwnd: HWND, light: bool) {
    LIGHT_MODE.set(light);
    let p = palette();
    THEME.with_borrow_mut(|t| t.set_palette(p));
    let dark_attr: i32 = if light { 0 } else { 1 };
    unsafe {
        let _ = DwmSetWindowAttribute(
            hwnd,
            DWMWA_USE_IMMERSIVE_DARK_MODE,
            (&dark_attr as *const i32).cast(),
            4,
        );
        let _ = RedrawWindow(
            Some(hwnd),
            None,
            None,
            RDW_INVALIDATE | RDW_ERASE | RDW_ALLCHILDREN | RDW_UPDATENOW,
        );
    }
}

fn paint_button(item: &DrawItem) {
    let id = item.id as i32;
    let dc = item.dc;
    let r = item.bounds;
    let mode = MODE.get();
    let p = palette();
    let is_active_tab = id == API && !CODEX.get() || id == PLAN && CODEX.get();
    let is_stop = id == LIVE && mode != Mode::Idle || matches!(id, DOWNLOAD | HOME_DOWNLOAD) && mode == Mode::Download;
    let (bg, fg, border) = if item.state & ODS_DISABLED != 0 {
        (p.panel, p.muted, p.edge)
    } else if item.state & ODS_SELECTED != 0 {
        (p.stop_bg, p.on_red, p.red)
    } else if is_stop {
        (p.stop_bg, p.on_red, p.red)
    } else if is_active_tab {
        (p.active_tint, p.ink, p.red)
    } else if matches!(id, LIVE | SAVE | LOGIN)
        || matches!(id, HOME_DOWNLOAD | DOWNLOAD) && setup::needs_giga() && !setup::using_type()
        || id == INSTALL && !setup::installed()
    {
        (p.red, p.on_red, p.red)
    } else {
        (p.btn, p.ink, p.edge)
    };
    // SAFETY: the owner-draw notification provides a valid DC and child handle.
    unsafe {
        FillRect(dc, &r, THEME.with_borrow(|t| t.bg));
    }
    rounded(dc, r, 8, border);
    let pad = if bg == p.red { 0 } else { px(1) };
    rounded(
        dc,
        RECT {
            left: r.left + pad,
            right: r.right - pad,
            top: r.top + pad,
            bottom: r.bottom - pad,
        },
        7,
        bg,
    );
    label(dc, r, &text(item.hwnd), 2, fg, DT_VCENTER | DT_SINGLELINE | DT_CENTER);
    if item.state & ODS_FOCUS != 0 {
        let inner = RECT {
            left: r.left + 4,
            right: r.right - 4,
            top: r.top + 4,
            bottom: r.bottom - 4,
        };
        unsafe {
            let _ = DrawFocusRect(dc, &inner);
        }
    }
}

fn paint(hwnd: HWND) {
    let p = palette();
    // SAFETY: paired BeginPaint/EndPaint during WM_PAINT only.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        FillRect(dc, &ps.rcPaint, THEME.with_borrow(|t| t.bg));
        let line = |area: Area, s: &str, font, fg| label(dc, rect(area), s, font, fg, DT_SINGLELINE | DT_VCENTER);
        if let Some(icon) = mark::header() {
            let _ = DrawIconEx(dc, px(30), px(18), icon, px(40), px(40), 0, None, DI_NORMAL);
        }
        line([80, 14, 109, 44], "windive", 3, p.ink);
        line([192, 20, 60, 36], super::VERSION, 0, p.muted);
        rounded(dc, rect([32, 68, 534, 1]), 0, p.edge);
        let prefs = PREFS.get();
        for &(id, _, [x, y, w, h]) in CONTROLS {
            if visible(id, prefs) && is_edit(id) {
                rounded(dc, rect([x, y, w, h]), 7, p.edge);
                rounded(dc, rect([x + 1, y + 1, w - 2, h - 2]), 6, p.input);
            }
        }
        if SETUP.get() {
            setup::paint(dc, p, &line);
        } else if prefs {
            if CODEX.get() {
                rounded(dc, rect([32, 142, 534, 216]), 10, p.panel);
                line([52, 154, 484, 34], "ChatGPT через Codex", 2, p.ink);
                line(
                    [52, 192, 488, 25],
                    "Используется подписка из официального Codex CLI.",
                    1,
                    p.muted,
                );
                line(
                    [52, 219, 488, 25],
                    "Если вы уже вошли, повторный вход не понадобится.",
                    1,
                    p.muted,
                );
                line(
                    [52, 316, 490, 26],
                    "Ключи API хранятся отдельно. Автопереключения нет.",
                    0,
                    p.muted,
                );
            } else {
                for (y, name) in [
                    (174, "Адрес API  ·  можно указать свой сервер"),
                    (
                        238,
                        "API-ключ  ·  формат OpenAI  ·  создайте ключ в кабинете провайдера",
                    ),
                    (302, "ID модели с поддержкой изображений из каталога провайдера"),
                ] {
                    line([32, y, 534, 24], name, 0, p.muted);
                }
            }
            line([32, 368, 534, 24], "Распознавание речи на этом компьютере", 0, p.muted);
        } else {
            if !setup::has_type() {
                line([32, 83, 261, 31], "Голосовое управление", 2, p.ink);
                line([32, 115, 261, 26], setup::speech_label(), 0, p.muted);
            }
            line(
                [32, 219, 534, 25],
                if MODE.get() == Mode::Download && CHECK_TYPE.get() {
                    "Проверяю файлы Type на этом компьютере. Загрузка не нужна."
                } else if MODE.get() == Mode::Download {
                    "Ход установки показан внизу. Для отмены нажмите Esc."
                } else if !setup::speech_ready() && setup::has_type() && MODE.get() == Mode::Idle {
                    "Выберите модель из Type или скачайте отдельную для WinDive."
                } else if !setup::speech_ready() && MODE.get() == Mode::Idle {
                    "Для Live нужен пакет речи. Текстовые команды уже доступны."
                } else if setup::has_type() && MODE.get() == Mode::Idle {
                    "«Live с Type» работает локально. Начните со слова «Компьютер»."
                } else if !tray::available() && !setup::installed() && BACKUP.get() {
                    "Остановить    Ctrl + Shift + F10. Кнопка × закрывает WinDive."
                } else if !tray::available() && !setup::installed() {
                    "Остановить    Ctrl + Shift + Space. Кнопка × закрывает WinDive."
                } else if BACKUP.get() {
                    "Остановить    Ctrl + Shift + F10. Кнопка × скрывает окно."
                } else {
                    "Остановить    Ctrl + Shift + Space. Кнопка × скрывает окно."
                },
                0,
                p.muted,
            );
            line([32, 258, 534, 32], "Текстовая команда", 2, p.ink);
            rounded(dc, rect([32, 372, 534, 119]), 10, p.panel);
            rounded(dc, rect([48, 391, 4, 18]), 2, p.red);
            line(
                [64, 382, 485, 35],
                if SHARED_ACTIVE.get() {
                    "Live с Type   /   без облака"
                } else if CODEX.get() {
                    "ChatGPT   /   Codex"
                } else if CLOUD.get() {
                    "Управление через API"
                } else {
                    "Локальные команды"
                },
                2,
                p.ink,
            );
            label(
                dc,
                rect([48, 425, 503, 61]),
                if SHARED_ACTIVE.get() {
                    "Говорите «Компьютер, выдели всё» или «Компьютер, стоп». Во время диктовки Type тоже слышит эти слова."
                } else if CODEX.get() || CLOUD.get() {
                    "Для сложных задач выбранный сервис получает команду и снимок экрана. Закройте личные документы перед запуском."
                } else {
                    "Откройте настройки, чтобы выбрать провайдера API или подписку ChatGPT для сложных задач."
                },
                0,
                p.muted,
                DT_WORDBREAK,
            );
        }
        rounded(dc, rect([32, 517, 534, 1]), 0, p.edge);
        STATUS.with_borrow(|(msg, error)| {
            let tint = if *error {
                p.warn
            } else if MODE.get() != Mode::Idle {
                p.red
            } else {
                p.muted
            };
            rounded(dc, rect([33, 543, 9, 9]), 5, tint);
            label(
                dc,
                rect([54, 534, 512, 49]),
                msg,
                1,
                if *error { p.warn } else { p.ink },
                DT_WORDBREAK,
            );
        });
        let _ = EndPaint(hwnd, &ps);
    }
}

fn child(hwnd: HWND, id: i32) -> HWND {
    // SAFETY: ids refer to controls created once during initialization.
    unsafe { GetDlgItem(Some(hwnd), id).unwrap_or_default() }
}
fn text(hwnd: HWND) -> String {
    unsafe {
        let mut b = vec![0u16; GetWindowTextLengthW(hwnd).max(0) as usize + 1];
        let n = GetWindowTextW(hwnd, &mut b);
        String::from_utf16_lossy(&b[..n.max(0) as usize])
    }
}
fn set(hwnd: HWND, value: &str) {
    // SAFETY: synchronous WM_SETTEXT copies the provided nul-terminated slice.
    unsafe {
        let _ = SetWindowTextW(hwnd, PCWSTR(wide(value).as_ptr()));
    }
}

fn status(hwnd: HWND, message: &str, error: bool) {
    let changed = MODE.get() == Mode::Live && STATUS.with_borrow(|s| tray::phase(&s.0) != tray::phase(message));
    STATUS.with_borrow_mut(|s| *s = (message.to_owned(), error));
    if changed {
        tray::sync(hwnd);
    }
    let area = rect([0, 520, WIDTH, HEIGHT - 520]);
    unsafe {
        let _ = InvalidateRect(Some(hwnd), Some(&area), false);
    }
}

fn page(hwnd: HWND, prefs: bool) {
    SETUP.set(false);
    render_page(hwnd, prefs);
}
fn render_page(hwnd: HWND, prefs: bool) {
    PREFS.set(prefs);
    if !prefs {
        setup::labels(hwnd);
    }
    set(
        child(hwnd, SETUP_BTN),
        if SETUP.get() {
            "Назад"
        } else {
            "Установка и трей"
        },
    );
    set(child(hwnd, TAB), if prefs { "Назад" } else { "Настройки" });
    unsafe {
        for &(id, _, area) in CONTROLS {
            if matches!(id, LIVE | LOCAL_LIVE) {
                let [x, y, w, h] = match id {
                    LIVE if !setup::has_type() => [32, 153, 302, 58],
                    LOCAL_LIVE if !setup::has_type() => [346, 153, 220, 58],
                    _ => area,
                };
                let _ = MoveWindow(child(hwnd, id), px(x), px(y), px(w), px(h), false);
            }
            let _ = ShowWindow(child(hwnd, id), if visible(id, prefs) { SW_SHOW } else { SW_HIDE });
        }
        let _ = SetFocus(Some(child(
            hwnd,
            if SETUP.get() {
                if setup::installed() { DOWNLOAD } else { INSTALL }
            } else if prefs {
                if CODEX.get() { LOGIN } else { CHOOSE }
            } else {
                TASK
            },
        )));
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}

fn enabled(id: i32, next: Mode, speech: bool) -> bool {
    match next {
        Mode::Idle => speech || !matches!(id, LIVE | LOCAL_LIVE | TYPE_LIVE),
        Mode::Download => matches!(id, DOWNLOAD | HOME_DOWNLOAD),
        Mode::Stopping => false,
        _ => id == LIVE,
    }
}

fn mode(hwnd: HWND, next: Mode) {
    MODE.set(next);
    mark::apply(hwnd);
    tray::sync(hwnd);
    let speech = setup::speech_ready();
    unsafe {
        for &(id, _, _) in CONTROLS {
            let _ = EnableWindow(child(hwnd, id), enabled(id, next, speech));
        }
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
    set(
        child(hwnd, LIVE),
        if next == Mode::Download {
            Mode::Idle.caption()
        } else {
            next.caption()
        },
    );
    setup::buttons(hwnd);
    set(
        hwnd,
        match next {
            Mode::Live | Mode::Task if BACKUP.get() => "WinDive  ·  Остановить  ·  Ctrl + Shift + F10",
            Mode::Live => "WinDive  ·  Live  ·  Ctrl + Shift + Space",
            Mode::Task => "WinDive  ·  Выполняю  ·  Ctrl + Shift + Space",
            _ => "WinDive",
        },
    );
}
fn settings(hwnd: HWND) -> Settings {
    let field = |id| text(child(hwnd, id)).trim().to_owned();
    Settings {
        codex: CODEX.get(),
        light: LIGHT_MODE.get(),
        endpoint: field(ENDPOINT),
        key: field(KEY),
        model: field(MODEL),
        speech: field(SPEECH),
    }
}

fn fill(hwnd: HWND, cfg: &Settings) {
    CODEX.set(cfg.codex);
    CLOUD.set(!cfg.key.is_empty() || cfg.endpoint.starts_with("http://"));
    for (id, value) in [
        (ENDPOINT, &cfg.endpoint),
        (KEY, &cfg.key),
        (MODEL, &cfg.model),
        (SPEECH, &cfg.speech),
    ] {
        set(child(hwnd, id), value);
    }
    refresh_provider(hwnd);
}

fn refresh_provider(hwnd: HWND) {
    let endpoint = text(child(hwnd, ENDPOINT));
    let name = super::settings::providers()
        .into_iter()
        .find(|(_, url)| *url == endpoint)
        .map(|x| x.0)
        .unwrap_or_else(|| "Свой сервер".into());
    set(child(hwnd, CHOOSE), &format!("{}    ▾", name));
}
const RESTART_ITEM: usize = 7;

fn can_restart(mode: Mode, pending: bool) -> bool {
    mode == Mode::Idle && pending
}

fn append_restart(menu: HMENU) {
    if MODE.get() != Mode::Idle {
        return;
    }
    if let Some(version) = super::update::pending_version() {
        let title = wide(&format!("Готово обновление · {version}"));
        unsafe {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_GRAYED, 0, PCWSTR(title.as_ptr()));
            let _ = AppendMenuW(menu, MF_STRING, RESTART_ITEM, w!("Обновить и перезапустить"));
        }
    }
}

fn restart_update(hwnd: HWND) {
    if can_restart(MODE.get(), super::update::pending_version().is_some()) {
        RESTART_UPDATED.set(true);
        if unsafe { DestroyWindow(hwnd) }.is_err() {
            RESTART_UPDATED.set(false);
            status(hwnd, "Не удалось закрыть WinDive для обновления.", true);
        }
    }
}
fn updates(hwnd: HWND) {
    let enabled = super::update::auto_enabled();
    let option = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, 1, w!("Проверить сейчас"));
        let flags = if enabled { MF_STRING | MF_CHECKED } else { MF_STRING };
        let _ = AppendMenuW(menu, flags, 2, w!("Автоматически обновлять при выходе"));
        append_restart(menu);
        let mut r = RECT::default();
        let _ = GetWindowRect(child(hwnd, UPDATE), &mut r);
        let idx = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, r.left, r.bottom, None, hwnd, None).0;
        let _ = DestroyMenu(menu);
        idx
    };
    match option {
        id if id == RESTART_ITEM as i32 => restart_update(hwnd),
        1 => start(hwnd, Mode::Update, "::update".into()),
        2 => match super::update::toggle_auto() {
            Ok(true) => status(hwnd, "Автообновления включены.", false),
            Ok(false) => status(hwnd, "Автообновления выключены.", false),
            Err(e) => status(hwnd, &e, true),
        },
        _ => {}
    }
}
fn choose(hwnd: HWND) {
    let mut choices = super::settings::providers();
    choices.push(("Другой сервер…".into(), String::new()));
    // The menu only contains provider labels, never credential values.
    let index = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        for (i, (name, url)) in choices.iter().enumerate() {
            let flags = if text(child(hwnd, ENDPOINT)) == *url {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            };
            let _ = AppendMenuW(menu, flags, i + 1, PCWSTR(wide(&name.replace('&', "&&")).as_ptr()));
        }
        let mut r = RECT::default();
        let _ = GetWindowRect(child(hwnd, CHOOSE), &mut r);
        let idx = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, r.left, r.bottom, None, hwnd, None).0;
        let _ = DestroyMenu(menu);
        idx
    };
    if index < 1 {
        return;
    }
    let Some((_, url)) = choices.get(index as usize - 1) else {
        return;
    };
    let mut next = super::settings::for_endpoint(url);
    next.speech = text(child(hwnd, SPEECH));
    next.codex = false;
    fill(hwnd, &next);
    if url.is_empty() {
        unsafe {
            let _ = SetFocus(Some(child(hwnd, ENDPOINT)));
        }
    }
    status(
        hwnd,
        if !next.key.is_empty() {
            "Ключ загружен. Проверьте модель и сохраните выбор."
        } else {
            "Укажите адрес, ключ и ID модели. Для локального сервера ключ необязателен."
        },
        false,
    );
}
fn clear_key(hwnd: HWND) {
    let key = child(hwnd, KEY);
    if !key.0.is_null() {
        set(key, "");
        // Do not let edit undo restore a credential for the previous host.
        unsafe {
            SendMessageW(key, EM_EMPTYUNDOBUFFER, None, None);
        }
    }
}

fn scrub(value: &str, key: &str) -> String {
    let value = if key.is_empty() {
        value.to_string()
    } else {
        value.replace(key, "••••")
    };
    value
        .split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(500)
        .collect()
}
fn quit(hwnd: HWND) {
    // Let the worker close WinHTTP handles and remove both temporary archives.
    // WM_DESTROY cannot wait synchronously for a slow network response.
    if JOB.with_borrow(|job| job.as_ref().is_some_and(|j| j.downloading)) {
        EXIT_AFTER_CLEANUP.set(true);
        stop(hwnd);
        status(hwnd, "Удаляю временные файлы перед выходом…", false);
    } else {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

fn stop(hwnd: HWND) {
    if MODE.get() == Mode::Idle {
        return;
    }
    freefall_windows::win::monitor::interrupt_typing();
    JOB.with_borrow(|job| {
        if let Some(job) = job {
            job.stop.store(true, Ordering::Release)
        }
    });
    mode(hwnd, Mode::Stopping);
    status(hwnd, "Останавливаю сеанс…", false);
}
fn finish(hwnd: HWND, result: Result<(), String>) {
    let Some(job) = JOB.take() else { return };
    let previous = MODE.get();
    unsafe {
        let _ = KillTimer(Some(hwnd), 1);
        if job.hotkey {
            let _ = UnregisterHotKey(Some(hwnd), HOTKEY);
        }
    }
    if EXIT_AFTER_CLEANUP.replace(false) {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
        return;
    }
    SHARED_ACTIVE.set(false);
    mode(hwnd, Mode::Idle);
    if job.downloading {
        if result.is_ok() {
            let cfg = load();
            set(child(hwnd, SPEECH), &cfg.speech);
            super::voice::warm(std::path::Path::new(&cfg.speech));
        }
        setup::labels(hwnd);
    }
    if job.downloading && result.is_ok() {
        status(
            hwnd,
            if setup::editing() {
                "GigaAM готов. Осталось сохранить настройки подключения."
            } else if !SETUP.get() && setup::using_type() {
                "GigaAM из Type готов. Можно начать Live без повторной загрузки."
            } else if !SETUP.get() {
                "GigaAM готов. Нажмите «Live без облака» или «Начать Live»."
            } else {
                "GigaAM готов. Перейдите к командам и нажмите «Live без облака»."
            },
            false,
        );
    }
    if result.is_ok() {
        let report = STATUS.with_borrow(|s| {
            (s.0.starts_with("WAV · 5/5 · ") || s.0.starts_with("Live остановлен · действий ")).then(|| s.0.clone())
        });
        if let Some(report) = report {
            set(hwnd, &format!("WinDive · {report}"));
        }
    }
    if previous == Mode::Stopping
        && !(job.downloading && result.is_ok())
        && !STATUS.with_borrow(|s| s.0.starts_with("Live остановлен"))
    {
        status(
            hwnd,
            if job.downloading {
                if CHECK_TYPE.get() {
                    "Проверка GigaAM из Type отменена."
                } else {
                    "Установка GigaAM отменена."
                }
            } else {
                "Сеанс остановлен."
            },
            false,
        );
    } else if let Err(error) = result {
        status(hwnd, &scrub(&error, &job.key), true);
        if job.hotkey || previous == Mode::Download {
            unsafe {
                let _ = ShowWindow(hwnd, SW_SHOWNOACTIVATE);
            }
        }
    } else if STATUS.with_borrow(|s| s.0 == "Запускаю…") {
        status(hwnd, "Готово.", false);
    }
}

fn receive(hwnd: HWND) {
    // Only the UI thread consumes the receiver. Release its borrow before any
    // window calls, which may synchronously deliver additional notifications.
    let mut message = None;
    let mut ready = false;
    let mut done = None;
    JOB.with_borrow(|slot| {
        if let Some(job) = slot {
            for _ in 0..100 {
                match job.rx.try_recv() {
                    Ok(Event::Status(value)) => {
                        if matches!(value.as_str(), "Live · слушаю" | "Live без облака · слушаю" | "С Type · обращение «Компьютер» · слушаю")
                        {
                            ready = true;
                        }
                        if value.starts_with("Пауза ·") {
                            ready = false;
                        }
                        message = Some(scrub(&value, &job.key));
                    }
                    Ok(Event::Finished(r)) => {
                        done = Some(r);
                        break;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        done = Some(Err("Сеанс прерван.".into()));
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
        }
    });
    if let Some(value) = message {
        if value == "Live · загружаю модель речи…" {
            status(hwnd, loading_hint(), false);
        } else {
            status(hwnd, &value, false)
        }
    }
    if let Some(result) = done {
        finish(hwnd, result)
    } else if ready {
        tray::ready(hwnd);
    }
}

fn loading_hint() -> &'static str {
    if tray::available() {
        "Загружаю речь. Окно скроется, когда можно будет говорить."
    } else {
        "Загружаю речь. Окно свернётся, когда можно будет говорить."
    }
}

fn shortcut(hwnd: HWND, backup: bool) -> bool {
    let key = if backup { VK_F10 } else { VK_SPACE };
    unsafe { RegisterHotKey(Some(hwnd), HOTKEY, MOD_CONTROL | MOD_SHIFT | MOD_NOREPEAT, key.0.into()).is_ok() }
}

fn start(hwnd: HWND, next: Mode, task: String) {
    start_session(hwnd, next, task, false)
}
fn start_session(hwnd: HWND, next: Mode, task: String, local_only: bool) {
    if MODE.get() != Mode::Idle {
        return;
    }
    let mut cfg = settings(hwnd);
    let sharing = next == Mode::Live && task == "::live-type";
    if sharing {
        let Some(pack) = super::giga::local_asr::installed() else {
            status(hwnd, "Совместимая GigaAM из Type недоступна. Проверьте установку Type.", true);
            return;
        };
        // Scoped override only. Keep the user's other Live profile unchanged.
        cfg.speech = pack.to_string_lossy().into_owned();
        cfg.codex = false;
        cfg.key.clear();
        cfg.endpoint.clear();
    }
    if next == Mode::Download {
        // Reuse an already installed pack even if the saved selection was Vosk.
        cfg.speech = setup::giga_path().unwrap_or_default().to_string_lossy().into_owned();
    }
    let desktop = next.controls_desktop();
    if next == Mode::Probe
        && !cfg.codex
        && (cfg.endpoint.is_empty()
            || cfg.model.is_empty()
            || cfg.key.is_empty() && !cfg.endpoint.starts_with("http://"))
    {
        page(hwnd, true);
        status(hwnd, "Укажите адрес API, ключ и модель.", true);
        return;
    }
    if next == Mode::Live && !is_pack(std::path::Path::new(&cfg.speech)) {
        setup::open(hwnd);
        status(
            hwnd,
            "Для Live скачайте GigaAM v4 или выберите папку готовой модели.",
            true,
        );
        return;
    }
    unsafe {
        if desktop && !shortcut(hwnd, BACKUP.get()) {
            if shortcut(hwnd, !BACKUP.get()) {
                let _ = UnregisterHotKey(Some(hwnd), HOTKEY);
                BACKUP.set(!BACKUP.get());
                let _ = InvalidateRect(Some(hwnd), None, false);
                status(
                    hwnd,
                    "Сочетание занято. Проверьте новую клавишу остановки и повторите запуск.",
                    true,
                );
            } else {
                status(
                    hwnd,
                    "Ctrl + Shift + Space и Ctrl + Shift + F10 заняты. Освободите одно сочетание.",
                    true,
                );
            }
            return;
        }
        if SetTimer(Some(hwnd), 1, 60, None) == 0 {
            if desktop {
                let _ = UnregisterHotKey(Some(hwnd), HOTKEY);
            }
            status(hwnd, "Не удалось запустить таймер сеанса.", true);
            return;
        }
    }
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    JOB.replace(Some(Job {
        stop: stop.clone(),
        rx,
        key: cfg.key.clone(),
        hotkey: desktop,
        downloading: next == Mode::Download,
    }));
    CHECK_TYPE.set(next == Mode::Download && task == "::use-type");
    SHARED_ACTIVE.set(sharing);
    mode(hwnd, next);
    status(hwnd, "Запускаю…", false);
    if next == Mode::Live {
        status(hwnd, loading_hint(), false);
        tray::wait_for_audio(hwnd);
    } else if next == Mode::Task {
        // Minimize before handing off to the worker. No SetForegroundWindow
        // or automatic restore on a successful action: keep the target focused.
        unsafe {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        }
    }
    if thread::Builder::new()
        .name("WinDive".into())
        .spawn(move || {
            let mut emit = |value| {
                let _ = tx.send(Event::Status(value));
            };
            let result = if next == Mode::Download && task == "::use-type" {
                super::voice::prepare_local(&stop, &mut emit)
            } else if next == Mode::Download {
                super::speech_setup::prepare(std::path::Path::new(&cfg.speech), &stop, &mut emit)
            } else {
                work(cfg, task, stop, local_only, &mut emit)
            };
            let _ = tx.send(Event::Finished(result));
        })
        .is_err()
    {
        finish(hwnd, Err("Не удалось запустить сеанс.".into()));
    }
}

#[repr(C)]
struct BrowseInfo {
    owner: HWND,
    root: *mut c_void,
    display: *mut u16,
    title: *const u16,
    flags: u32,
    callback: *const c_void,
    data: isize,
    image: i32,
}
#[link(name = "shell32")]
unsafe extern "system" {
    fn SHBrowseForFolderW(info: *mut BrowseInfo) -> *mut c_void;
    fn SHGetPathFromIDListW(id: *mut c_void, path: *mut u16) -> i32;
}

fn is_pack(path: &std::path::Path) -> bool {
    setup::giga_present(path)
        || setup::is_type(path)
        || (path.is_absolute()
            && include_str!("voice/vosk.sha256")
                .lines()
                .all(|line| path.join(&line[66..]).is_file()))
}

fn select_pack(hwnd: HWND, path: &std::path::Path) {
    if !is_pack(path) {
        status(
            hwnd,
            "Выберите папку GigaAM v4 с файлами модели и библиотекой ONNX Runtime.",
            true,
        );
        return;
    }
    if SETUP.get() {
        if let Err(error) = super::settings::save_speech(path) {
            status(hwnd, &error, true);
            return;
        }
        set(child(hwnd, SPEECH), &path.to_string_lossy());
        super::voice::warm(path);
        setup::labels(hwnd);
        status(hwnd, "Папка речи выбрана. Теперь можно перейти к командам.", false);
        return;
    }
    set(child(hwnd, SPEECH), &path.to_string_lossy());
    let name = if setup::is_type(path) {
        "GigaAM из Type"
    } else if path.join("network").is_dir() {
        "GigaAM v4"
    } else {
        "Vosk"
    };
    status(hwnd, &format!("Выбран {name}. Нажмите «Сохранить»."), false);
}

fn preset(hwnd: HWND) {
    if let Some(p) = setup::giga_path() {
        select_pack(hwnd, &p);
    } else {
        setup::open(hwnd);
        status(
            hwnd,
            "Нажмите «Скачать GigaAM» или выберите папку готовой модели.",
            false,
        );
    }
}

fn pick(hwnd: HWND) {
    // SAFETY: OleInitialize wraps the UI loop. The shell owns the picker,
    // while the returned item list must be freed with CoTaskMemFree.
    unsafe {
        let mut display = [0u16; 260];
        let mut info = BrowseInfo {
            owner: hwnd,
            root: std::ptr::null_mut(),
            display: display.as_mut_ptr(),
            title: w!("Выберите папку GigaAM v4 с manifest.json и каталогами network и runtime").as_ptr(),
            flags: 0x51,
            callback: std::ptr::null(),
            data: 0,
            image: 0,
        };
        let id = SHBrowseForFolderW(&mut info);
        if id.is_null() {
            return;
        }
        let mut path = [0u16; 260];
        let ok = SHGetPathFromIDListW(id, path.as_mut_ptr()) != 0;
        CoTaskMemFree(Some(id));
        if ok {
            let value = String::from_utf16_lossy(&path[..path.iter().position(|&c| c == 0).unwrap_or(path.len())]);
            select_pack(hwnd, std::path::Path::new(&value));
        } else {
            status(hwnd, "Не удаётся открыть папку.", true);
        }
    }
}

fn command(hwnd: HWND, id: i32) {
    if MODE.get() != Mode::Idle {
        if id == LIVE || matches!(id, DOWNLOAD | HOME_DOWNLOAD) && MODE.get() == Mode::Download {
            stop(hwnd)
        }
        return;
    }
    match id {
        SETUP_BTN => {
            if SETUP.get() {
                setup::home(hwnd)
            } else {
                setup::open(hwnd)
            }
        }
        OPEN_HOME => setup::home(hwnd),
        INSTALL => setup::install(hwnd),
        HOME_TYPE if setup::has_type() => start(hwnd, Mode::Download, "::use-type".into()),
        DOWNLOAD | HOME_DOWNLOAD => start(hwnd, Mode::Download, String::new()),
        SPEECH_DIR => pick(hwnd),
        TRAY_SETTINGS => setup::taskbar(hwnd),
        QUIT => quit(hwnd),
        THEME_BTN => {
            let next_light = !LIGHT_MODE.get();
            apply_theme(hwnd, next_light);
            super::settings::save_theme(next_light);
        }
        CHOOSE => choose(hwnd),
        API | PLAN => {
            CODEX.set(id == PLAN);
            page(hwnd, true);
            status(
                hwnd,
                if id == PLAN {
                    "Нажмите «Войти через Codex», затем «Проверить модель» и «Сохранить»."
                } else {
                    "Выберите провайдера. Проверка отправляет только картинку с цифрами."
                },
                false,
            )
        }
        LOGIN => start(hwnd, Mode::Login, "::login".into()),
        LIVE => start(hwnd, Mode::Live, String::new()),
        LOCAL_LIVE => start_session(hwnd, Mode::Live, String::new(), true),
        TYPE_LIVE if setup::has_type() => start_session(hwnd, Mode::Live, "::live-type".into(), true),
        RUN => {
            let task = text(child(hwnd, TASK)).trim().to_owned();
            if task.is_empty() || task.starts_with("::") {
                status(hwnd, "Введите текст команды.", true);
            } else {
                start(hwnd, Mode::Task, task);
            }
        }
        TAB => {
            let prefs = !PREFS.get();
            if !prefs {
                fill(hwnd, &load());
            }
            page(hwnd, prefs);
            status(
                hwnd,
                if prefs {
                    "Ключ хранится в вашем профиле Windows."
                } else {
                    "Готов к работе."
                },
                false,
            );
        }
        SAVE => {
            let cfg = settings(hwnd);
            match save(&cfg) {
                Ok(()) => {
                    CODEX.set(cfg.codex);
                    CLOUD.set(!cfg.key.is_empty() || cfg.endpoint.starts_with("http://"));
                    super::voice::warm(std::path::Path::new(&cfg.speech));
                    fill(hwnd, &load());
                    page(hwnd, false);
                    status(hwnd, "Настройки сохранены.", false);
                }
                Err(err) => status(hwnd, &scrub(&err, &cfg.key), true),
            }
        }
        PROBE => start(hwnd, Mode::Probe, "::probe".into()),
        UPDATE => updates(hwnd),
        BROWSE => pick(hwnd),
        GIGA => preset(hwnd),
        _ => {}
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: Win32 invokes this procedure for our own registered window.
    unsafe {
        if tray::handle(hwnd, msg, wp, lp) {
            return LRESULT(0);
        }
        match msg {
            WM_PAINT => paint(hwnd),
            WM_ERASEBKGND => return LRESULT(1),
            WM_CTLCOLOREDIT | WM_CTLCOLORSTATIC => {
                let dc = HDC(wp.0 as *mut _);
                let p = palette();
                SetBkColor(dc, color(p.input));
                SetTextColor(dc, color(p.ink));
                return LRESULT(THEME.with_borrow(|t| t.edit.0 as isize));
            }
            WM_DRAWITEM if wp.0 != 0 && lp.0 != 0 => {
                paint_button(&*(lp.0 as *const DrawItem));
                return LRESULT(1);
            }
            WM_COMMAND => {
                let id = (wp.0 & 0xffff) as i32;
                let code = (wp.0 >> 16) as u32;
                if id == ENDPOINT && code == EN_CHANGE {
                    clear_key(hwnd);
                    set(child(hwnd, CHOOSE), "Выбрать провайдера и ключ    ▾");
                } else if code == BN_CLICKED {
                    command(hwnd, id);
                }
            }
            WM_HOTKEY if wp.0 == HOTKEY as usize => stop(hwnd),
            WM_TIMER if wp.0 == 1 => receive(hwnd),
            WM_TIMER if wp.0 == 2 && matches!(MODE.get(), Mode::Idle | Mode::Live) => {
                super::update::background();
            }
            WM_DPICHANGED => {
                mark::reload(hwnd);
                tray::sync(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            WM_DESTROY => {
                tray::remove(hwnd);
                if let Some(job) = JOB.take() {
                    freefall_windows::win::monitor::interrupt_typing();
                    job.stop.store(true, Ordering::Release);
                    if job.hotkey {
                        let _ = UnregisterHotKey(Some(hwnd), HOTKEY);
                    }
                    // Give audio/hooks a brief moment to unwind cleanly before process exit.
                    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(450);
                    while std::time::Instant::now() < deadline {
                        match job.rx.recv_timeout(std::time::Duration::from_millis(25)) {
                            Ok(Event::Finished(_)) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
                            _ => {}
                        }
                    }
                }
                PostQuitMessage(0);
            }
            _ => return DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
    LRESULT(0)
}

fn create_controls(parent: HWND) -> windows::core::Result<()> {
    for &(id, caption, [x, y, w, h]) in CONTROLS {
        let edit = is_edit(id);
        let style = if edit {
            ES_AUTOHSCROLL | if id == KEY { ES_PASSWORD } else { 0 }
        } else {
            BS_OWNERDRAW
        };
        let inset = if edit { 12 } else { 0 };
        let top = if edit { (h - 22) / 2 } else { 0 };
        // SAFETY: standard controls parented to this thread's main window.
        unsafe {
            let handle = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                if edit { w!("EDIT") } else { w!("BUTTON") },
                PCWSTR(wide(caption).as_ptr()),
                WS_CHILD | WS_TABSTOP | WINDOW_STYLE(style as u32),
                px(x + inset),
                px(y + top),
                px(w - 2 * inset),
                px(h - 2 * top),
                Some(parent),
                Some(HMENU(id as isize as *mut _)),
                None,
                None,
            )?;
            SendMessageW(
                handle,
                WM_SETFONT,
                Some(WPARAM(THEME.with_borrow(|t| t.fonts[1].0 as usize))),
                None,
            );
            if edit {
                SendMessageW(handle, EM_SETLIMITTEXT, Some(WPARAM(4096)), None);
                if id == SPEECH {
                    SendMessageW(handle, EM_SETREADONLY, Some(WPARAM(1)), None);
                }
            }
        }
    }
    Ok(())
}

fn window(class: PCWSTR) -> windows::core::Result<()> {
    // SAFETY: this thread owns the window, controls, and all associated GDI state.
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_SYSTEM_AWARE);
        let instance = GetModuleHandleW(None)?;

        let mut work_area = RECT::default();
        SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut work_area as *mut RECT).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        )?;
        let width = work_area.right - work_area.left;
        let height = work_area.bottom - work_area.top;
        DPI.set(
            (GetDpiForSystem() as i32)
                .min((width - 36) * 96 / WIDTH)
                .min((height - 76) * 96 / HEIGHT)
                .max(64),
        );
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: class,
            hCursor: LoadCursorW(None, IDC_ARROW)?,
            hIcon: LoadIconW(Some(instance.into()), PCWSTR(std::ptr::without_provenance(1)))
                .or_else(|_| LoadIconW(None, IDI_APPLICATION))?,
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err(windows::core::Error::from_thread());
        }
        let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        let mut bounds = rect([0, 0, WIDTH, HEIGHT]);
        AdjustWindowRect(&mut bounds, style, false)?;
        let w = bounds.right - bounds.left;
        let h = bounds.bottom - bounds.top;
        let hwnd = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            class,
            if cfg!(test) {
                w!("WinDive · Проверка загрузки")
            } else {
                w!("WinDive")
            },
            style,
            work_area.left + (width - w) / 2,
            work_area.top + (height - h) / 2,
            w,
            h,
            None,
            None,
            Some(instance.into()),
            None,
        )?;
        let cfg = load();
        apply_theme(hwnd, cfg.light);
        create_controls(hwnd)?;
        super::voice::warm(std::path::Path::new(&cfg.speech));
        // Building the Start menu index can take longer than launching Notepad.
        // Populate the existing OnceLock outside the voice/action threads using STA.
        let _ = thread::Builder::new().name("WinDive-Apps".into()).spawn(|| {
            super::apps::init();
        });
        fill(hwnd, &cfg);
        // Probe availability without taking the shortcut away while idle.
        BACKUP.set(!shortcut(hwnd, false));
        if !BACKUP.get() {
            let _ = UnregisterHotKey(Some(hwnd), HOTKEY);
        }
        mark::reload(hwnd);
        tray::prepare(hwnd, wc.hIcon, setup::installed());
        let _ = SetTimer(Some(hwnd), 2, 5000, None);
        setup::home(hwnd);
        let _ = ShowWindow(hwnd, SW_SHOW);
        // A launcher's first ShowWindow flag may hide or minimize a fresh window.
        // Restore only at startup. Later explicit Hide/Minimize must be respected.
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetFocus(Some(child(
            hwnd,
            if setup::speech_ready() {
                TASK
            } else if setup::has_type() {
                HOME_TYPE
            } else {
                HOME_DOWNLOAD
            },
        )));
        let mut msg = MSG::default();
        loop {
            match GetMessageW(&mut msg, None, 0, 0).0 {
                0 => break,
                -1 => return Err(windows::core::Error::from_thread()),
                _ => {}
            }
            if msg.message == WM_KEYDOWN {
                if msg.wParam.0 == VK_Q.0 as usize
                    && GetKeyState(VK_CONTROL.0 as i32) < 0
                    && GetKeyState(VK_MENU.0 as i32) >= 0
                {
                    quit(hwnd);
                    continue;
                }
                if msg.wParam.0 == VK_ESCAPE.0 as usize {
                    if MODE.get() != Mode::Idle {
                        stop(hwnd)
                    } else if SETUP.get() {
                        setup::home(hwnd)
                    } else if PREFS.get() {
                        command(hwnd, TAB)
                    }
                    continue;
                }
                if msg.wParam.0 == VK_RETURN.0 as usize {
                    let id = GetDlgCtrlID(msg.hwnd);
                    command(
                        hwnd,
                        if id == TASK {
                            RUN
                        } else if is_edit(id) {
                            SAVE
                        } else {
                            id
                        },
                    );
                    continue;
                }
            }
            if !IsDialogMessageW(hwnd, &msg).as_bool() {
                let _ = TranslateMessage(&msg);
                DispatchMessageW(&msg);
            }
        }
    }
    Ok(())
}

pub fn run() -> Result<(), String> {
    // SAFETY: the shell folder picker requires an initialized STA.
    unsafe {
        let class = w!("WinDiveLiveRust.Tray");
        let Some(_instance) = tray::claim(class).map_err(|e| e.to_string())? else {
            return Ok(());
        };
        OleInitialize(None).map_err(|e| e.to_string())?;
        let result = window(class).map_err(|e| e.to_string());
        mark::release();
        OleUninitialize();
        result?;
        let restart = if setup::restart_pending() {
            Some(super::install::target()?)
        } else {
            // Resolve the current path before replacing the binary. The old
            // process may point at the rollback copy after the rename.
            let requested = RESTART_UPDATED.replace(false);
            let path = if requested {
                Some(std::env::current_exe().map_err(|e| e.to_string())?)
            } else {
                None
            };
            if super::update::on_exit()? { path } else { None }
        };
        drop(_instance);
        if let Some(path) = restart {
            std::process::Command::new(path)
                .spawn()
                .map_err(|_| "Запустите WinDive снова.".to_string())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    // Run the regular first-run window with a disposable local profile.
    // No Windows or application settings of the interactive user are used.
    #[test]
    #[ignore = "interactive first-run check; requires a new isolated directory"]
    fn new_profile_window() {
        let root = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA").unwrap());
        assert_eq!(root.file_name().unwrap(), "WinDive Test Profile");
        assert!(root.is_absolute() && root.is_dir());
        assert_eq!(
            root.parent().unwrap().canonicalize().unwrap(),
            std::env::current_exe()
                .unwrap()
                .parent()
                .unwrap()
                .canonicalize()
                .unwrap()
        );
        assert_eq!(std::env::var_os("APPDATA").unwrap(), root.as_os_str());
        unsafe {
            OleInitialize(None).unwrap();
            let result = window(w!("WinDiveLiveRust.TestFirstRun"));
            mark::release();
            OleUninitialize();
            result.unwrap();
        }
    }

    #[test]
    fn home_download_and_session_controls() {
        assert!(visible(HOME_DOWNLOAD, false) && !visible(HOME_DOWNLOAD, true));
        assert!(enabled(HOME_DOWNLOAD, Mode::Idle, false));
        assert!(enabled(HOME_TYPE, Mode::Idle, false));
        assert!(!enabled(HOME_TYPE, Mode::Download, true));
        assert!(!visible(HOME_TYPE, true));
        assert!(!visible(TYPE_LIVE, true));
        assert!(enabled(RUN, Mode::Idle, false));
        for id in [LIVE, LOCAL_LIVE, TYPE_LIVE] {
            assert!(!enabled(id, Mode::Idle, false));
            assert!(enabled(id, Mode::Idle, true));
            assert!(!enabled(id, Mode::Download, true));
        }
        for id in [HOME_DOWNLOAD, DOWNLOAD] {
            assert!(enabled(id, Mode::Download, false));
            assert!(!enabled(id, Mode::Stopping, false));
            assert!(!enabled(id, Mode::Live, true));
        }
        assert!(enabled(LIVE, Mode::Task, false));
        assert!(can_restart(Mode::Idle, true));
        assert!(!can_restart(Mode::Idle, false));
        for m in [
            Mode::Live,
            Mode::Task,
            Mode::Download,
            Mode::Update,
            Mode::Stopping,
            Mode::Login,
            Mode::Probe,
        ] {
            assert!(!can_restart(m, true));
        }
    }
    #[test]
    fn pages_fit_and_do_not_overlap() {
        SETUP.set(true);
        for (i, &(id, _, [x, y, w, h])) in CONTROLS.iter().enumerate() {
            if !visible(id, false) {
                continue;
            }
            assert!(x >= 0 && x + w <= WIDTH && y >= 0 && y + h <= 517);
            for &(other, _, [a, b, c, d]) in &CONTROLS[..i] {
                assert!(!visible(other, false) || x + w <= a || y + h <= b || a + c <= x || b + d <= y);
            }
        }
        SETUP.set(false);
        for codex in [true, false] {
            CODEX.set(codex);
            for prefs in [false, true] {
                for (i, &(id, _, [x, y, w, h])) in CONTROLS.iter().enumerate() {
                    if !visible(id, prefs) {
                        continue;
                    }
                    assert!(x >= 0 && x + w <= WIDTH && y >= 0 && y + h <= 517);
                    for &(other, _, [a, b, c, d]) in &CONTROLS[..i] {
                        assert!(!visible(other, prefs) || x + w <= a || y + h <= b || a + c <= x || b + d <= y);
                    }
                }
            }
            assert_eq!(visible(LOGIN, true), codex);
            assert_eq!(visible(KEY, true), !codex);
        }
        assert!(!visible(KEY, false) && visible(KEY, true));
        assert!(visible(LOCAL_LIVE, false) && !visible(LOCAL_LIVE, true));
        assert!(visible(LIVE, false) && !visible(LIVE, true));
    }
    #[test]
    fn redact_worker_status() {
        assert_eq!(scrub("Проверка\n   sk-fixture", "sk-fixture"), "Проверка ••••");
    }
    #[test]
    fn only_explicit_execution_can_minimize() {
        assert!(Mode::Live.controls_desktop() && Mode::Task.controls_desktop());
        assert!(!Mode::Probe.controls_desktop() && !Mode::Update.controls_desktop());
    }
}
