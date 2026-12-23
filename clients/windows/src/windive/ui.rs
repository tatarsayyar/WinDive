//! WinDive 5: compact v3.2.2-style native settings, offline command routing, and gallery.
use crate::{R, VERSION, config, memory, overlay, wide};
use serde_json::{Value, json};
use std::{
    cell::RefCell,
    path::Path,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicIsize, Ordering},
        mpsc::{self, Receiver, SyncSender},
    },
};
use windows::{
    Win32::{
        Foundation::*,
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{Controls::*, HiDpi::*, Input::KeyboardAndMouse::*, Shell::*, WindowsAndMessaging::*},
    },
    core::{Error as WinError, Owned, PCWSTR, w},
};

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetUserDefaultUILanguage() -> u16;
}

const CLASS: PCWSTR = w!("WinDive5");
const VIEWPORT_CLASS: PCWSTR = w!("WinDive5SettingsViewport");
const TITLE: PCWSTR = w!("WinDive");
const STYLE: WINDOW_STYLE = WINDOW_STYLE(WS_OVERLAPPEDWINDOW.0 | WS_VSCROLL.0 | WS_CLIPCHILDREN.0);
const WAKE: u32 = WM_APP + 1;
const TRAY: u32 = WM_APP + 2;
const TIMER: usize = 1;
const GUIDE: &str = "https://windive.sayyar.space/";
const GOOGLE_WS: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
const OPENAI_WS: &str = "wss://api.openai.com/v1/realtime";
type Text = (&'static str, &'static str); // Russian, English
const fn same(s: &'static str) -> Text {
    (s, s)
}
fn tr(en: bool, (ru, eng): Text) -> &'static str {
    config::tr(en, ru, eng)
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Page {
    #[default]
    Home,
    Pro,
}
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
enum Step {
    #[default]
    Provider,
    Key,
    Done,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Field {
    Key,
    Model,
    LiveModel,
    LiveKey,
    RouterKey,
}
impl Field {
    fn secret(self) -> bool {
        matches!(self, Self::Key | Self::LiveKey | Self::RouterKey)
    }
    fn limit(self) -> usize {
        if self.secret() { 4096 } else { 192 }
    }
    fn path(self) -> &'static [&'static str] {
        match self {
            Self::Key => &["key"],
            Self::Model => &["model"],
            Self::LiveModel => &["routes", "live", "model_id"],
            Self::LiveKey => &["routes", "live", "api_key"],
            Self::RouterKey => &["routes", "router", "api_key"],
        }
    }
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Pick(Group, usize),
    Claude,
    Setup,
    Finish,
    Focus(Field),
    Apply(Field),
    Task(&'static str),
    Folder,
    Guide,
    Reset,
    ToggleTheme,
}
use Act::*;
use Field::*;

#[derive(Clone, Copy)]
struct Caption(Text, Text);
const fn cap(text: Text) -> Caption {
    Caption(text, text)
}
const fn on_off(on: Text, off: Text) -> [Caption; 2] {
    [Caption(("Вкл.", "On"), on), Caption(("Выкл.", "Off"), off)]
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Group {
    Page,
    Mode,
    Voice,
    Provider,
    Engine,
    Interface,
    Theme,
    Quiet,
    Shortcut,
    Activation,
    Speech,
    Spoken,
    Hints,
    Updates,
}
use Group::Page as Nav;
use Group::{
    Activation, Engine, Hints, Interface, Mode, Provider, Quiet, Shortcut, Speech, Spoken, Theme, Updates, Voice,
};

#[derive(Clone, Copy)]
enum Values {
    Strings(&'static [&'static str]),
    Switch(bool),
}
use Values::{Strings, Switch};
#[derive(Clone, Copy)]
struct Pref(&'static [&'static str], Values);
const MODES: &[&str] = &["control", "live", "dictation"];
const LANGUAGES: &[&str] = &["auto", "ru", "en"];
const GROUPS: &[Group] = &[
    Nav, Mode, Voice, Provider, Engine, Interface, Theme, Quiet, Shortcut, Activation, Speech, Spoken, Hints, Updates,
];
const CHOICES: [&[Caption]; Updates as usize + 1] = [
    &[cap(("Главная", "Home")), cap(("Настройки", "Settings"))],
    &[
        Caption(
            ("Управлять голосом", "Voice control"),
            ("Голосовое управление", "Voice control"),
        ),
        Caption(("Живой разговор", "Fast Live"), ("Быстрый лайв", "Fast Live")),
        Caption(("Диктовать текст", "Dictate text"), ("Диктовка", "Dictation")),
    ],
    &[
        cap(("Женский голос", "Female voice")),
        cap(("Мужской голос", "Male voice")),
    ],
    &[
        Caption(same("OpenCode Go"), ("провайдер опенкод го", "provider opencode go")),
        Caption(same("OpenRouter"), ("провайдер опенроутер", "provider openrouter")),
        Caption(same("DeepSeek"), ("провайдер дипсик", "provider deepseek")),
        Caption(same("RouterAI"), ("провайдер роутер аи", "provider routerai")),
        Caption(same("Google"), ("провайдер гугл", "provider google")),
        Caption(same("OpenAI"), ("провайдер опен аи", "provider openai")),
        Caption(same("LM Studio"), ("провайдер лм студио", "provider lm studio")),
    ],
    &[
        cap(("Локальный лайв", "Local Live")),
        Caption(same("Gemini Live"), ("джемини лайв", "Gemini Live")),
        Caption(same("OpenAI Realtime"), ("опен аи реалтайм", "OpenAI Realtime")),
    ],
    &[
        Caption(("Система", "System"), ("язык системы", "system language")),
        Caption(same("Русский"), ("русский интерфейс", "russian interface")),
        Caption(same("English"), ("английский интерфейс", "english interface")),
    ],
    &[cap(("Светлая тема", "Light theme")), cap(("Тёмная тема", "Dark theme"))],
    &[
        Caption(("Тихий: Вкл.", "Quiet: On"), ("тихий режим включить", "quiet mode on")),
        Caption(
            ("Тихий: Выкл.", "Quiet: Off"),
            ("тихий режим выключить", "quiet mode off"),
        ),
    ],
    &[
        Caption(same("Ctrl + Win"), ("клавиши контрол вин", "hotkey ctrl win")),
        Caption(same("Ctrl + Alt + D"), ("клавиши контрол альт ди", "hotkey ctrl alt d")),
    ],
    &[
        cap(("Удержание клавиш", "Hold hotkey")),
        cap(("Переключение клавиш", "Toggle hotkey")),
    ],
    &[
        Caption(("Авто", "Auto"), ("авто язык речи", "automatic speech language")),
        Caption(same("Русский"), ("русская речь", "russian speech")),
        Caption(same("English"), ("английская речь", "english speech")),
    ],
    &[
        Caption(
            ("Озвучка: Вкл.", "Spoken: On"),
            ("озвучку включить", "spoken replies on"),
        ),
        Caption(
            ("Озвучка: Выкл.", "Spoken: Off"),
            ("озвучку выключить", "spoken replies off"),
        ),
    ],
    &[
        Caption(("Подсказки: Вкл.", "Hints: On"), ("подсказки включить", "hints on")),
        Caption(("Подсказки: Выкл.", "Hints: Off"), ("подсказки выключить", "hints off")),
    ],
    &on_off(
        ("автообновления включить", "automatic updates on"),
        ("автообновления выключить", "automatic updates off"),
    ),
];
impl Group {
    fn captions(self) -> &'static [Caption] {
        CHOICES[self as usize]
    }
    fn pref(self) -> Option<Pref> {
        Some(match self {
            Mode => Pref(&["mode"], Strings(MODES)),
            Interface => Pref(&["ui_lang"], Strings(LANGUAGES)),
            Theme => Pref(&["light"], Switch(true)),
            Quiet => Pref(&["quiet"], Switch(false)),
            Shortcut => Pref(&["hotkey"], Strings(&["Ctrl+Win", "Ctrl+Alt+D"])),
            Activation => Pref(&["activation"], Strings(&["hold", "toggle"])),
            Speech => Pref(&["lang"], Strings(LANGUAGES)),
            Spoken => Pref(&["audio", "spoken"], Switch(true)),
            Hints => Pref(&["audio", "hints"], Switch(true)),
            Updates => Pref(&["updates"], Switch(true)),
            _ => return None,
        })
    }
}
const COMMANDS: &[(Act, Caption)] = &[
    (Setup, Caption(("Назад", "Back"), ("настройка ключа", "key setup"))),
    (Finish, cap(("Завершить настройку", "Finish setup"))),
    (
        Focus(Key),
        Caption(("Ключ провайдера", "Provider key"), ("ввести ключ", "enter api key")),
    ),
    (
        Apply(Key),
        Caption(("Сохранить", "Save"), ("Сохранить ключ", "Save API key")),
    ),
    (Focus(Model), cap(("изменить модель", "edit model id"))),
    (Apply(Model), cap(("Сохранить модель", "Save model ID"))),
    (Focus(LiveModel), cap(("изменить модель лайв", "edit live model"))),
    (Apply(LiveModel), cap(("Сохранить модель лайв", "Save Live model"))),
    (Focus(LiveKey), cap(("ввести ключ лайв", "enter live key"))),
    (Apply(LiveKey), cap(("Сохранить ключ лайв", "Save Live key"))),
    (
        Focus(RouterKey),
        Caption(
            ("Ключ RouterAI · Decision 2", "RouterAI key · Decision 2"),
            ("ввести ключ роутер аи", "enter routerai key"),
        ),
    ),
    (Apply(RouterKey), cap(("Сохранить ключ RouterAI", "Save RouterAI key"))),
    (
        Claude,
        Caption(
            same("Claude / OpenRouter"),
            ("клод через опенроутер", "claude via openrouter"),
        ),
    ),
    (
        Task("preview"),
        Caption(("Прослушать", "Preview"), ("Прослушать голос", "Preview voice")),
    ),
    (
        Task("download"),
        Caption(
            ("Скачать модели", "Download models"),
            ("Скачать модели", "Download models"),
        ),
    ),
    (Task("diagnostics"), cap(("Диагностика", "Run diagnostics"))),
    (Task("update"), cap(("Проверить обновления", "Check for updates"))),
    (Folder, cap(("Папка моделей", "Models folder"))),
    (
        Guide,
        Caption(("Как начать", "How to start"), ("открыть инструкцию", "open guide")),
    ),
    (Reset, cap(("Сбросить память", "Reset memory"))),
    (ToggleTheme, Caption(same("◐"), ("переключить тему", "toggle theme"))),
];
const ALIASES: &[(Act, Text)] = &[
    (Pick(Nav, 0), ("открыть главную", "open home")),
    (Pick(Nav, 1), ("открыть настройки", "open settings")),
    (Pick(Nav, 1), ("для профи", "pro settings")),
    (Pick(Nav, 1), ("настройки", "settings")),
    (Pick(Mode, 0), ("управление", "control mode")),
    (Pick(Mode, 2), ("режим диктовки", "dictation mode")),
    (Pick(Voice, 1), ("включи мужской голос", "use male voice")),
    (Pick(Voice, 0), ("включи женский голос", "use female voice")),
    (Pick(Theme, 0), ("включи светлую тему", "use light theme")),
    (Pick(Theme, 1), ("включи тёмную тему", "use dark theme")),
    (Pick(Quiet, 0), ("включи тихий режим", "enable quiet mode")),
];
fn phrases() -> impl Iterator<Item = (Act, Text)> {
    GROUPS
        .iter()
        .flat_map(|&g| g.captions().iter().enumerate().map(move |(i, c)| (Pick(g, i), c.1)))
        .chain(COMMANDS.iter().map(|(a, c)| (*a, c.1)))
        .chain(ALIASES.iter().copied())
}
fn caption(action: Act) -> Caption {
    match action {
        Pick(group, i) => group.captions()[i],
        _ => COMMANDS.iter().find(|(a, _)| *a == action).expect("command defined").1,
    }
}

