//! WinDive 5: native settings, offline command routing, and the editorial gallery.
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
    core::{Error as WinError, PCWSTR, w},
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
}
impl Field {
    fn secret(self) -> bool {
        matches!(self, Self::Key | Self::LiveKey)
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
}
use Act::*;
use Field::*;

// A caption doubles as an offline phrase unless a more descriptive phrase is supplied.
// That phrase also names controls whose visual labels would be ambiguous in UI Automation.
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
    Strings(&'static [&'static str]), // first value is the default
    Switch(bool),                     // On first, then Off; stores the default
}
use Values::{Strings, Switch};
#[derive(Clone, Copy)]
struct Pref(&'static [&'static str], Values);
const MODES: &[&str] = &["control", "live", "dictation"];
const LANGUAGES: &[&str] = &["auto", "ru", "en"];
const GROUPS: &[Group] = &[
    Nav, Mode, Voice, Provider, Engine, Interface, Theme, Quiet, Shortcut, Activation, Speech, Spoken, Hints, Updates,
];
// Indexed by Group, in display order. Only use a distinct phrase when the visible
// caption is ambiguous, provider-branded, or mixes scripts.
const CHOICES: [&[Caption]; Updates as usize + 1] = [
    &[cap(("Главная", "Home")), cap(("Для профи", "Pro settings"))],
    &[
        cap(("Голосовое управление", "Voice control")),
        cap(("Быстрый лайв", "Fast Live")),
        cap(("Диктовка", "Dictation")),
    ],
    &[
        cap(("Женский голос", "Female voice")),
        cap(("Мужской голос", "Male voice")),
    ],
    &[
        Caption(same("RouterAI"), ("провайдер роутер аи", "provider routerai")),
        Caption(same("OpenRouter"), ("провайдер опенроутер", "provider openrouter")),
        Caption(same("DeepSeek"), ("провайдер дипсик", "provider deepseek")),
        Caption(same("OpenCode Go"), ("провайдер опенкод го", "provider opencode go")),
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
    &on_off(
        ("тихий режим включить", "quiet mode on"),
        ("тихий режим выключить", "quiet mode off"),
    ),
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
    &on_off(
        ("озвучку включить", "spoken replies on"),
        ("озвучку выключить", "spoken replies off"),
    ),
    &on_off(("подсказки включить", "hints on"), ("подсказки выключить", "hints off")),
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
    (Apply(Key), cap(("Сохранить ключ", "Save API key"))),
    (Focus(Model), cap(("изменить модель", "edit model id"))),
    (Apply(Model), cap(("Сохранить модель", "Save model ID"))),
    (Focus(LiveModel), cap(("изменить модель лайв", "edit live model"))),
    (Apply(LiveModel), cap(("Сохранить модель лайв", "Save Live model"))),
    (Focus(LiveKey), cap(("ввести ключ лайв", "enter live key"))),
    (Apply(LiveKey), cap(("Сохранить ключ лайв", "Save Live key"))),
    (
        Claude,
        Caption(
            same("Claude / OpenRouter"),
            ("клод через опенроутер", "claude via openrouter"),
        ),
    ),
    (Task("preview"), cap(("Прослушать голос", "Preview voice"))),
    (Task("download"), cap(("Скачать модели", "Download models"))),
    (Task("diagnostics"), cap(("Диагностика", "Run diagnostics"))),
    (Task("update"), cap(("Проверить обновления", "Check for updates"))),
    (Folder, cap(("Папка моделей", "Models folder"))),
    (
        Guide,
        Caption(same("windive.sayyar.space ↗"), ("открыть инструкцию", "open guide")),
    ),
    (Reset, cap(("Сбросить память", "Reset memory"))),
];
const ALIASES: &[(Act, Text)] = &[
    (Pick(Nav, 0), ("открыть главную", "open home")),
    (Pick(Nav, 1), ("открыть настройки", "open settings")),
    (Pick(Nav, 1), ("настройки", "settings")),
    (Pick(Mode, 0), ("управление", "control mode")),
    (Pick(Mode, 2), ("режим диктовки", "dictation mode")),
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
            // Preserve the ID's case; never slice the original string by a folded byte offset.
            let tail = &words[prefix.split_whitespace().count()..];
            return Some(match tail {
                [id] if model_id(id) => Request::Model(field, (*id).into()),
                _ => Request::InvalidModel,
            });
        }
    }
    // Consume attempted spoken credentials without queuing, displaying, or forwarding them.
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
        // The timer also drains the mailbox if the OS message queue is full.
        let _ = unsafe { PostMessageW(Some(HWND(hwnd as _)), WAKE, WPARAM(0), LPARAM(0)) };
    }
    // A recognized utterance is never cloud input, even during shutdown or overload.
    true
}

