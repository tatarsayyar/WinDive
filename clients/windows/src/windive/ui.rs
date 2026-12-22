//! Native WinDive window. The UI thread owns every HWND. Workers exchange
//! status strings and cancellation flags. The settings dispatcher posts a
//! signal to this thread and queues an owned action, never borrowed UI state.
mod catalog;
mod mark;
mod modes;
pub(crate) mod hotkey;
#[cfg(feature="desktop-lab")]
pub(crate) mod coach;
pub(crate) fn coaching()->bool {
    #[cfg(feature="desktop-lab")]
    { coach::active() }
    #[cfg(not(feature="desktop-lab"))]
    { false }
}
use modes::{HOME_MODE, PREF_MODE, OFFLINE_TOGGLE, GO_TAB, GOOGLE_TAB, OPENAI_TAB, ROUTER_TAB};
pub(crate) fn hybrid_route() -> bool { modes::hybrid() }
pub(crate) fn manual_route() -> bool { modes::manual() }
mod setup;
mod connect;
mod tips;
mod tour;
mod tray;
use crate::i18n::{self, Key, Lang, bi};
use super::{Settings, load, settings::Provider};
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
#[cfg(feature="desktop-lab")]
pub(crate) use tray::tray_status;
pub(crate) use tray::RESTORE as RESTORE_MAIN;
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

pub(crate) const REMOVE_IDLE: u32 = WM_APP + 64;
const SETTING_REQUEST: u32 = WM_APP + 70;
const TTS_VOICE: i32 = 173;
const TTS_PREVIEW: i32 = 174;
const WIDTH: i32 = 598;
const HEIGHT: i32 = 590;
const CHOOSE: i32 = 117;
const THEME_BTN: i32 = 119;
const GUIDE_BTN: i32 = 165;
const LIVE: i32 = 101;
const SETUP_BTN: i32 = 121;
const INSTALL: i32 = 122;
const OPEN_HOME: i32 = 123;
const DOWNLOAD: i32 = 124;
const SPEECH_DIR: i32 = 125;
const TRAY_SETTINGS: i32 = 126;
pub(crate) const QUIT: i32 = 127;
const HOME_DOWNLOAD: i32 = 128;
const VOICE: i32 = 129;
const MODELS: i32 = 131;
const SEARCH: i32 = 132;
const PREVIOUS: i32 = 133;
const NEXT: i32 = 134;
const FIRST: i32 = 140;
const LAST: i32 = 145;
const COUNT: usize = (LAST - FIRST + 1) as usize;
const RUN: i32 = 102;
const TASK: i32 = 103;
const ENDPOINT: i32 = 104;
const KEY: i32 = 105;
const MODEL: i32 = 106;
const SPEECH: i32 = 107;
const SPEECH_FOLDER: i32 = 108;
const PROBE: i32 = 109;
const SAVE: i32 = 110;
const UPDATE: i32 = 111;
const TAB: i32 = 112;
const VOICE_FOLDER: i32 = 113;
const DICTATE: i32 = 146;
const ROUTES: i32 = 150;
const CONVERSE: i32 = 151;
const QUIET: i32 = 172;
const CONNECT_PROVIDER: i32 = 175;
const CONNECT_LINK: i32 = 176;
const CONNECT_KEY: i32 = 177;
const CONNECT_SAVE: i32 = 178;
const RESET_MEMORY: i32 = 179;
const DIAGNOSTICS: i32 = 180;
const CONNECT_GUIDE: i32 = 181;
// The current worker drains text and releases its microphone and held keys.
// Only finish() on the owning UI thread can start the next mode.
static NEXT_VOICE: std::sync::atomic::AtomicI32 = std::sync::atomic::AtomicI32::new(0);
pub(crate) fn switch_voice(mode: crate::addressed::Control) {
    use crate::addressed::Control::*;
    NEXT_VOICE.store(match mode {
        Dictate => DICTATE, Command => LIVE, Live => CONVERSE, Stop => 0,
    }, std::sync::atomic::Ordering::SeqCst);
}
fn quiet_label() -> &'static str {
    if crate::settings::quiet() {
        bi("✓ Quiet mode", "✓ Тихий режим")
    } else {
        bi("Show on-screen hints", "Подсказки на экране")
    }
}
const LANGUAGE: i32 = 152;
const HOTKEY: i32 = 0x5744;
const EM_SETLIMITTEXT: u32 = 0x00c5;
const EM_EMPTYUNDOBUFFER: u32 = 0x00cd;
const EM_SETREADONLY: u32 = 0x00cf;
const EM_SETCUEBANNER: u32 = 0x1501;
const ODS_SELECTED: u32 = 1;
const ODS_DISABLED: u32 = 4;
const ODS_FOCUS: u32 = 16;

type Area = [i32; 4];
const CONTROLS: &[(i32, &str, Area)] = &[
    (tour::START, "Как начать", [408, 72, 158, 26]),
    (tour::BACK, "Назад", [32, 441, 110, 44]),
    (tour::REPLAY, "Повторить", [150, 441, 128, 44]),
    (tour::MUTE, "Без звука", [286, 441, 130, 44]),
    (tour::FORWARD, "Далее", [424, 441, 142, 44]),
    (tour::CLOSE, "Закрыть урок", [365, 19, 201, 38]),
    (HOME_MODE,"Updates",[305,435,248,32]),
    (PREF_MODE,"Dictation",[271,432,150,27]),
    (OFFLINE_TOGGLE,"Offline",[146,432,119,27]),
    (LANGUAGE, "Language", [32, 432, 108, 27]),
    (RESET_MEMORY, "Сбросить память", [427,432,139,27]),
    (DIAGNOSTICS, "Диагностика", [411,72,155,25]),
    (SETUP_BTN, "Установка и значок", [231, 19, 133, 38]),
    (GUIDE_BTN, "?", [370, 19, 32, 38]),
    (THEME_BTN, "◐", [408, 19, 41, 38]),
    (TAB, "Настройки", [457, 19, 109, 38]),
    (HOME_DOWNLOAD, "Скачать · 486 МБ", [366, 249, 200, 27]),
    (VOICE, "Скачать · 201 МБ", [366, 280, 200, 27]),
    (DICTATE, "Диктовать текст", [32, 101, 260, 49]),
    (LIVE, "Управлять голосом", [302, 101, 264, 49]),
    (TASK, "", [32, 322, 388, 36]),
    (RUN, "Выполнить", [432, 322, 134, 36]),
    (CONNECT_PROVIDER, "RouterAI", [44, 415, 188, 30]),
    (CONNECT_LINK, "Открыть кабинет", [240, 415, 153, 30]),
    (CONNECT_GUIDE, "Инструкция", [401, 415, 153, 30]),
    (CONNECT_KEY, "", [44, 471, 349, 30]),
    (CONNECT_SAVE, "Сохранить", [401, 471, 153, 30]),
    (GO_TAB, "OpenCode Go", [32, 101, 154, 36]),
    (GOOGLE_TAB, "Google", [194, 101, 115, 36]),
    (OPENAI_TAB, "OpenAI", [317, 101, 115, 36]),
    (ROUTER_TAB, "RouterAI", [440, 101, 126, 36]),
    (CHOOSE, "Provider", [32, 145, 258, 34]),
    (ROUTES, "Live", [298, 145, 268, 34]),
    (CONVERSE, "Живой разговор", [32, 158, 534, 44]),
    (TTS_VOICE, "Голос озвучки", [32, 357, 208, 29]),
    (TTS_PREVIEW, "Прослушать", [246, 357, 130, 29]),
    (QUIET, "Тихий режим", [382, 357, 184, 29]),
    (ENDPOINT, "", [32, 201, 534, 35]),
    (KEY, "", [32, 259, 534, 35]),
    (MODEL, "", [32, 317, 340, 35]),
    (MODELS, "Найти и выбрать", [382, 317, 184, 35]),
    (SEARCH, "", [32, 121, 534, 40]),
    (FIRST, "", [32, 174, 534, 39]),
    (141, "", [32, 219, 534, 39]),
    (142, "", [32, 264, 534, 39]),
    (143, "", [32, 309, 534, 39]),
    (144, "", [32, 354, 534, 39]),
    (LAST, "", [32, 399, 534, 39]),
    (PREVIOUS, "Назад", [32, 456, 131, 40]),
    (NEXT, "Далее", [435, 456, 131, 40]),
    (SPEECH, "", [32, 393, 250, 38]),
    (SPEECH_FOLDER, "Речь и диктовка · папка", [32, 390, 262, 38]),
    (VOICE_FOLDER, "Голосовые ответы · папка", [304, 390, 262, 38]),
    (PROBE, "Проверить модель", [32, 463, 182, 43]),
    (UPDATE, "Проверить сейчас", [224, 463, 181, 43]),
    (SAVE, "Сохранить", [415, 463, 151, 43]),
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
    Catalog,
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
            Self::Idle => i18n::tr(i18n::ui(), Key::Start),
            Self::Stopping => bi("Stopping…", "Останавливаю…"),
            _ => i18n::tr(i18n::ui(), Key::Stop),
        }
    }
}

enum Event {
    Status(String),
    Models(Vec<String>),
    Finished(Result<(), String>, Option<super::DictationCompletion>),
}
struct Job {
    conversation: bool,
    models: Option<Vec<String>>,
    progress: std::time::Instant,
    warned: bool,
    listening: bool,
    stop: Arc<AtomicBool>,
    rx: mpsc::Receiver<Event>,
    key: String,
    hotkey: bool,
    downloading: bool,
}

thread_local! {
    static ACTION: Cell<&'static str> = const { Cell::new("startup") };
    static DPI: Cell<i32> = const { Cell::new(96) };
    static RESTART_UPDATED: Cell<bool> = const { Cell::new(false) };
    static EXIT_AFTER_CLEANUP: Cell<bool> = const { Cell::new(false) };
    static VOICE_DOWNLOAD: Cell<bool> = const { Cell::new(false) };
    static OFFLINE: Cell<bool> = const {Cell::new(false)};
    static SETUP: Cell<bool> = const { Cell::new(false) };
    static PREFS: Cell<bool> = const { Cell::new(false) };
    static BACKUP: Cell<bool> = const { Cell::new(false) };
    static DICTATING: Cell<bool> = const { Cell::new(false) };
    // None: not draining; Some: draining with/without a queued restart.
    static DICTATION_DRAINING: Cell<Option<bool>> = const { Cell::new(None) };
    static DICTATION_EDIT: Cell<Option<i32>> = const { Cell::new(None) };
    static CLOUD: Cell<bool> = const { Cell::new(false) };
    static LIGHT_MODE: Cell<bool> = const { Cell::new(false) };
    static MODE: Cell<Mode> = const { Cell::new(Mode::Idle) };
    static STATUS: RefCell<(String,bool)> = const { RefCell::new((String::new(),false)) };
    static ANSWER_VISIBLE: Cell<bool> = const { Cell::new(false) };
    static JOB: RefCell<Option<Job>> = const { RefCell::new(None) };
    static DEFER_SETTINGS: Cell<Option<i32>> = const { Cell::new(None) };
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
    if tour::active() {
        return matches!(id, tour::BACK | tour::FORWARD | tour::REPLAY | tour::MUTE | tour::CLOSE);
    }
    if id == tour::START { return !catalog::open() && !settings; }
    if catalog::open() {
        return matches!(id, THEME_BTN | TAB | SEARCH | NEXT | PREVIOUS)
            || ((FIRST..=LAST).contains(&id) && catalog::row(id).is_some());
    }
    if matches!(id, SETUP_BTN | TAB | THEME_BTN | GUIDE_BTN) {
        return true;
    }
    if SETUP.get() {
        return matches!(id, INSTALL | OPEN_HOME | DOWNLOAD | SPEECH_DIR | TRAY_SETTINGS | QUIT);
    }
    if settings {
        return matches!(id, ENDPOINT | KEY | MODEL | CHOOSE | MODELS | ROUTES
            | PREF_MODE | OFFLINE_TOGGLE | LANGUAGE | GO_TAB | GOOGLE_TAB | OPENAI_TAB
            | ROUTER_TAB | QUIET | TTS_VOICE | TTS_PREVIEW | SPEECH_FOLDER | VOICE_FOLDER | PROBE | UPDATE | SAVE | RESET_MEMORY | DIAGNOSTICS);
    }
    matches!(id, HOME_DOWNLOAD | VOICE | LIVE | DICTATE | TASK | RUN | CONVERSE | TTS_VOICE | TTS_PREVIEW)
        || !CLOUD.get() && !modes::offline()
            && matches!(id, CONNECT_PROVIDER | CONNECT_LINK | CONNECT_GUIDE | CONNECT_KEY | CONNECT_SAVE)
}
fn is_edit(id: i32) -> bool {
    matches!(id, TASK | ENDPOINT | KEY | MODEL | SPEECH | SEARCH | CONNECT_KEY)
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
    let is_active_tab = modes::selected(id);
    let is_stop = id == LIVE && mode != Mode::Idle
        || matches!(id, DOWNLOAD | HOME_DOWNLOAD | VOICE)
            && mode == Mode::Download
            && (id == VOICE) == VOICE_DOWNLOAD.get();
    let (bg, fg, border) = if item.state & ODS_DISABLED != 0 {
        (p.panel, p.muted, p.edge)
    } else if item.state & ODS_SELECTED != 0 || is_stop {
        (p.stop_bg, p.on_red, p.red)
    } else if is_active_tab {
        (p.active_tint, p.ink, p.red)
    } else if matches!(id, DICTATE | SAVE | CONNECT_SAVE | tour::FORWARD)
        || matches!(id, HOME_DOWNLOAD | DOWNLOAD) && setup::needs_giga()
        || id == INSTALL && !setup::installed()
    {
        (p.red, p.on_red, p.red)
    } else {
        (p.btn, p.ink, p.edge)
    };
    let keyboard = item.state & ODS_FOCUS != 0
        && item.state & 0x200 == 0
        && unsafe { SendMessageW(item.hwnd, WM_QUERYUISTATE, None, None) }.0 & 1 == 0;
    button_shape(
        dc,
        r,
        if matches!(id, CONNECT_PROVIDER | CONNECT_LINK | CONNECT_GUIDE | CONNECT_SAVE) { p.panel } else { p.bg },
        bg,
        if keyboard { p.red } else { border },
        if keyboard { px(2) } else { px(1) },
    );
    let (area, font, format) = button_text_layout(id, r);
    label(dc, area, &text(item.hwnd), font, fg, format);
}