#[derive(Debug, PartialEq, Eq)]
enum Request {
    Act(Act),
    Model(Field, String),
    InvalidModel,
    KeyRequiresManualEntry,
    Unknown,
}
fn fold(s: &str) -> String {
    s.to_lowercase().replace('ё', "е")
}
fn model_id(s: &str) -> bool {
    !s.is_empty() && s.len() <= 192 && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"._/:-@+".contains(&c))
}
fn parse(text: &str) -> Option<Request> {
    let text = text.trim().trim_end_matches(['.', '!', '?', '…']).trim_end();
    let words: Vec<_> = text.split_whitespace().collect();
    let explicit = words.len() > 1 && matches!(fold(words[0]).as_str(), "settings" | "настройки");
    let words = &words[usize::from(explicit)..];
    let normalized = fold(&words.join(" "));
    if let Some((a, _)) = phrases().find(|(_, (ru, en))| normalized == fold(en) || normalized == fold(ru)) {
        return Some(Request::Act(a));
    }
    if let Some(name) = normalized
        .strip_prefix("provider ")
        .or_else(|| normalized.strip_prefix("провайдер "))
    {
        let i = Provider
            .captions()
            .iter()
            .position(|c| c.0.1.eq_ignore_ascii_case(name));
        return Some(i.map_or(Request::Unknown, |i| Request::Act(Pick(Provider, i))));
    }
    for (prefix, field) in [
        ("set live model ", LiveModel),
        ("модель лайв ", LiveModel),
        ("set model ", Model),
        ("установить модель ", Model),
    ] {
        if normalized.starts_with(prefix) {
            let tail = &words[prefix.split_whitespace().count()..];
            return Some(match tail {
                [id] if model_id(id) => Request::Model(field, (*id).into()),
                _ => Request::InvalidModel,
            });
        }
    }
    if phrases().any(|(a, (ru, en))| {
        matches!(a, Focus(f) | Apply(f) if f.secret())
            && [ru, en].iter().any(|prefix| {
                normalized
                    .strip_prefix(&fold(prefix))
                    .is_some_and(|s| s.starts_with([' ', ':', '=']))
            })
    }) {
        return Some(Request::KeyRequiresManualEntry);
    }
    explicit.then_some(Request::Unknown)
}

static WINDOW: AtomicIsize = AtomicIsize::new(0);
type Mailbox = (SyncSender<Request>, Mutex<Receiver<Request>>);
static MAILBOX: OnceLock<Mailbox> = OnceLock::new();
fn mailbox() -> &'static Mailbox {
    MAILBOX.get_or_init(|| {
        let (tx, rx) = mpsc::sync_channel(32);
        (tx, Mutex::new(rx))
    })
}
pub fn settings_cmd(text: &str) -> bool {
    let Some(request) = parse(text) else { return false };
    let hwnd = WINDOW.load(Ordering::Acquire);
    if hwnd != 0 && mailbox().0.try_send(request).is_ok() {
        let _ = unsafe { PostMessageW(Some(HWND(hwnd as _)), WAKE, WPARAM(0), LPARAM(0)) };
    }
    true
}

const ENGINES: [(&str, &str, &str, &str); 2] = [
    ("google", "google-live", GOOGLE_WS, "gemini-4-live"),
    ("openai", "openai-realtime", OPENAI_WS, "gpt-realtime"),
];
fn native(c: &Value) -> usize {
    match &c["routes"] {
        r if r["native"] != true => 0,
        r if r["live"]["protocol"] == ENGINES[1].1 => 2,
        _ => 1,
    }
}
fn engine(n: usize) -> Option<(&'static str, &'static str, &'static str, &'static str)> {
    ENGINES.get(n.checked_sub(1)?).copied()
}
fn set_native(c: &mut Value, n: usize) {
    c["routes"]["native"] = json!(n != 0);
    if let Some((provider, protocol, url, model)) = engine(n) {
        let live = &mut c["routes"]["live"];
        if live["protocol"] != protocol {
            *live = json!({"protocol":protocol,"base_url":url,"model_id":model,"api_key":""});
        } else if live["base_url"] != url {
            live["base_url"] = json!(url);
            live["api_key"] = json!("");
        }
        c["live_provider"] = json!(provider);
    }
}
fn at<'a>(c: &'a Value, path: &[&str]) -> &'a Value {
    path.iter().fold(c, |v, k| &v[*k])
}
fn put(c: &mut Value, path: &[&str], value: Value) {
    *path.iter().fold(c, |v, k| &mut v[*k]) = value;
}
impl Pref {
    fn selected(self, c: &Value) -> usize {
        match self.1 {
            Strings(values) => values.iter().position(|s| at(c, self.0) == *s).unwrap_or(0),
            Switch(default) => usize::from(!at(c, self.0).as_bool().unwrap_or(default)),
        }
    }
    fn set(self, c: &mut Value, i: usize) {
        put(
            c,
            self.0,
            match self.1 {
                Strings(values) => json!(values[i]),
                Switch(_) => json!(i == 0),
            },
        );
    }
}
fn mode(c: &Value) -> usize {
    match c["mode"].as_str() {
        Some("dictation") => 2,
        Some("live") => 1,
        None => usize::from(c["audio"]["fast_live"] == true),
        _ => 0,
    }
}
fn preference(c: &mut Value, group: Group, i: usize) {
    if let Some(pref) = group.pref() {
        pref.set(c, i);
    }
    match group {
        Engine => set_native(c, i),
        Mode => c["audio"]["fast_live"] = json!(i == 1),
        _ => (),
    }
}

pub fn english(c: &Value) -> bool {
    match c["ui_lang"].as_str() {
        Some("ru") => false,
        Some("en") => true,
        _ => (unsafe { GetUserDefaultUILanguage() } & 0x03ff) != 0x19,
    }
}
fn provider(c: &Value) -> Option<usize> {
    let url = c["endpoint"].as_str()?.trim_end_matches('/');
    config::PRESETS
        .iter()
        .position(|(_, endpoint, _)| url == endpoint.trim_end_matches('/'))
}
fn go_router(c: &Value) -> bool {
    provider(c) == Some(0) && c["routes"]["router"]["protocol"] == config::ROUTER_BEARER
}
fn key_saved(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.trim().is_empty())
}

// --- v3.2.2 palette & typography ---
pub const ACCENT: COLORREF = rgb(250, 22, 34);
const fn rgb(r: u32, g: u32, b: u32) -> COLORREF {
    COLORREF(r | (g << 8) | (b << 16))
}
const fn gray(v: u32) -> COLORREF {
    rgb(v, v, v)
}
struct Palette {
    bg: COLORREF,
    panel: COLORREF,
    field: COLORREF,
    pill: COLORREF,
    tint: COLORREF,
    ink: COLORREF,
    dim: COLORREF,
    rule: COLORREF,
    badge_bg: COLORREF,
    badge_fg: COLORREF,
}
impl Palette {
    fn new(light: bool) -> Self {
        if light {
            Self {
                bg: rgb(248, 249, 251),
                panel: rgb(240, 242, 246),
                field: gray(255),
                pill: rgb(245, 246, 249),
                tint: rgb(255, 238, 240),
                ink: rgb(22, 24, 30),
                dim: rgb(92, 97, 108),
                rule: rgb(211, 215, 223),
                badge_bg: rgb(18, 18, 22),
                badge_fg: gray(255),
            }
        } else {
            Self {
                bg: rgb(14, 15, 19),
                panel: rgb(22, 23, 29),
                field: rgb(27, 28, 34),
                pill: rgb(30, 31, 38),
                tint: rgb(52, 18, 23),
                ink: rgb(245, 245, 248),
                dim: rgb(165, 168, 179),
                rule: rgb(58, 60, 70),
                badge_bg: gray(255),
                badge_fg: rgb(14, 14, 18),
            }
        }
    }
}
#[derive(Clone, Copy)]
enum Face {
    Hero,
    Section,
    Body,
    Button,
    Small,
}
pub fn font(dpi: u32, h: i32, weight: i32) -> Owned<HFONT> {
    let mut request = LOGFONTW {
        lfHeight: -scale(h, dpi),
        lfWeight: weight,
        lfCharSet: DEFAULT_CHARSET,
        lfQuality: CLEARTYPE_QUALITY,
        ..Default::default()
    };
    for (to, from) in request.lfFaceName.iter_mut().zip("Segoe UI".encode_utf16()) {
        *to = from;
    }
    unsafe { Owned::new(CreateFontIndirectW(&request)) }
}
struct Fonts([Owned<HFONT>; 5]);
impl Fonts {
    fn new(dpi: u32) -> Self {
        Self([(24, 800), (16, 700), (14, 400), (14, 600), (12, 400)].map(|(h, w)| font(dpi, h, w)))
    }
    fn get(&self, face: Face) -> HFONT {
        *self.0[face as usize]
    }
    fn set(&self, wnd: HWND, kind: Control) {
        let face = if matches!(kind, Control::Button(_)) {
            Face::Button
        } else {
            Face::Body
        };
        unsafe { SendMessageW(wnd, WM_SETFONT, Some(WPARAM(self.get(face).0 as usize)), None) };
    }
}
pub fn scale(v: i32, dpi: u32) -> i32 {
    (v * dpi as i32 + 48) / 96
}
fn rect(x: i32, y: i32, w: i32, h: i32) -> RECT {
    RECT {
        left: x,
        top: y,
        right: x + w,
        bottom: y + h,
    }
}
fn width(r: RECT) -> i32 {
    r.right - r.left
}
fn height(r: RECT) -> i32 {
    r.bottom - r.top
}
fn shift(mut r: RECT, y: i32) -> RECT {
    r.top += y;
    r.bottom += y;
    r
}
fn inset(r: RECT, by: i32) -> RECT {
    rect(r.left + by, r.top + by, width(r) - 2 * by, height(r) - 2 * by)
}
pub fn round(dc: HDC, r: RECT, d: i32, color: COLORREF) {
    unsafe {
        let pen = SelectObject(dc, GetStockObject(NULL_PEN));
        let brush = SelectObject(dc, GetStockObject(DC_BRUSH));
        SetDCBrushColor(dc, color);
        let _ = RoundRect(dc, r.left, r.top, r.right, r.bottom, d, d);
        SelectObject(dc, brush);
        SelectObject(dc, pen);
    }
}
fn fill(dc: HDC, r: RECT, color: COLORREF) {
    unsafe {
        SetDCBrushColor(dc, color);
        FillRect(dc, &r, HBRUSH(GetStockObject(DC_BRUSH).0));
    }
}
fn text(dc: HDC, font: HFONT, s: &str, mut r: RECT, color: COLORREF, measure: bool) -> RECT {
    if s.is_empty() {
        r.bottom = r.top;
        return r;
    }
    let mut value: Vec<_> = s.encode_utf16().collect();
    unsafe {
        let prev = SelectObject(dc, font.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, color);
        let flags = DT_WORDBREAK | DT_NOPREFIX;
        let format = if measure { flags | DT_CALCRECT } else { flags };
        DrawTextW(dc, &mut value, &mut r, format);
        SelectObject(dc, prev);
    }
    r
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Control {
    Button(Act),
    Label(Field),
    Edit(Field),
    Status,
}
enum Item {
    Panel(RECT, COLORREF, i32),
    Rule(RECT),
    Mark(RECT, COLORREF, i32),
    Text(RECT, Face, COLORREF, String),
}
#[derive(Clone, Copy, PartialEq, Eq)]
enum Tone {
    Neutral,
    Accent,
    Outlined,
}
struct Child {
    kind: Control,
    hwnd: HWND,
    r: RECT,
    caption: String,
    selected: bool,
    tone: Tone,
    backdrop: Option<COLORREF>,
}
impl Child {
    fn new(kind: Control, r: RECT, caption: impl Into<String>) -> Self {
        Self {
            kind,
            hwnd: HWND::default(),
            r,
            caption: caption.into(),
            selected: false,
            tone: Tone::Neutral,
            backdrop: None,
        }
    }
    fn name(&self, en: bool) -> String {
        let caption = match self.kind {
            Control::Button(a @ Pick(Quiet | Spoken | Hints | Updates | Interface | Speech, _)) => tr(en, caption(a).1),
            _ => &self.caption,
        };
        let suffix = if self.selected {
            tr(en, (" (выбрано)", " (selected)"))
        } else {
            ""
        };
        format!("{caption}{suffix}")
    }
    fn connect(&mut self, parent: HWND, old: &mut Vec<Child>, fonts: &Fonts, en: bool) {
        let name = self.name(en);
        if let Some(i) = old.iter().position(|c| c.kind == self.kind) {
            self.hwnd = old.swap_remove(i).hwnd;
            if !matches!(self.kind, Control::Edit(_)) && !has_text(self.hwnd, &name) {
                let _ = unsafe { SetWindowTextW(self.hwnd, PCWSTR(wide(&name).as_ptr())) };
            }
        } else if let Ok(hwnd) = make_control(parent, self.kind, &name) {
            self.hwnd = hwnd;
        }
        if !self.hwnd.0.is_null() {
            fonts.set(self.hwnd, self.kind);
        }
    }
}
#[derive(Default)]
struct Scene {
    items: Vec<Item>,
    children: Vec<Child>,
    w: i32,
    h: i32,
    dpi: u32,
}
const EDIT_HEIGHT: i32 = 36;

#[derive(Clone, Copy)]
struct View<'a> {
    cfg: &'a Value,
    state: ViewState,
}
#[derive(Clone, Copy, Default)]
struct ViewState {
    voice: i32,
    installed: bool,
    page: Page,
    step: Step,
    draft: usize,
    draft_saved: bool,
}
impl View<'_> {
    fn selected(self, group: Group) -> Option<usize> {
        Some(match group {
            Nav => self.state.page as usize,
            Voice => self.state.voice as usize,
            Provider => return provider(self.cfg),
            Engine => native(self.cfg),
            Mode => mode(self.cfg),
            _ => group.pref()?.selected(self.cfg),
        })
    }
}