const ENGINES: [(&str, &str, &str, &str); 2] = [
    ("google", "google-live", GOOGLE_WS, "gemini-4-live"),
    ("openai", "openai-realtime", OPENAI_WS, "gpt-realtime"),
];
fn native(c: &Value) -> usize {
    if c["routes"]["native"] == true {
        if c["routes"]["live"]["protocol"] == ENGINES[1].1 {
            2
        } else {
            1
        }
    } else {
        0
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
            // Never carry a Live credential or endpoint to a different provider.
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
        _ => (unsafe { GetUserDefaultUILanguage() } & 0x03ff) != 0x19, // LANG_RUSSIAN
    }
}
fn provider(c: &Value) -> Option<usize> {
    let url = c["endpoint"].as_str()?.trim_end_matches('/');
    config::PRESETS
        .iter()
        .position(|(_, endpoint, _)| url == endpoint.trim_end_matches('/'))
}
fn key_saved(v: &Value) -> bool {
    v.as_str().is_some_and(|s| !s.trim().is_empty())
}

// The scene has no HWND dependencies: the same physical-pixel layout feeds both render paths.
const ACCENT: COLORREF = rgb(250, 22, 34);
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
    ink: COLORREF,
    dim: COLORREF,
    rule: COLORREF,
    red: COLORREF,
}
impl Palette {
    fn backgrounds(&self) -> [COLORREF; 3] {
        [self.panel, self.field, self.bg]
    }
    fn new(light: bool) -> Self {
        let [bg, panel, field, ink, dim, rule] = if light {
            [244, 255, 250, 20, 84, 151]
        } else {
            [18, 28, 23, 247, 179, 113]
        }
        .map(gray);
        let red = if light { rgb(186, 10, 23) } else { rgb(255, 111, 119) };
        Self {
            bg,
            panel,
            field,
            ink,
            dim,
            rule,
            red,
        }
    }
}
#[derive(Clone, Copy)]
enum Face {
    Hero,
    Section,
    Body,
    Button,
    Index,
}
const FACES: [(&str, i32, i32); 5] = [
    ("Georgia", 47, 400),
    ("Georgia", 23, 400),
    ("Segoe UI", 15, 400),
    ("Segoe UI", 15, 600),
    ("Consolas", 14, 700),
];
struct Fonts([HFONT; 5]);
impl Fonts {
    fn new(dpi: u32) -> Self {
        Self(FACES.map(|(name, h, weight)| {
            let mut request = LOGFONTW {
                lfHeight: -scale(h, dpi),
                lfWeight: weight,
                lfCharSet: DEFAULT_CHARSET,
                lfQuality: CLEARTYPE_QUALITY,
                ..Default::default()
            };
            for (to, from) in request.lfFaceName.iter_mut().zip(name.encode_utf16()) {
                *to = from;
            }
            unsafe { CreateFontIndirectW(&request) }
        }))
    }
    fn set(&self, wnd: HWND, kind: Control) {
        let face = if matches!(kind, Control::Button(_)) {
            Face::Button
        } else {
            Face::Body
        };
        unsafe { SendMessageW(wnd, WM_SETFONT, Some(WPARAM(self.0[face as usize].0 as usize)), None) };
    }
}
impl Drop for Fonts {
    fn drop(&mut self) {
        for f in self.0 {
            if !f.is_invalid() {
                let _ = unsafe { DeleteObject(f.into()) };
            }
        }
    }
}
fn scale(v: i32, dpi: u32) -> i32 {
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
fn fill(dc: HDC, r: RECT, color: COLORREF) {
    unsafe {
        let brush = CreateSolidBrush(color);
        FillRect(dc, &r, brush);
        let _ = DeleteObject(brush.into());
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
        DrawTextW(
            dc,
            &mut value,
            &mut r,
            if measure { flags | DT_CALCRECT } else { flags },
        );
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
    Shape(RECT, COLORREF),
    Text(RECT, Face, COLORREF, String),
}
struct Child {
    kind: Control,
    hwnd: HWND,
    r: RECT,
    caption: String,
    selected: bool,
    primary: bool,
}
impl Child {
    fn new(kind: Control, r: RECT, caption: impl Into<String>) -> Self {
        Self {
            kind,
            hwnd: HWND::default(),
            r,
            caption: caption.into(),
            selected: false,
            primary: false,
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
const EDIT_HEIGHT: i32 = 40;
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
        let font = self.fonts.0[face as usize];
        text(self.dc, font, s, rect(0, 0, w, 0), self.p.ink, true)
    }
    fn label(&mut self, face: Face, color: COLORREF, s: &str) {
        let h = height(self.measure(face, s, self.w)) + self.s(3);
        let r = rect(self.x, self.y, self.w, h);
        self.scene.items.push(Item::Text(r, face, color, s.into()));
        self.y += h;
    }
    fn line(&mut self) {
        let r = rect(self.x, self.y, self.w, self.s(1));
        self.scene.items.push(Item::Shape(r, self.p.rule));
        self.gap(1);
    }
    fn cards(&mut self, cards: &[Card]) {
        for Card(index, category, title, body) in cards {
            let (x, y, w) = (self.x, self.y, self.w);
            let slot = self.scene.items.len();
            self.scene.items.push(Item::Shape(RECT::default(), self.p.panel));
            self.line();
            let pad = self.s(18);
            (self.x, self.w) = (x + pad, w - pad * 2);
            self.gap(13);
            let category = tr(self.en, *category);
            self.label(Face::Index, self.p.red, &format!("{index:02}   /   {category}"));
            self.label(Face::Section, self.p.ink, tr(self.en, *title));
            self.gap(9);
            body(self);
            self.gap(16);
            self.scene.items[slot] = Item::Shape(rect(x, y, w, self.y - y), self.p.panel);
            (self.x, self.w) = (x, w);
            self.gap(16);
        }
    }
    fn columns(&mut self, left: &[Card], right: &[Card]) {
        if self.w < self.s(700) {
            self.cards(left);
            self.cards(right);
            return;
        }
        let (x, y, w) = (self.x, self.y, self.w);
        let gap = self.s(16);
        self.w = (w - gap) / 2;
        self.cards(left);
        let end = self.y;
        self.x += self.w + gap;
        (self.y, self.w) = (y, x + w - self.x);
        self.cards(right);
        (self.x, self.y, self.w) = (x, self.y.max(end), w);
    }
    fn buttons(&mut self, actions: impl Iterator<Item = Act>, primary: Option<Act>, alternate: Option<(Act, Text)>) {
        let buttons: Vec<_> = actions
            .map(|a| {
                let text = alternate
                    .filter(|(id, _)| *id == a)
                    .map_or_else(|| caption(a).0, |(_, label)| label);
                let selected = matches!(a, Pick(g, i) if self.view.selected(g) == Some(i));
                (a, tr(self.en, text), selected, primary == Some(a))
            })
            .collect();
        let (gap, pad) = (self.s(8), 2 * self.s(14));
        let max = (((self.w + gap) / self.s(144)).max(1) as usize).min(buttons.len());
        let cell = |count| (self.w + gap) / count as i32 - gap;
        let fits = |w| {
            buttons
                .iter()
                .all(|&(_, s, _, _)| width(self.measure(Face::Button, s, w - pad)) <= w - pad)
        };
        let count = (2..=max).rev().find(|&n| fits(cell(n))).unwrap_or(1);
        let w = cell(count);
        for row in buttons.chunks(count) {
            let measure = |&(_, s, _, _)| height(self.measure(Face::Button, s, w - pad)) + self.s(18);
            let h = row.iter().map(measure).fold(self.s(40), i32::max);
            for (i, &(a, s, selected, hot)) in row.iter().enumerate() {
                let r = rect(self.x + i as i32 * (w + gap), self.y, w, h);
                let mut child = Child::new(Control::Button(a), r, s);
                (child.selected, child.primary) = (selected, hot);
                self.scene.children.push(child);
            }
            self.y += h + gap;
        }
    }
    fn rows(&mut self, rows: &[Row]) {
        for &row in rows {
            let label = |t| tr(self.en, t);
            match row {
                Gap(n) => self.gap(n),
                Body(s) => self.label(Face::Body, self.p.dim, label(s)),
                Index(s) => self.label(Face::Index, self.p.red, label(s)),
                Commands(actions) => self.buttons(actions.iter().copied(), None, None),
                Choices(group, title, limit, extra) => {
                    if !title.0.is_empty() {
                        self.label(Face::Body, self.p.ink, tr(self.en, title));
                    }
                    let actions = (0..limit.min(group.captions().len())).map(|i| Pick(group, i));
                    self.buttons(actions.chain(extra.iter().copied()), None, None);
                }
                Input(field, title) => {
                    let label = label(title);
                    let lh = height(self.measure(Face::Body, label, self.w)) + self.s(4);
                    let eh = self.s(EDIT_HEIGHT);
                    // Secrets never enter the scene, accessible names, or gallery.
                    let value = if field.secret() {
                        ""
                    } else {
                        at(self.view.cfg, field.path()).as_str().unwrap_or("")
                    };
                    self.scene.children.extend([
                        Child::new(Control::Label(field), rect(self.x, self.y, self.w, lh), label),
                        Child::new(Control::Edit(field), rect(self.x, self.y + lh, self.w, eh), value),
                    ]);
                    self.y += lh + eh + self.s(8);
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
enum Row {
    Gap(i32),
    Index(Text),
    Body(Text),
    Commands(&'static [Act]),
    Choices(Group, Text, usize, &'static [Act]),
    Input(Field, Text),
}
use Row::*;
const fn choices(group: Group, title: Text) -> Row {
    Choices(group, title, usize::MAX, &[])
}
struct Card(u8, Text, Text, fn(&mut Flow<'_>));
const HOME_LEFT: &[Card] = &[
    Card(1, ("РЕЖИМ", "MODE"), ("Выберите режим", "Choose a mode"), mode_card),
    Card(
        2,
        ("ГОЛОС", "VOICE"),
        ("Голос GigaEdge", "GigaEdge voice"),
        |f| f.rows(&VOICE_ROWS),
    ),
];
const HOME_RIGHT: &[Card] = &[
    Card(3, ("МОДЕЛИ", "MODELS"), ("Локальная речь", "Local speech"), models_card),
    Card(
        4,
        ("ПОДКЛЮЧЕНИЕ", "CONNECTION"),
        ("Настройка ключа", "API key setup"),
        key_card,
    ),
];
const PRO_LEFT: &[Card] = &[
    Card(
        1,
        ("ПРОФИЛЬ", "PROFILE"),
        ("Провайдер и модель", "Provider and model"),
        |f| f.rows(PROFILE_ROWS),
    ),
    Card(2, same("LIVE"), ("Движок разговора", "Conversation engine"), live_card),
];
const PRO_RIGHT: &[Card] = &[
    Card(
        3,
        ("РАБОЧЕЕ МЕСТО", "WORKSPACE"),
        ("Управление и вид", "Controls and appearance"),
        |f| f.rows(WORKSPACE_ROWS),
    ),
    Card(
        4,
        ("ЗВУК", "AUDIO"),
        ("Речь и подсказки", "Speech and hints"),
        |f| f.rows(AUDIO_ROWS),
    ),
];
const MAINTENANCE: &[Card] = &[Card(
    5,
    ("ОБСЛУЖИВАНИЕ", "MAINTENANCE"),
    ("На этом устройстве", "On this device"),
    maintenance_card,
)];
const VOICE_ROWS: [Row; 2] = [
    Choices(Voice, same(""), 2, &[Task("preview")]),
    Body(("Синтез речи на устройстве.", "Speech synthesis runs on this device.")),
];
const PROFILE_ROWS: &[Row] = &[
    Body(("У каждого провайдера свой ключ.", "Each provider has its own key.")),
    Gap(8),
    Choices(Provider, same(""), usize::MAX, &[Claude]),
    Input(Model, ("ID модели ответа", "Reply model ID")),
    Commands(&[Apply(Model), Focus(Key)]),
];
const WORKSPACE_ROWS: &[Row] = &[
    choices(Interface, ("Интерфейс", "Interface")),
    choices(Theme, ("Тема", "Theme")),
    choices(Quiet, ("Тихий оверлей", "Quiet overlay")),
    choices(Shortcut, ("Клавиши диктовки", "Dictation shortcut")),
    choices(Activation, ("Активация Ctrl + Win", "Ctrl + Win activation")),
];
const AUDIO_ROWS: &[Row] = &[
    choices(Speech, ("Язык речи", "Speech language")),
    choices(Spoken, ("Озвучивать ответы", "Speak replies")),
    choices(Hints, ("Подсказки", "Hints")),
];
fn mode_card(f: &mut Flow<'_>) {
    f.rows(&[choices(Mode, same(""))]);
    let description = match mode(f.view.cfg) {
        1 => ("Разговор с голосовым ответом.", "Conversation with spoken replies."),
        2 => (
            "Преобразует речь в текст в активном поле.",
            "Turns speech into text in the focused field.",
        ),
        _ => (
            "Голосовые команды для Windows, без ключа.",
            "Voice commands for Windows, no key required.",
        ),
    };
    f.rows(&[Body(description), Gap(7)]);
    f.label(Face::Index, f.p.ink, "Ctrl + Win  /  Ctrl + Alt + D");
}
fn models_card(f: &mut Flow<'_>) {
    let (title, description) = if f.view.state.installed {
        (
            ("●  ПАКЕТ НАЙДЕН", "●  PACK FOUND"),
            (
                "GigaAM v4 и GigaEdge в папке моделей.",
                "GigaAM v4 and GigaEdge in the models folder.",
            ),
        )
    } else {
        (
            ("○  НУЖНЫ МОДЕЛИ", "○  MODELS NEEDED"),
            (
                "Загрузите пакет Giga, чтобы распознавать речь без сети.",
                "Download the Giga pack for offline recognition.",
            ),
        )
    };
    f.rows(&[Index(title), Body(description), Gap(9), Commands(&[Task("download")])]);
}
const WIZARD: &[Text] = &[
    ("ШАГ 1 ИЗ 3  ·  ПРОВАЙДЕР", "STEP 1 OF 3  ·  PROVIDER"),
    ("ШАГ 2 ИЗ 3  ·  КЛЮЧ", "STEP 2 OF 3  ·  KEY"),
    ("ШАГ 3 ИЗ 3  ·  ГОТОВО", "STEP 3 OF 3  ·  READY"),
];
fn key_card(f: &mut Flow<'_>) {
    let v = f.view.state;
    f.rows(&[Index(WIZARD[v.step as usize])]);
    match v.step {
        Step::Provider => {
            let body = if key_saved(&f.view.cfg["key"]) {
                ("Ключ текущего профиля сохранён.", "The active profile has a saved key.")
            } else {
                (
                    "Выберите сервис для ответов в Live. Для локальных команд ключ не нужен.",
                    "Choose a service for Live replies. Local commands do not need a key.",
                )
            };
            f.rows(&[Body(body), Gap(6), Choices(Provider, same(""), 3, &[])]);
        }
        Step::Key => {
            f.label(Face::Button, f.p.ink, tr(f.en, caption(Pick(Provider, v.draft)).0));
            let body = if v.draft_saved {
                (
                    "Пустое поле сохраняет прежний ключ.",
                    "Leave the field blank to keep the saved key.",
                )
            } else if v.draft == 6 {
                (
                    "Для локального сервера ключ необязателен.",
                    "The local server does not require a key.",
                )
            } else {
                (
                    "Вставьте ключ вручную. Он скрыт и сохраняется средствами Windows.",
                    "Paste your key. It is masked and stored using Windows protection.",
                )
            };
            f.rows(&[Body(body), Gap(7), Input(Key, ("Ключ API", "API key"))]);
            f.buttons([Apply(Key), Setup].into_iter(), Some(Apply(Key)), None);
        }
        Step::Done => {
            let body = (
                "Профиль сохранён на этом устройстве. Для разговора выберите Быстрый Live.",
                "Your profile is saved on this device. Choose Fast Live to start a conversation.",
            );
            f.rows(&[Body(body), Gap(7)]);
            let another = (Setup, ("Настроить другой ключ", "Set up another key"));
            f.buttons([Finish, Setup].into_iter(), Some(Finish), Some(another));
        }
    }
    f.rows(&[Commands(&[Guide])]);
}
fn live_card(f: &mut Flow<'_>) {
    f.rows(&[choices(Engine, same(""))]);
    if native(f.view.cfg) == 0 {
        f.rows(&[Body((
            "Распознавание и синтез на устройстве; текст запроса — выбранному провайдеру.",
            "Recognition and synthesis stay on this device; prompt text goes to the selected provider.",
        ))]);
        return;
    }
    let label = if key_saved(at(f.view.cfg, LiveKey.path())) {
        ("Ключ Live (сохранён)", "Live key (saved)")
    } else {
        ("Ключ API для Live", "Live API key")
    };
    f.rows(&[
        Body((
            "В режиме Live звук отправляется выбранному сервису.",
            "Live mode sends audio to the selected service.",
        )),
        Gap(6),
        Input(LiveModel, ("ID модели Live", "Live model ID")),
        Commands(&[Apply(LiveModel)]),
        Input(LiveKey, label),
        Commands(&[Apply(LiveKey)]),
    ]);
}
fn maintenance_card(f: &mut Flow<'_>) {
    f.rows(&[Commands(&[Folder, Reset, Task("diagnostics")])]);
    if !cfg!(feature = "microsoft-store") {
        let title = (
            "Проверять подписанные обновления автоматически",
            "Check for signed updates automatically",
        );
        f.rows(&[choices(Updates, title), Commands(&[Task("update")])]);
    }
}
fn compose(dc: HDC, fonts: &Fonts, p: &Palette, dpi: u32, w: i32, view: View<'_>) -> Scene {
    let en = english(view.cfg);
    let margin = scale(if w < scale(620, dpi) { 16 } else { 32 }, dpi);
    let content = (w - margin * 2).min(scale(1120, dpi));
    let scene = Scene {
        items: vec![Item::Shape(rect(0, 0, w, scale(4, dpi)), ACCENT)],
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
        y: 0,
        en,
    };
    f.rows(&[
        Gap(22),
        Index(("WINDIVE   /   ГОЛОСОВАЯ СТАНЦИЯ", "WINDIVE   /   VOICE WORKSTATION")),
    ]);
    let (title, description, left, right) = if view.state.page == Page::Home {
        (
            "WinDive",
            (
                "Голос, текст и управление Windows — в одном месте.",
                "Voice, text, and Windows control in one place.",
            ),
            HOME_LEFT,
            HOME_RIGHT,
        )
    } else {
        (
            tr(en, caption(Pick(Nav, 1)).0),
            (
                "Провайдеры, звук и настройки рабочего места.",
                "Providers, audio, and workspace preferences.",
            ),
            PRO_LEFT,
            PRO_RIGHT,
        )
    };
    f.label(Face::Hero, p.ink, title);
    f.rows(&[Body(description), Gap(12), choices(Nav, same("")), Gap(4)]);
    f.line();
    f.gap(16);
    f.columns(left, right);
    if view.state.page == Page::Pro {
        f.cards(MAINTENANCE);
    }
    f.line();
    f.rows(&[
        Gap(10),
        Body((
            "Голосовые команды для настроек работают офлайн.",
            "Voice commands for settings work offline.",
        )),
    ]);
    f.label(Face::Index, p.dim, &format!("WINDIVE    /    {VERSION}"));
    f.gap(18);
    f.scene.h = f.y;
    f.scene
}

fn button_paint(dc: HDC, fonts: &Fonts, p: &Palette, dpi: u32, r: RECT, cap: &str, flags: (bool, bool, bool, bool)) {
    let (chosen, hot, down, focused) = flags;
    let edge = scale(1, dpi);
    fill(dc, r, if chosen || hot { ACCENT } else { p.rule });
    fill(
        dc,
        inset(r, edge),
        if hot {
            if down { rgb(212, 13, 25) } else { ACCENT }
        } else if down {
            p.bg
        } else {
            p.field
        },
    );
    if chosen && !hot {
        fill(dc, rect(r.left, r.top, scale(4, dpi), height(r)), ACCENT);
    }
    let mut label = inset(r, scale(14, dpi));
    let h = height(text(dc, fonts.0[Face::Button as usize], cap, label, p.ink, true));
    label.top = r.top + (height(r) - h) / 2;
    label.bottom = label.top + h + edge;
    text(
        dc,
        fonts.0[Face::Button as usize],
        cap,
        label,
        if hot { gray(0) } else { p.ink },
        false,
    );
    if focused {
        let _ = unsafe { DrawFocusRect(dc, &inset(r, scale(4, dpi))) };
    }
}
fn paint(dc: HDC, fonts: &Fonts, p: &Palette, scene: &Scene, scroll: i32, viewport: i32, gallery: bool) {
    fill(dc, rect(0, 0, scene.w, viewport), p.bg);
    for item in &scene.items {
        match item {
            Item::Shape(r, color) => fill(dc, shift(*r, -scroll), *color),
            Item::Text(r, face, color, s) => {
                text(dc, fonts.0[*face as usize], s, shift(*r, -scroll), *color, false);
            }
        }
    }
    if gallery {
        let body = fonts.0[Face::Body as usize];
        for child in &scene.children {
            let Child {
                kind,
                caption,
                r,
                selected,
                primary,
                ..
            } = child;
            match kind {
                Control::Button(_) => button_paint(
                    dc,
                    fonts,
                    p,
                    scene.dpi,
                    *r,
                    caption,
                    (*selected, *primary, false, false),
                ),
                Control::Label(_) => {
                    text(dc, body, caption, *r, p.ink, false);
                }
                Control::Edit(_) => {
                    fill(dc, *r, p.rule);
                    fill(dc, inset(*r, scale(1, scene.dpi)), p.field);
                    text(dc, body, caption, inset(*r, scale(8, scene.dpi)), p.ink, false);
                }
                Control::Status => (),
            }
        }
    }
}
pub fn gallery(dir: &Path) -> R {
    std::fs::create_dir_all(dir)?;
    for (dpi, suffix) in [(96, ""), (120, "-125"), (144, "-150"), (192, "-200")] {
        let (w, fonts) = (scale(1060, dpi), Fonts::new(dpi));
        for (theme, light) in [("light", true), ("dark", false)] {
            let p = Palette::new(light);
            for lang in ["en", "ru"] {
                let cfg = json!({"ui_lang":lang, "light":light, "endpoint":config::PRESETS[0].1, "model":config::PRESETS[0].2,
                    "routes":{"native":true,"live":{"protocol":"google-live","model_id":"gemini-4-live"}}});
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
const CHOOSE_ENGINE: Text = (
    "Сначала выберите нативный движок Live.",
    "Choose a native Live engine first.",
);

fn draft_config(index: usize) -> R<Value> {
    let mut c = config::load()?;
    if provider(&c) != Some(index) {
        // These are workspace preferences, not provider account settings.
        let prefs = ["light", "activation"].map(|k| (k, c[k].clone()));
        config::select(&mut c, index)?;
        for (key, value) in prefs {
            c[key] = value;
        }
        // The Live route is per endpoint; the live-provider marker is global.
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
    brushes: [HBRUSH; 3],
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
impl Drop for Window {
    fn drop(&mut self) {
        for brush in self.brushes {
            let _ = unsafe { DeleteObject(brush.into()) };
        }
    }
}
impl Window {
    fn new(cfg: R<Value>, dpi: u32, icon: HICON, taskbar: u32) -> Self {
        let status = if cfg.is_ok() {
            ("Офлайн-команды настроек готовы.", "Offline settings commands ready.")
        } else {
            FAILED
        };
        let cfg = cfg.unwrap_or_else(|_| json!({}));
        let p = Palette::new(cfg["light"].as_bool().unwrap_or(true));
        let brushes = p.backgrounds().map(|col| unsafe { CreateSolidBrush(col) });
        Self {
            cfg,
            status,
            p,
            brushes,
            fonts: Fonts::new(dpi),
            view: ViewState {
                voice: memory::voice(),
                installed: crate::pack().is_ok(),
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
    }
    fn remove(&mut self, kind: Control) {
        if let Some(i) = self.scene.children.iter().position(|c| c.kind == kind) {
            let child = self.scene.children.remove(i);
            let _ = unsafe { DestroyWindow(child.hwnd) };
        }
    }

    fn start_key(&mut self, index: usize, claude: bool) -> R<Control> {
        let c = draft_config(index)?;
        self.forget_key_edits();
        (self.view.page, self.view.step, self.view.draft) = (Page::Home, Step::Key, index);
        (self.view.draft_saved, self.claude) = (key_saved(&c["key"]), claude);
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
        let mut c = if field == Key {
            draft_config(self.view.draft)?
        } else {
            config::load()?
        };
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
        } else if field == LiveKey || (self.view.draft != 6 && !key_saved(&c["key"])) {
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
        if field == Key {
            self.view.step = Step::Done;
        }
        Ok(())
    }
    fn focus_key(&mut self) -> R<Control> {
        if (self.view.page, self.view.step) == (Page::Home, Step::Key) {
            return Ok(Control::Edit(Key));
        }
        if let Some(i) = provider(&self.cfg) {
            return self.start_key(i, false);
        }
        (self.view.page, self.view.step, self.status) = (Page::Home, Step::Provider, CHOOSE_PROVIDER);
        Ok(Control::Button(Pick(Provider, 0)))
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
            Pick(Provider, i) => self.start_key(i, false)?,
            Claude => self.start_key(1, true)?,
            Setup => {
                self.clear(Key);
                (self.view.page, self.view.step) = (Page::Home, Step::Provider);
                Control::Button(Pick(Provider, provider(&self.cfg).filter(|i| *i < 3).unwrap_or(0)))
            }
            Finish => {
                if self.view.step != Step::Done {
                    return self.notice(("Сначала сохраните профиль.", "Save the profile first."));
                }
                self.scroll = 0;
                Control::Button(Pick(Nav, 0))
            }
            Focus(Key) => self.focus_key()?,
            Focus(field) => {
                if field != Model && native(&self.cfg) == 0 {
                    return self.notice(CHOOSE_ENGINE);
                }
                self.view.page = Page::Pro;
                Control::Edit(field)
            }
            Apply(field) => {
                if field == Key && self.view.step != Step::Key {
                    return self.notice(CHOOSE_PROVIDER);
                }
                let Some(s) = self.read(field) else {
                    return self.notice(("Сначала откройте поле настройки.", "Open the settings field first."));
                };
                self.write_field(field, s.trim())?;
                if field == Key && self.view.step == Step::Done {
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
                    (self.view.page, self.scroll) = (page, 0);
                }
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
        let light = self.cfg["light"].as_bool().unwrap_or(true);
        let p = Palette::new(light);
        if p.bg != self.p.bg {
            self.p = p;
            for brush in self.brushes {
                let _ = unsafe { DeleteObject(brush.into()) };
            }
            self.brushes = self.p.backgrounds().map(|c| unsafe { CreateSolidBrush(c) });
        }
        let dc = unsafe { GetDC(Some(hw)) };
        if dc.is_invalid() {
            return;
        }
        let mut old = std::mem::take(&mut self.scene.children);
        self.scene = compose(
            dc,
            &self.fonts,
            &self.p,
            self.dpi,
            width(client),
            View {
                cfg: &self.cfg,
                state: self.view,
            },
        );
        let en = english(&self.cfg);
        let s = |n| scale(n, self.dpi);
        let status = tr(en, self.status);
        let status_w = width(client) - 2 * s(14);
        let font = self.fonts.0[Face::Body as usize];
        let r = text(dc, font, status, rect(0, 0, status_w, 0), self.p.dim, true);
        let status_h = s(51).max(height(r) + s(8));
        unsafe { ReleaseDC(Some(hw), dc) };
        self.viewport = (height(client) - status_h).max(1);
        place(self.body, None, rect(0, 0, width(client), self.viewport), SWP_NOZORDER);
        let r = rect(s(14), self.viewport, status_w, status_h);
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
        // Clip with the viewport rather than hiding HWNDs: offscreen controls stay in the UIA tree.
        // Preserve label/edit adjacency in the native sibling order for accessible edit names.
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
        let flags = (
            child.selected,
            child.primary || state(ODS_HOTLIGHT),
            state(ODS_SELECTED),
            state(ODS_FOCUS),
        );
        button_paint(
            draw.hDC,
            &self.fonts,
            &self.p,
            self.dpi,
            draw.rcItem,
            &child.caption,
            flags,
        );
        Some(())
    }
    fn scroll_bar(&mut self, hw: HWND, command: SCROLLBAR_COMMAND) {
        let line = scale(38, self.dpi);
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
    let (class, style, ex) = match kind {
        Control::Button(_) => (
            w!("BUTTON"),
            WS_TABSTOP | WINDOW_STYLE((BS_OWNERDRAW | BS_NOTIFY) as u32),
            WINDOW_EX_STYLE(0),
        ),
        Control::Label(_) | Control::Status => (w!("STATIC"), WINDOW_STYLE(0), WINDOW_EX_STYLE(0)),
        Control::Edit(f) => {
            let pass = if f.secret() { ES_PASSWORD } else { 0 };
            (
                w!("EDIT"),
                WS_TABSTOP | WINDOW_STYLE((ES_AUTOHSCROLL | pass) as u32),
                WS_EX_CLIENTEDGE,
            )
        }
    };
    unsafe {
        let wnd = child_window(parent, class, PCWSTR(wide(text).as_ptr()), style, ex, id, None)?;
        if let Control::Edit(field) = kind {
            SendMessageW(wnd, EM_SETLIMITTEXT, Some(WPARAM(field.limit())), None);
        }
        Ok(wnd)
    }
}
fn has_text(hw: HWND, s: &str) -> bool {
    // Called only for labels and buttons, never for passwords.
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

// Win32 calls can synchronously reenter the window procedure. Only the outer call
// may mutate the scene; reentrant drawing uses the standard control fallback.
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
    // A bounded batch leaves room for input and WM_TIMER even with a busy producer.
    for _ in 0..32 {
        let request = mailbox().1.lock().ok().and_then(|rx| rx.try_recv().ok());
        let Some(request) = request else {
            break;
        };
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
                    y: scale(270, dpi),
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
                    // Focus notifications can fire inside layout/SetFocus.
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
                    let i = match s.kind(child) {
                        Some(Control::Edit(_)) => 1,
                        Some(Control::Status) => 2,
                        _ => 0,
                    };
                    let dc = HDC(wp.0 as _);
                    SetTextColor(dc, if i == 2 { s.p.dim } else { s.p.ink });
                    SetBkColor(dc, s.p.backgrounds()[i]);
                    LRESULT(s.brushes[i].0 as isize)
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
                if ui(|s| {
                    s.forget_key_edits();
                    s.tray
                }) == Some(true)
                {
                    let _ = ShowWindow(hw, SW_HIDE);
                } else {
                    return fallback();
                }
            }
            WM_DESTROY => {
                WINDOW.store(0, Ordering::Release);
                let _ = KillTimer(Some(hw), TIMER);
                let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(hw));
                PostQuitMessage(0);
            }
            _ => {
                if msg < 0xc000
                    || ui(|s| {
                        if msg != s.taskbar {
                            return false;
                        }
                        s.tray = add_tray(hw, s.icon);
                        true
                    }) != Some(true)
                {
                    return fallback();
                }
            }
        }
        LRESULT(0)
    }
}

fn child_window(
    parent: HWND,
    class: PCWSTR,
    title: PCWSTR,
    style: WINDOW_STYLE,
    ex: WINDOW_EX_STYLE,
    id: usize,
    instance: Option<HINSTANCE>,
) -> windows::core::Result<HWND> {
    let menu = (id != 0).then(|| HMENU(std::ptr::without_provenance_mut(id)));
    unsafe {
        CreateWindowExW(
            ex,
            class,
            title,
            WS_CHILD | style,
            0,
            0,
            0,
            0,
            Some(parent),
            menu,
            instance,
            None,
        )
    }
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
        let (w, h) = (scale(1060, dpi), scale(760, dpi));
        let mut work = rect(0, 0, w, h);
        system_param(SPI_GETWORKAREA, &mut work);
        let (w, h) = (w.min(width(work)), h.min(height(work)));
        let pos = CW_USEDEFAULT;
        let ex = WINDOW_EX_STYLE(0);
        let hw = CreateWindowExW(
            ex,
            CLASS,
            TITLE,
            STYLE,
            pos,
            pos,
            w,
            h,
            None,
            None,
            Some(instance),
            None,
        )?;
        let result = pump(hw, icon, instance);
        if IsWindow(Some(hw)).as_bool() {
            let _ = DestroyWindow(hw);
        }
        UI.with(|s| s.replace(None));
        // Discard commands queued during the previous GUI lifetime.
        if let Ok(rx) = mailbox().1.lock() {
            while rx.try_recv().is_ok() {}
        }
        result
    }
}

fn pump(hw: HWND, icon: HICON, instance: HINSTANCE) -> R {
    unsafe {
        SetWindowDisplayAffinity(hw, WDA_EXCLUDEFROMCAPTURE).or_else(|_| SetWindowDisplayAffinity(hw, WDA_MONITOR))?;
        let style = WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN;
        let body = child_window(hw, VIEWPORT_CLASS, w!(""), style, WINDOW_EX_STYLE(0), 0, Some(instance))?;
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
                let cfg = json!({"ui_lang":lang,"endpoint":config::PRESETS[0].1,"routes":{"native":true,"live":{"protocol":"google-live","model_id":"gemini-4-live"}}});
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
                    for w in [320, 764, 1060] {
                        let scene = compose(dc, &fonts, &p, dpi, scale(w, dpi), v);
                        let labels = scene.items.into_iter().filter_map(|item| match item {
                            Item::Text(r, f, _, s) => Some((r, f, s)),
                            _ => None,
                        });
                        let labels = labels.chain(scene.children.into_iter().filter_map(|c| match c.kind {
                            Control::Button(_) => Some((inset(c.r, scale(14, dpi)), Face::Button, c.caption)),
                            Control::Label(_) => Some((c.r, Face::Body, c.caption)),
                            Control::Edit(_) if !c.caption.is_empty() => {
                                Some((inset(c.r, scale(8, dpi)), Face::Body, c.caption))
                            }
                            _ => None,
                        }));
                        for (r, face, s) in labels {
                            assert!(r.left >= 0 && r.top >= 0 && r.right <= scene.w && r.bottom <= scene.h);
                            let need = text(dc, fonts.0[face as usize], &s, r, p.ink, true);
                            let available_h = height(r)
                                + if matches!(face, Face::Button) {
                                    2 * scale(14, dpi)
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
}