fn button_text_layout(id: i32, mut area: RECT) -> (RECT, usize, DRAW_TEXT_FORMAT) {
    area.left += px(7);
    area.right -= px(7);
    let row = (FIRST..=LAST).contains(&id);
    let font = if matches!(id,HOME_MODE|PREF_MODE|OFFLINE_TOGGLE|GO_TAB|GOOGLE_TAB|OPENAI_TAB|ROUTER_TAB|RESET_MEMORY|DIAGNOSTICS|HOME_DOWNLOAD|VOICE|CONNECT_PROVIDER|CONNECT_LINK|CONNECT_GUIDE|CONNECT_SAVE|SETUP_BTN) {
        0
    } else if row || id == LANGUAGE {
        1
    } else {
        2
    };
    (area, font, DT_VCENTER | DT_SINGLELINE | if row { DT_LEFT } else { DT_CENTER })
}

// Draw the border and fill in one pass. Only corner pixels need antialiasing.
fn button_shape(dc: HDC, r: RECT, canvas: u32, fill: u32, stroke: u32, edge: i32) {
    let (w, h) = (r.right - r.left, r.bottom - r.top);
    if w <= 0 || h <= 0 {
        return;
    }
    let radius = px(10).min(h / 2).min(w / 2);
    let blend = |a: u32, b: u32, t: f32| {
        let k = (t.clamp(0., 1.) * 256.) as u32;
        let mix = |mask| (((a & mask) * (256 - k) + (b & mask) * k) >> 8) & mask;
        mix(0xff00ffu32) | mix(0x00ff00u32)
    };
    let mut bitmap = vec![fill; (w * h) as usize];
    for y in 0..h {
        let row = &mut bitmap[(y * w) as usize..((y + 1) * w) as usize];
        let dy = radius - 1 - y.min(h - 1 - y);
        if dy >= radius - edge {
            row.fill(stroke);
        }
        for x in 0..radius {
            let d = if dy < 0 {
                x as f32 + 0.5
            } else {
                let (dx, dy) = ((radius - x) as f32 - 0.5, dy as f32 + 0.5);
                radius as f32 - (dx * dx + dy * dy).sqrt()
            };
            let color = blend(canvas, blend(stroke, fill, d + 0.5 - edge as f32), d + 0.5);
            row[x as usize] = color;
            row[(w - 1 - x) as usize] = color;
        }
    }
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: w,
            biHeight: -h,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    unsafe {
        StretchDIBits(
            dc,
            r.left,
            r.top,
            w,
            h,
            0,
            0,
            w,
            h,
            Some(bitmap.as_ptr().cast()),
            &info,
            DIB_RGB_COLORS,
            SRCCOPY,
        );
    }
}

// Keep worker events unchanged for the ready/stop state machine.
fn displayed(message: &str) -> std::borrow::Cow<'_, str> {
    use std::borrow::Cow::Borrowed;
    if i18n::ui() == Lang::Ru { return Borrowed(message); }
    if let Some(answer) = message.strip_prefix("Ответ · ").filter(|s| !s.trim().is_empty()) { return Borrowed(answer); }
    Borrowed(match message {
        super::STOPPED => "Voice session ended.",
        super::READY_LOCAL => "Listening · local only. AI is not configured.",
        super::READY_AI => "Listening · local commands and AI",
        super::READY_DICTATE => "Microphone ready",
        super::READY_LIVE => "Live conversation · speak now",
        "Пауза · жду микрофон" => "Paused · waiting for the microphone",
        "Отменено · слушаю" => "Canceled · listening",
        "Слушаю продолжение команды…" => "Listening for the rest of the command…",
        "Проверяю подписанный выпуск…" => "Checking for signed updates…",
        "Установлена актуальная версия" => "WinDive is up to date.",
        "Укажите имя модели с поддержкой изображений" => "Enter a model ID with image support.",
        "Неверный адрес API" => "Check the API URL.",
        _ => message,
    })
}

#[cfg(test)]
mod gallery;

fn paint(hwnd: HWND) {
    // SAFETY: paired BeginPaint/EndPaint during WM_PAINT only.
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        let dc = BeginPaint(hwnd, &mut ps);
        paint_surface(dc, &ps.rcPaint);
        let _ = EndPaint(hwnd, &ps);
    }
}

fn paint_surface(dc: HDC, dirty: &RECT) {
    let p = palette();
    // SAFETY: the caller owns a live paint or memory DC for this draw.
    unsafe {
        FillRect(dc, dirty, THEME.with_borrow(|t| t.bg));
        let line = |area: Area, s: &str, font, fg| label(dc, rect(area), s, font, fg, DT_SINGLELINE | DT_VCENTER);
        if let Some(icon) = mark::header() {
            let _ = DrawIconEx(dc, px(30), px(18), icon, px(40), px(40), 0, None, DI_NORMAL);
        }
        line([80, 14, 109, 44], "windive", 3, p.ink);
        line(
            [191, 20, 39, 36],
            super::VERSION.split_once('-').map_or(super::VERSION, |v| v.1),
            0,
            p.muted,
        );
        rounded(dc, rect([32, 68, 534, 1]), 0, p.edge);
        let prefs = PREFS.get();
        if tour::active() {
            tour::paint(dc,p);
        } else if catalog::open() {
            line(
                [32, 78, 534, 36],
                bi("Search by model ID or provider", "Поиск по ID модели или названию провайдера"),
                2,
                p.ink,
            );
            label(
                dc,
                rect([165, 456, 268, 40]),
                &catalog::label_text(),
                0,
                p.muted,
                DT_SINGLELINE | DT_CENTER | DT_VCENTER,
            );
        } else if SETUP.get() {
            setup::paint(dc, p, &line);
        } else if prefs {
            line(
                [32, 73, 370, 24],
                bi("API keys stay on this PC", "Ключи API хранятся на этом компьютере"),
                0,
                p.ink,
            );
            for (y, name) in [
                (179, bi("API address", "Адрес API")),
                (237, bi("API key · stored securely for this provider", "Ключ API · сохраняется отдельно для каждого сервиса")),
                (295, bi("Model for screen control", "Модель для управления компьютером")),
            ] {
                line([32, y, 534, 22], name, 0, p.muted);
            }
        } else {
            line([32, 72, 360, 26], bi("Your voice, your computer", "Ваш голос — ваш компьютер"), 1, p.muted);
            line([32, 249, 326, 27], &format!("GigaAM  ·  {}", setup::model_status(HOME_DOWNLOAD)), 0, p.muted);
            line([32, 280, 326, 27], &format!("GigaEdge  ·  {}", setup::model_status(VOICE)), 0, p.muted);
            if !CLOUD.get() && !modes::offline() {
                rounded(dc, rect([32, 369, 534, 140]), 10, p.panel);
                line([44, 371, 506, 25], bi("Connect AI in three steps", "Подключите ИИ за три шага"), 2, p.ink);
                line([44, 394, 506, 20], connect::detail(), 0, p.muted);
                line([44, 445, 506, 25], bi("1. Choose a service   2. Get a key   3. Paste and save", "1. Выберите сервис   2. Получите ключ   3. Вставьте и сохраните"), 0, p.muted);
            } else {
                rounded(dc, rect([32, 369, 534, 140]), 10, p.panel);
                line([48, 381, 502, 27], if modes::offline() { bi("Offline mode", "Режим офлайн") } else { bi("AI is configured", "ИИ подключён") }, 2, p.ink);
                label(dc, rect([48, 416, 502, 72]), if modes::offline() {
                    bi("Enable AI in For pros to use live conversation.", "Для живого разговора включите ИИ в разделе «Для профи».")
                } else {
                    bi("AI may receive your screen and UI labels. Live services may also receive microphone audio.", "ИИ может получать экран и названия элементов. Сервисы живого разговора могут получать звук микрофона.")
                }, 0, p.muted, DT_WORDBREAK);
            }
        }
        for &(id, _, area) in CONTROLS {
            if visible(id, prefs) && is_edit(id) {
                let [x, y, w, h] = page_bounds(id, area, prefs);
                rounded(dc, rect([x, y, w, h]), 7, p.edge);
                rounded(dc, rect([x + 1, y + 1, w - 2, h - 2]), 6, p.input);
            }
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
            if ANSWER_VISIBLE.get() {
                rounded(dc, rect([33, 526, 9, 9]), 5, tint);
                label(dc, rect(ANSWER_HEADER), &displayed(msg), 0, p.muted, DT_SINGLELINE | DT_VCENTER);
                return;
            }
            rounded(dc, rect([33, 543, 9, 9]), 5, tint);
            label(
                dc,
                rect([54, 534, 512, 49]),
                &displayed(msg),
                1,
                if *error { p.warn } else { p.ink },
                DT_WORDBREAK,
            );
        });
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

// A popup is owned by the UI thread and destroyed immediately after tracking.
fn popup(hwnd: HWND, anchor: i32, build: impl FnOnce(HMENU)) -> Option<i32> {
    unsafe {
        let menu = CreatePopupMenu().ok()?;
        build(menu);
        let mut bounds = RECT::default();
        let _ = GetWindowRect(child(hwnd, anchor), &mut bounds);
        let choice = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, bounds.left, bounds.bottom, None, hwnd, None).0;
        let _ = DestroyMenu(menu);
        Some(choice)
    }
}

fn error_code(message: &str) -> &'static str {
    let m = message.to_lowercase();
    for (needle, code) in [
        ("429", "HTTP_429"), ("401", "HTTP_401"), ("403", "HTTP_403"),
        ("http 5", "HTTP_5XX"), ("таймаут", "TIMEOUT"), ("timed out", "TIMEOUT"),
        ("истекло время", "TIMEOUT"), ("ключ", "API_KEY"), ("api key", "API_KEY"),
        ("gigaam", "SPEECH_PACK"), ("микрофон", "MICROPHONE"), ("microphone", "MICROPHONE"),
        ("текст команды", "EMPTY_TASK"), ("enter a command", "EMPTY_TASK"),
        ("live ws", "LIVE_CONNECTION"), ("профил", "PROFILE"), ("profile", "PROFILE"),
        ("worker", "WORKER_EXIT"), ("поток", "WORKER_EXIT"),
        ("winhttp", "NETWORK"), ("модел", "MODEL"), ("model", "MODEL"),
    ] {
        if m.contains(needle) { return code; }
    }
    "FAILED"
}

pub(super) fn readable_error(message: &str) -> &str {
    match error_code(message) {
        "HTTP_429" => bi("AI request limit reached. Try again later.", "Лимит запросов к ИИ исчерпан. Повторите позже."),
        "HTTP_401" | "HTTP_403" => bi("Check the provider key in Settings.", "Проверьте ключ провайдера в настройках."),
        "NETWORK" | "LIVE_CONNECTION" => bi("Could not connect. Check the network and try again.", "Не удалось подключиться. Проверьте интернет и повторите."),
        "HTTP_5XX" => bi("The AI service is temporarily unavailable.", "Сервис ИИ временно недоступен."),
        "TIMEOUT" => bi("The response took too long. Try again.", "Ответ занял слишком много времени. Повторите команду."),
        _ => message,
    }
}
const ANSWER_VIEW: i32 = 390;
const ANSWER_HEADER: Area = [54, 519, 512, 22];
const ANSWER_AREA: Area = [54, 541, 512, 44];
fn inline_answer(s: &str) -> bool {
    s.starts_with("Ответ · ") || s.starts_with("Answer · ")
}
fn clear_answer(hwnd: HWND) {
    if ANSWER_VISIBLE.replace(false) {
        let view = child(hwnd, ANSWER_VIEW);
        set(view, "");
        unsafe {
            let _ = ShowWindow(view, SW_HIDE);
            let _ = InvalidateRect(Some(hwnd), Some(&rect([0, 519, WIDTH, HEIGHT - 519])), false);
        }
    }
}