struct Flow<'a> {
    view: View<'a>,
    scene: Scene,
    fonts: &'a Fonts,
    p: &'a Palette,
    dc: HDC,
    x: i32,
    w: i32,
    y: i32,
    en: bool,
}
impl Flow<'_> {
    fn s(&self, n: i32) -> i32 {
        scale(n, self.scene.dpi)
    }
    fn gap(&mut self, n: i32) {
        self.y += self.s(n);
    }
    fn measure(&self, face: Face, s: &str, w: i32) -> RECT {
        text(self.dc, self.fonts.get(face), s, rect(0, 0, w, 0), self.p.ink, true)
    }
    fn label(&mut self, face: Face, color: COLORREF, s: &str) {
        let h = height(self.measure(face, s, self.w)) + self.s(2);
        let r = rect(self.x, self.y, self.w, h);
        self.scene.items.push(Item::Text(r, face, color, s.into()));
        self.y += h;
    }
    fn rule(&mut self) {
        self.scene
            .items
            .push(Item::Rule(rect(self.x, self.y, self.w, self.s(1).max(1))));
        self.y += self.s(10);
    }
    fn button(&mut self, a: Act, r: RECT, label: &str, selected: bool, tone: Tone) {
        let mut child = Child::new(Control::Button(a), r, label);
        (child.selected, child.tone) = (selected, tone);
        self.scene.children.push(child);
    }
    fn header(&mut self) {
        let h = self.s(36);
        let y = self.y;
        let bx = self.x;
        // White/dark rounded square badge with W and #FA1622 dot (exact v3.2.2 mark).
        self.scene.items.extend([
            Item::Mark(rect(bx, y, h, h), self.p.badge_bg, self.s(14)),
            Item::Text(
                rect(bx + self.s(7), y + self.s(6), self.s(22), self.s(24)),
                Face::Section,
                self.p.badge_fg,
                "W".into(),
            ),
            Item::Mark(
                rect(bx + self.s(24), y + self.s(21), self.s(6), self.s(6)),
                ACCENT,
                self.s(6),
            ),
            Item::Text(
                rect(bx + h + self.s(10), y + self.s(1), self.s(102), self.s(34)),
                Face::Hero,
                self.p.ink,
                "windive".into(),
            ),
        ]);

        // Right-aligned compact header pills: [Модели] [?] [◐] [Настройки / Назад]
        let gap = self.s(6);
        let nav_act = if self.view.state.page == Page::Home {
            Pick(Nav, 1)
        } else {
            Pick(Nav, 0)
        };
        let nav_lbl = tr(
            self.en,
            if self.view.state.page == Page::Home {
                ("Настройки", "Settings")
            } else {
                ("Назад", "Back")
            },
        );
        let pad = self.s(18);
        let nav_w = (width(self.measure(Face::Button, nav_lbl, self.w)) + pad).max(self.s(74));
        let icon_w = self.s(32);
        let mut right = self.x + self.w;
        let controls_w = nav_w + 2 * icon_w + 2 * gap;
        let nav_y = if self.w < self.s(160) + controls_w {
            y + h + gap
        } else {
            y
        };

        let nav_r = rect(right - nav_w, nav_y, nav_w, h);
        self.button(nav_act, nav_r, nav_lbl, false, Tone::Neutral);
        right = nav_r.left - gap;

        let theme_r = rect(right - icon_w, nav_y, icon_w, h);
        self.button(ToggleTheme, theme_r, "◐", false, Tone::Neutral);
        right = theme_r.left - gap;

        let help_r = rect(right - icon_w, nav_y, icon_w, h);
        self.button(Guide, help_r, "?", false, Tone::Neutral);
        if self.w >= self.s(188) && (nav_y != y || help_r.left >= bx + self.s(194)) {
            self.scene.items.push(Item::Text(
                rect(bx + h + self.s(110), y + self.s(12), self.s(42), self.s(18)),
                Face::Small,
                self.p.dim,
                VERSION.into(),
            ));
        }

        self.y = nav_y + h + self.s(10);
        self.rule();
    }
    fn buttons(&mut self, actions: impl Iterator<Item = Act>, accent: Option<Act>, outlined: bool) {
        let buttons: Vec<_> = actions
            .map(|a| {
                let selected = matches!(a, Pick(g, i) if self.view.selected(g) == Some(i));
                let tone = if accent == Some(a) {
                    Tone::Accent
                } else if selected {
                    if outlined { Tone::Outlined } else { Tone::Accent }
                } else {
                    Tone::Neutral
                };
                (a, tr(self.en, caption(a).0), selected, tone)
            })
            .collect();
        let (gap, pad) = (self.s(6), 2 * self.s(10));
        let max = (((self.w + gap) / self.s(108)).max(1) as usize)
            .min(buttons.len())
            .min(3);
        let cell = |count| (self.w + gap) / count as i32 - gap;
        let one_line = height(self.measure(Face::Button, "A", self.w));
        let fits = |w| {
            buttons.iter().all(|&(_, s, _, _)| {
                let m = self.measure(Face::Button, s, w - pad);
                width(m) <= w - pad && height(m) <= one_line
            })
        };
        let count = (2..=max).rev().find(|&n| fits(cell(n))).unwrap_or(1);
        let w = cell(count);
        for row in buttons.chunks(count) {
            let measure = |&(_, s, _, _)| height(self.measure(Face::Button, s, w - pad)) + self.s(14);
            let h = row.iter().map(measure).fold(self.s(34), i32::max);
            for (i, &(a, s, selected, tone)) in row.iter().enumerate() {
                let r = rect(self.x + i as i32 * (w + gap), self.y, w, h);
                self.button(a, r, s, selected, tone);
            }
            self.y += h + gap;
        }
    }
    fn input(&mut self, field: Field, title: Text) {
        let label = tr(self.en, title);
        let lh = height(self.measure(Face::Small, label, self.w)) + self.s(3);
        let eh = self.s(EDIT_HEIGHT);
        let value = if field.secret() {
            ""
        } else {
            at(self.view.cfg, field.path()).as_str().unwrap_or("")
        };
        let box_r = rect(self.x, self.y + lh, self.w, eh);
        self.scene.items.push(Item::Panel(box_r, self.p.field, self.s(10)));
        self.scene.children.extend([
            Child::new(Control::Label(field), rect(self.x, self.y, self.w, lh), label),
            Child::new(Control::Edit(field), inset(box_r, self.s(8)), value),
        ]);
        self.y += lh + eh + self.s(8);
    }
    fn status_row(&mut self, title: &str, subtitle: &str, cta: Act, cta_lbl: &str, tone: Tone) {
        let cta_w = self.s(148).min(self.w / 2);
        let left_w = self.w - cta_w - self.s(10);
        let title_h = height(self.measure(Face::Body, title, left_w)) + self.s(2);
        let sub_h = height(self.measure(Face::Small, subtitle, left_w)) + self.s(2);
        let row_h = (title_h + sub_h).max(self.s(38));
        let y0 = self.y;
        self.scene.items.extend([
            Item::Text(rect(self.x, y0, left_w, title_h), Face::Body, self.p.ink, title.into()),
            Item::Text(
                rect(self.x, y0 + title_h, left_w, sub_h),
                Face::Small,
                self.p.dim,
                subtitle.into(),
            ),
        ]);
        self.button(
            cta,
            rect(self.x + self.w - cta_w, y0, cta_w, row_h),
            cta_lbl,
            false,
            tone,
        );
        self.y += row_h + self.s(10);
    }
    fn home(&mut self) {
        self.label(
            Face::Hero,
            self.p.ink,
            tr(self.en, ("Говорите с компьютером", "Talk to your computer")),
        );
        self.label(
            Face::Small,
            self.p.dim,
            tr(
                self.en,
                ("Выберите, как хотите говорить.", "Choose how you want to speak."),
            ),
        );
        self.gap(16);

        // Local models compact status rows (v3.2.2 style).
        let installed = self.view.state.installed;
        let dl_lbl = tr(
            self.en,
            if installed {
                ("Установлено ✓", "Installed ✓")
            } else {
                ("Скачать · 687 МБ", "Download · 687 MB")
            },
        );
        self.status_row(
            tr(self.en, ("Распознавание речи", "Speech recognition")),
            tr(
                self.en,
                (
                    "GigaAM v4 (Сбер) · команды и диктовка",
                    "GigaAM v4 · commands & dictation",
                ),
            ),
            Task("download"),
            dl_lbl,
            if installed { Tone::Neutral } else { Tone::Accent },
        );

        let voice_lbl = tr(
            self.en,
            if self.view.state.voice == 1 {
                ("Мужской · тест", "Male · preview")
            } else {
                ("Женский · тест", "Female · preview")
            },
        );
        self.status_row(
            tr(self.en, ("Голосовые ответы", "Spoken replies")),
            tr(
                self.en,
                (
                    "GigaEdge TTS (Сбер) · озвучка действий",
                    "GigaEdge TTS · on-device voice",
                ),
            ),
            Task("preview"),
            voice_lbl,
            Tone::Neutral,
        );
        self.gap(2);
        self.rule();

        // Two hero mode buttons side by side (v3.2.2 primary red + neutral pill).
        let cur = mode(self.view.cfg);
        let gap = self.s(8);
        let half = (self.w - gap) / 2;
        let hero_h = self.s(42).max(
            height(self.measure(Face::Button, tr(self.en, caption(Pick(Mode, 0)).0), half - self.s(16))).max(height(
                self.measure(Face::Button, tr(self.en, caption(Pick(Mode, 2)).0), half - self.s(16)),
            )) + self.s(16),
        );
        let hy = self.y;
        self.button(
            Pick(Mode, 0),
            rect(self.x, hy, half, hero_h),
            tr(self.en, ("Управлять голосом", "Voice control")),
            cur == 0,
            if cur == 0 { Tone::Accent } else { Tone::Neutral },
        );
        self.button(
            Pick(Mode, 2),
            rect(self.x + half + gap, hy, self.w - half - gap, hero_h),
            tr(self.en, ("Диктовать текст", "Dictate text")),
            cur == 2,
            if cur == 2 { Tone::Accent } else { Tone::Neutral },
        );
        self.y += hero_h + self.s(6);

        let ai_sub = if key_saved(&self.view.cfg["key"]) {
            let name = provider(self.view.cfg).map_or("API", |i| config::PRESETS[i].0);
            let hotkey = self.view.cfg["hotkey"]
                .as_str()
                .filter(|s| !s.is_empty())
                .unwrap_or("Ctrl+Win");
            format!("{name} · {hotkey}")
        } else {
            tr(
                self.en,
                ("Только локально · ИИ не настроен", "Local only · AI not configured"),
            )
            .into()
        };
        let dict_sub = tr(self.en, ("Диктовка без интернета", "Offline dictation"));
        let sub_h =
            height(self.measure(Face::Small, &ai_sub, half)).max(height(self.measure(Face::Small, dict_sub, half)))
                + self.s(4);
        self.scene.items.extend([
            Item::Text(rect(self.x, self.y, half, sub_h), Face::Small, self.p.dim, ai_sub),
            Item::Text(
                rect(self.x + half + gap, self.y, self.w - half - gap, sub_h),
                Face::Small,
                self.p.dim,
                dict_sub.into(),
            ),
        ]);
        self.y += sub_h + self.s(12);

        // Compact Live + Updates container (bottom card of v3.2.2 Home).
        let pad = self.s(10);
        let card_top = self.y;
        let slot = self.scene.items.len();
        self.scene
            .items
            .push(Item::Panel(RECT::default(), self.p.panel, self.s(12)));
        let (ox, ow) = (self.x, self.w);
        (self.x, self.w) = (ox + pad, ow - pad * 2);
        self.y += pad;
        let live_lbl = tr(self.en, ("Живой разговор", "Live conversation"));
        let upd_lbl = tr(self.en, ("Проверить обновления", "Check for updates"));
        let pad_x = 2 * self.s(8);
        let lw = (self.w - gap) / 2;
        let one_line = height(self.measure(Face::Button, "A", self.w));
        let fits_one = |s| {
            let m = self.measure(Face::Button, s, lw - pad_x);
            width(m) <= lw - pad_x && height(m) <= one_line
        };
        let side_by_side = !cfg!(feature = "microsoft-store") && fits_one(live_lbl) && fits_one(upd_lbl);
        let live_h = self.s(36);
        let live_tone = if cur == 1 { Tone::Outlined } else { Tone::Neutral };
        if side_by_side {
            self.button(
                Pick(Mode, 1),
                rect(self.x, self.y, lw, live_h),
                live_lbl,
                cur == 1,
                live_tone,
            );
            self.button(
                Task("update"),
                rect(self.x + lw + gap, self.y, self.w - lw - gap, live_h),
                upd_lbl,
                false,
                Tone::Neutral,
            );
            self.y += live_h + self.s(8);
        } else {
            self.button(
                Pick(Mode, 1),
                rect(self.x, self.y, self.w, live_h),
                live_lbl,
                cur == 1,
                live_tone,
            );
            self.y += live_h + self.s(6);
            if !cfg!(feature = "microsoft-store") {
                self.button(
                    Task("update"),
                    rect(self.x, self.y, self.w, live_h),
                    upd_lbl,
                    false,
                    Tone::Neutral,
                );
                self.y += live_h + self.s(8);
            }
        }
        self.label(
            Face::Small,
            self.p.dim,
            tr(
                self.en,
                (
                    "Добавьте ключи в настройках. Голосовые команды настроек работают офлайн.",
                    "Add API keys in Settings. Offline voice commands work without internet.",
                ),
            ),
        );
        self.y += pad;
        self.scene.items[slot] = Item::Panel(rect(ox, card_top, ow, self.y - card_top), self.p.panel, self.s(12));
        (self.x, self.w) = (ox, ow);

        // Inline key wizard step when user triggered quick provider setup.
        if self.view.state.step != Step::Provider {
            self.gap(10);
            self.wizard_inline();
        }
        self.gap(10);
    }
    fn wizard_inline(&mut self) {
        let v = self.view.state;
        let pad = self.s(12);
        let top = self.y;
        let slot = self.scene.items.len();
        self.scene
            .items
            .push(Item::Panel(RECT::default(), self.p.panel, self.s(12)));
        let (ox, ow) = (self.x, self.w);
        (self.x, self.w) = (ox + pad, ow - pad * 2);
        self.y += pad;
        match v.step {
            Step::Key => {
                self.label(
                    Face::Section,
                    self.p.ink,
                    tr(self.en, caption(Pick(Provider, v.draft)).0),
                );
                let hint = if v.draft_saved {
                    (
                        "Пустое поле сохранит текущий ключ.",
                        "Leave blank to keep your saved key.",
                    )
                } else if v.draft == 6 {
                    ("Локальный ключ необязателен.", "Local key is optional.")
                } else {
                    (
                        "Вставьте ключ — Windows защитит его через DPAPI.",
                        "Paste your key — Windows protects it with DPAPI.",
                    )
                };
                self.label(Face::Small, self.p.dim, tr(self.en, hint));
                self.gap(4);
                self.input(Key, ("Ключ API", "API key"));
                self.buttons([Apply(Key), Setup].into_iter(), Some(Apply(Key)), false);
            }
            Step::Done => {
                self.label(
                    Face::Body,
                    self.p.ink,
                    tr(
                        self.en,
                        ("Профиль сохранён на этом компьютере.", "Profile saved on this device."),
                    ),
                );
                self.gap(6);
                self.buttons([Finish, Setup].into_iter(), Some(Finish), false);
            }
            Step::Provider => (),
        }
        self.y += pad;
        self.scene.items[slot] = Item::Panel(rect(ox, top, ow, self.y - top), self.p.panel, self.s(12));
        (self.x, self.w) = (ox, ow);
    }
    fn settings(&mut self) {
        self.label(Face::Hero, self.p.ink, tr(self.en, ("Настройки", "Settings")));
        self.gap(8);
        let saved = key_saved(&self.view.cfg["key"]);
        let key_header = if saved {
            (
                "Ключи API · ✓ сохранён на этом компьютере",
                "API keys · ✓ saved on this computer",
            )
        } else {
            (
                "Ключи API хранятся на этом компьютере",
                "API keys are stored on this computer",
            )
        };
        self.label(
            Face::Section,
            self.p.ink,
            tr(self.en, ("Провайдер и ключи", "Provider & keys")),
        );
        self.label(Face::Small, self.p.dim, tr(self.en, key_header));
        self.gap(8);

        // Provider pills (outlined red active state matching v3.2.2).
        let providers = (0..Provider.captions().len())
            .map(|i| Pick(Provider, i))
            .chain([Claude]);
        self.buttons(providers, None, true);
        self.gap(4);

        // Active endpoint hint + Model & Key fields.
        let endpoint = self.view.cfg["endpoint"].as_str().unwrap_or(config::PRESETS[0].1);
        self.label(Face::Small, self.p.dim, &format!("API: {endpoint}"));
        self.gap(4);

        let key_lbl = if saved {
            (
                "Ключ API · ✓ сохранён (вставьте новый для замены)",
                "API key · ✓ saved (paste new to replace)",
            )
        } else {
            (
                "Ключ API · сохраняется отдельно для каждого сервиса",
                "API key · stored per service",
            )
        };
        self.input(Key, key_lbl);
        self.buttons([Apply(Key)].into_iter(), Some(Apply(Key)), false);
        self.gap(4);
        self.input(
            Model,
            ("Модель для управления компьютером", "Model for chat & computer control"),
        );
        self.buttons([Apply(Model)].into_iter(), None, false);

        // Dedicated RouterAI Decision 2 key slot when OpenCode Go is selected.
        if go_router(self.view.cfg) {
            self.gap(4);
            let r_saved = key_saved(at(self.view.cfg, RouterKey.path()));
            let r_lbl = if r_saved {
                (
                    "Ключ RouterAI · Decision 2 · ✓ сохранён",
                    "RouterAI · Decision 2 key · ✓ saved",
                )
            } else {
                (
                    "Ключ RouterAI · Decision 2 (отдельно от OpenCode Go)",
                    "RouterAI · Decision 2 key (separate from OpenCode Go)",
                )
            };
            self.input(RouterKey, r_lbl);
            self.buttons([Apply(RouterKey)].into_iter(), None, false);
        }

        self.gap(6);
        self.rule();

        // Live conversation engine (v3.2.2 right selector row).
        self.label(
            Face::Section,
            self.p.ink,
            tr(self.en, ("Режим живого разговора", "Live conversation engine")),
        );
        self.gap(4);
        self.buttons((0..Engine.captions().len()).map(|i| Pick(Engine, i)), None, true);
        if native(self.view.cfg) != 0 {
            let live_lbl = if key_saved(at(self.view.cfg, LiveKey.path())) {
                ("Ключ Live · ✓ сохранён", "Live key · ✓ saved")
            } else {
                ("Ключ API для Live", "Live API key")
            };
            self.input(LiveModel, ("Модель Live", "Live model ID"));
            self.buttons([Apply(LiveModel)].into_iter(), None, false);
            self.gap(4);
            self.input(LiveKey, live_lbl);
            self.buttons([Apply(LiveKey)].into_iter(), Some(Apply(LiveKey)), false);
        }

        self.gap(6);
        self.rule();

        // Voice + Quiet row (exact v3.2.2 Image 3 layout).
        self.label(
            Face::Section,
            self.p.ink,
            tr(self.en, ("Голос и тихий режим", "Voice & quiet mode")),
        );
        self.gap(4);
        self.buttons(
            [Pick(Voice, 0), Pick(Voice, 1), Task("preview")].into_iter(),
            None,
            true,
        );
        self.label(Face::Small, self.p.dim, tr(self.en, ("Тихий режим", "Quiet mode")));
        self.buttons([Pick(Quiet, 0), Pick(Quiet, 1)].into_iter(), None, true);

        self.gap(8);
        self.rule();
        self.label(
            Face::Section,
            self.p.ink,
            tr(self.en, ("Язык интерфейса и речи", "Interface & speech language")),
        );
        self.gap(4);
        self.label(Face::Small, self.p.dim, tr(self.en, ("Интерфейс", "Interface")));
        self.buttons((0..Interface.captions().len()).map(|i| Pick(Interface, i)), None, true);
        self.label(Face::Small, self.p.dim, tr(self.en, ("Речь", "Speech")));
        self.buttons((0..Speech.captions().len()).map(|i| Pick(Speech, i)), None, true);

        self.gap(8);
        self.rule();
        self.label(
            Face::Section,
            self.p.ink,
            tr(self.en, ("Звук, клавиши и тема", "Audio, hotkeys & theme")),
        );
        self.gap(4);
        self.buttons([Pick(Theme, 0), Pick(Theme, 1)].into_iter(), None, true);
        self.buttons([Pick(Spoken, 0), Pick(Spoken, 1)].into_iter(), None, true);
        self.buttons([Pick(Hints, 0), Pick(Hints, 1)].into_iter(), None, true);
        self.buttons([Pick(Shortcut, 0), Pick(Shortcut, 1)].into_iter(), None, true);
        self.buttons([Pick(Activation, 0), Pick(Activation, 1)].into_iter(), None, true);

        self.gap(6);
        self.rule();

        // Local folders & maintenance.
        let mut maint = vec![Folder, Reset, Task("diagnostics")];
        if !cfg!(feature = "microsoft-store") {
            maint.push(Task("update"));
        }
        self.buttons(maint.into_iter(), None, false);
        if !cfg!(feature = "microsoft-store") {
            self.label(
                Face::Small,
                self.p.dim,
                tr(self.en, ("Автообновления", "Automatic updates")),
            );
            self.gap(3);
            self.buttons([Pick(Updates, 0), Pick(Updates, 1)].into_iter(), None, true);
        }
        self.gap(8);
    }
}

fn compose(dc: HDC, fonts: &Fonts, p: &Palette, dpi: u32, w: i32, view: View<'_>) -> Scene {
    let en = english(view.cfg);
    let margin = scale(if w < scale(420, dpi) { 12 } else { 20 }, dpi);
    let content = (w - margin * 2).min(scale(620, dpi));
    let scene = Scene {
        w,
        dpi,
        ..Scene::default()
    };
    let mut f = Flow {
        view,
        scene,
        fonts,
        p,
        dc,
        x: (w - content) / 2,
        w: content,
        y: scale(14, dpi),
        en,
    };
    f.header();
    match view.state.page {
        Page::Home => f.home(),
        Page::Pro => f.settings(),
    }
    // Owner-drawn children must clear to their containing card, not always the page.
    let items = &f.scene.items;
    for child in &mut f.scene.children {
        child.backdrop = items.iter().rev().find_map(|item| match item {
            Item::Panel(r, color, _)
                if child.r.left >= r.left
                    && child.r.top >= r.top
                    && child.r.right <= r.right
                    && child.r.bottom <= r.bottom =>
            {
                Some(*color)
            }
            _ => None,
        });
    }
    f.scene.h = f.y;
    f.scene
}

fn button_paint(dc: HDC, fonts: &Fonts, p: &Palette, dpi: u32, r: RECT, child: &Child, flags: (bool, bool, bool)) {
    let (hover, down, focused) = flags;
    fill(dc, r, child.backdrop.unwrap_or(p.bg));
    let edge = scale(1, dpi).max(1);
    let rad = scale(14, dpi).min(height(r));
    let (border, bg, fg) = match child.tone {
        Tone::Accent => {
            let c = if down { rgb(206, 12, 24) } else { ACCENT };
            (c, c, gray(255))
        }
        Tone::Outlined => (ACCENT, if down || hover { p.rule } else { p.tint }, p.ink),
        Tone::Neutral => (p.rule, if down || hover { p.rule } else { p.pill }, p.ink),
    };
    round(dc, r, rad, border);
    round(dc, inset(r, edge), (rad - 2 * edge).max(2), bg);
    let mut label = inset(r, scale(8, dpi));
    let font = fonts.get(Face::Button);
    let cap = &child.caption;
    let th = height(text(dc, font, cap, label, fg, true));
    label.top = r.top + (height(r) - th) / 2;
    label.bottom = label.top + th + edge;
    let mut units: Vec<u16> = cap.encode_utf16().collect();
    unsafe {
        let prev = SelectObject(dc, font.into());
        SetBkMode(dc, TRANSPARENT);
        SetTextColor(dc, fg);
        DrawTextW(dc, &mut units, &mut label, DT_CENTER | DT_WORDBREAK | DT_NOPREFIX);
        SelectObject(dc, prev);
    }
    if focused {
        let _ = unsafe { DrawFocusRect(dc, &inset(r, scale(3, dpi))) };
    }
}