// Coalesce replies separately. A "listening" event may follow the answer
// before the next UI timer tick. Only the child edit retains the reply.
#[derive(Default)]
struct PendingMessages {
    answer: Option<String>,
    status: Option<String>,
}
impl PendingMessages {
    fn push(&mut self, value: &str, key: &str) {
        let clean = scrub(value, key);
        if inline_answer(&clean) {
            self.answer = Some(clean);
            self.status = None;
        } else {
            self.status = Some(clean);
        }
    }
}

fn status(hwnd: HWND, message: &str, error: bool) {
    let message = if message.trim().is_empty() {
        if error { bi("Action failed. Check your settings.", "Сбой действия. Проверьте настройки.") }
        else { bi("Working…", "Выполняю…") }
    } else { message };
    if error {
        clear_answer(hwnd);
        let code = error_code(message);
        crate::diagnostic::record(ACTION.get(), code);
        crate::diagnostic::step(ACTION.get(), code);
    }
    let message = if error { readable_error(message) } else { message };
    let message = if !error && inline_answer(message) {
        let view = child(hwnd, ANSWER_VIEW);
        // The localized heading is already rendered separately.
        let body = message.strip_prefix("Ответ · ").or_else(|| message.strip_prefix("Answer · ")).unwrap_or(message);
        set(view, body);
        ANSWER_VISIBLE.set(true);
        unsafe { let _ = ShowWindow(view, SW_SHOWNA); }
        if unsafe { SendMessageW(view, windows::Win32::UI::Controls::EM_GETLINECOUNT, None, None) }.0 > 2 {
            bi("Answer · scroll to read more", "Ответ · прокрутите, чтобы прочитать дальше")
        } else {
            bi("Answer", "Ответ")
        }
    } else { message };
    let changed = MODE.get() == Mode::Live && STATUS.with_borrow(|s| tray::phase(&s.0) != tray::phase(message));
    STATUS.with_borrow_mut(|s| *s = (message.to_owned(), error));
    if changed {
        tray::sync(hwnd);
    }
    let area = rect([0, 519, WIDTH, HEIGHT - 519]);
    unsafe {
        let _ = InvalidateRect(Some(hwnd), Some(&area), false);
        if IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() {
            let _ = UpdateWindow(hwnd);
        }
    }
}

fn page(hwnd: HWND, prefs: bool) {
    SETUP.set(false);
    render_page(hwnd, prefs);
}

use crate::settings_cmd::{self, Action as Setting};
use std::{sync::{Mutex, atomic::AtomicIsize}, time::Duration};
static SETTINGS_OWNER: AtomicIsize = AtomicIsize::new(0);
type PendingSetting = (Setting, mpsc::SyncSender<Result<String, String>>);
static PENDING_SETTING: Mutex<Option<PendingSetting>> = Mutex::new(None);

pub(crate) fn request_setting(action: Setting) -> Result<String, String> {
    let owner = SETTINGS_OWNER.load(Ordering::Acquire);
    if owner == 0 {
        return settings_cmd::preference(&action)
            .unwrap_or_else(|| Err(bi("Open WinDive to change this setting.", "Откройте WinDive, чтобы изменить эту настройку.").into()));
    }
    let (reply, result) = mpsc::sync_channel(1);
    let mut pending = PENDING_SETTING.lock().map_err(|_| "Настройки недоступны.")?;
    if pending.is_some() { return Err("Дождитесь предыдущей команды настроек.".into()); }
    let hwnd = HWND(owner as *mut _);
    *pending = Some((action, reply));
    if unsafe { PostMessageW(Some(hwnd), SETTING_REQUEST, WPARAM(0), LPARAM(0)) }.is_err() {
        pending.take();
        return Err("Окно настроек недоступно.".into());
    }
    drop(pending);
    match result.recv_timeout(Duration::from_secs(2)) {
        Ok(result) => result,
        Err(_) => {
            if let Ok(mut pending) = PENDING_SETTING.lock() { pending.take(); }
            Err("Окно настроек не подтвердило команду.".into())
        }
    }
}

fn receive_setting(hwnd: HWND) {
    let pending = PENDING_SETTING.lock().ok().and_then(|mut slot| slot.take());
    if let Some((action, reply)) = pending {
        let result = apply_setting(hwnd, action);
        show_setting_result(hwnd, result.clone());
        let _ = reply.send(result);
    }
}

fn show_setting_result(hwnd: HWND, result: Result<String, String>) {
    match result {
        Ok(message) => status(hwnd, &message, false),
        Err(error) => status(hwnd, &error, true),
    }
}

fn apply_ui_setting(hwnd: HWND, action: Setting) {
    let result = apply_setting(hwnd, action);
    if let Ok(message) = &result {
        crate::overlay::answer(hwnd.0 as isize, message, None);
    }
    show_setting_result(hwnd, result);
}

fn refresh_setting_controls(hwnd: HWND) {
    let prefs = crate::settings::audio();
    set(child(hwnd, QUIET), quiet_label());
    let voice = match prefs.tts_voice {
        crate::settings::TtsVoice::Female => bi("Female", "Женский"),
        crate::settings::TtsVoice::Male => bi("Male", "Мужской"),
    };
    set(child(hwnd, TTS_VOICE), &format!("GigaEdge · {voice}  ▾"));
    set(child(hwnd, PREF_MODE), &hotkey::caption());
}

fn voice_menu(hwnd: HWND) {
    use crate::settings::TtsVoice::{Female, Male};
    let selected = crate::settings::audio().tts_voice;
    let voices = [Female, Male];
    let Some(index) = popup(hwnd, TTS_VOICE, |menu| unsafe {
        for (i, voice) in voices.into_iter().enumerate() {
            let label = format!("{} ({})", settings_cmd::voice_label(voice), voice.id());
            let flags = if voice == selected { MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, flags, i + 1, PCWSTR(wide(&label).as_ptr()));
        }
        let _ = AppendMenuW(menu, MF_GRAYED, 0, PCWSTR(wide(bi(
            "Six extra Russian voices require SaluteSpeech. Local voices work offline.",
            "Ещё шесть русских голосов требуют SaluteSpeech. Локальные голоса работают офлайн.",
        )).as_ptr()));
    }) else { return };
    if let Some(voice) = usize::try_from(index - 1).ok().and_then(|i| voices.get(i)) {
        apply_ui_setting(hwnd, Setting::Voice(*voice));
    }
}

fn label_accessible_controls(hwnd: HWND) {
    use windows::Win32::{
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        UI::Accessibility::{CAccPropServices, IAccPropServices, PROPID_ACC_NAME},
    };
    unsafe {
        let Ok(service): windows::core::Result<IAccPropServices> = CoCreateInstance(&CAccPropServices, None, CLSCTX_INPROC_SERVER) else { return; };
        for (id, label) in [
            (TASK, bi("WinDive command", "Команда WinDive")),
            (MODEL, bi("AI model ID", "Идентификатор модели ИИ")),
            (SEARCH, bi("Find an AI model", "Поиск модели ИИ")),
            (ENDPOINT, bi("API address", "Адрес API")),
            (KEY, bi("Protected API key", "Защищённый ключ API")),
            (CONNECT_KEY, bi("Protected API key", "Защищённый ключ API")),
            (THEME_BTN, bi("Switch app theme", "Переключить тему оформления")),
            (GUIDE_BTN, bi("WinDive help", "Справка WinDive")),
        ] {
            // Set the accessible name, never the edit's value. ES_PASSWORD
            // remains on Key so Windows exposes the protected edit role.
            let _ = service.SetHwndPropStr(child(hwnd, id), OBJID_CLIENT.0 as u32, 0, PROPID_ACC_NAME, PCWSTR(wide(label).as_ptr()));
        }
    }
}

fn launch_setting(hwnd: HWND, id: i32) {
    match id {
        UPDATE if !crate::STORE => start(hwnd, Mode::Update, "::update".into()),
        VOICE | DOWNLOAD => setup::model_action(hwnd, id),
        _ => command(hwnd, id),
    }
}

fn apply_setting(hwnd: HWND, action: Setting) -> Result<String, String> {
    use crate::settings_cmd::{Operation, Page, Provider};
    if let Some(result) = settings_cmd::preference(&action) {
        if result.is_ok() {
            if matches!(&action, Setting::Conversation(_)) { modes::labels(hwnd); }
            if matches!(&action, Setting::Microphone(_) | Setting::MicrophoneDevice(_)) { setup::refresh_devices(); }
            refresh_setting_controls(hwnd);
            unsafe { let _ = InvalidateRect(Some(hwnd), None, false); }
        }
        return result;
    }
    let message = match action {
        Setting::Offline(value) => modes::set_offline(hwnd, value)?,
        Setting::Theme(value) => {
            let next = value.unwrap_or_else(|| !LIGHT_MODE.get());
            super::settings::save_theme(next)?;
            apply_theme(hwnd, next);
            bi("Theme saved.", "Тема сохранена.")
        }
        Setting::Languages(language, both) => {
            let ui = if both && matches!(language, None | Some(Lang::Ru | Lang::En)) { language }
                else { i18n::interface() };
            return save_language(hwnd, ui, language);
        }
        Setting::Shortcut(choice) => return hotkey::select_setting(hwnd, choice),
        Setting::Page(Page::Show) => {
            tray::show(hwnd);
            bi("WinDive shown.", "WinDive открыт.")
        }
        Setting::Page(Page::Minimize) => {
            unsafe { let _ = ShowWindow(hwnd, SW_MINIMIZE); }
            bi("WinDive minimized.", "WinDive свёрнут.")
        }
        Setting::Page(section) => {
            tray::show(hwnd);
            match section {
                Page::Home => page(hwnd, false),
                Page::Settings => page(hwnd, true),
                Page::Setup => setup::open(hwnd),
                Page::Help => setup::guide(hwnd),
                Page::Show | Page::Minimize => unreachable!(),
            }
            bi("WinDive page opened.", "Раздел WinDive открыт.")
        }
        Setting::Provider(provider) => {
            let tab = match provider {
                Provider::Go => GO_TAB, Provider::Google => GOOGLE_TAB,
                Provider::OpenAi => OPENAI_TAB, Provider::Router => ROUTER_TAB,
            };
            tray::show(hwnd);
            page(hwnd, true);
            modes::select(hwnd, tab);
            bi("Provider settings opened.", "Открыты настройки провайдера.")
        }
        Setting::Model(model) => {
            let key = text(child(hwnd, KEY));
            if !key.is_empty() && model.contains(&key) {
                return Err(bi("Protected text was blocked.", "Секретные данные заблокированы.").into());
            }
            if model.len() > 160 || model.is_empty() || !model.bytes().all(|b| b.is_ascii_alphanumeric() || b"/-._:@".contains(&b)) {
                return Err(bi("Say the exact model ID or dictate it into the model field.", "Назовите точный ID модели или продиктуйте его в поле модели.").into());
            }
            tray::show(hwnd);
            page(hwnd, true);
            set(child(hwnd, MODEL), &model);
            bi("Model selected. Save to apply.", "Модель выбрана. Нажмите «Сохранить», чтобы применить.")
        }
        Setting::Operation(operation) => {
            if operation == Operation::Probe && modes::offline() {
                return Err(bi("Enable AI before testing a provider.", "Разрешите ИИ перед проверкой провайдера.").into());
            }
            let id = match operation {
                Operation::CheckUpdate => UPDATE,
                Operation::Save => return save_ui_settings(hwnd),
                Operation::Probe => PROBE,
                Operation::SpeechFolder => SPEECH_FOLDER,
                Operation::VoiceFolder => VOICE_FOLDER,
                Operation::DownloadSpeech => DOWNLOAD,
                Operation::DownloadVoice => VOICE,
            };
            if matches!(id, SPEECH_FOLDER | VOICE_FOLDER) {
                setup::model_folder(hwnd, id);
                bi("Opening model folder.", "Открываю папку модели.")
            } else if MODE.get() == Mode::Idle {
                launch_setting(hwnd, id);
                bi("Started.", "Действие запущено.")
            } else if DEFER_SETTINGS.get().is_none() {
                DEFER_SETTINGS.set(Some(id));
                bi("Will start when the current session ends.", "Запущу после завершения текущего сеанса.")
            } else {
                return Err(bi("Another action is already waiting.", "Другое действие уже ожидает запуска.").into());
            }
        }
        _ => return Err("Настройка недоступна.".into()),
    };
    settings_cmd::confirm(message, crate::settings::audio().spoken)
}

fn save_ui_settings(hwnd: HWND) -> Result<String, String> {
    let cfg = settings(hwnd);
    crate::settings::save_from_ui(&cfg).map_err(|error| scrub(&error, &cfg.key))?;
    modes::saved(hwnd);
    fill(hwnd, &load());
    page(hwnd, false);
    settings_cmd::confirm(bi("Settings saved.", "Настройки сохранены."), crate::settings::audio().spoken)
}