fn paint(dc: HDC, fonts: &Fonts, p: &Palette, scene: &Scene, scroll: i32, viewport: i32, gallery: bool) {
    fill(dc, rect(0, 0, scene.w, viewport), p.bg);
    for item in &scene.items {
        match item {
            Item::Mark(r, c, d) => round(dc, shift(*r, -scroll), *d, *c),
            Item::Rule(r) => fill(dc, shift(*r, -scroll), p.rule),
            Item::Panel(r, color, d) => {
                let r = shift(*r, -scroll);
                round(dc, r, *d, p.rule);
                round(dc, inset(r, scale(1, scene.dpi).max(1)), *d, *color);
            }
            Item::Text(r, face, color, s) => {
                text(dc, fonts.get(*face), s, shift(*r, -scroll), *color, false);
            }
        }
    }
    if gallery {
        let body = fonts.get(Face::Body);
        for child in &scene.children {
            let r = child.r;
            match child.kind {
                Control::Button(_) => button_paint(dc, fonts, p, scene.dpi, r, child, (false, false, false)),
                Control::Label(_) | Control::Edit(_) => {
                    text(dc, body, &child.caption, r, p.ink, false);
                }
                Control::Status => (),
            }
        }
    }
}

pub fn gallery(dir: &Path) -> R {
    std::fs::create_dir_all(dir)?;
    for (dpi, suffix) in [(96, ""), (120, "-125"), (144, "-150"), (192, "-200")] {
        let (w, fonts) = (scale(560, dpi), Fonts::new(dpi));
        for (theme, light) in [("light", true), ("dark", false)] {
            let p = Palette::new(light);
            for lang in ["en", "ru"] {
                let cfg = json!({"ui_lang":lang, "light":light, "endpoint":config::PRESETS[0].1, "model":config::PRESETS[0].2,
                    "routes":{"native":true,"router":{"protocol":config::ROUTER_BEARER},"live":{"protocol":"google-live","model_id":"gemini-4-live"}}});
                for (name, page) in [("home", Page::Home), ("pro", Page::Pro)] {
                    let state = ViewState {
                        page,
                        installed: true,
                        ..Default::default()
                    };
                    let dc = unsafe { CreateCompatibleDC(None) };
                    if dc.is_invalid() {
                        return Err("Unable to create gallery measurement context".into());
                    }
                    let scene = compose(dc, &fonts, &p, dpi, w, View { cfg: &cfg, state });
                    let _ = unsafe { DeleteDC(dc) };
                    let path = dir.join(format!("{name}-{lang}-{theme}{suffix}.png"));
                    overlay::png(&path, w, scene.h, |dc| paint(dc, &fonts, &p, &scene, 0, scene.h, true))?;
                }
            }
        }
    }
    Ok(())
}

const SAVED: Text = ("Настройки сохранены.", "Settings saved.");
const FAILED: Text = (
    "Не удалось применить настройку. Запустите диагностику.",
    "Could not apply the setting. Run diagnostics for help.",
);
const INVALID_KEY: Text = (
    "Вставьте ключ без пробелов, затем сохраните.",
    "Paste a key without spaces, then save.",
);
const INVALID_MODEL: Text = ("Введите корректный ID модели.", "Enter a valid model ID.");
const CHOOSE_PROVIDER: Text = ("Сначала выберите провайдера.", "Choose a provider first.");
const NO_GO_ROUTER: Text = (
    "Ключ Decision 2 доступен для маршрута RouterAI в OpenCode Go.",
    "The Decision 2 key is available for the RouterAI route in OpenCode Go.",
);
const CHOOSE_ENGINE: Text = (
    "Сначала выберите нативный движок Live.",
    "Choose a native Live engine first.",
);

fn draft_config(index: usize) -> R<Value> {
    let mut c = config::load()?;
    if provider(&c) != Some(index) {
        config::select(&mut c, index)?;
        if let Some((provider, ..)) = engine(native(&c)) {
            c["live_provider"] = json!(provider);
        }
    }
    Ok(c)
}

struct Window {
    cfg: Value,
    view: ViewState,
    claude: bool,
    status: Text,
    fonts: Fonts,
    p: Palette,
    scene: Scene,
    body: HWND,
    dpi: u32,
    scroll: i32,
    viewport: i32,
    wheel: i32,
    ticks: u8,
    tray: bool,
    taskbar: u32,
    icon: HICON,
}
impl Window {
    fn new(cfg: R<Value>, dpi: u32, icon: HICON, taskbar: u32) -> Self {
        let status = if cfg.is_ok() {
            ("Готов к работе", "Ready")
        } else {
            FAILED
        };
        let cfg = cfg.unwrap_or_else(|_| json!({}));
        let p = Palette::new(cfg["light"].as_bool().unwrap_or(true));
        let draft = provider(&cfg).unwrap_or(0);
        let draft_saved = key_saved(&cfg["key"]);
        Self {
            cfg,
            status,
            p,
            fonts: Fonts::new(dpi),
            view: ViewState {
                voice: memory::voice(),
                installed: crate::pack().is_ok(),
                draft,
                draft_saved,
                ..Default::default()
            },
            claude: false,
            scene: Scene {
                dpi,
                ..Scene::default()
            },
            body: HWND::default(),
            dpi,
            scroll: 0,
            viewport: 0,
            wheel: 0,
            ticks: 0,
            tray: false,
            icon,
            taskbar,
        }
    }
    fn child(&self, kind: Control) -> Option<HWND> {
        self.scene.children.iter().find(|e| e.kind == kind).map(|e| e.hwnd)
    }
    fn clear(&self, f: Field) {
        if let Some(wnd) = self.child(Control::Edit(f)) {
            unsafe {
                let _ = SetWindowTextW(wnd, w!(""));
                let _ = SendMessageW(wnd, EM_EMPTYUNDOBUFFER, None, None);
            }
        }
    }
    fn forget_key_edits(&self) {
        self.clear(Field::Key);
        self.clear(Field::LiveKey);
        self.clear(RouterKey);
    }
    fn remove(&mut self, kind: Control) {
        if let Some(i) = self.scene.children.iter().position(|c| c.kind == kind) {
            let child = self.scene.children.remove(i);
            let _ = unsafe { DestroyWindow(child.hwnd) };
        }
    }
    fn select_provider(&mut self, index: usize, claude: bool) -> R<Control> {
        let mut c = draft_config(index)?;
        if claude {
            c["model"] = json!("anthropic/claude-sonnet-4.6");
        }
        self.forget_key_edits();
        self.save(c)?;
        self.remove(Control::Edit(Model));
        (self.view.draft, self.view.draft_saved, self.claude) = (index, key_saved(&self.cfg["key"]), claude);
        if self.view.page == Page::Home {
            self.view.step = Step::Key;
        }
        Ok(Control::Edit(Key))
    }
    fn read(&self, field: Field) -> Option<String> {
        let handle = self.child(Control::Edit(field))?;
        let mut buf = vec![0u16; field.limit() + 1];
        let n = unsafe { GetWindowTextW(handle, &mut buf) }.max(0) as usize;
        let s = String::from_utf16(&buf[..n]).ok();
        buf.fill(0);
        s
    }
    fn save(&mut self, c: Value) -> R {
        config::save(&c)?;
        (self.cfg, self.status) = (c, SAVED);
        Ok(())
    }
    fn notice<T: Default>(&mut self, status: Text) -> R<T> {
        self.status = status;
        Ok(T::default())
    }
    fn write_field(&mut self, field: Field, value: &str) -> R {
        if !field.secret() && !model_id(value) {
            return self.notice(INVALID_MODEL);
        }
        if field.secret() && value.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
            return self.notice(INVALID_KEY);
        }
        let target_idx = provider(&self.cfg).unwrap_or(self.view.draft);
        let mut c = if field == Key {
            draft_config(target_idx)?
        } else {
            config::load()?
        };
        if field == RouterKey && !go_router(&c) {
            return self.notice(NO_GO_ROUTER);
        }
        if matches!(field, LiveKey | LiveModel) {
            let Some((_, _, expected, _)) = engine(native(&c)) else {
                return self.notice(CHOOSE_ENGINE);
            };
            if field == LiveKey && c["routes"]["live"]["base_url"] != expected {
                return self.notice((
                    "Выберите стандартный движок Live перед сохранением ключа.",
                    "Select a standard Live engine before saving its key.",
                ));
            }
        }
        if !value.is_empty() {
            put(&mut c, field.path(), json!(value));
        } else if matches!(field, LiveKey | RouterKey) || (target_idx != 6 && !key_saved(&c["key"])) {
            return self.notice(INVALID_KEY);
        }
        if field == Key && self.claude {
            c["model"] = json!("anthropic/claude-sonnet-4.6");
        }
        self.save(c)?;
        if field.secret() {
            self.clear(field);
        } else {
            self.remove(Control::Edit(field));
        }
        if field == Key && self.view.page == Page::Home {
            self.view.step = Step::Done;
        }
        Ok(())
    }
    fn action(&mut self, hw: HWND, request: Request) -> R<Option<Control>> {
        let action = match request {
            Request::Act(action) => action,
            Request::Model(field, s) => return self.write_field(field, &s).map(|()| None),
            Request::InvalidModel => return self.notice(INVALID_MODEL),
            Request::KeyRequiresManualEntry => {
                return self.notice((
                    "Вставьте ключ вручную. Не произносите его вслух.",
                    "Paste the key manually. Don't say it aloud.",
                ));
            }
            Request::Unknown => return self.notice(("Неизвестная команда настройки.", "Unknown settings command.")),
        };
        let focus = match action {
            Claude => {
                self.view.page = Page::Pro;
                self.select_provider(1, true)?
            }
            Setup => {
                self.clear(Key);
                (self.view.page, self.view.step) = (Page::Home, Step::Provider);
                Control::Button(Pick(Nav, 1))
            }
            Finish => {
                self.view.step = Step::Provider;
                self.scroll = 0;
                Control::Button(Pick(Nav, 0))
            }
            Focus(Key) => {
                self.view.page = Page::Pro;
                Control::Edit(Key)
            }
            Pick(Provider, config::ROUTERAI) | Focus(RouterKey) => {
                if !go_router(&self.cfg) {
                    return self.notice(NO_GO_ROUTER);
                }
                self.view.page = Page::Pro;
                Control::Edit(RouterKey)
            }
            Pick(Provider, i) => self.select_provider(i, false)?,
            Focus(field) => {
                if field != Model && native(&self.cfg) == 0 {
                    return self.notice(CHOOSE_ENGINE);
                }
                self.view.page = Page::Pro;
                Control::Edit(field)
            }
            Apply(field) => {
                if field == Key && self.view.page == Page::Home && self.view.step != Step::Key {
                    return self.notice(CHOOSE_PROVIDER);
                }
                let Some(s) = self.read(field) else {
                    return self.notice(("Сначала откройте поле настройки.", "Open the settings field first."));
                };
                self.write_field(field, s.trim())?;
                if field == Key && self.view.page == Page::Home && self.view.step == Step::Done {
                    Control::Button(Finish)
                } else {
                    Control::Edit(field)
                }
            }
            _ => return self.command(hw, action).map(|()| None),
        };
        Ok(Some(focus))
    }
    fn command(&mut self, hw: HWND, action: Act) -> R {
        match action {
            Pick(Nav, i) => {
                let page = [Page::Home, Page::Pro][i];
                if self.view.page != page {
                    self.forget_key_edits();
                    (self.view.page, self.view.step, self.scroll) = (page, Step::Provider, 0);
                }
            }
            ToggleTheme => {
                let mut c = config::load()?;
                let next = !c["light"].as_bool().unwrap_or(true);
                c["light"] = json!(next);
                self.save(c)?;
            }
            Pick(Voice, i) => {
                memory::set_voice(i as i32)?;
                (self.view.voice, self.status) = (memory::voice(), SAVED);
            }
            Pick(Updates, _) | Task("update") if cfg!(feature = "microsoft-store") => (),
            Pick(group, i) => {
                let mut c = config::load()?;
                preference(&mut c, group, i);
                self.save(c)?;
                if group == Engine {
                    self.clear(LiveKey);
                    self.remove(Control::Edit(LiveModel));
                }
            }
            Task(name) => {
                crate::task(name);
                self.status = match name {
                    "download" => ("Запрошена загрузка моделей.", "Model download requested."),
                    "preview" => ("Запрошено воспроизведение голоса.", "Voice preview requested."),
                    "diagnostics" => ("Запрошена диагностика.", "Diagnostics requested."),
                    _ => ("Запрошена проверка обновлений.", "Update check requested."),
                };
            }
            Folder => {
                use std::os::windows::ffi::OsStrExt;
                let dir = crate::root().join("Models");
                std::fs::create_dir_all(&dir)?;
                let path: Vec<_> = dir.as_os_str().encode_wide().chain([0]).collect();
                shell_open(hw, PCWSTR(path.as_ptr()))?;
            }
            Guide => shell_open(hw, PCWSTR(wide(GUIDE).as_ptr()))?,
            Reset => {
                memory::reset()?;
                self.view.voice = memory::voice();
                self.status = ("Память очищена.", "Memory cleared.");
            }
            _ => unreachable!("focus commands are handled before dispatch"),
        }
        Ok(())
    }
    fn layout(&mut self, hw: HWND) {
        let mut client = RECT::default();
        if self.body.0.is_null()
            || unsafe { GetClientRect(hw, &mut client) }.is_err()
            || width(client) < scale(180, self.dpi)
            || height(client) < 80
        {
            return;
        }
        self.p = Palette::new(self.cfg["light"].as_bool().unwrap_or(true));
        let dc = unsafe { GetDC(Some(hw)) };
        if dc.is_invalid() {
            return;
        }
        let mut old = std::mem::take(&mut self.scene.children);
        let view = View {
            cfg: &self.cfg,
            state: self.view,
        };
        self.scene = compose(dc, &self.fonts, &self.p, self.dpi, width(client), view);
        let en = english(&self.cfg);
        let s = |n| scale(n, self.dpi);
        let status = format!("●  {}", tr(en, self.status));
        let status_w = width(client) - 2 * s(18);
        let font = self.fonts.get(Face::Body);
        let r = text(dc, font, &status, rect(0, 0, status_w, 0), self.p.dim, true);
        let status_h = s(40).max(height(r) + s(12));
        unsafe { ReleaseDC(Some(hw), dc) };
        self.viewport = (height(client) - status_h).max(1);
        place(self.body, None, rect(0, 0, width(client), self.viewport), SWP_NOZORDER);
        let r = rect(s(18), self.viewport + s(8), status_w, status_h - s(8));
        self.scene.children.push(Child::new(Control::Status, r, status));
        self.scene.children.retain_mut(|child| {
            let parent = if child.kind == Control::Status { hw } else { self.body };
            child.connect(parent, &mut old, &self.fonts, en);
            !child.hwnd.0.is_null()
        });
        for child in old {
            let _ = unsafe { DestroyWindow(child.hwnd) };
        }
        self.scroll_to(hw, self.scroll, true);
    }
    fn scroll_to(&mut self, hw: HWND, y: i32, reorder: bool) {
        let y = y.clamp(0, (self.scene.h - self.viewport).max(0));
        if !reorder && y == self.scroll {
            return;
        }
        self.scroll = y;
        let si = SCROLLINFO {
            cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
            fMask: SIF_RANGE | SIF_PAGE | SIF_POS | SIF_DISABLENOSCROLL,
            nMax: self.scene.h.saturating_sub(1),
            nPage: self.viewport as u32,
            nPos: y,
            ..Default::default()
        };
        unsafe {
            SetScrollInfo(hw, SB_VERT, &si, true);
        }
        let mut after = HWND_TOP;
        let mut flags = SWP_SHOWWINDOW;
        if !reorder {
            flags |= SWP_NOZORDER;
        }
        for child in &self.scene.children {
            let fixed = child.kind == Control::Status;
            let r = if fixed { child.r } else { shift(child.r, -y) };
            let sibling = if fixed { HWND_TOP } else { after };
            place(child.hwnd, Some(sibling), r, flags);
            if !fixed {
                after = child.hwnd;
            }
        }
        unsafe {
            let _ = RedrawWindow(Some(self.body), None, None, RDW_INVALIDATE | RDW_ALLCHILDREN);
            if reorder {
                let _ = InvalidateRect(Some(hw), None, false);
            }
        }
    }
    fn kind(&self, hwnd: HWND) -> Option<Control> {
        self.scene.children.iter().find(|c| c.hwnd == hwnd).map(|c| c.kind)
    }
    fn draw_button(&self, draw: &DRAWITEMSTRUCT) -> Option<()> {
        let child = self.scene.children.iter().find(|c| c.hwnd == draw.hwndItem)?;
        if !matches!(child.kind, Control::Button(_)) {
            return None;
        }
        let state = |flag: ODS_FLAGS| draw.itemState.0 & flag.0 != 0;
        let flags = (state(ODS_HOTLIGHT), state(ODS_SELECTED), state(ODS_FOCUS));
        button_paint(draw.hDC, &self.fonts, &self.p, self.dpi, draw.rcItem, child, flags);
        Some(())
    }
    fn scroll_bar(&mut self, hw: HWND, command: SCROLLBAR_COMMAND) {
        let line = scale(36, self.dpi);
        let page = (self.viewport - line).max(1);
        let y = match command {
            SB_LINEUP => self.scroll - line,
            SB_LINEDOWN => self.scroll + line,
            SB_PAGEUP => self.scroll - page,
            SB_PAGEDOWN => self.scroll + page,
            SB_TOP => 0,
            SB_BOTTOM => self.scene.h,
            SB_THUMBTRACK | SB_THUMBPOSITION => {
                let mut info = SCROLLINFO {
                    cbSize: size_of::<SCROLLINFO>() as u32,
                    fMask: SIF_TRACKPOS,
                    ..Default::default()
                };
                if unsafe { GetScrollInfo(hw, SB_VERT, &mut info) }.is_err() {
                    return;
                }
                info.nTrackPos
            }
            _ => return,
        };
        self.scroll_to(hw, y, false);
    }
    fn scroll_wheel(&mut self, hw: HWND, delta: i32) {
        let mut lines = 3u32;
        system_param(SPI_GETWHEELSCROLLLINES, &mut lines);
        self.wheel += delta;
        let detents = self.wheel / WHEEL_DELTA as i32;
        self.wheel %= WHEEL_DELTA as i32;
        let step = if lines == u32::MAX {
            self.viewport
        } else {
            scale(18, self.dpi) * lines.min(100) as i32
        };
        self.scroll_to(hw, self.scroll - detents * step, false);
    }
    fn refresh(&mut self, hw: HWND) {
        self.ticks = (self.ticks + 1) % 40;
        if self.ticks == 0 {
            self.tray = self.tray || add_tray(hw, self.icon);
            if !unsafe { IsWindowVisible(hw) }.as_bool() || unsafe { IsIconic(hw) }.as_bool() {
                return;
            }
            let installed = crate::pack().is_ok();
            if self.view.installed != installed {
                self.view.installed = installed;
                self.layout(hw);
            }
        }
    }
    fn ensure(&mut self, hw: HWND, wnd: HWND) {
        if let Some(c) = self
            .scene
            .children
            .iter()
            .find(|c| c.hwnd == wnd && c.kind != Control::Status)
        {
            let pad = scale(10, self.dpi);
            let low = c.r.bottom - self.viewport + pad;
            let high = c.r.top - pad;
            self.scroll_to(hw, self.scroll.clamp(low.min(high), high), false);
        }
    }
    fn go(&mut self, hw: HWND, request: Request) {
        let focus = match self.action(hw, request) {
            Ok(focus) => focus,
            Err(_) => {
                self.status = FAILED;
                None
            }
        };
        self.layout(hw);
        if let Some(target) = focus {
            if unsafe { IsIconic(hw).as_bool() || !IsWindowVisible(hw).as_bool() } {
                show(hw);
            }
            if let Some(wnd) = self.child(target) {
                self.ensure(hw, wnd);
                let _ = unsafe { SetFocus(Some(wnd)) };
            }
        }
    }
    fn key(&mut self, hw: HWND, msg: &MSG) -> bool {
        if msg.message != WM_KEYDOWN {
            return false;
        }
        let current = unsafe { GetFocus() };
        match msg.wParam.0 as u16 {
            x if x == VK_TAB.0 => {
                let back = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
                let from = self
                    .kind(current)
                    .filter(|c| matches!(c, Control::Button(_) | Control::Edit(_)));
                let Ok(wnd) = (unsafe { GetNextDlgTabItem(self.body, from.map(|_| current), back) }) else {
                    return false;
                };
                self.ensure(hw, wnd);
                let _ = unsafe { SetFocus(Some(wnd)) };
                true
            }
            x if x == VK_RETURN.0 => {
                let a = match self.kind(current) {
                    Some(Control::Edit(f)) => Apply(f),
                    Some(Control::Button(a)) => a,
                    _ => return false,
                };
                self.go(hw, Request::Act(a));
                true
            }
            x if x == VK_NEXT.0 || x == VK_PRIOR.0 => {
                let d = (self.viewport - scale(36, self.dpi)).max(1);
                self.scroll_to(hw, self.scroll + if x == VK_NEXT.0 { d } else { -d }, false);
                true
            }
            _ => false,
        }
    }
}