fn edit_cues(hwnd: HWND) {
    for (id, hint) in [
        (TASK, bi("Type a command…", "Текстовая команда…")),
        (CONNECT_KEY, bi("Paste API key…", "Вставьте ключ API…")),
    ] {
        let hint = wide(hint);
        unsafe { SendMessageW(child(hwnd, id), EM_SETCUEBANNER, None, Some(LPARAM(hint.as_ptr() as isize))); }
    }
}

fn render_page(hwnd: HWND, prefs: bool) {
    PREFS.set(prefs);
    edit_cues(hwnd);
    modes::labels(hwnd);
    setup::labels(hwnd);
    refresh_setting_controls(hwnd);
    connect::labels(hwnd);
    set(
        child(hwnd, SETUP_BTN),
        if SETUP.get() {
            i18n::tr(i18n::ui(), Key::Back)
        } else {
            bi("Setup", "Установка")
        },
    );
    set(child(hwnd, TAB), if prefs { i18n::tr(i18n::ui(), Key::Back) } else { bi("For pros", "Для профи") });
    unsafe {
        for &(id, _, area) in CONTROLS {
            let [x, y, w, h] = control_bounds(id, page_bounds(id, area, prefs));
            let _ = MoveWindow(child(hwnd, id), px(x), px(y), px(w), px(h), false);
            let _ = ShowWindow(child(hwnd, id), if visible(id, prefs) { SW_SHOW } else { SW_HIDE });
        }
        let _ = SetFocus(Some(child(
            hwnd,
            if tour::active() {
                tour::FORWARD
            } else if catalog::open() {
                SEARCH
            } else if SETUP.get() {
                if setup::installed() { DOWNLOAD } else { INSTALL }
            } else if prefs {
                CHOOSE
            } else {
                DICTATE
            },
        )));
        let _ = RedrawWindow(Some(hwnd), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN);
    }
}

fn enabled(id: i32, next: Mode) -> bool {
    if DICTATING.get() && matches!(next, Mode::Live | Mode::Stopping) && DICTATION_EDIT.get() == Some(id) {
        return true;
    }
    match next {
        // Preflight explains a missing pack and offers the download on click.
        Mode::Idle => true,
        Mode::Download => {
            if VOICE_DOWNLOAD.get() {
                id == VOICE
            } else {
                matches!(id, DOWNLOAD | HOME_DOWNLOAD)
            }
        }
        Mode::Stopping => false,
        Mode::Task if matches!(id, TASK | RUN) => true,
        _ => id == LIVE || id == DICTATE && DICTATING.get() && next == Mode::Live,
    }
}