fn place(wnd: HWND, after: Option<HWND>, r: RECT, flags: SET_WINDOW_POS_FLAGS) {
    let _ = unsafe { SetWindowPos(wnd, after, r.left, r.top, width(r), height(r), flags | SWP_NOACTIVATE) };
}
fn make_control(parent: HWND, kind: Control, text: &str) -> windows::core::Result<HWND> {
    let id = match kind {
        Control::Button(a) => 100 + phrases().position(|(action, _)| a == action).expect("button defined"),
        Control::Label(f) => 200 + f as usize,
        Control::Edit(f) => 210 + f as usize,
        Control::Status => 220,
    };
    let tab = |style: i32| WS_TABSTOP | WINDOW_STYLE(style as u32);
    let (class, style) = match kind {
        Control::Button(_) => (w!("BUTTON"), tab(BS_OWNERDRAW | BS_NOTIFY)),
        Control::Label(_) | Control::Status => (w!("STATIC"), WINDOW_STYLE(0)),
        Control::Edit(f) => (
            w!("EDIT"),
            tab(ES_AUTOHSCROLL | if f.secret() { ES_PASSWORD } else { 0 }),
        ),
    };
    unsafe {
        let wnd = child_window(parent, class, PCWSTR(wide(text).as_ptr()), style, id, None)?;
        if let Control::Edit(field) = kind {
            SendMessageW(wnd, EM_SETLIMITTEXT, Some(WPARAM(field.limit())), None);
        }
        Ok(wnd)
    }
}
fn has_text(hw: HWND, s: &str) -> bool {
    let mut buf = [0u16; 256];
    let len = unsafe { GetWindowTextW(hw, &mut buf) }.max(0) as usize;
    s.encode_utf16().eq(buf[..len].iter().copied())
}
fn shell_open(hw: HWND, target: PCWSTR) -> R {
    let handle = unsafe {
        ShellExecuteW(
            Some(hw),
            w!("open"),
            target,
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if handle.0 as isize > 32 {
        Ok(())
    } else {
        Err("Could not open item".into())
    }
}

thread_local! { static UI: RefCell<Option<Window>> = const { RefCell::new(None) }; }

fn ui<T>(f: impl FnOnce(&mut Window) -> T) -> Option<T> {
    UI.with(|cell| cell.try_borrow_mut().ok()?.as_mut().map(f))
}

const FOCUS: u32 = WM_APP + 3;
const TRAY_ID: u32 = 1;
const TRAY_OPEN: i32 = 1;
const TRAY_EXIT: i32 = 2;
const NIN_KEYSELECT: u32 = NIN_SELECT | 1;

fn show(hw: HWND) {
    unsafe {
        let _ = ShowWindow(hw, if IsIconic(hw).as_bool() { SW_RESTORE } else { SW_SHOW });
        let _ = SetForegroundWindow(hw);
    }
}
fn tray_data(hw: HWND) -> NOTIFYICONDATAW {
    NOTIFYICONDATAW {
        cbSize: std::mem::size_of::<NOTIFYICONDATAW>() as u32,
        hWnd: hw,
        uID: TRAY_ID,
        ..Default::default()
    }
}
fn add_tray(hw: HWND, icon: HICON) -> bool {
    let mut data = tray_data(hw);
    data.uFlags = NIF_MESSAGE | NIF_ICON | NIF_TIP | NIF_SHOWTIP;
    data.uCallbackMessage = TRAY;
    data.hIcon = icon;
    for (out, ch) in data.szTip.iter_mut().zip("WinDive".encode_utf16()) {
        *out = ch;
    }
    unsafe {
        if !Shell_NotifyIconW(NIM_ADD, &data).as_bool() {
            return false;
        }
        data.Anonymous.uVersion = NOTIFYICON_VERSION_4;
        let _ = Shell_NotifyIconW(NIM_SETVERSION, &data);
    }
    true
}
fn tray_menu(hw: HWND, en: bool, wp: WPARAM, event: u32) {
    unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        for (id, label) in [
            (TRAY_OPEN, ("Открыть WinDive", "Open WinDive")),
            (TRAY_EXIT, ("Выход", "Exit")),
        ] {
            let text = wide(tr(en, label));
            let _ = AppendMenuW(menu, MF_STRING, id as usize, PCWSTR(text.as_ptr()));
        }
        let mut pt = POINT {
            x: wp.0 as i16 as i32,
            y: (wp.0 >> 16) as i16 as i32,
        };
        if event != WM_CONTEXTMENU || (pt.x, pt.y) == (-1, -1) {
            let _ = GetCursorPos(&mut pt);
        }
        let _ = SetForegroundWindow(hw);
        let flags = TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY;
        let cmd = TrackPopupMenu(menu, flags, pt.x, pt.y, None, hw, None).0;
        let _ = DestroyMenu(menu);
        let _ = PostMessageW(Some(hw), WM_NULL, WPARAM(0), LPARAM(0));
        match cmd {
            TRAY_OPEN => show(hw),
            TRAY_EXIT => {
                let _ = DestroyWindow(hw);
            }
            _ => (),
        }
    }
}
fn drain(hw: HWND) {
    let request = mailbox().1.try_lock().ok().and_then(|rx| rx.try_recv().ok());
    if let Some(request) = request {
        ui(|s| s.go(hw, request));
    }
}
fn painting(hw: HWND, f: impl FnOnce(HDC, RECT)) {
    unsafe {
        let mut ps = PAINTSTRUCT::default();
        f(BeginPaint(hw, &mut ps), ps.rcPaint);
        let _ = EndPaint(hw, &ps);
    }
}
unsafe extern "system" fn viewport_proc(hw: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_COMMAND | WM_DRAWITEM | WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT | WM_MOUSEWHEEL => {
                if let Ok(parent) = GetParent(hw) {
                    return SendMessageW(parent, msg, Some(wp), Some(lp));
                }
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                painting(hw, |dc, _| {
                    ui(|s| paint(dc, &s.fonts, &s.p, &s.scene, s.scroll, s.viewport, false));
                });
                return LRESULT(0);
            }
            _ => (),
        }
        DefWindowProcW(hw, msg, wp, lp)
    }
}
unsafe extern "system" fn window_proc(hw: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        let child = HWND(lp.0 as _);
        let fallback = || DefWindowProcW(hw, msg, wp, lp);
        match msg {
            WM_GETMINMAXINFO => {
                let dpi = GetDpiForWindow(hw).max(96);
                (*(lp.0 as *mut MINMAXINFO)).ptMinTrackSize = POINT {
                    x: scale(360, dpi),
                    y: scale(320, dpi),
                };
            }
            WM_DPICHANGED => {
                let dpi = (wp.0 & 0xffff) as u32;
                ui(|s| {
                    s.scroll = s.scroll * dpi as i32 / s.dpi as i32;
                    s.dpi = dpi;
                    let old = std::mem::replace(&mut s.fonts, Fonts::new(dpi));
                    for child in &s.scene.children {
                        s.fonts.set(child.hwnd, child.kind);
                    }
                    drop(old);
                });
                place(hw, None, *(lp.0 as *const RECT), SWP_NOZORDER);
                ui(|s| s.layout(hw));
            }
            WM_SIZE => {
                if wp.0 != SIZE_MINIMIZED as usize {
                    ui(|s| s.layout(hw));
                }
            }
            WM_COMMAND if lp.0 != 0 => match (wp.0 >> 16) as u32 {
                BN_CLICKED => {
                    ui(|s| {
                        if let Some(Control::Button(action)) = s.kind(child) {
                            s.go(hw, Request::Act(action));
                        }
                    });
                }
                BN_SETFOCUS | EN_SETFOCUS => {
                    let _ = PostMessageW(Some(hw), FOCUS, WPARAM(0), lp);
                }
                _ => (),
            },
            FOCUS => {
                if GetFocus() == child {
                    ui(|s| s.ensure(hw, child));
                }
            }
            WM_DRAWITEM if lp.0 != 0 => {
                let draw = &*(lp.0 as *const DRAWITEMSTRUCT);
                if ui(|s| s.draw_button(draw)).flatten().is_some() {
                    return LRESULT(1);
                }
                return fallback();
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
                return ui(|s| {
                    let (bg, ink) = match s.kind(child) {
                        Some(Control::Edit(_)) => (s.p.field, s.p.ink),
                        Some(Control::Status) => (s.p.bg, s.p.dim),
                        _ => (s.p.bg, s.p.dim),
                    };
                    let dc = HDC(wp.0 as _);
                    SetTextColor(dc, ink);
                    SetBkColor(dc, bg);
                    SetDCBrushColor(dc, bg);
                    LRESULT(GetStockObject(DC_BRUSH).0 as isize)
                })
                .unwrap_or_else(fallback);
            }
            WM_VSCROLL => {
                ui(|s| s.scroll_bar(hw, SCROLLBAR_COMMAND((wp.0 & 0xffff) as i32)));
            }
            WM_MOUSEWHEEL => {
                ui(|s| s.scroll_wheel(hw, (wp.0 >> 16) as i16 as i32));
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => painting(hw, |dc, r| {
                ui(|s| {
                    fill(dc, r, s.p.bg);
                    fill(dc, rect(0, s.viewport, s.scene.w, scale(1, s.dpi)), s.p.rule);
                });
            }),
            WAKE => drain(hw),
            WM_TIMER if wp.0 == TIMER => {
                crate::tick();
                drain(hw);
                ui(|s| s.refresh(hw));
            }
            TRAY => match (lp.0 & 0xffff) as u32 {
                NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONUP | WM_LBUTTONDBLCLK => show(hw),
                event @ (WM_CONTEXTMENU | WM_RBUTTONUP) => {
                    tray_menu(hw, ui(|s| english(&s.cfg)).unwrap_or(true), wp, event)
                }
                _ => (),
            },
            WM_CLOSE => {
                let hide = ui(|s| {
                    s.forget_key_edits();
                    s.tray
                });
                if hide != Some(true) {
                    return fallback();
                }
                let _ = ShowWindow(hw, SW_HIDE);
            }
            WM_DESTROY => {
                WINDOW.store(0, Ordering::Release);
                let _ = KillTimer(Some(hw), TIMER);
                let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(hw));
                PostQuitMessage(0);
            }
            _ if msg >= 0xc000 && ui(|s| s.taskbar) == Some(msg) => {
                ui(|s| s.tray = add_tray(hw, s.icon));
            }
            _ => return fallback(),
        }
        LRESULT(0)
    }
}

fn child_window(
    parent: HWND,
    class: PCWSTR,
    title: PCWSTR,
    style: WINDOW_STYLE,
    id: usize,
    instance: Option<HINSTANCE>,
) -> windows::core::Result<HWND> {
    let menu = (id != 0).then(|| HMENU(std::ptr::without_provenance_mut(id)));
    let ex = WINDOW_EX_STYLE(0);
    let style = WS_CHILD | style;
    unsafe { CreateWindowExW(ex, class, title, style, 0, 0, 0, 0, Some(parent), menu, instance, None) }
}
fn system_param<T>(action: SYSTEM_PARAMETERS_INFO_ACTION, value: &mut T) {
    let p = (value as *mut T).cast();
    let _ = unsafe { SystemParametersInfoW(action, 0, Some(p), SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0)) };
}
pub fn run() -> R {
    unsafe {
        let instance: HINSTANCE = GetModuleHandleW(None)?.into();
        let icon = LoadIconW(Some(instance), PCWSTR(std::ptr::without_provenance(1)))
            .or_else(|_| LoadIconW(None, IDI_APPLICATION))?;
        let cursor = LoadCursorW(None, IDC_ARROW)?;
        let viewport = WNDCLASSW {
            lpfnWndProc: Some(viewport_proc),
            hInstance: instance,
            hCursor: cursor,
            lpszClassName: VIEWPORT_CLASS,
            ..Default::default()
        };
        let main = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            lpszClassName: CLASS,
            hIcon: icon,
            ..viewport
        };
        if RegisterClassW(&viewport) == 0 {
            return Err(WinError::from_thread().into());
        }
        let result = if RegisterClassW(&main) == 0 {
            Err(WinError::from_thread().into())
        } else {
            let result = run_window(instance, icon);
            let _ = UnregisterClassW(CLASS, Some(instance));
            result
        };
        let _ = UnregisterClassW(VIEWPORT_CLASS, Some(instance));
        result
    }
}
fn run_window(instance: HINSTANCE, icon: HICON) -> R {
    unsafe {
        let dpi = GetDpiForSystem().max(96);
        let (w, h) = (scale(560, dpi), scale(620, dpi));
        let mut work = rect(0, 0, w, h);
        system_param(SPI_GETWORKAREA, &mut work);
        let (w, h) = (w.min(width(work)), h.min(height(work)));
        let pos = CW_USEDEFAULT;
        let ex = WINDOW_EX_STYLE(0);
        let module = Some(instance);
        let hw = CreateWindowExW(ex, CLASS, TITLE, STYLE, pos, pos, w, h, None, None, module, None)?;
        let result = pump(hw, icon, instance);
        if IsWindow(Some(hw)).as_bool() {
            let _ = DestroyWindow(hw);
        }
        UI.with(|s| s.replace(None));
        if let Ok(rx) = mailbox().1.lock() {
            while rx.try_recv().is_ok() {}
        }
        result
    }
}
fn pump(hw: HWND, icon: HICON, instance: HINSTANCE) -> R {
    unsafe {
        SetWindowDisplayAffinity(hw, WDA_EXCLUDEFROMCAPTURE).or_else(|_| SetWindowDisplayAffinity(hw, WDA_MONITOR))?;
        let style = WS_VISIBLE | WS_CLIPCHILDREN;
        let body = child_window(hw, VIEWPORT_CLASS, w!(""), style, 0, Some(instance))?;
        let mut state = Window::new(
            config::load(),
            GetDpiForWindow(hw).max(96),
            icon,
            RegisterWindowMessageW(w!("TaskbarCreated")),
        );
        state.body = body;
        state.tray = add_tray(hw, icon);
        UI.with(|s| s.replace(Some(state)));
        ui(|s| s.layout(hw));
        if SetTimer(Some(hw), TIMER, 50, None) == 0 {
            return Err(WinError::from_thread().into());
        }
        WINDOW.store(hw.0 as isize, Ordering::Release);
        show(hw);
        let mut msg = MSG::default();
        loop {
            match GetMessageW(&mut msg, None, 0, 0).0 {
                -1 => return Err(WinError::from_thread().into()),
                0 => return Ok(()),
                _ => (),
            }
            if (msg.hwnd == hw || IsChild(hw, msg.hwnd).as_bool()) && ui(|s| s.key(hw, &msg)) == Some(true) {
                continue;
            }
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn home_does_not_advertise_a_fixed_dictation_shortcut() {
        let dc = unsafe { CreateCompatibleDC(None) };
        assert!(!dc.is_invalid());
        let fonts = Fonts::new(96);
        let p = Palette::new(false);
        for hotkey in ["Ctrl+Win", "Ctrl+Alt+D"] {
            let cfg = json!({"ui_lang":"ru", "hotkey":hotkey});
            let scene = compose(
                dc,
                &fonts,
                &p,
                96,
                560,
                View {
                    cfg: &cfg,
                    state: ViewState::default(),
                },
            );
            assert!(
                scene
                    .items
                    .iter()
                    .any(|item| matches!(item, Item::Text(_, _, _, s) if s == "Диктовка без интернета"))
            );
            assert!(
                !scene
                    .items
                    .iter()
                    .any(|item| matches!(item, Item::Text(_, _, _, s) if s.contains("Диктовка без интернета ·")))
            );
        }
        let _ = unsafe { DeleteDC(dc) };
    }
    #[test]
    fn offline_phrases_match_controls() {
        for (a, (ru, en)) in phrases() {
            for s in [en, ru] {
                assert_eq!(parse(s), Some(Request::Act(a)), "{s}");
            }
        }
        assert_eq!(
            parse("settings enter api key: test"),
            Some(Request::KeyRequiresManualEntry)
        );
        assert_eq!(parse("how tall is that?"), None);
    }
    #[test]
    fn spoken_preferences_are_exact_local_commands() {
        for (text, group, index) in [
            ("Включи мужской голос!", Voice, 1),
            ("включи женский голос", Voice, 0),
            ("Включи светлую тему.", Theme, 0),
            ("включи темную тему", Theme, 1),
            ("включи тихий режим", Quiet, 0),
        ] {
            assert_eq!(parse(text), Some(Request::Act(Pick(group, index))));
        }
        assert_eq!(parse("включи тихий режим и сбрось память"), None);
    }
    #[test]
    fn mode_flag_stays_in_sync() {
        let mut cfg = json!({"audio":{"fast_live":true,"spoken":false}});
        assert_eq!(mode(&cfg), 1);
        cfg["mode"] = json!("control");
        assert_eq!(mode(&cfg), 0);
        for (i, expected) in MODES.iter().enumerate() {
            preference(&mut cfg, Mode, i);
            assert_eq!(cfg["mode"], *expected);
            assert_eq!(cfg["audio"]["fast_live"], i == 1);
            assert_eq!(mode(&cfg), i);
        }
        cfg["audio"]["fast_live"] = json!(true);
        assert_eq!(mode(&cfg), 2);
        assert_eq!(cfg["audio"]["spoken"], false);
    }
    #[test]
    fn labels_fit_both_pages_at_all_scales() {
        let dc = unsafe { CreateCompatibleDC(None) };
        assert!(!dc.is_invalid());
        let p = Palette::new(false);
        for dpi in [96, 120, 144, 192] {
            let fonts = Fonts::new(dpi);
            for lang in ["en", "ru"] {
                let cfg = json!({"ui_lang":lang,"endpoint":config::PRESETS[0].1,"routes":{"native":true,"router":{"protocol":config::ROUTER_BEARER},"live":{"protocol":"google-live","model_id":"gemini-4-live"}}});
                let variants = [
                    (Page::Home, Step::Provider),
                    (Page::Home, Step::Key),
                    (Page::Home, Step::Done),
                    (Page::Pro, Step::Provider),
                ];
                for (page, step) in variants {
                    let v = View {
                        cfg: &cfg,
                        state: ViewState {
                            page,
                            step,
                            ..Default::default()
                        },
                    };
                    for w in [380, 560, 764] {
                        let scene = compose(dc, &fonts, &p, dpi, scale(w, dpi), v);
                        let labels = scene.items.into_iter().filter_map(|item| match item {
                            Item::Text(r, f, _, s) => Some((r, f, s)),
                            _ => None,
                        });
                        let labels = labels.chain(scene.children.into_iter().filter_map(|c| match c.kind {
                            Control::Button(_) => Some((inset(c.r, scale(8, dpi)), Face::Button, c.caption)),
                            Control::Label(_) => Some((c.r, Face::Small, c.caption)),
                            Control::Edit(_) if !c.caption.is_empty() => Some((c.r, Face::Body, c.caption)),
                            _ => None,
                        }));
                        for (r, face, s) in labels {
                            assert!(r.left >= 0 && r.top >= 0 && r.right <= scene.w && r.bottom <= scene.h);
                            let need = text(dc, fonts.get(face), &s, r, p.ink, true);
                            let available_h = height(r)
                                + if matches!(face, Face::Button) {
                                    2 * scale(8, dpi)
                                } else {
                                    0
                                };
                            assert!(
                                width(need) <= width(r) && height(need) <= available_h,
                                "{dpi} {lang} {w} {s} {need:?} {r:?}"
                            );
                        }
                    }
                }
            }
        }
        let _ = unsafe { DeleteDC(dc) };
    }
    #[test]
    fn home_mode_selection_and_card_backdrop_follow_state() {
        let dc = unsafe { CreateCompatibleDC(None) };
        assert!(!dc.is_invalid());
        let p = Palette::new(false);
        let fonts = Fonts::new(96);
        for (value, selected) in [("control", 0), ("live", 1), ("dictation", 2)] {
            let cfg = json!({"ui_lang":"en", "mode":value});
            let scene = compose(
                dc,
                &fonts,
                &p,
                96,
                560,
                View {
                    cfg: &cfg,
                    state: ViewState::default(),
                },
            );
            for i in 0..3 {
                let child = scene
                    .children
                    .iter()
                    .find(|c| c.kind == Control::Button(Pick(Mode, i)))
                    .unwrap();
                assert_eq!(child.selected, i == selected);
                if i == 0 {
                    assert_eq!(matches!(child.tone, Tone::Accent), selected == 0);
                }
                if i == 1 {
                    assert!(child.backdrop == Some(p.panel));
                }
            }
        }
        let _ = unsafe { DeleteDC(dc) };
    }
}