const RESTORE_HOTKEY:i32=0x45b;
fn mode(hwnd: HWND, next: Mode) {
    MODE.set(next);
    tips::enabled(next == Mode::Idle);
    crate::overlay::controls(hwnd,match next {
        Mode::Live=>1, Mode::Task=>4,
        Mode::Stopping if DICTATING.get()=>5,
        _=>0,
    });
    mark::apply(hwnd);
    tray::sync(hwnd);
    unsafe {
        for &(id, _, _) in CONTROLS {
            let _ = EnableWindow(child(hwnd, id), enabled(id, next));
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
    set(child(hwnd, DICTATE), if DICTATING.get() {next.caption()} else {i18n::tr(i18n::ui(), Key::Dictate)});
    setup::buttons(hwnd);
    set(
        hwnd,
        match next {
            Mode::Live | Mode::Task if BACKUP.get() => bi("WinDive  ·  Stop  ·  Ctrl + Shift + F10", "WinDive  ·  Остановить  ·  Ctrl + Shift + F10"),
            Mode::Live => bi("WinDive  ·  Listening  ·  Ctrl + Shift + Space", "WinDive  ·  Слушаю  ·  Ctrl + Shift + Space"),
            Mode::Task => bi("WinDive  ·  Running  ·  Ctrl + Shift + Space", "WinDive  ·  Выполняю  ·  Ctrl + Shift + Space"),
            _ => "WinDive",
        },
    );
}
fn settings(hwnd: HWND) -> Settings {
    let field = |id| text(child(hwnd, id)).trim().to_owned();
    Settings {
        provider: Provider::Api,
        opencode_model: String::new(),
        light: LIGHT_MODE.get(),
        lang: i18n::preferred(),
        ui_lang: i18n::interface(),
        endpoint: field(ENDPOINT),
        key: field(KEY),
        model: field(MODEL),
        speech: field(SPEECH),
    }
}

fn planner_model(cfg: &Settings) -> &str {
    if cfg.endpoint.trim_end_matches('/') == crate::settings::GOOGLE && cfg.model == crate::settings::DECISION {
        crate::settings::GOOGLE_MODELS[0]
    } else {
        &cfg.model
    }
}

fn fill(hwnd: HWND, cfg: &Settings) {
    CLOUD.set(!modes::offline() && modes::config(cfg).is_ok_and(|c|crate::drive::ai_configured(&c)));
    for (id, value) in [
        (ENDPOINT, cfg.endpoint.as_str()),
        (KEY, cfg.key.as_str()),
        (MODEL, planner_model(cfg)),
        (SPEECH, cfg.speech.as_str()),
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
        .unwrap_or_else(|| bi("Custom server", "Свой сервер").into());
    set(child(hwnd, CHOOSE), &format!("{}    ▾", name));
}
const RESTART_ITEM: usize = 8;

fn can_restart(mode: Mode, pending: bool) -> bool {
    mode == Mode::Idle && pending
}

fn append_restart(menu: HMENU) {
    if MODE.get() != Mode::Idle {
        return;
    }
    if let Some(version) = super::update::pending_version() {
        let title = wide(&if i18n::ui() == Lang::Ru { format!("Готово обновление · {version}") } else { format!("Update ready · {version}") });
        unsafe {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
            let _ = AppendMenuW(menu, MF_GRAYED, 0, PCWSTR(title.as_ptr()));
            let _ = AppendMenuW(menu, MF_STRING, RESTART_ITEM, if i18n::ui() == Lang::Ru { w!("Обновить и перезапустить") } else { w!("Update and restart") });
        }
    }
}

fn restart_update(hwnd: HWND) {
    if can_restart(MODE.get(), super::update::pending_version().is_some()) {
        RESTART_UPDATED.set(true);
        if unsafe { DestroyWindow(hwnd) }.is_err() {
            RESTART_UPDATED.set(false);
            status(hwnd, bi("Could not close WinDive to update.", "Не удалось закрыть WinDive для обновления."), true);
        }
    }
}
// Language preferences are independent of unsaved API fields.
fn languages(hwnd: HWND) {
    let (mut ui, mut lang) = (i18n::interface(), i18n::preferred());
    let Some(id) = popup(hwnd, LANGUAGE, |menu| unsafe {
        for (base, heading, current, choices) in [
            (1, bi("Interface", "Интерфейс"), ui, &i18n::ALL[..2]),
            (10, bi("Tips and replies", "Подсказки и ответы"), lang, &i18n::ALL[..]),
        ] {
            let _ = AppendMenuW(menu, MF_GRAYED, 0, PCWSTR(wide(heading).as_ptr()));
            let options = std::iter::once(None).chain(choices.iter().copied().map(Some));
            for (n, choice) in options.enumerate() {
                let flags = if current == choice { MF_CHECKED } else { MF_STRING };
                let title = choice.map_or(bi("Auto", "Авто"), Lang::name);
                let _ = AppendMenuW(menu, flags, base + n, PCWSTR(wide(title).as_ptr()));
            }
        }
    }) else {
        return status(hwnd, bi("Cannot open language menu.", "Не удалось открыть меню языка."), true);
    };
    match id {
        1 => ui = None,
        2 | 3 => ui = Some(i18n::ALL[(id - 2) as usize]),
        10 => lang = None,
        11..=20 => lang = Some(i18n::ALL[(id - 11) as usize]),
        _ => return status(hwnd, bi("Language unchanged.", "Язык не изменён."), false),
    }
    show_setting_result(hwnd, save_language(hwnd, ui, lang));
}
fn save_language(hwnd: HWND, ui: Option<Lang>, lang: Option<Lang>) -> Result<String, String> {
    crate::settings::save_languages(ui, lang)?;
    i18n::select(ui, lang);
    for &(id, caption, _) in CONTROLS {
        if !is_edit(id) && !(FIRST..=LAST).contains(&id) {
            set(child(hwnd, id), caption_for(id, caption));
        }
    }
    refresh_provider(hwnd);
    // Relabel without replacing the current voice job or moving focus.
    modes::labels(hwnd);
    setup::labels(hwnd);
    refresh_setting_controls(hwnd);
    label_accessible_controls(hwnd);
    edit_cues(hwnd);
    unsafe { let _ = InvalidateRect(Some(hwnd), None, true); }
    crate::settings_cmd::confirm(bi("Language saved.", "Язык сохранён."), crate::settings::audio().spoken)
}

fn updates(hwnd: HWND) {
    if crate::STORE { return setup::store_updates(hwnd); }
    let enabled = super::update::auto_enabled();
    let Some(option) = popup(hwnd, UPDATE, |menu| unsafe {
        let _ = AppendMenuW(menu, MF_STRING, 1, if i18n::ui() == Lang::Ru { w!("Проверить сейчас") } else { w!("Check for updates") });
        let flags = if enabled { MF_STRING | MF_CHECKED } else { MF_STRING };
        let _ = AppendMenuW(menu, flags, 2, if i18n::ui() == Lang::Ru { w!("Автоматически обновлять при выходе") } else { w!("Update automatically on exit") });
        append_restart(menu);
    }) else { return };
    match option {
        id if id == RESTART_ITEM as i32 => restart_update(hwnd),
        1 => start(hwnd, Mode::Update, "::update".into()),
        2 => match super::update::toggle_auto() {
            Ok(true) => status(hwnd, bi("Automatic updates enabled.", "Автообновления включены."), false),
            Ok(false) => status(hwnd, bi("Automatic updates disabled.", "Автообновления выключены."), false),
            Err(e) => status(hwnd, &e, true),
        },
        _ => {}
    }
}
fn choose(hwnd: HWND) {
    let mut choices = super::settings::providers();
    choices.push((bi("Other provider · enter URL…", "Другой провайдер · ввести адрес…").into(), String::new()));
    // The menu only contains provider labels, never credential values.
    let Some(index) = popup(hwnd, CHOOSE, |menu| unsafe {
        for (i, (name, url)) in choices.iter().enumerate() {
            let flags = if text(child(hwnd, ENDPOINT)) == *url { MF_CHECKED } else { MF_STRING };
            let name = if url == crate::settings::GOOGLE {
                name.replacen("Google Gemini", bi("Google Gemini + Decision 2 · direct", "Google Gemini + Decision 2 · напрямую"), 1)
            } else { name.clone() };
            let name = if url.is_empty() { name } else {
                let saved = super::settings::for_endpoint(url);
                format!("{name}   ·   {}", modes::service(url, !saved.key.is_empty()))
            };
            let _ = AppendMenuW(menu, flags, i + 1, PCWSTR(wide(&name.replace('&', "&&")).as_ptr()));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let name = bi("Claude (Anthropic) · via OpenRouter", "Claude (Anthropic) · через OpenRouter");
        let _ = AppendMenuW(menu, MF_STRING, choices.len() + 1, PCWSTR(wide(name).as_ptr()));
    }) else { return };
    let Some(index) = index.checked_sub(1).and_then(|n| usize::try_from(n).ok()) else { return };
    if let Some((_, url)) = choices.get(index) {
        select_provider(hwnd, url);
    } else if index == choices.len() {
        select_model_shortcut(hwnd, crate::settings::OPENROUTER, "anthropic/claude-sonnet-4.5");
    }
}
fn select_model_shortcut(hwnd: HWND, url: &str, model: &str) {
    select_provider(hwnd, url);
    set(child(hwnd, MODEL), model);
    status(hwnd, bi("Model selected. Save to apply.", "Модель выбрана. Нажмите «Сохранить», чтобы применить."), false);
}
fn select_provider(hwnd: HWND, url: &str) {
    let mut next = super::settings::for_endpoint(url);
    next.speech = text(child(hwnd, SPEECH));
    fill(hwnd, &next);
    modes::labels(hwnd);
    if url.is_empty() {
        unsafe {
            let _ = SetFocus(Some(child(hwnd, ENDPOINT)));
        }
    }
    status(
        hwnd,
        if !next.key.is_empty() {
            bi("Key loaded. Test the model and save your choice.", "Ключ загружен. Проверьте модель и сохраните выбор.")
        } else {
            bi("Paste your API key and select Browse models. For a custom server, enter its URL.", "Вставьте ключ провайдера и нажмите «Найти и выбрать». Для своего сервера укажите адрес.")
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
    if inline_answer(&value) {
        // Win32 multiline EDIT expects CRLF. Preserve paragraphs and indentation.
        return value.replace("\r\n", "\n").replace('\r', "\n").replace('\n', "\r\n");
    }
    value.split_whitespace().collect::<Vec<_>>().join(" ")
}
fn quit(hwnd: HWND) {
    cancel_dictation_restart();
    NEXT_VOICE.store(0, Ordering::SeqCst);
    // Let the worker close WinHTTP handles and remove both temporary archives.
    // WM_DESTROY cannot wait synchronously for a slow network response.
    if JOB.with_borrow(|job| job.as_ref().is_some_and(|j| j.downloading)) {
        EXIT_AFTER_CLEANUP.set(true);
        stop(hwnd);
        status(hwnd, bi("Removing temporary files before quitting…", "Удаляю временные файлы перед выходом…"), false);
    } else {
        unsafe {
            let _ = DestroyWindow(hwnd);
        }
    }
}

fn stop(hwnd: HWND) {
    cancel_dictation_restart();
    NEXT_VOICE.store(0, Ordering::SeqCst);
    DEFER_SETTINGS.set(None);
    if MODE.get() == Mode::Idle {
        return;
    }
    crate::platform::win::monitor::interrupt_typing();
    JOB.with_borrow(|job| {
        if let Some(job) = job {
            job.stop.store(true, Ordering::Release)
        }
    });
    JOB.with_borrow_mut(|j| if let Some(j) = j {
        j.progress = std::time::Instant::now();
        j.warned = false;
    });
    mode(hwnd, Mode::Stopping);
    status(hwnd, bi("Stopping session…", "Останавливаю сеанс…"), false);
}
fn finish(hwnd: HWND, result: Result<(), String>, completion: Option<super::DictationCompletion>) {
    let deferred = DEFER_SETTINGS.take();
    let Some(job) = JOB.take() else { return };
    let previous = MODE.get();
    let was_dictating = DICTATING.get();
    let next_voice = NEXT_VOICE.swap(0, Ordering::SeqCst);
    let restart = take_dictation_restart(previous, was_dictating, result.is_ok(), completion,
        EXIT_AFTER_CLEANUP.get(), next_voice);
    let completed = result.is_ok() && previous != Mode::Stopping && !job.stop.load(Ordering::Acquire);
    // The dictation worker records verified, copied, unconfirmed, etc.
    // A normal second Ctrl+Win is also Mode::Stopping. Keep its actual result.
    if !DICTATING.get() || result.is_err() {
        crate::diagnostic::step(ACTION.get(), if result.is_err() { "failed" }
            else if previous == Mode::Stopping { "stopped" } else { "finished" });
    }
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
    DICTATING.set(false);
    DICTATION_EDIT.set(None);
    OFFLINE.set(false);
    modes::update_label(hwnd);
    mode(hwnd, Mode::Idle);
    if restart {
        start_dictation(hwnd);
        return;
    }
    if next_voice != 0 && previous == Mode::Live && result.is_ok() {
        command(hwnd, next_voice);
        return;
    }
    if job.downloading {
        if result.is_ok() && !VOICE_DOWNLOAD.get() {
            let cfg = load();
            set(child(hwnd, SPEECH), &cfg.speech);
        }
        setup::labels(hwnd);
    }
    if job.downloading && result.is_ok() {
        status(
            hwnd,
            if VOICE_DOWNLOAD.get() {
                bi("GigaEdge TTS is ready for Russian speech.", "GigaEdge TTS готова. Для озвучки скажите «Компьютер, включи озвучку».")
            } else if setup::editing() {
                bi("GigaAM is ready. Save your connection settings.", "GigaAM готова. Сохраните настройки подключения.")
            } else {
                bi("Speech recognition is ready. Select Voice control.", "Модель распознавания готова. Нажмите «Управлять голосом».")
            },
            false,
        );
    }
    if result.is_ok() {
        let report = STATUS
            .with_borrow(|s| s.0.starts_with("WAV · 5/5 · ").then(|| s.0.clone()));
        if let Some(report) = report {
            set(hwnd, &format!("WinDive · {}", displayed(&report)));
        }
        if previous == Mode::Probe {
            status(hwnd, bi("Model checked.", "Модель проверена."), false);
        }
    }
    if previous == Mode::Stopping && !was_dictating && result.is_ok()
        && !(job.downloading && result.is_ok())
        && !STATUS.with_borrow(|s| s.0.starts_with(super::STOPPED))
    {
        status(
            hwnd,
            if job.downloading {
                if VOICE_DOWNLOAD.get() {
                    bi("GigaEdge TTS download canceled.", "Загрузка GigaEdge TTS отменена.")
                } else {
                    bi("GigaAM installation canceled.", "Установка GigaAM отменена.")
                }
            } else {
                bi("Session stopped.", "Сеанс остановлен.")
            },
            false,
        );
    } else if let Err(error) = result {
        let denied = previous == Mode::Live && error.contains("0x80070005");
        if denied {
            let hint = bi(
                "Allow microphone access from For pros → Sound & keys.",
                "Разрешите доступ к микрофону через «Для профи» → «Звук и клавиши».",
            );
            status(hwnd, hint, true);
            crate::overlay::answer(crate::scene::window(), hint, None);
        } else {
            status(hwnd, &scrub(&error, &job.key), true);
        }
        if !denied && (job.hotkey || previous == Mode::Download) {
            if previous == Mode::Download { tray::show(hwnd); }
            // Do not put provider messages, user commands or screen content in a popup.
            let label = match error_code(&error) {
                "API_KEY" | "HTTP_401" | "HTTP_403" => i18n::hint(Key::BadKey),
                "MICROPHONE" => i18n::hint(Key::NoMic),
                "HTTP_429" => i18n::hint(Key::Quota),
                _ => bi("See WinDive for details.", "Подробности в окне WinDive."),
            };
            crate::overlay::answer(crate::scene::window(), label, None);
        }
    } else if STATUS.with_borrow(|s| s.0 == bi("Starting…", "Запускаю…") || s.0 == bi("Connecting…", "Подключаюсь…")) {
        status(hwnd, i18n::tr(i18n::ui(), Key::Done), false);
    }
    if completed && next_voice == 0 && let Some(id) = deferred {
        launch_setting(hwnd, id);
    }
}

fn receive(hwnd: HWND) {
    crate::drive::steer::expire_browser(false);
    // Only the UI thread consumes the receiver. Release its borrow before any
    // window calls, which may synchronously deliver additional notifications.
    let mut models = None;
    let mut slow = false;
    let mut messages = PendingMessages::default();
    let mut ready = false;
    let mut done = None;
    JOB.with_borrow_mut(|slot| {
        if let Some(job) = slot {
            for _ in 0..100 {
                match job.rx.try_recv() {
                    Ok(Event::Models(ids)) => job.models = Some(ids),
                    Ok(Event::Status(value)) => {
                        if matches!(
                            value.as_str(),
                            super::READY_DICTATE | super::READY_AI | super::READY_LOCAL | super::READY_LIVE
                        ) {
                            ready = true;
                        }
                        // A quiet, connected session is healthy. Only watch its startup.
                        if ready {
                            job.listening = true;
                            if MODE.get()==Mode::Live {
                                crate::overlay::controls(hwnd, if job.conversation {8}
                                    else if DICTATING.get() {2} else {3});
                            }
                        }
                        if value.starts_with("Пауза ·") {
                            if MODE.get()==Mode::Live {crate::overlay::controls(hwnd,6);}
                            ready = false;
                        }
                        job.progress = std::time::Instant::now();
                        job.warned = false;
                        if MODE.get() != Mode::Probe { messages.push(&value, &job.key); }
                    }
                    Ok(Event::Finished(r, completion)) => {
                        models = job.models.take();
                        done = Some((r, completion));
                        break;
                    }
                    Err(mpsc::TryRecvError::Disconnected) => {
                        done = Some((Err(bi("Worker exited unexpectedly. Try again.", "Рабочий поток прерван. Повторите действие.").into()), None));
                        break;
                    }
                    Err(mpsc::TryRecvError::Empty) => break,
                }
            }
            if done.is_none() && (MODE.get() != Mode::Live || !job.listening)
                && !job.warned && job.progress.elapsed().as_secs() >= 10
            {
                job.warned = true;
                slow = true;
            }
        }
    });
    if slow {
        let hint = if MODE.get() == Mode::Stopping {
            bi("Still stopping. Waiting for resources to close.", "Останавливаю. Жду освобождения ресурсов.")
        } else {
            bi("Still waiting for a response. Press Esc in WinDive to cancel.", "Жду ответа. Для отмены нажмите Esc в окне WinDive.")
        };
        crate::diagnostic::step(ACTION.get(), "waiting");
        status(hwnd, hint, false);
        if MODE.get() == Mode::Task {
            crate::overlay::show(crate::scene::window(), i18n::hint(Key::Analyzing), None);
        }
    }
    if let Some(answer) = messages.answer {
        status(hwnd, &answer, false);
    }
    if let Some(value) = messages.status {
        if value == super::LOADING {
            status(hwnd, loading_hint(), false);
        } else {
            status(hwnd, &value, false)
        }
    }
    if let Some((result, completion)) = done {
        let show = result.is_ok() && MODE.get() == Mode::Catalog && !EXIT_AFTER_CLEANUP.get();
        finish(hwnd, result, completion);
        if show && let Some(ids) = models {
            catalog::show(hwnd, ids);
        }
    } else if ready && MODE.get() == Mode::Live {
        crate::overlay::show(crate::scene::window(), i18n::hint(Key::Listening), None);
        tray::ready(hwnd);
        let prompt = if DICTATING.get() {
            hotkey::hint()
        } else if JOB.with_borrow(|j| j.as_ref().is_some_and(|job| job.conversation)) {
            bi("Live · say «Стоп живой» to finish.", "Живой разговор · для завершения скажите «Стоп живой».").to_owned()
        } else {
            bi("Voice control · say «Стоп управление» to finish.", "Управление · для завершения скажите «Стоп управление».").to_owned()
        };
        crate::overlay::answer(crate::scene::window(), &prompt, None);
    }
}

fn loading_hint() -> &'static str {
    if tray::available() {
        bi("Loading speech. The window will hide when you can speak.", "Загружаю речь. Окно скроется, когда можно будет говорить.")
    } else {
        bi("Loading speech. The window will minimize when you can speak.", "Загружаю речь. Окно свернётся, когда можно будет говорить.")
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
        status(hwnd, bi("Finish the current action first.", "Сначала завершите текущее действие."), true);
        return;
    }
    if task == "::dictate" && own_protected_edit(hwnd) {
        let label = bi("Dictation is unavailable in the API key field.", "Поле ключа API защищено от диктовки.");
        status(hwnd, label, true);
        crate::overlay::answer(hwnd.0 as isize, label, None);
        return;
    }
    clear_answer(hwnd);
    let mut cfg = settings(hwnd);
    crate::diagnostic::reset();
    let use_route=next.controls_desktop() && !matches!(task.as_str(),"::conversation"|"::dictate");
    if use_route {
        cfg=match modes::config(&cfg) {
            Ok(v)=>v,
            Err(e)=>{status(hwnd,&e,true);return;}
        };
    }
    let local_only=local_only || use_route && (modes::offline() || next==Mode::Live && !crate::drive::ai_configured(&cfg));
    if task == "::fast-live" && local_only {
        let hint = bi("Add a model API key to start Fast Live.", "Для быстрого разговора нужен ключ модели в настройках.");
        status(hwnd,hint,true);
        crate::overlay::answer(crate::scene::window(),hint,None);
        return;
    }
    if local_only {
        cfg.provider = Provider::Api;
        cfg.key.clear();
        cfg.endpoint.clear();
    }
    if next == Mode::Download && task != "::voice" {
        cfg.speech = setup::giga_path().unwrap_or_default().to_string_lossy().into_owned();
    }
    let desktop = next.controls_desktop();
    if next == Mode::Probe
        && cfg.provider == Provider::Api
        && (cfg.endpoint.is_empty()
            || cfg.model.is_empty()
            || cfg.key.is_empty() && !cfg.endpoint.starts_with("http://"))
    {
        page(hwnd, true);
        let why = if cfg.endpoint.is_empty() {
            bi("Enter the API address.", "Укажите адрес API.")
        } else if cfg.key.is_empty() && !cfg.endpoint.starts_with("http://") {
            bi("No API key. Enter it in Settings → API key.", "Нет ключа API. Введите его в настройках.")
        } else {
            bi("Choose a model or enter its ID.", "Выберите модель или введите её ID.")
        };
        status(hwnd, why, true);
        return;
    }
    if next == Mode::Live && task != "::conversation" && !is_pack(std::path::Path::new(&cfg.speech)) {
        status(
            hwnd,
            bi("GigaAM v4 missing. Select Download or choose the speech folder.", "Нет пакета GigaAM v4. Нажмите «Скачать» у распознавания речи или выберите папку в установке."),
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
                    bi("Shortcut in use. Check the new stop shortcut and try again.", "Сочетание занято. Проверьте новую клавишу остановки и повторите запуск."),
                    true,
                );
            } else {
                status(
                    hwnd,
                    bi("Ctrl + Shift + Space and Ctrl + Shift + F10 are in use. Free one shortcut.", "Ctrl + Shift + Space и Ctrl + Shift + F10 заняты. Освободите одно сочетание."),
                    true,
                );
            }
            return;
        }
        if SetTimer(Some(hwnd), 1, 60, None) == 0 {
            if desktop {
                let _ = UnregisterHotKey(Some(hwnd), HOTKEY);
            }
            status(hwnd, bi("Could not start the session timer.", "Не удалось запустить таймер сеанса."), true);
            return;
        }
    }
    let stop = Arc::new(AtomicBool::new(false));
    let (tx, rx) = mpsc::channel();
    JOB.replace(Some(Job {
        conversation: matches!(task.as_str(), "::conversation" | "::fast-live"),
        models: None,
        progress: std::time::Instant::now(),
        warned: false,
        listening: false,
        stop: stop.clone(),
        rx,
        key: cfg.key.clone(),
        hotkey: desktop,
        downloading: next == Mode::Download,
    }));
    VOICE_DOWNLOAD.set(next == Mode::Download && task == "::voice");
    DICTATING.set(task == "::dictate");
    DICTATION_EDIT.set(if DICTATING.get() { own_dictation_edit(hwnd) } else { None });
    OFFLINE.set(local_only);
    mode(hwnd, next);
    crate::diagnostic::step(ACTION.get(), "starting");
    status(
        hwnd,
        if next == Mode::Catalog {
            bi("Requesting models from the provider…", "Запрашиваю список моделей у провайдера…")
        } else if matches!(next, Mode::Probe) || task == "::conversation" {
            bi("Connecting…", "Подключаюсь…")
        } else {
            bi("Starting…", "Запускаю…")
        },
        false,
    );
    if next == Mode::Live && task == "::conversation" {
        unsafe {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        }
    } else if next == Mode::Live {
        status(hwnd, if local_only && task.is_empty() {
            bi("Loading speech. Local only. Set up AI in Settings.", "Загружаю речь. Только локальные команды. ИИ можно подключить в настройках.")
        } else { loading_hint() }, false);
        tray::wait_for_audio(hwnd, DICTATION_EDIT.get().is_none());
    } else if next == Mode::Task && !crate::drive::own_command(&task) {
        // Minimize before handing off to the worker. No SetForegroundWindow
        // or automatic restore on a successful action: keep the target focused.
        unsafe {
            let _ = ShowWindow(hwnd, SW_MINIMIZE);
        }
    }
    let stage = ACTION.get();
    if next.controls_desktop() {
        let hint = if DICTATING.get() {
            bi("Starting microphone…", "Подключаю микрофон…")
        } else { "" };
        crate::overlay::show(crate::scene::window(), hint, None);
    }
    if thread::Builder::new()
        .name("WinDive".into())
        .spawn(move || {
            crate::diagnostic::step(stage, if matches!(next, Mode::Probe | Mode::Catalog) || task == "::conversation" {
                "connecting"
            } else { "executing" });
            let mut emit = |value: String| {
                if matches!(value.as_str(), super::READY_LOCAL | super::READY_AI | super::READY_DICTATE | super::READY_LIVE) {
                    crate::diagnostic::step(stage, "listening");
                }
                let _ = tx.send(Event::Status(value));
            };
            let mut completion = None;
            let result = if next == Mode::Catalog {
                let models = super::brain::list_models(&cfg.endpoint, &cfg.key, &stop);
                models.map(|ids| {
                    let _ = tx.send(Event::Models(ids));
                })
            } else if next == Mode::Download && task == "::voice" {
                super::speech_setup::voice(&stop, &mut emit)
            } else if next == Mode::Download {
                super::speech_setup::prepare(std::path::Path::new(&cfg.speech), &stop, &mut emit)
            } else {
                super::work_with_completion(cfg, task, stop, local_only, &mut completion, &mut emit)
            };
            let _ = tx.send(Event::Finished(result, completion));
        })
        .is_err()
    {
        finish(hwnd, Err(bi("Could not start the session.", "Не удалось запустить сеанс.").into()), None);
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
}

fn select_pack(hwnd: HWND, path: &std::path::Path) {
    if !is_pack(path) {
        status(
            hwnd,
            bi("Choose a GigaAM v4 folder with the model and ONNX Runtime.", "Выберите папку GigaAM v4 с файлами модели и библиотекой ONNX Runtime."),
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
        setup::labels(hwnd);
        status(hwnd, bi("Speech folder selected. You can now use voice control.", "Папка речи выбрана. Теперь можно перейти к командам."), false);
        return;
    }
    set(child(hwnd, SPEECH), &path.to_string_lossy());
    let name="GigaAM v4";
    status(hwnd, &if i18n::ui() == Lang::Ru { format!("Выбран {name}. Нажмите «Сохранить».") } else { format!("{name} selected. Click Save.") }, false);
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
            title: if i18n::ui() == Lang::Ru { w!("Выберите папку GigaAM v4 с manifest.json и каталогами network и runtime") } else { w!("Select the GigaAM v4 folder with manifest.json, network and runtime") }.as_ptr(),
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
            status(hwnd, bi("Could not open folder.", "Не удаётся открыть папку."), true);
        }
    }
}

fn begin_dictation_drain() { DICTATION_DRAINING.set(Some(false)); }

fn cancel_dictation_restart() { DICTATION_DRAINING.set(None); }

fn take_dictation_restart(previous: Mode, dictating: bool, ok: bool,
    completion: Option<super::DictationCompletion>, exit: bool, next: i32) -> bool {
    let pending = DICTATION_DRAINING.take() == Some(true);
    pending && dictating && previous == Mode::Stopping && ok
        && completion == Some(super::DictationCompletion::Clean) && !exit && next == 0
}

fn dictation_action(stop_other: bool) -> hotkey::Toggle {
    use hotkey::Toggle;
    match MODE.get() {
        Mode::Idle => Toggle::Start,
        Mode::Live if DICTATING.get() => Toggle::Finish,
        Mode::Live if stop_other => Toggle::StopOther,
        Mode::Stopping if DICTATING.get() && DICTATION_DRAINING.get().is_some() => {
            let pending = !DICTATION_DRAINING.get().unwrap_or(false);
            DICTATION_DRAINING.set(Some(pending));
            Toggle::Pending(pending)
        }
        _ => Toggle::Busy,
    }
}

fn start_dictation(hwnd: HWND) {
    ACTION.set("dictate");
    // start_session checks the protected field again, including on restart.
    start_session(hwnd, Mode::Live, "::dictate".into(), true);
    if MODE.get() == Mode::Idle { tray::show(hwnd); }
}

fn toggle_voice(hwnd: HWND) { dictation_toggle(hwnd, true); }

#[cfg(test)]
mod dictation_state_tests {
    use super::*;
    use hotkey::Toggle;

    #[test]
    fn production_toggle_and_drain_gate_queue_only_one_safe_restart() {
        use super::super::DictationCompletion::{Clean, Incomplete};
        cancel_dictation_restart();
        MODE.set(Mode::Idle);
        DICTATING.set(false);
        assert_eq!(dictation_action(true), Toggle::Start);
        MODE.set(Mode::Live);
        DICTATING.set(true);
        assert_eq!(dictation_action(false), Toggle::Finish);
        begin_dictation_drain();
        MODE.set(Mode::Stopping);
        assert_eq!(dictation_action(true), Toggle::Pending(true));
        assert_eq!(dictation_action(false), Toggle::Pending(false));
        assert_eq!(dictation_action(true), Toggle::Pending(true));
        assert!(take_dictation_restart(Mode::Stopping, true, true, Some(Clean), false, 0));
        assert!(!take_dictation_restart(Mode::Stopping, true, true, Some(Clean), false, 0));
        assert_eq!(dictation_action(true), Toggle::Busy);
        begin_dictation_drain();
        assert_eq!(dictation_action(true), Toggle::Pending(true));
        cancel_dictation_restart(); // shared by explicit stop and exit
        assert_eq!(dictation_action(true), Toggle::Busy);
        assert!(!take_dictation_restart(Mode::Stopping, true, true, Some(Clean), false, 0));

        for (previous, dictating, ok, completion, exit, next) in [
            (Mode::Stopping, true, false, Some(Clean), false, 0),
            (Mode::Stopping, true, true, Some(Incomplete), false, 0),
            (Mode::Stopping, true, true, None, false, 0),
            (Mode::Stopping, true, true, Some(Clean), true, 0),
            (Mode::Stopping, true, true, Some(Clean), false, LIVE),
            (Mode::Live, true, true, Some(Clean), false, 0),
            (Mode::Stopping, false, true, Some(Clean), false, 0),
        ] {
            begin_dictation_drain();
            assert_eq!(dictation_action(true), Toggle::Pending(true));
            assert!(!take_dictation_restart(previous, dictating, ok, completion, exit, next));
            assert!(!take_dictation_restart(Mode::Stopping, true, true, Some(Clean), false, 0));
        }
        MODE.set(Mode::Live);
        DICTATING.set(false);
        assert_eq!(dictation_action(true), Toggle::StopOther);
        assert_eq!(dictation_action(false), Toggle::Busy);
        MODE.set(Mode::Idle);
    }

    #[test]
    fn terminal_machine_code_drives_finished_event_not_status_text() {
        use super::super::{dictation_result, DictationCompletion};
        for (args, expected) in [
            ((true, false, false, 1, 1), DictationCompletion::Clean),
            ((true, true, false, 0, 0), DictationCompletion::Clean),
            ((true, false, false, 0, 0), DictationCompletion::Clean),
            ((false, false, false, 0, 0), DictationCompletion::Incomplete),
            ((true, false, true, 1, 1), DictationCompletion::Incomplete),
            ((true, false, false, 1, 0), DictationCompletion::Incomplete),
        ] {
            let (code, _) = dictation_result(args.0, args.1, args.2, args.3, args.4);
            let (tx, rx) = mpsc::channel();
            tx.send(Event::Status("arbitrary translated or later status".into())).unwrap();
            tx.send(Event::Finished(Ok(()), DictationCompletion::from_code(code, true))).unwrap();
            assert!(matches!(rx.recv().unwrap(), Event::Status(_)));
            let Event::Finished(result, completion) = rx.recv().unwrap() else { panic!("missing completion") };
            begin_dictation_drain();
            MODE.set(Mode::Stopping);
            DICTATING.set(true);
            assert_eq!(dictation_action(true), Toggle::Pending(true));
            assert_eq!(take_dictation_restart(Mode::Stopping, true, result.is_ok(), completion, false, 0),
                expected == DictationCompletion::Clean);
        }
        assert_eq!(DictationCompletion::from_code("stopped", true), Some(DictationCompletion::Clean));
        assert_eq!(DictationCompletion::from_code("unknown", true), Some(DictationCompletion::Incomplete));
        assert_eq!(DictationCompletion::from_code("stopped", false), None); // canceled during spoken finish
        DICTATING.set(false);
        MODE.set(Mode::Idle);
    }
}

fn own_dictation_edit(hwnd: HWND) -> Option<i32> {
    use windows::Win32::UI::Input::KeyboardAndMouse::GetFocus;
    unsafe {
        if GetForegroundWindow() != hwnd { return None; }
        let focus = GetFocus();
        let id = GetDlgCtrlID(focus);
        (matches!(id, TASK | MODEL | SEARCH | ENDPOINT) && focus == child(hwnd, id)).then_some(id)
    }
}

fn own_protected_edit(hwnd: HWND) -> bool {
    unsafe {
        GetForegroundWindow() == hwnd
            && [KEY, CONNECT_KEY].into_iter().any(|id| windows::Win32::UI::Input::KeyboardAndMouse::GetFocus() == child(hwnd, id))
    }
}

fn toggle_dictation(hwnd: HWND) { dictation_toggle(hwnd, false); }

fn dictation_toggle(hwnd: HWND, stop_other: bool) {
    if EXIT_AFTER_CLEANUP.get() { return; }
    tour::close(hwnd);
    match dictation_action(stop_other) {
        hotkey::Toggle::Start => start_dictation(hwnd),
        hotkey::Toggle::Finish => {
            if crate::voice::finish_dictation() {
                begin_dictation_drain();
                mode(hwnd, Mode::Stopping);
                status(hwnd, bi("Finishing dictation…", "Завершаю диктовку…"), false);
            } else {
                let starting = JOB.with_borrow(|j| j.as_ref().is_some_and(|job| !job.listening));
                // No registered PCM cutoff yet (or during reconnect): cancel safely.
                stop(hwnd);
                if starting {
                    crate::diagnostic::step("dictate", "not_ready");
                    crate::overlay::answer(crate::scene::window(), super::dictation_result(false, false, false, 0, 0).1, None);
                }
            }
        }
        hotkey::Toggle::StopOther => stop(hwnd),
        hotkey::Toggle::Pending(_) => {},
        hotkey::Toggle::Busy => crate::overlay::answer(crate::scene::window(),
            bi("Finish the current session first.", "Сначала завершите текущий сеанс."), None),
    }
}

fn command(hwnd: HWND, id: i32) {
    if MODE.get() == Mode::Idle && (tour::active() || id == tour::START && visible(id,PREFS.get())) {
        return tour::action(hwnd,id);
    }
    if id == DICTATE && !catalog::open() {
        toggle_dictation(hwnd);
        return;
    }
    if MODE.get() != Mode::Idle {
        if id == LIVE || matches!(id, DOWNLOAD | HOME_DOWNLOAD | VOICE) && MODE.get() == Mode::Download {
            stop(hwnd)
        }
        return;
    }
    let action = match id {
        RUN => "task", LIVE => "voice", DICTATE => "dictate",
        CONVERSE => "live_ws", SAVE => "save", PROBE => "probe",
        LANGUAGE => "language", TAB => "settings", THEME_BTN => "theme",
        ROUTES => "routes", UPDATE => "update", HOME_DOWNLOAD | DOWNLOAD | VOICE => "download",
        MODELS => "models", _ => "control",
    };
    ACTION.set(action);
    crate::diagnostic::step(action, "clicked");
    if matches!(id, RUN | LIVE | DICTATE | CONVERSE | PROBE | SAVE | LANGUAGE | ROUTES) {
        clear_answer(hwnd);
        status(hwnd, bi("Starting…", "Запускаю…"), false);
    }
    if catalog::open() && id != THEME_BTN {
        return catalog::action(hwnd, id);
    }
    match id {
        HOME_MODE | UPDATE | INSTALL if crate::STORE => setup::store_updates(hwnd),
        HOME_MODE | UPDATE if super::update::pending_version().is_some() => restart_update(hwnd),
        HOME_MODE | UPDATE => start(hwnd, Mode::Update, "::update".into()),
        PREF_MODE => hotkey::choose(hwnd),
        OFFLINE_TOGGLE => modes::toggle_offline(hwnd),
        GUIDE_BTN | CONNECT_GUIDE => setup::guide(hwnd),
        SETUP_BTN => {
            if SETUP.get() {
                setup::home(hwnd)
            } else {
                setup::open(hwnd)
            }
        }
        OPEN_HOME => setup::home(hwnd),
        LANGUAGE => languages(hwnd),
        INSTALL => setup::install(hwnd),
        VOICE | DOWNLOAD | HOME_DOWNLOAD => setup::model_action(hwnd, id),
        MODELS | PROBE if modes::offline() => {
            status(hwnd, bi("Enable AI before contacting a provider.", "Разрешите ИИ перед подключением к провайдеру."), true);
        }
        MODELS => start(hwnd, Mode::Catalog, String::new()),
        SPEECH_DIR => pick(hwnd),
        TRAY_SETTINGS => setup::taskbar(hwnd),
        QUIT => quit(hwnd),
        THEME_BTN => apply_ui_setting(hwnd, crate::settings_cmd::Action::Theme(None)),
        CHOOSE => choose(hwnd),
        CONNECT_PROVIDER => connect::choose(hwnd),
        CONNECT_LINK => connect::link(hwnd),
        CONNECT_SAVE => connect::save(hwnd),
        DIAGNOSTICS => setup::diagnostics(hwnd),
        RESET_MEMORY => {
            let question = bi("Reset saved memory? This cannot be undone.", "Сбросить сохранённую память? Это действие нельзя отменить.");
            if unsafe { MessageBoxW(Some(hwnd), PCWSTR(wide(question).as_ptr()), w!("WinDive"), MB_YESNO | MB_ICONQUESTION) } == IDYES {
                apply_ui_setting(hwnd, Setting::ResetMemory);
            }
        }
        GO_TAB | GOOGLE_TAB | OPENAI_TAB | ROUTER_TAB => modes::select(hwnd, id),
        QUIET => apply_ui_setting(hwnd, crate::settings_cmd::Action::Quiet(!crate::settings::quiet())),
        TTS_VOICE => voice_menu(hwnd),
        TTS_PREVIEW => apply_ui_setting(hwnd, crate::settings_cmd::Action::Preview),
        ROUTES => modes::conversation(hwnd),
        CONVERSE => {
            if modes::offline() {
                page(hwnd, true);
                status(hwnd,bi("Enable AI for live conversation.", "Включите ИИ для живого разговора."),true);
                return;
            }
            let cfg = settings(hwnd);
            if modes::fast_live(&cfg) {
                ACTION.set("live_fast");
                start_session(hwnd, Mode::Live, "::fast-live".into(), false);
            } else if let Err(e) = crate::settings::routes::Routes::load(&cfg).and_then(|r| r.live.resolved(&cfg)) {
                page(hwnd, true);
                let why = scrub(&e, &cfg.key);
                status(hwnd, &format!("{} · {why}", bi("Settings → Live conversation", "Настройки → Разговор")), true);
            } else {
                start(hwnd, Mode::Live, "::conversation".into());
            }
        }
        LIVE => {
            start_session(hwnd, Mode::Live, String::new(), false);
        }
        RUN => {
            let task = text(child(hwnd, TASK)).trim().to_owned();
            if task.is_empty() || task.starts_with("::") {
                status(hwnd, bi("Enter a command.", "Введите текст команды."), true);
            } else {
                let private = crate::drive::private_text(&task);
                if private {
                    set(child(hwnd, TASK), "");
                    unsafe { let _ = SendMessageW(child(hwnd, TASK), 0x00cd, None, None); }
                }
                if let Some(action) = settings_cmd::parse(&task) {
                    if private || crate::drive::sensitive(&task) {
                        return status(hwnd, bi("Protected input was blocked.", "Секретные данные заблокированы."), true);
                    }
                    return apply_ui_setting(hwnd, action);
                }
                if MODE.get()==Mode::Task {
                    if crate::drive::steer::submit(&task) {
                        status(hwnd,bi("Changing goal…","Меняю цель…"),false);
                        unsafe{let _=ShowWindow(hwnd,SW_MINIMIZE);}
                    }else{
                        status(hwnd,bi("Correction not accepted","Поправка не принята"),true);
                    }
                }else { start(hwnd, Mode::Task, task); }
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
                    bi("Choose one AI connection. Provider keys are stored separately.", "Выберите один способ подключения ИИ. Ключи разных сервисов хранятся отдельно.")
                } else {
                    i18n::tr(i18n::ui(), Key::Ready)
                },
                false,
            );
        }
        SAVE => {
            show_setting_result(hwnd, save_ui_settings(hwnd));
        }
        PROBE => start(hwnd, Mode::Probe, "::probe".into()),
        SPEECH_FOLDER | VOICE_FOLDER => setup::model_folder(hwnd, id),
        _ => {}
    }
}

extern "system" fn wndproc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: Win32 invokes this procedure for our own registered window.
    unsafe {
        if matches!(msg, WM_CLOSE | WM_DESTROY) {
            clear_answer(hwnd);
        }
        if msg == WM_CLOSE || msg == WM_SIZE && wp.0 == SIZE_MINIMIZED as usize {
            tour::stop_audio();
        }
        if tray::handle(hwnd, msg, wp, lp) {
            return LRESULT(0);
        }
        match msg {
            tour::UNAVAILABLE => tour::failed(hwnd,wp.0),
            REMOVE_IDLE if MODE.get() == Mode::Idle && !PREFS.get() && !setup::editing() && text(child(hwnd, TASK)).trim().is_empty() => quit(hwnd),
            WM_PAINT => paint(hwnd),
            WM_NOTIFY => tips::notify(lp),
            WM_CONTEXTMENU if wp.0 == child(hwnd, UPDATE).0 as usize && MODE.get() == Mode::Idle => updates(hwnd),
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
                if id==TASK && code==EN_SETFOCUS && MODE.get()==Mode::Task {
                    crate::drive::steer::editing();
                    status(hwnd,bi("Enter a new goal","Введите новую цель"),false);
                } else if id == SEARCH && code == EN_CHANGE && catalog::open() {
                    catalog::filter(hwnd);
                } else if id == ENDPOINT && code == EN_CHANGE {
                    clear_key(hwnd);
                    set(child(hwnd, MODEL), "");
                    set(child(hwnd, CHOOSE), bi("Custom server    ▾", "Свой сервер    ▾"));
                } else if code == BN_CLICKED {
                    command(hwnd, id);
                }
            }
            SETTING_REQUEST => receive_setting(hwnd),
            crate::overlay::END_SESSION if MODE.get()==Mode::Live && DICTATING.get()=>toggle_dictation(hwnd),
            crate::overlay::END_SESSION if MODE.get()==Mode::Live || MODE.get()==Mode::Task=>stop(hwnd),
            // X cancels pending speech without quitting the tray or activating a dialog.
            crate::overlay::POWER if matches!(MODE.get(),Mode::Live|Mode::Task|Mode::Stopping)=>stop(hwnd),
            WM_HOTKEY if wp.0==RESTORE_HOTKEY as usize => tray::show(hwnd),
            hotkey::MASK if hotkey::accepts(wp.0) => hotkey::mask_win(lp.0),
            hotkey::TOGGLE if hotkey::accepts(wp.0) => toggle_voice(hwnd),
            WM_HOTKEY if wp.0 == hotkey::ALT_ID as usize && hotkey::accepts_alt() => toggle_voice(hwnd),
            WM_HOTKEY if wp.0 == HOTKEY as usize => stop(hwnd),
            WM_TIMER if wp.0 == 1 => receive(hwnd),
            WM_TIMER if wp.0 == 2 && matches!(MODE.get(), Mode::Idle | Mode::Live) => {
                super::update::background();
                setup::model_tick(hwnd);
                modes::update_label(hwnd);
            }
            WM_DPICHANGED => {
                if lp.0 != 0 {
                    relayout(hwnd, (wp.0 & 0xffff) as i32, *(lp.0 as *const RECT));
                }
                mark::reload(hwnd);
                tray::sync(hwnd);
                let _ = InvalidateRect(Some(hwnd), None, false);
            }
            WM_DESTROY => {
                cancel_dictation_restart();
                NEXT_VOICE.store(0, Ordering::SeqCst);
                DEFER_SETTINGS.set(None);
                SETTINGS_OWNER.store(0, std::sync::atomic::Ordering::Release);
                tour::stop_audio();
                crate::drive::steer::expire_browser(true);
                crate::overlay::controls(hwnd,0);
                let _=UnregisterHotKey(Some(hwnd),RESTORE_HOTKEY);
                hotkey::remove(hwnd);
                tray::remove(hwnd);
                if let Some(job) = JOB.take() {
                    crate::platform::win::monitor::interrupt_typing();
                    job.stop.store(true, Ordering::Release);
                    if job.hotkey {
                        let _ = UnregisterHotKey(Some(hwnd), HOTKEY);
                    }
                    // Give audio/hooks a brief moment to unwind cleanly before process exit.
                    let deadline = std::time::Instant::now() + std::time::Duration::from_millis(450);
                    while std::time::Instant::now() < deadline {
                        match job.rx.recv_timeout(std::time::Duration::from_millis(25)) {
                            Ok(Event::Finished(..)) | Err(mpsc::RecvTimeoutError::Disconnected) => break,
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

fn page_bounds(id: i32, area: Area, prefs: bool) -> Area {
    if !prefs && !SETUP.get() && !catalog::open() && !tour::active() {
        match id {
            TTS_VOICE => return [32, 210, 226, 31],
            TTS_PREVIEW => return [266, 210, 130, 31],
            _ => {}
        }
    }
    area
}
fn control_bounds(id: i32, area: Area) -> Area {
    match id {
        _ if is_edit(id) => {
            let [x, y, w, h] = area;
            let top = (h - 22) / 2;
            [x + 12, y + top, w - 24, h - 2 * top]
        }
        _ => area,
    }
}
fn layout_answer(hwnd: HWND) {
    let view = child(hwnd, ANSWER_VIEW);
    if view.is_invalid() { return; }
    let r = rect(ANSWER_AREA);
    unsafe {
        SendMessageW(view, WM_SETFONT, Some(WPARAM(THEME.with_borrow(|t| t.fonts[0].0 as usize))), None);
        let _ = MoveWindow(view, r.left, r.top, r.right - r.left, r.bottom - r.top, true);
    }
}

fn relayout(hwnd: HWND, dpi: i32, suggested: RECT) {
    if dpi <= 0 {
        return;
    }
    // The suggested rectangle belongs to the destination monitor.
    // Keep previous GDI handles alive until every child has the new font.
    unsafe {
        let monitor = MonitorFromRect(&suggested, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: std::mem::size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        let mut scale = dpi;
        if GetMonitorInfoW(monitor, &mut info).as_bool() {
            let a = info.rcWork;
            scale = scale
                .min((a.right - a.left - 36) * 96 / WIDTH)
                .min((a.bottom - a.top - 76) * 96 / HEIGHT)
                .max(64);
        }
        DPI.set(scale);
        let old = THEME.replace(Theme::new(palette()));
        let mut bounds = rect([0, 0, WIDTH, HEIGHT]);
        let style = WS_CAPTION | WS_SYSMENU | WS_MINIMIZEBOX | WS_CLIPCHILDREN;
        if AdjustWindowRectExForDpi(&mut bounds, style, false, WINDOW_EX_STYLE(0), dpi as u32).is_ok() {
            let _ = SetWindowPos(
                hwnd,
                None,
                suggested.left,
                suggested.top,
                bounds.right - bounds.left,
                bounds.bottom - bounds.top,
                SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        for &(id, _, area) in CONTROLS {
            let handle = child(hwnd, id);
            if handle.is_invalid() {
                continue;
            }
            let [x, y, w, h] = control_bounds(id, page_bounds(id, area, PREFS.get()));
            SendMessageW(
                handle,
                WM_SETFONT,
                Some(WPARAM(THEME.with_borrow(|t| t.fonts[1].0 as usize))),
                None,
            );
            let _ = MoveWindow(handle, px(x), px(y), px(w), px(h), true);
        }
        layout_answer(hwnd);
        drop(old);
    }
}

fn caption_for(id: i32, original: &'static str) -> &'static str {
    match id {
        tour::START => bi("Quick tour", "Как начать"),
        tour::BACK => bi("Back","Назад"),
        tour::REPLAY => bi("Replay","Повторить"),
        tour::CLOSE => bi("Close tour","Закрыть урок"),
        LANGUAGE => bi("Language ▾", "Язык ▾"),
        SETUP_BTN => bi("Setup", "Установка"),
        TAB => bi("For pros", "Для профи"),
        CONNECT_LINK => bi("Open account", "Открыть кабинет"),
        CONNECT_GUIDE => bi("Guide", "Инструкция"),
        CONNECT_SAVE => bi("Save key", "Сохранить ключ"),
        RESET_MEMORY => bi("Reset memory", "Сбросить память"),
        DIAGNOSTICS => bi("Diagnostics", "Диагностика"),
        HOME_DOWNLOAD => bi("Download · 486 MB", "Скачать · 486 МБ"),
        VOICE => bi("Download · 201 MB", "Скачать · 201 МБ"),
        LIVE => i18n::tr(i18n::ui(), Key::Start),
        DICTATE => i18n::tr(i18n::ui(), Key::Dictate),
        RUN => i18n::tr(i18n::ui(), Key::Run),
        CHOOSE => bi("Select a provider   ▾", "Выбрать провайдера   ▾"),
        QUIET => quiet_label(),
        TTS_VOICE => bi("Voice", "Голос озвучки"),
        TTS_PREVIEW => bi("Preview voice", "Прослушать"),
        CONVERSE => bi("Live conversation", "Живой разговор"),
        MODELS => i18n::tr(i18n::ui(), Key::Find),
        PREVIOUS => i18n::tr(i18n::ui(), Key::Back),
        NEXT => i18n::tr(i18n::ui(), Key::Next),
        SPEECH_FOLDER => bi("Speech and dictation folder", "Речь и диктовка · папка"),
        VOICE_FOLDER => bi("Spoken replies folder", "Голосовые ответы · папка"),
        PROBE => i18n::tr(i18n::ui(), Key::Test),
        UPDATE => i18n::tr(i18n::ui(), Key::Update),
        SAVE => i18n::tr(i18n::ui(), Key::Save),
        INSTALL => bi("Install for me", "Установить для меня"),
        OPEN_HOME => bi("Continue without installing", "Продолжить без установки"),
        DOWNLOAD => bi("Download GigaAM · 486 MB", "Скачать GigaAM · 486 МБ"),
        SPEECH_DIR => bi("Choose speech folder…", "Выбрать папку речи…"),
        TRAY_SETTINGS => bi("Open taskbar settings", "Открыть настройки панели задач"),
        QUIT => i18n::tr(i18n::ui(), Key::Exit),
        _ => original,
    }
}

fn create_controls(parent: HWND) -> windows::core::Result<()> {
    unsafe {
        CreateWindowExW(
            WINDOW_EX_STYLE(0), w!("EDIT"), PCWSTR::null(),
            WS_CHILD | WS_VSCROLL | WINDOW_STYLE((ES_MULTILINE | ES_READONLY | ES_AUTOVSCROLL) as u32),
            0, 0, 0, 0, Some(parent),
            Some(HMENU(ANSWER_VIEW as isize as *mut _)), None, None,
        )?;
        layout_answer(parent);
    }
    for &(id, caption, area) in CONTROLS {
        let [x, y, w, h] = control_bounds(id, page_bounds(id, area, PREFS.get()));
        let edit = is_edit(id);
        let style = if edit {
            ES_AUTOHSCROLL | if matches!(id, KEY | CONNECT_KEY) { ES_PASSWORD } else { 0 }
        } else {
            BS_OWNERDRAW
        };
        // SAFETY: standard controls parented to this thread's main window.
        unsafe {
            let handle = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                if edit { w!("EDIT") } else { w!("BUTTON") },
                PCWSTR(wide(caption_for(id, caption)).as_ptr()),
                WS_CHILD | WS_TABSTOP | WINDOW_STYLE(style as u32),
                px(x),
                px(y),
                px(w),
                px(h),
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

fn window(class: PCWSTR, isolated: bool) -> windows::core::Result<()> {
    // SAFETY: this thread owns the window, controls, and all associated GDI state.
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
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
        i18n::select(cfg.ui_lang, cfg.lang);
        modes::restore();
        if !modes::offline() && let Ok(mut route)=modes::config(&cfg) {
            route.model = planner_model(&route).to_owned();
            crate::brain::warm_start(&route);
        }
        apply_theme(hwnd, cfg.light);
        create_controls(hwnd)?;
        label_accessible_controls(hwnd);
        SETTINGS_OWNER.store(hwnd.0 as isize, std::sync::atomic::Ordering::Release);
        setup::refresh_devices();
        tips::attach(hwnd);
        if !isolated {
            hotkey::install(hwnd);
            let _=RegisterHotKey(Some(hwnd),RESTORE_HOTKEY,MOD_CONTROL|MOD_ALT|MOD_NOREPEAT,VK_W.0.into());
        }
        // Building the Start menu index can take longer than launching Notepad.
        // Populate the existing OnceLock outside the voice/action threads using STA.
        let _ = thread::Builder::new().name("WinDive-Apps".into()).spawn(|| {
            super::apps::init();
        });
        fill(hwnd, &cfg);
        // Probe availability without taking the shortcut away while idle.
        if !isolated {
            BACKUP.set(!shortcut(hwnd, false));
            if !BACKUP.get() {
                let _ = UnregisterHotKey(Some(hwnd), HOTKEY);
            }
        }
        mark::reload(hwnd);
        tray::prepare(hwnd, wc.hIcon);
        let _ = SetTimer(Some(hwnd), 2, 5000, None);
        setup::home(hwnd);
        if !crate::STORE && let Err(e) = crate::install::apps::refresh() {
            status(hwnd, &e, true);
        }
        if let Some(warning) = crate::settings::profile_warning() {
            status(hwnd, warning, true);
        }
        let _ = ShowWindow(hwnd, SW_SHOW);
        // A launcher's first ShowWindow flag may hide or minimize a fresh window.
        // Restore only at startup. Later explicit Hide/Minimize must be respected.
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        }
        let _ = SetFocus(Some(child(
            hwnd,
            DICTATE,
        )));
        let mut msg = MSG::default();
        loop {
            match GetMessageW(&mut msg, None, 0, 0).0 {
                0 => break,
                -1 => return Err(windows::core::Error::from_thread()),
                _ => {}
            }
            if msg.message == WM_KEYDOWN {
                if msg.wParam.0 == VK_F1.0 as usize && !catalog::open() {
                    if msg.lParam.0 & (1 << 30) == 0 {
                        command(hwnd, GUIDE_BTN);
                    }
                    continue;
                }
                if msg.wParam.0 == VK_A.0 as usize
                    && is_edit(GetDlgCtrlID(msg.hwnd))
                    && GetKeyState(VK_CONTROL.0 as i32) < 0
                    && GetKeyState(VK_MENU.0 as i32) >= 0
                {
                    SendMessageW(
                        msg.hwnd,
                        windows::Win32::UI::Controls::EM_SETSEL,
                        Some(WPARAM(0)),
                        Some(LPARAM(-1)),
                    );
                    continue;
                }
                if msg.wParam.0 == VK_Q.0 as usize
                    && GetKeyState(VK_CONTROL.0 as i32) < 0
                    && GetKeyState(VK_MENU.0 as i32) >= 0
                {
                    quit(hwnd);
                    continue;
                }
                if msg.wParam.0 == VK_ESCAPE.0 as usize {
                    if tour::active() { tour::close(hwnd); } else if MODE.get() != Mode::Idle {
                        stop(hwnd)
                    } else if catalog::open() {
                        catalog::action(hwnd, TAB)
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
                        if id == SEARCH {
                            FIRST
                        } else if id == TASK {
                            RUN
                        } else if id == CONNECT_KEY {
                            CONNECT_SAVE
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
        let isolated = tray::isolated();
        let class = if isolated { w!("WinDiveLiveRust.Isolated") } else { w!("WinDiveLiveRust.Tray") };
        let Some(_instance) = tray::claim(class).map_err(|e| e.to_string())? else {
            return Ok(());
        };
        OleInitialize(None).map_err(|e| e.to_string())?;
        let result = window(class, isolated).map_err(|e| e.to_string());
        mark::release();
        OleUninitialize();
        result?;
        if isolated { return Ok(()); }
        let restart = if setup::restart_pending() {
            Some(super::install::machine_target()?)
        } else {
            // Resolve the current path before replacing the binary. The old
            // process may point at the rollback copy after the rename.
            let requested = RESTART_UPDATED.replace(false);
            let path = if requested {
                Some(std::env::current_exe().map_err(|e| e.to_string())?)
            } else {
                None
            };
            if super::update::on_exit(requested)? { path } else { None }
        };
        drop(_instance);
        if let Some(path) = restart {
            std::process::Command::new(path)
                .spawn()
                .map_err(|_| bi("Restart WinDive.", "Запустите WinDive снова.").to_string())?;
        }
        Ok(())
    }
}

#[cfg(test)]
mod response_tests {
    use super::*;

    #[test]
    fn answer_survives_status_batch_and_keeps_redacted_paragraphs() {
        let mut batch = PendingMessages::default();
        batch.push("Ответ · первый", "");
        batch.push("Answer · A\n  abc\r\n\rB", "abc");
        batch.push("  Слушаю   дальше ", "");
        assert_eq!(batch.answer.as_deref(), Some("Answer · A\r\n  ••••\r\n\r\nB"));
        assert_eq!(batch.status.as_deref(), Some("Слушаю дальше"));
        batch.push("Ответ · второй", "");
        assert_eq!(batch.answer.as_deref(), Some("Ответ · второй"));
        assert!(batch.status.is_none());
    }

    #[test]
    fn answer_scales_with_footer_without_covering_status() {
        for dpi in [96, 120, 144, 192, 96] {
            DPI.set(dpi);
            let header = rect(ANSWER_HEADER);
            let body = rect(ANSWER_AREA);
            assert!(header.top > px(518) && header.bottom <= body.top);
            assert!(body.bottom < px(HEIGHT) && body.right < px(WIDTH));
            assert_eq!(body.right - body.left, px(512));
            assert_eq!(body.bottom - body.top, px(44));
        }
    }

    #[test]
    fn commands_remain_clickable_without_a_speech_pack() {
        for id in [RUN, LIVE, DICTATE, CONVERSE, SAVE, PROBE, LANGUAGE, GUIDE_BTN] {
            assert!(enabled(id, Mode::Idle));
        }
        for (input, expected) in [
            ("HTTP 429", "HTTP_429"), ("Нет ключа API", "API_KEY"),
            ("No microphone", "MICROPHONE"), ("Введите текст команды.", "EMPTY_TASK"),
            ("Нет пакета GigaAM v4", "SPEECH_PACK"),
        ] {
            assert_eq!(error_code(input), expected);
            assert_eq!(displayed(input), input);
        }
        assert!(!displayed("Ответ · ").trim().is_empty());
    }

    #[test]
    fn page_controls_do_not_overlap_at_windows_scalings() {
        for dpi in [96, 120, 144, 192] {
            DPI.set(dpi);
            for (prefs, setup, cloud) in [(false,false,false), (false,false,true), (false,true,false), (true,false,false)] {
                SETUP.set(setup);
                CLOUD.set(cloud);
                let mut shown = Vec::<(i32, RECT)>::new();
                for &(id, _, area) in CONTROLS {
                    if !visible(id, prefs) { continue; }
                    let [x,y,w,h] = control_bounds(id, page_bounds(id, area, prefs));
                    let r = RECT { left: px(x), top: px(y), right: px(x)+px(w), bottom: px(y)+px(h) };
                    assert!(r.left >= 0 && r.right <= px(WIDTH) && r.top >= 0 && r.bottom < px(520));
                    for (other, a) in &shown {
                        assert!(r.top >= a.bottom || a.top >= r.bottom || r.left >= a.right || a.left >= r.right,
                            "Overlap at {dpi} dpi: {id} vs {other}");
                    }
                    shown.push((id,r));
                }
                assert_eq!(shown.iter().any(|(id,_)| *id == LANGUAGE), prefs);
                assert_eq!(shown.iter().any(|(id,_)| *id == CONNECT_GUIDE),
                    !prefs && !setup && !cloud && !modes::offline());
            }
        }
        DPI.set(96);
        SETUP.set(false);
        CLOUD.set(false);
    }
}
