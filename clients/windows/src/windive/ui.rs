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
const PROVIDERS: [&str; 7] = [
    "RouterAI",
    "OpenRouter",
    "DeepSeek",
    "OpenCode Go",
    "Google",
    "OpenAI",
    "LM Studio",
];

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Page {
    Home,
    Pro,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Step {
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
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Act {
    Page(Page),
    Mode(u8),
    Voice(i32),
    Provider(usize),
    Claude,
    Setup(Step),
    Focus(Field),
    Apply(Field),
    Language(&'static str),
    Speech(&'static str),
    Light(bool),
    Quiet(bool),
    Spoken(bool),
    Hints(bool),
    Hotkey(&'static str),
    Activation(&'static str),
    Native(u8),
    Updates(bool),
    Task(&'static str),
    Folder,
    Guide,
    Reset,
}

// The same action IDs drive the visual controls, native accessibility proxies, and offline phrases.
type Phrase = (&'static str, &'static str, Act);
const PHRASES: &[Phrase] = &[
    ("home", "главная", Act::Page(Page::Home)),
    ("pro settings", "для профи", Act::Page(Page::Pro)),
    ("open home", "открыть главную", Act::Page(Page::Home)),
    ("open settings", "открыть настройки", Act::Page(Page::Pro)),
    ("settings", "настройки", Act::Page(Page::Pro)),
    ("voice control", "голосовое управление", Act::Mode(0)),
    ("fast live", "быстрый лайв", Act::Mode(1)),
    ("dictation mode", "режим диктовки", Act::Mode(2)),
    ("dictation", "диктовка", Act::Mode(2)),
    ("control mode", "управление", Act::Mode(0)),
    ("female voice", "женский голос", Act::Voice(0)),
    ("male voice", "мужской голос", Act::Voice(1)),
    ("preview voice", "прослушать голос", Act::Task("preview")),
    ("download models", "скачать модели", Act::Task("download")),
    ("models folder", "папка моделей", Act::Folder),
    ("key setup", "настройка ключа", Act::Setup(Step::Provider)),
    ("enter api key", "ввести ключ", Act::Focus(Field::Key)),
    ("save api key", "сохранить ключ", Act::Apply(Field::Key)),
    ("finish setup", "завершить настройку", Act::Setup(Step::Done)),
    ("open guide", "открыть инструкцию", Act::Guide),
    ("provider routerai", "провайдер роутер аи", Act::Provider(0)),
    ("provider openrouter", "провайдер опенроутер", Act::Provider(1)),
    ("provider deepseek", "провайдер дипсик", Act::Provider(2)),
    ("provider opencode go", "провайдер опенкод го", Act::Provider(3)),
    ("provider google", "провайдер гугл", Act::Provider(4)),
    ("provider openai", "провайдер опен аи", Act::Provider(5)),
    ("provider lm studio", "провайдер лм студио", Act::Provider(6)),
    ("claude via openrouter", "клод через опенроутер", Act::Claude),
    ("edit model id", "изменить модель", Act::Focus(Field::Model)),
    ("save model id", "сохранить модель", Act::Apply(Field::Model)),
    ("local live", "локальный лайв", Act::Native(0)),
    ("gemini live", "джемини лайв", Act::Native(1)),
    ("openai realtime", "опен аи реалтайм", Act::Native(2)),
    ("edit live model", "изменить модель лайв", Act::Focus(Field::LiveModel)),
    ("save live model", "сохранить модель лайв", Act::Apply(Field::LiveModel)),
    ("enter live key", "ввести ключ лайв", Act::Focus(Field::LiveKey)),
    ("save live key", "сохранить ключ лайв", Act::Apply(Field::LiveKey)),
    ("quiet mode on", "тихий режим включить", Act::Quiet(true)),
    ("quiet mode off", "тихий режим выключить", Act::Quiet(false)),
    ("spoken replies on", "озвучку включить", Act::Spoken(true)),
    ("spoken replies off", "озвучку выключить", Act::Spoken(false)),
    ("hints on", "подсказки включить", Act::Hints(true)),
    ("hints off", "подсказки выключить", Act::Hints(false)),
    ("hold hotkey", "удержание клавиш", Act::Activation("hold")),
    ("toggle hotkey", "переключение клавиш", Act::Activation("toggle")),
    ("hotkey ctrl win", "клавиши контрол вин", Act::Hotkey("Ctrl+Win")),
    (
        "hotkey ctrl alt d",
        "клавиши контрол альт ди",
        Act::Hotkey("Ctrl+Alt+D"),
    ),
    ("english interface", "английский интерфейс", Act::Language("en")),
    ("russian interface", "русский интерфейс", Act::Language("ru")),
    ("system language", "язык системы", Act::Language("auto")),
    ("english speech", "английская речь", Act::Speech("en")),
    ("russian speech", "русская речь", Act::Speech("ru")),
    ("automatic speech language", "авто язык речи", Act::Speech("auto")),
    ("light theme", "светлая тема", Act::Light(true)),
    ("dark theme", "тёмная тема", Act::Light(false)),
    ("reset memory", "сбросить память", Act::Reset),
    ("run diagnostics", "диагностика", Act::Task("diagnostics")),
    ("check for updates", "проверить обновления", Act::Task("update")),
    ("automatic updates on", "автообновления включить", Act::Updates(true)),
    ("automatic updates off", "автообновления выключить", Act::Updates(false)),
];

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
    let mut words = text.split_whitespace();
    let explicit = text.split_whitespace().count() > 1
        && words
            .next()
            .is_some_and(|s| s.eq_ignore_ascii_case("settings") || fold(s) == "настройки");
    let p = if explicit {
        words.collect::<Vec<_>>().join(" ")
    } else {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    let normalized = fold(&p);
    if let Some((_, _, a)) = PHRASES
        .iter()
        .find(|(en, ru, _)| normalized == *en || normalized == fold(ru))
    {
        return Some(Request::Act(*a));
    }
    if let Some(name) = normalized
        .strip_prefix("provider ")
        .or_else(|| normalized.strip_prefix("провайдер "))
    {
        return Some(
            PROVIDERS
                .iter()
                .position(|s| s.eq_ignore_ascii_case(name))
                .map_or(Request::Unknown, |i| Request::Act(Act::Provider(i))),
        );
    }
    for (prefix, field) in [
        ("set live model ", Field::LiveModel),
        ("модель лайв ", Field::LiveModel),
        ("set model ", Field::Model),
        ("установить модель ", Field::Model),
    ] {
        if normalized.starts_with(prefix) {
            // Split the original words, not a UTF-8 byte offset into a case-folded string.
            let id = p
                .splitn(prefix.split_whitespace().count() + 1, ' ')
                .last()
                .unwrap_or("");
            return Some(if model_id(id) {
                Request::Model(field, id.into())
            } else {
                Request::InvalidModel
            });
        }
    }
    // Consume attempted spoken credentials without queuing, displaying, or forwarding them.
    if PHRASES
        .iter()
        .filter(|(_, _, act)| {
            matches!(
                act,
                Act::Focus(Field::Key | Field::LiveKey) | Act::Apply(Field::Key | Field::LiveKey)
            )
        })
        .any(|(en, ru, _)| {
            [*en, &fold(ru)].iter().any(|prefix| {
                normalized
                    .strip_prefix(prefix)
                    .is_some_and(|s| s.starts_with([' ', ':', '=']))
            })
        })
    {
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

fn native(c: &Value) -> u8 {
    if c["routes"]["native"].as_bool() != Some(true) {
        0
    } else if c["routes"]["live"]["protocol"].as_str() == Some("openai-realtime") {
        2
    } else {
        1
    }
}
fn set_native(c: &mut Value, n: u8) {
    c["routes"]["native"] = json!(n != 0);
    if n == 0 {
        return;
    }
    let (provider, protocol, url, model) = if n == 1 {
        ("google", "google-live", GOOGLE_WS, "gemini-4-live")
    } else {
        ("openai", "openai-realtime", OPENAI_WS, "gpt-realtime")
    };
    if c["routes"]["live"]["protocol"].as_str() != Some(protocol) {
        // Never carry a Live credential or endpoint to a different provider.
        c["routes"]["live"] = json!({"protocol":protocol,"base_url":url,"model_id":model,"api_key":""});
    } else if c["routes"]["live"]["base_url"].as_str() != Some(url) {
        c["routes"]["live"]["base_url"] = json!(url);
        c["routes"]["live"]["api_key"] = json!("");
    }
    c["live_provider"] = json!(provider);
}
fn preference(c: &mut Value, action: Act) -> bool {
    match action {
        Act::Mode(i @ 0..=2) => c["mode"] = json!(["control", "live", "dictation"][i as usize]),
        Act::Light(v) => c["light"] = json!(v),
        Act::Quiet(v) => c["quiet"] = json!(v),
        Act::Language(v) => c["ui_lang"] = json!(v),
        Act::Speech(v) => c["lang"] = json!(v),
        Act::Spoken(v) => c["audio"]["spoken"] = json!(v),
        Act::Hints(v) => c["audio"]["hints"] = json!(v),
        Act::Hotkey(v) => c["hotkey"] = json!(v),
        Act::Activation(v) => c["activation"] = json!(v),
        Act::Updates(v) => c["updates"] = json!(v),
        Act::Native(i @ 0..=2) => set_native(c, i),
        _ => return false,
    }
    true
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
    fn new(light: bool) -> Self {
        if light {
            Self {
                bg: gray(244),
                panel: gray(255),
                field: gray(250),
                ink: gray(20),
                dim: gray(84),
                rule: gray(151),
                red: rgb(186, 10, 23),
            }
        } else {
            Self {
                bg: gray(18),
                panel: gray(28),
                field: gray(23),
                ink: gray(247),
                dim: gray(179),
                rule: gray(113),
                red: rgb(255, 111, 119),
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
        Self(FACES.map(|(name, h, weight)| unsafe {
            CreateFontW(
                -scale(h, dpi),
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
                PCWSTR(wide(name).as_ptr()),
            )
        }))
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
    let mut value = wide(s);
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
    Button(RECT, Act, String, bool, bool),
    Input(RECT, Field, String, String),
}
struct Scene {
    items: Vec<Item>,
    w: i32,
    h: i32,
    dpi: u32,
}
struct Flow<'a> {
    scene: Scene,
    fonts: &'a Fonts,
    p: &'a Palette,
    dc: HDC,
    x: i32,
    w: i32,
    y: i32,
    en: bool,
}
type Button<'a> = (Act, &'a str, bool, bool); // action, caption, selected, primary
fn b(action: Act, caption: &str) -> Button<'_> {
    (action, caption, false, false)
}
fn primary(action: Act, caption: &str) -> Button<'_> {
    (action, caption, false, true)
}
fn choice(action: Act, caption: &str, selected: bool) -> Button<'_> {
    (action, caption, selected, false)
}

impl Flow<'_> {
    fn s(&self, n: i32) -> i32 {
        scale(n, self.scene.dpi)
    }
    fn l<'a>(&self, ru: &'a str, en: &'a str) -> &'a str {
        config::tr(self.en, ru, en)
    }
    fn gap(&mut self, n: i32) {
        self.y += self.s(n);
    }
    fn measured(&self, face: Face, s: &str, w: i32) -> i32 {
        height(text(
            self.dc,
            self.fonts.0[face as usize],
            s,
            rect(0, 0, w, 0),
            self.p.ink,
            true,
        ))
    }
    fn label(&mut self, face: Face, color: COLORREF, s: &str) {
        let h = self.measured(face, s, self.w) + self.s(3);
        self.scene
            .items
            .push(Item::Text(rect(self.x, self.y, self.w, h), face, color, s.into()));
        self.y += h;
    }
    fn body(&mut self, ru: &str, en: &str) {
        self.label(Face::Body, self.p.dim, self.l(ru, en));
    }
    fn overline(&mut self, ru: &str, en: &str) {
        self.label(Face::Index, self.p.red, self.l(ru, en));
    }
    fn line(&mut self) {
        self.scene
            .items
            .push(Item::Shape(rect(self.x, self.y, self.w, self.s(1)), self.p.rule));
        self.gap(1);
    }
    fn card(&mut self, index: &str, title: &str, content: impl FnOnce(&mut Self)) {
        let (x, y, w) = (self.x, self.y, self.w);
        let slot = self.scene.items.len();
        self.scene.items.push(Item::Shape(RECT::default(), self.p.panel));
        self.scene
            .items
            .push(Item::Shape(rect(x, y, w, self.s(1)), self.p.rule));
        let padding = self.s(18);
        self.x += padding;
        self.w -= padding * 2;
        self.gap(14);
        self.label(Face::Index, self.p.red, index);
        self.label(Face::Section, self.p.ink, title);
        self.gap(9);
        content(self);
        self.gap(16);
        self.scene.items[slot] = Item::Shape(rect(x, y, w, self.y - y), self.p.panel);
        (self.x, self.w) = (x, w);
        self.gap(16);
    }
    fn columns(&mut self, a: impl FnOnce(&mut Self), b: impl FnOnce(&mut Self)) {
        if self.w < self.s(700) {
            a(self);
            b(self);
            return;
        }
        let (x, y, w) = (self.x, self.y, self.w);
        let gap = self.s(16);
        self.w = (w - gap) / 2;
        a(self);
        let end = self.y;
        self.x = x + self.w + gap;
        self.w = x + w - self.x;
        self.y = y;
        b(self);
        self.y = self.y.max(end);
        (self.x, self.w) = (x, w);
    }
    fn buttons(&mut self, buttons: &[Button<'_>]) {
        let g = self.s(8);
        let count = (((self.w + g) / self.s(144)).max(1) as usize).min(buttons.len());
        for row in buttons.chunks(count) {
            let w = (self.w - g * (count as i32 - 1)) / count as i32;
            let h = row
                .iter()
                .map(|(_, cap, _, _)| self.measured(Face::Button, cap, w - self.s(28)) + self.s(18))
                .max()
                .unwrap_or(0)
                .max(self.s(40));
            for (i, &(action, cap, selected, hot)) in row.iter().enumerate() {
                self.scene.items.push(Item::Button(
                    rect(self.x + i as i32 * (w + g), self.y, w, h),
                    action,
                    cap.into(),
                    selected,
                    hot,
                ));
            }
            self.y += h + g;
        }
    }
    fn input(&mut self, field: Field, label: &str, initial: &str) {
        let label_h = self.measured(Face::Body, label, self.w) + self.s(4);
        let h = label_h + self.s(34);
        self.scene.items.push(Item::Input(
            rect(self.x, self.y, self.w, h),
            field,
            label.into(),
            initial.into(),
        ));
        self.y += h + self.s(8);
    }
    fn toggle(&mut self, title: (&str, &str), on: Act, off: Act, selected: bool) {
        self.label(Face::Body, self.p.ink, self.l(title.0, title.1));
        self.buttons(&[
            choice(on, self.l("Вкл.", "On"), selected),
            choice(off, self.l("Выкл.", "Off"), !selected),
        ]);
    }
}

const MODES: [&str; 3] = ["control", "live", "dictation"];
#[derive(Clone, Copy)]
struct View<'a> {
    cfg: &'a Value,
    voice: i32,
    installed: bool,
    page: Page,
    step: Step,
    draft: usize,
    draft_saved: bool,
}
fn compose(dc: HDC, fonts: &Fonts, p: &Palette, dpi: u32, w: i32, v: View<'_>) -> Scene {
    let c = v.cfg;
    let en = english(c);
    let l = |ru, eng| config::tr(en, ru, eng);
    let margin = scale(if w < scale(620, dpi) { 16 } else { 32 }, dpi);
    let content = (w - margin * 2).min(scale(1120, dpi));
    let mut f = Flow {
        scene: Scene {
            items: vec![],
            w,
            h: 0,
            dpi,
        },
        fonts,
        p,
        dc,
        x: (w - content) / 2,
        w: content,
        y: 0,
        en,
    };
    f.scene.items.push(Item::Shape(rect(0, 0, w, f.s(4)), ACCENT));
    f.gap(22);
    f.overline("WINDIVE   /   ГОЛОСОВАЯ СТАНЦИЯ", "WINDIVE   /   VOICE WORKSTATION");
    let home = v.page == Page::Home;
    f.label(
        Face::Hero,
        p.ink,
        if home {
            "WinDive"
        } else {
            l("Для профи", "Pro settings")
        },
    );
    if home {
        f.body(
            "Голос, текст и управление Windows — в одном месте.",
            "Voice, text, and Windows control in one place.",
        );
    } else {
        f.body(
            "Провайдеры, звук и настройки рабочего места.",
            "Providers, audio, and workspace preferences.",
        );
    }
    f.gap(12);
    f.buttons(&[
        choice(Act::Page(Page::Home), l("Главная", "Home"), home),
        choice(Act::Page(Page::Pro), l("Для профи", "Pro settings"), !home),
    ]);
    f.gap(4);
    f.line();
    f.gap(16);
    if home {
        f.columns(
            |f| {
                f.card(
                    l("01   /   РЕЖИМ", "01   /   MODE"),
                    l("Выберите режим", "Choose a mode"),
                    |f| {
                        let mode = c["mode"].as_str().unwrap_or("control");
                        f.buttons(&[
                            choice(Act::Mode(0), l("Управление", "Voice control"), mode == MODES[0]),
                            choice(Act::Mode(1), l("Быстрый Live", "Fast Live"), mode == MODES[1]),
                            choice(Act::Mode(2), l("Диктовка", "Dictation"), mode == MODES[2]),
                        ]);
                        match mode {
                            "dictation" => f.body(
                                "Преобразует речь в текст в активном поле.",
                                "Turns speech into text in the focused field.",
                            ),
                            "live" => f.body("Разговор с голосовым ответом.", "Conversation with spoken replies."),
                            _ => f.body(
                                "Голосовые команды для Windows, без ключа.",
                                "Voice commands for Windows, no key required.",
                            ),
                        }
                        f.gap(7);
                        f.label(Face::Index, p.ink, "Ctrl + Win  /  Ctrl + Alt + D");
                    },
                );
                f.card(
                    l("02   /   ГОЛОС", "02   /   VOICE"),
                    l("Голос GigaEdge", "GigaEdge voice"),
                    |f| {
                        f.buttons(&[
                            choice(Act::Voice(0), l("Женский", "Female"), v.voice == 0),
                            choice(Act::Voice(1), l("Мужской", "Male"), v.voice == 1),
                            b(Act::Task("preview"), l("Прослушать", "Preview voice")),
                        ]);
                        f.body("Синтез речи на устройстве.", "Speech synthesis runs on this device.");
                    },
                );
            },
            |f| {
                f.card(
                    l("03   /   МОДЕЛИ", "03   /   MODELS"),
                    l("Локальная речь", "Local speech"),
                    |f| {
                        if v.installed {
                            f.overline("●  ПАКЕТ НАЙДЕН", "●  PACK FOUND");
                            f.body(
                                "GigaAM v4 и GigaEdge в папке моделей.",
                                "GigaAM v4 and GigaEdge in the models folder.",
                            );
                        } else {
                            f.overline("○  НУЖНЫ МОДЕЛИ", "○  MODELS NEEDED");
                            f.body(
                                "Загрузите пакет Giga, чтобы распознавать речь без сети.",
                                "Download the Giga pack for offline recognition.",
                            );
                        }
                        f.gap(9);
                        f.buttons(&[b(Act::Task("download"), l("Скачать модели", "Download models"))]);
                    },
                );
                f.card(
                    l("04   /   ПОДКЛЮЧЕНИЕ", "04   /   CONNECTION"),
                    l("Настройка ключа", "API key setup"),
                    |f| {
                        match v.step {
                            Step::Provider => {
                                f.overline("ШАГ 1 ИЗ 3  ·  ПРОВАЙДЕР", "STEP 1 OF 3  ·  PROVIDER");
                                if key_saved(&c["key"]) {
                                    f.body("Ключ текущего профиля сохранён.", "The active profile has a saved key.");
                                } else {
                                    f.body(
                                        "Выберите сервис для ответов в Live. Для локальных команд ключ не нужен.",
                                        "Choose a service for Live replies. Local commands do not need a key.",
                                    );
                                }
                                f.gap(6);
                                f.buttons(
                                    &PROVIDERS[..3]
                                        .iter()
                                        .enumerate()
                                        .map(|(i, name)| choice(Act::Provider(i), name, provider(c) == Some(i)))
                                        .collect::<Vec<_>>(),
                                );
                            }
                            Step::Key => {
                                f.overline("ШАГ 2 ИЗ 3  ·  КЛЮЧ", "STEP 2 OF 3  ·  KEY");
                                f.label(Face::Button, p.ink, PROVIDERS[v.draft]);
                                if v.draft_saved {
                                    f.body(
                                        "Пустое поле сохраняет прежний ключ.",
                                        "Leave the field blank to keep the saved key.",
                                    );
                                } else if v.draft == 6 {
                                    f.body(
                                        "Для локального сервера ключ необязателен.",
                                        "The local server does not require a key.",
                                    );
                                } else {
                                    f.body(
                                        "Вставьте ключ вручную. Он скрыт и сохраняется средствами Windows.",
                                        "Paste your key. It is masked and stored using Windows protection.",
                                    );
                                }
                                f.gap(7);
                                f.input(Field::Key, l("Ключ API", "API key"), "");
                                f.buttons(&[
                                    primary(Act::Apply(Field::Key), l("Сохранить ключ", "Save API key")),
                                    b(Act::Setup(Step::Provider), l("Назад", "Back")),
                                ]);
                            }
                            Step::Done => {
                                f.overline("ШАГ 3 ИЗ 3  ·  ГОТОВО", "STEP 3 OF 3  ·  READY");
                                f.body(
                                    "Профиль сохранён на этом устройстве. Для разговора выберите Быстрый Live.",
                                    "Your profile is saved on this device. Choose Fast Live to start a conversation.",
                                );
                                f.gap(7);
                                f.buttons(&[
                                    primary(Act::Setup(Step::Done), l("Завершить настройку", "Finish setup")),
                                    b(
                                        Act::Setup(Step::Provider),
                                        l("Настроить другой ключ", "Set up another key"),
                                    ),
                                ]);
                            }
                        }
                        f.buttons(&[b(Act::Guide, "windive.sayyar.space ↗")]);
                    },
                );
            },
        );
    } else {
        f.columns(
            |f| {
                f.card(
                    l("01   /   ПРОФИЛЬ", "01   /   PROFILE"),
                    l("Провайдер и модель", "Provider and model"),
                    |f| {
                        f.body(
                            "Ключи хранятся отдельно для каждого провайдера.",
                            "Keys are stored separately for each provider.",
                        );
                        f.gap(8);
                        let mut names: Vec<_> = PROVIDERS
                            .iter()
                            .enumerate()
                            .map(|(i, name)| choice(Act::Provider(i), name, provider(c) == Some(i)))
                            .collect();
                        names.push(b(Act::Claude, l("Claude / OpenRouter", "Claude / OpenRouter")));
                        f.buttons(&names);
                        f.input(
                            Field::Model,
                            l("ID модели ответа", "Reply model ID"),
                            c["model"].as_str().unwrap_or(""),
                        );
                        f.buttons(&[
                            b(Act::Apply(Field::Model), l("Сохранить модель", "Save model ID")),
                            b(Act::Focus(Field::Key), l("Ключ провайдера", "Provider key")),
                        ]);
                    },
                );
                f.card(
                    "02   /   LIVE",
                    l("Движок разговора", "Conversation engine"),
                    |f| {
                        let engine = native(c);
                        f.buttons(&[
                            choice(Act::Native(0), l("Локальный звук", "Local audio"), engine == 0),
                            choice(Act::Native(1), "Gemini Live", engine == 1),
                            choice(Act::Native(2), "OpenAI Realtime", engine == 2),
                        ]);
                        if engine == 0 {
                            f.body("Распознавание и синтез на устройстве; текст запроса — выбранному провайдеру.",
                           "Recognition and synthesis stay on this device; prompt text goes to the selected provider.");
                        } else {
                            f.body(
                                "В режиме Live звук отправляется выбранному сервису.",
                                "Live mode sends audio to the selected service.",
                            );
                            f.gap(6);
                            f.input(
                                Field::LiveModel,
                                l("ID модели Live", "Live model ID"),
                                c["routes"]["live"]["model_id"].as_str().unwrap_or(""),
                            );
                            f.buttons(&[b(
                                Act::Apply(Field::LiveModel),
                                l("Сохранить модель Live", "Save Live model"),
                            )]);
                            let saved = key_saved(&c["routes"]["live"]["api_key"]);
                            f.input(
                                Field::LiveKey,
                                if saved {
                                    l("Ключ Live (сохранён)", "Live key (saved)")
                                } else {
                                    l("Ключ API для Live", "Live API key")
                                },
                                "",
                            );
                            f.buttons(&[b(Act::Apply(Field::LiveKey), l("Сохранить ключ Live", "Save Live key"))]);
                        }
                    },
                );
            },
            |f| {
                f.card(
                    l("03   /   РАБОЧЕЕ МЕСТО", "03   /   WORKSPACE"),
                    l("Управление и вид", "Controls and appearance"),
                    |f| {
                        f.label(Face::Body, p.ink, l("Интерфейс", "Interface"));
                        let ui_lang = c["ui_lang"].as_str().unwrap_or("auto");
                        f.buttons(&[
                            choice(Act::Language("auto"), l("Система", "System"), ui_lang == "auto"),
                            choice(Act::Language("ru"), "Русский", ui_lang == "ru"),
                            choice(Act::Language("en"), "English", ui_lang == "en"),
                        ]);
                        f.label(Face::Body, p.ink, l("Тема", "Theme"));
                        let light = c["light"].as_bool().unwrap_or(true);
                        f.buttons(&[
                            choice(Act::Light(true), l("Светлая", "Light"), light),
                            choice(Act::Light(false), l("Тёмная", "Dark"), !light),
                        ]);
                        f.toggle(
                            ("Тихий оверлей", "Quiet overlay"),
                            Act::Quiet(true),
                            Act::Quiet(false),
                            c["quiet"].as_bool().unwrap_or(false),
                        );
                        f.label(Face::Body, p.ink, l("Клавиши диктовки", "Dictation shortcut"));
                        let hk = c["hotkey"].as_str().unwrap_or("Ctrl+Win");
                        f.buttons(&[
                            choice(Act::Hotkey("Ctrl+Win"), "Ctrl + Win", hk == "Ctrl+Win"),
                            choice(Act::Hotkey("Ctrl+Alt+D"), "Ctrl + Alt + D", hk == "Ctrl+Alt+D"),
                        ]);
                        f.label(Face::Body, p.ink, l("Активация Ctrl + Win", "Ctrl + Win activation"));
                        let toggle = c["activation"].as_str() == Some("toggle");
                        f.buttons(&[
                            choice(Act::Activation("hold"), l("Удержание", "Hold"), !toggle),
                            choice(Act::Activation("toggle"), l("Переключение", "Toggle"), toggle),
                        ]);
                    },
                );
                f.card(
                    l("04   /   ЗВУК", "04   /   AUDIO"),
                    l("Речь и подсказки", "Speech and hints"),
                    |f| {
                        f.label(Face::Body, p.ink, l("Язык речи", "Speech language"));
                        let lang = c["lang"].as_str().unwrap_or("auto");
                        f.buttons(&[
                            choice(Act::Speech("auto"), l("Авто", "Auto"), lang == "auto"),
                            choice(Act::Speech("ru"), "Русский", lang == "ru"),
                            choice(Act::Speech("en"), "English", lang == "en"),
                        ]);
                        f.toggle(
                            ("Озвучивать ответы", "Speak replies"),
                            Act::Spoken(true),
                            Act::Spoken(false),
                            c["audio"]["spoken"].as_bool().unwrap_or(true),
                        );
                        f.toggle(
                            ("Подсказки", "Hints"),
                            Act::Hints(true),
                            Act::Hints(false),
                            c["audio"]["hints"].as_bool().unwrap_or(true),
                        );
                    },
                );
            },
        );
        f.card(
            l("05   /   ОБСЛУЖИВАНИЕ", "05   /   MAINTENANCE"),
            l("На этом устройстве", "On this device"),
            |f| {
                f.buttons(&[
                    b(Act::Folder, l("Папка моделей", "Models folder")),
                    b(Act::Reset, l("Сбросить память", "Reset memory")),
                    b(Act::Task("diagnostics"), l("Диагностика", "Diagnostics")),
                ]);
                if !cfg!(feature = "microsoft-store") {
                    f.toggle(
                        (
                            "Проверять подписанные обновления автоматически",
                            "Check for signed updates automatically",
                        ),
                        Act::Updates(true),
                        Act::Updates(false),
                        c["updates"].as_bool().unwrap_or(true),
                    );
                    f.buttons(&[b(Act::Task("update"), l("Проверить обновления", "Check for updates"))]);
                }
            },
        );
    }
    f.line();
    f.gap(10);
    f.body(
        "Голосовые команды для настроек работают офлайн.",
        "Voice commands for settings work offline.",
    );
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
            Item::Button(r, _, s, selected, hot) if gallery => {
                button_paint(dc, fonts, p, scene.dpi, *r, s, (*selected, *hot, false, false))
            }
            Item::Input(r, _, label, initial) if gallery => {
                let edit_h = scale(34, scene.dpi);
                let edit = rect(r.left, r.bottom - edit_h, width(*r), edit_h);
                text(dc, fonts.0[Face::Body as usize], label, *r, p.ink, false);
                fill(dc, edit, p.rule);
                fill(dc, inset(edit, scale(1, scene.dpi)), p.field);
                let pad = scale(8, scene.dpi);
                text(
                    dc,
                    fonts.0[Face::Body as usize],
                    initial,
                    inset(edit, pad),
                    p.ink,
                    false,
                );
            }
            _ => (),
        }
    }
}

pub fn gallery(dir: &Path) -> R {
    std::fs::create_dir_all(dir)?;
    for (lang, light, page) in ["en", "ru"].into_iter().flat_map(|lang| {
        [true, false]
            .into_iter()
            .flat_map(move |light| [Page::Home, Page::Pro].map(|page| (lang, light, page)))
    }) {
        let c = json!({"ui_lang":lang, "light":light, "endpoint":config::PRESETS[0].1, "model":config::PRESETS[0].2,
                       "routes":{"native":true,"live":{"protocol":"google-live","model_id":"gemini-4-live"}}});
        let view = View {
            cfg: &c,
            voice: 0,
            installed: true,
            page,
            step: Step::Provider,
            draft: 0,
            draft_saved: false,
        };
        let p = Palette::new(light);
        let name = if page == Page::Home { "home" } else { "pro" };
        let theme = if light { "light" } else { "dark" };
        for (dpi, suffix) in [(96, ""), (120, "-125"), (144, "-150"), (192, "-200")] {
            let w = scale(1060, dpi);
            let fonts = Fonts::new(dpi);
            let dc = unsafe { CreateCompatibleDC(None) };
            if dc.is_invalid() {
                return Err("Unable to create gallery measurement context".into());
            }
            let scene = compose(dc, &fonts, &p, dpi, w, view);
            let _ = unsafe { DeleteDC(dc) };
            let path = dir.join(format!("{name}-{lang}-{theme}{suffix}.png"));
            overlay::png(&path, w, scene.h, |dc| paint(dc, &fonts, &p, &scene, 0, scene.h, true))?;
        }
    }
    Ok(())
}

const SAVED: (&str, &str) = ("Настройки сохранены.", "Settings saved.");
const FAILED: (&str, &str) = (
    "Не удалось применить настройку. Запустите диагностику.",
    "Could not apply the setting. Run diagnostics for help.",
);
const INVALID_KEY: (&str, &str) = (
    "Вставьте ключ без пробелов, затем сохраните.",
    "Paste a key without spaces, then save.",
);
const INVALID_MODEL: (&str, &str) = ("Введите корректный ID модели.", "Enter a valid model ID.");
const CHOOSE_PROVIDER: (&str, &str) = ("Сначала выберите провайдера.", "Choose a provider first.");
const CHOOSE_ENGINE: (&str, &str) = (
    "Сначала выберите нативный движок Live.",
    "Choose a native Live engine first.",
);

struct Child {
    kind: Control,
    hwnd: HWND,
    r: RECT,
}
struct Window {
    cfg: Value,
    page: Page,
    step: Step,
    draft: usize,
    draft_saved: bool,
    claude: bool,
    voice: i32,
    installed: bool,
    status: (&'static str, &'static str),
    fonts: Fonts,
    p: Palette,
    brushes: [HBRUSH; 3],
    scene: Scene,
    children: Vec<Child>,
    body: HWND,
    dpi: u32,
    scroll: i32,
    viewport: i32,
    status_h: i32,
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
        let brushes = [p.panel, p.field, p.bg].map(|col| unsafe { CreateSolidBrush(col) });
        Self {
            cfg,
            status,
            p,
            brushes,
            fonts: Fonts::new(dpi),
            page: Page::Home,
            step: Step::Provider,
            draft: 0,
            draft_saved: false,
            claude: false,
            voice: memory::voice(),
            installed: crate::pack().is_ok(),
            scene: Scene {
                items: vec![],
                w: 0,
                h: 0,
                dpi,
            },
            children: vec![],
            body: HWND::default(),
            dpi,
            scroll: 0,
            viewport: 0,
            status_h: 0,
            wheel: 0,
            ticks: 0,
            tray: false,
            icon,
            taskbar,
        }
    }
    fn say(&mut self, status: (&'static str, &'static str)) {
        self.status = status;
    }
    fn child(&self, kind: Control) -> Option<HWND> {
        self.children.iter().find(|e| e.kind == kind).map(|e| e.hwnd)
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
        if let Some(i) = self.children.iter().position(|c| c.kind == kind) {
            let child = self.children.remove(i);
            let _ = unsafe { DestroyWindow(child.hwnd) };
        }
    }
    fn draft_config(&self, index: usize) -> R<Value> {
        let mut c = config::load()?;
        if provider(&c) != Some(index) {
            // Both preferences describe the workspace, not a provider account.
            let light = c["light"].clone();
            let activation = c["activation"].clone();
            config::select(&mut c, index)?;
            c["light"] = light;
            c["activation"] = activation;
            // The Live route is per endpoint, whereas live-provider is a global marker.
            if c["routes"]["native"].as_bool() == Some(true) {
                c["live_provider"] = json!(if c["routes"]["live"]["protocol"] == "openai-realtime" {
                    "openai"
                } else {
                    "google"
                });
            }
        }
        Ok(c)
    }
    fn start_key(&mut self, index: usize, claude: bool) -> R {
        let c = self.draft_config(index)?;
        self.forget_key_edits();
        self.page = Page::Home;
        self.step = Step::Key;
        self.draft = index;
        self.draft_saved = key_saved(&c["key"]);
        self.claude = claude;
        Ok(())
    }
    fn read(&self, field: Field) -> Option<String> {
        let handle = self.child(Control::Edit(field))?;
        let mut buf = vec![0u16; 4097];
        let n = unsafe { GetWindowTextW(handle, &mut buf) }.max(0) as usize;
        let s = String::from_utf16(&buf[..n]).ok();
        buf.fill(0);
        s
    }
    fn save(&mut self, c: Value) -> R {
        config::save(&c)?;
        self.cfg = c;
        self.say(SAVED);
        Ok(())
    }
    fn model(&mut self, field: Field, s: &str) -> R {
        if !model_id(s) {
            self.say(INVALID_MODEL);
            return Ok(());
        }
        let mut c = config::load()?;
        if field == Field::Model {
            c["model"] = json!(s);
        } else if native(&c) == 0 {
            self.say(CHOOSE_ENGINE);
            return Ok(());
        } else {
            c["routes"]["live"]["model_id"] = json!(s);
        }
        self.save(c)?;
        self.remove(Control::Edit(field));
        Ok(())
    }
    fn apply(&mut self, field: Field) -> R {
        if field == Field::Key && self.step != Step::Key {
            self.say(CHOOSE_PROVIDER);
            return Ok(());
        }
        let Some(s) = self.read(field) else {
            self.say(("Сначала откройте поле настройки.", "Open the settings field first."));
            return Ok(());
        };
        let s = s.trim();
        if matches!(field, Field::Model | Field::LiveModel) {
            return self.model(field, s);
        }
        if s.chars().any(|ch| ch.is_whitespace() || ch.is_control()) {
            self.say(INVALID_KEY);
            return Ok(());
        }
        if field == Field::Key {
            let mut c = self.draft_config(self.draft)?;
            if s.is_empty() && self.draft != 6 && !key_saved(&c["key"]) {
                self.say(INVALID_KEY);
                return Ok(());
            }
            if !s.is_empty() {
                c["key"] = json!(s);
            }
            if self.claude {
                c["model"] = json!("anthropic/claude-sonnet-4.6");
            }
            self.save(c)?;
            self.clear(Field::Key);
            self.step = Step::Done;
        } else {
            let mut c = config::load()?;
            let expected = match native(&c) {
                1 => GOOGLE_WS,
                2 => OPENAI_WS,
                _ => {
                    self.say(CHOOSE_ENGINE);
                    return Ok(());
                }
            };
            if c["routes"]["live"]["base_url"].as_str() != Some(expected) {
                self.say((
                    "Выберите стандартный движок Live перед сохранением ключа.",
                    "Select a standard Live engine before saving its key.",
                ));
                return Ok(());
            }
            if s.is_empty() {
                self.say(INVALID_KEY);
                return Ok(());
            }
            c["routes"]["live"]["api_key"] = json!(s);
            self.save(c)?;
            self.clear(Field::LiveKey);
        }
        Ok(())
    }
    fn action(&mut self, hw: HWND, request: Request) -> R<Option<Control>> {
        let action = match request {
            Request::Act(action) => action,
            Request::Model(field, s) => {
                self.model(field, &s)?;
                return Ok(None);
            }
            Request::InvalidModel => {
                self.say(INVALID_MODEL);
                return Ok(None);
            }
            Request::KeyRequiresManualEntry => {
                self.say((
                    "Вставьте ключ вручную. Не произносите его вслух.",
                    "Paste the key manually. Don't say it aloud.",
                ));
                return Ok(None);
            }
            Request::Unknown => {
                self.say(("Неизвестная команда настройки.", "Unknown settings command."));
                return Ok(None);
            }
        };
        let mut focus = None;
        match action {
            Act::Page(page) => {
                if self.page != page {
                    self.forget_key_edits();
                    self.page = page;
                    self.scroll = 0;
                }
            }
            Act::Mode(_)
            | Act::Language(_)
            | Act::Speech(_)
            | Act::Light(_)
            | Act::Quiet(_)
            | Act::Spoken(_)
            | Act::Hints(_)
            | Act::Hotkey(_)
            | Act::Activation(_)
            | Act::Native(_)
            | Act::Updates(_) => {
                if cfg!(feature = "microsoft-store") && matches!(action, Act::Updates(_)) {
                    return Ok(None);
                }
                let mut c = config::load()?;
                if preference(&mut c, action) {
                    self.save(c)?;
                }
                if matches!(action, Act::Native(_)) {
                    self.clear(Field::LiveKey);
                    self.remove(Control::Edit(Field::LiveModel));
                }
            }
            Act::Voice(voice) => {
                memory::set_voice(voice)?;
                self.voice = memory::voice();
                self.say(SAVED);
            }
            Act::Provider(index) => {
                self.start_key(index, false)?;
                focus = Some(Control::Edit(Field::Key));
            }
            Act::Claude => {
                self.start_key(1, true)?;
                focus = Some(Control::Edit(Field::Key));
            }
            Act::Setup(Step::Provider) => {
                self.clear(Field::Key);
                self.page = Page::Home;
                self.step = Step::Provider;
                focus = Some(Control::Button(Act::Provider(
                    provider(&self.cfg).filter(|i| *i < 3).unwrap_or(0),
                )));
            }
            Act::Setup(Step::Done) => {
                if self.step != Step::Done {
                    self.say(("Сначала сохраните профиль.", "Save the profile first."));
                } else {
                    self.scroll = 0;
                    focus = Some(Control::Button(Act::Page(Page::Home)));
                }
            }
            Act::Setup(Step::Key) => (),
            Act::Focus(Field::Key) => {
                if self.page != Page::Home || self.step != Step::Key {
                    if let Some(index) = provider(&self.cfg) {
                        self.start_key(index, false)?;
                    } else {
                        self.page = Page::Home;
                        self.step = Step::Provider;
                        self.say(CHOOSE_PROVIDER);
                        return Ok(Some(Control::Button(Act::Provider(0))));
                    }
                }
                focus = Some(Control::Edit(Field::Key));
            }
            Act::Focus(field) => {
                if field != Field::Model && native(&self.cfg) == 0 {
                    self.say(CHOOSE_ENGINE);
                } else {
                    self.page = Page::Pro;
                    focus = Some(Control::Edit(field));
                }
            }
            Act::Apply(field) => {
                self.apply(field)?;
                focus = if field == Field::Key && self.step == Step::Done {
                    Some(Control::Button(Act::Setup(Step::Done)))
                } else {
                    Some(Control::Edit(field))
                };
            }
            Act::Task(name) => {
                if name == "update" && cfg!(feature = "microsoft-store") {
                    return Ok(None);
                }
                crate::task(name);
                self.say(match name {
                    "download" => ("Запрошена загрузка моделей.", "Model download requested."),
                    "preview" => ("Запрошено воспроизведение голоса.", "Voice preview requested."),
                    "diagnostics" => ("Запрошена диагностика.", "Diagnostics requested."),
                    _ => ("Запрошена проверка обновлений.", "Update check requested."),
                });
            }
            Act::Folder => {
                let dir = crate::root().join("Models");
                std::fs::create_dir_all(&dir)?;
                use std::os::windows::ffi::OsStrExt;
                let path: Vec<_> = dir.as_os_str().encode_wide().chain([0]).collect();
                shell_open(hw, PCWSTR(path.as_ptr()))?;
            }
            Act::Guide => shell_open(hw, PCWSTR(wide(GUIDE).as_ptr()))?,
            Act::Reset => {
                memory::reset()?;
                self.voice = memory::voice();
                self.say(("Память очищена.", "Memory cleared."));
            }
        }
        Ok(focus)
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
            self.brushes = [self.p.panel, self.p.field, self.p.bg].map(|c| unsafe { CreateSolidBrush(c) });
        }
        let dc = unsafe { GetDC(Some(hw)) };
        if dc.is_invalid() {
            return;
        }
        self.scene = compose(
            dc,
            &self.fonts,
            &self.p,
            self.dpi,
            width(client),
            View {
                cfg: &self.cfg,
                voice: self.voice,
                installed: self.installed,
                page: self.page,
                step: self.step,
                draft: self.draft,
                draft_saved: self.draft_saved,
            },
        );
        unsafe {
            ReleaseDC(Some(hw), dc);
        }
        let s = |n| scale(n, self.dpi);
        self.status_h = s(51);
        self.viewport = (height(client) - self.status_h).max(1);
        let _ = unsafe {
            SetWindowPos(
                self.body,
                None,
                0,
                0,
                width(client),
                self.viewport,
                SWP_NOACTIVATE | SWP_NOZORDER,
            )
        };
        let mut specs = Vec::new();
        let en = english(&self.cfg);
        for item in &self.scene.items {
            match item {
                Item::Button(r, a, label, active, _) => {
                    // The accessible name is descriptive even for repeated visual On/Off labels.
                    let name = if matches!(
                        a,
                        Act::Quiet(_)
                            | Act::Spoken(_)
                            | Act::Hints(_)
                            | Act::Updates(_)
                            | Act::Language(_)
                            | Act::Speech(_)
                    ) {
                        PHRASES
                            .iter()
                            .find(|(_, _, id)| id == a)
                            .map(|(e, r, _)| config::tr(en, r, e))
                            .unwrap_or(label)
                    } else {
                        label
                    };
                    let name = if *active {
                        format!("{name} {}", config::tr(en, "(выбрано)", "(selected)"))
                    } else {
                        name.to_owned()
                    };
                    specs.push((Control::Button(*a), *r, name));
                }
                Item::Input(r, field, label, initial) => {
                    let edit_h = s(34);
                    specs.push((
                        Control::Label(*field),
                        rect(r.left, r.top, width(*r), height(*r) - edit_h),
                        label.clone(),
                    ));
                    specs.push((
                        Control::Edit(*field),
                        rect(r.left, r.bottom - edit_h, width(*r), edit_h),
                        initial.clone(),
                    ));
                }
                _ => (),
            }
        }
        specs.push((
            Control::Status,
            rect(s(14), self.viewport, width(client) - s(28), self.status_h),
            config::tr(en, self.status.0, self.status.1).into(),
        ));
        let mut old = std::mem::take(&mut self.children);
        for (kind, r, caption) in specs {
            let wnd = if let Some(i) = old.iter().position(|child| child.kind == kind) {
                let wnd = old.swap_remove(i).hwnd;
                if !matches!(kind, Control::Edit(_)) && !has_text(wnd, &caption) {
                    let _ = unsafe { SetWindowTextW(wnd, PCWSTR(wide(&caption).as_ptr())) };
                }
                wnd
            } else {
                match make_control(if kind == Control::Status { hw } else { self.body }, kind, &caption) {
                    Ok(wnd) => wnd,
                    Err(_) => continue,
                }
            };
            let font = if matches!(kind, Control::Button(_)) {
                Face::Button
            } else {
                Face::Body
            };
            unsafe {
                SendMessageW(
                    wnd,
                    WM_SETFONT,
                    Some(WPARAM(self.fonts.0[font as usize].0 as usize)),
                    None,
                );
            }
            self.children.push(Child { kind, hwnd: wnd, r });
        }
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
            nMin: 0,
            nMax: self.scene.h.saturating_sub(1),
            nPage: self.viewport as u32,
            nPos: y,
            nTrackPos: 0,
        };
        unsafe {
            SetScrollInfo(hw, SB_VERT, &si, true);
        }
        // Clip with the viewport rather than hiding HWNDs: offscreen controls stay in the UIA tree.
        // Preserve label/edit adjacency in the native sibling order for accessible edit names.
        let mut after = HWND_TOP;
        let mut flags = SWP_NOACTIVATE | SWP_SHOWWINDOW;
        if !reorder {
            flags |= SWP_NOZORDER;
        }
        for child in &self.children {
            let fixed = child.kind == Control::Status;
            let r = if fixed { child.r } else { shift(child.r, -y) };
            let sibling = if fixed { HWND_TOP } else { after };
            let _ = unsafe { SetWindowPos(child.hwnd, Some(sibling), r.left, r.top, width(r), height(r), flags) };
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
    fn ensure(&mut self, hw: HWND, wnd: HWND) {
        let Some(r) = self
            .children
            .iter()
            .find(|c| c.hwnd == wnd && c.kind != Control::Status)
            .map(|c| c.r)
        else {
            return;
        };
        let pad = scale(10, self.dpi);
        if r.top < self.scroll + pad {
            self.scroll_to(hw, r.top - pad, false);
        } else if r.bottom > self.scroll + self.viewport - pad {
            self.scroll_to(hw, r.bottom - self.viewport + pad, false);
        }
    }
    fn go(&mut self, hw: HWND, request: Request) {
        let focus = match self.action(hw, request) {
            Ok(focus) => focus,
            Err(_) => {
                self.say(FAILED);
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
        let children = self
            .children
            .iter()
            .filter(|c| matches!(c.kind, Control::Edit(_) | Control::Button(_)))
            .collect::<Vec<_>>();
        let current = unsafe { GetFocus() };
        let i = children.iter().position(|c| c.hwnd == current);
        match msg.wParam.0 as u16 {
            x if x == VK_TAB.0 && !children.is_empty() => {
                let back = unsafe { GetKeyState(VK_SHIFT.0 as i32) } < 0;
                let n = children.len();
                let next = i.map_or(if back { n - 1 } else { 0 }, |i| (i + if back { n - 1 } else { 1 }) % n);
                let wnd = children[next].hwnd;
                self.ensure(hw, wnd);
                let _ = unsafe { SetFocus(Some(wnd)) };
                true
            }
            x if x == VK_RETURN.0 => {
                match i.map(|i| children[i].kind) {
                    Some(Control::Edit(f)) => self.go(hw, Request::Act(Act::Apply(f))),
                    Some(Control::Button(a)) => self.go(hw, Request::Act(a)),
                    _ => return false,
                }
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

fn make_control(parent: HWND, kind: Control, text: &str) -> windows::core::Result<HWND> {
    let id = match kind {
        Control::Button(a) => {
            100 + PHRASES
                .iter()
                .position(|(_, _, action)| *action == a)
                .unwrap_or(PHRASES.len())
        }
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
            let pass = if matches!(f, Field::Key | Field::LiveKey) {
                ES_PASSWORD
            } else {
                0
            };
            (
                w!("EDIT"),
                WS_TABSTOP | WINDOW_STYLE((ES_AUTOHSCROLL | pass) as u32),
                WS_EX_CLIENTEDGE,
            )
        }
    };
    unsafe {
        let wnd = CreateWindowExW(
            ex,
            class,
            PCWSTR(wide(text).as_ptr()),
            WS_CHILD | style,
            0,
            0,
            0,
            0,
            Some(parent),
            Some(HMENU(std::ptr::without_provenance_mut(id))),
            None,
            None,
        )?;
        if let Control::Edit(field) = kind {
            let size = if matches!(field, Field::Key | Field::LiveKey) {
                4096
            } else {
                192
            };
            SendMessageW(wnd, EM_SETLIMITTEXT, Some(WPARAM(size)), None);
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
        let Ok(menu) = CreatePopupMenu() else {
            return;
        };
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            TRAY_OPEN as usize,
            if en {
                w!("Open WinDive")
            } else {
                w!("Открыть WinDive")
            },
        );
        let _ = AppendMenuW(
            menu,
            MF_STRING,
            TRAY_EXIT as usize,
            if en { w!("Exit") } else { w!("Выход") },
        );
        let mut pt = POINT {
            x: wp.0 as i16 as i32,
            y: (wp.0 >> 16) as i16 as i32,
        };
        if event != WM_CONTEXTMENU || (pt.x == -1 && pt.y == -1) {
            let _ = GetCursorPos(&mut pt);
        }
        let _ = SetForegroundWindow(hw);
        let cmd = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_RIGHTBUTTON | TPM_NONOTIFY,
            pt.x,
            pt.y,
            None,
            hw,
            None,
        )
        .0;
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
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hw, &mut ps);
                ui(|s| paint(dc, &s.fonts, &s.p, &s.scene, s.scroll, s.viewport, false));
                let _ = EndPaint(hw, &ps);
                return LRESULT(0);
            }
            _ => (),
        }
        DefWindowProcW(hw, msg, wp, lp)
    }
}

unsafe extern "system" fn window_proc(hw: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            WM_GETMINMAXINFO => {
                let dpi = GetDpiForWindow(hw).max(96);
                let m = &mut *(lp.0 as *mut MINMAXINFO);
                m.ptMinTrackSize = POINT {
                    x: scale(360, dpi),
                    y: scale(270, dpi),
                };
                return LRESULT(0);
            }
            WM_DPICHANGED => {
                let dpi = (wp.0 & 0xffff) as u32;
                let r = *(lp.0 as *const RECT);
                ui(|s| {
                    s.scroll = s.scroll * dpi as i32 / s.dpi as i32;
                    s.dpi = dpi;
                    let old = std::mem::replace(&mut s.fonts, Fonts::new(dpi));
                    for child in &s.children {
                        let face = if matches!(child.kind, Control::Button(_)) {
                            Face::Button
                        } else {
                            Face::Body
                        };
                        SendMessageW(
                            child.hwnd,
                            WM_SETFONT,
                            Some(WPARAM(s.fonts.0[face as usize].0 as usize)),
                            None,
                        );
                    }
                    drop(old);
                });
                let _ = SetWindowPos(
                    hw,
                    None,
                    r.left,
                    r.top,
                    width(r),
                    height(r),
                    SWP_NOZORDER | SWP_NOACTIVATE,
                );
                ui(|s| s.layout(hw));
                return LRESULT(0);
            }
            WM_SIZE => {
                if wp.0 != SIZE_MINIMIZED as usize {
                    ui(|s| s.layout(hw));
                }
                return LRESULT(0);
            }
            WM_COMMAND if lp.0 != 0 => {
                let code = (wp.0 >> 16) as u32;
                let child = HWND(lp.0 as _);
                match code {
                    BN_CLICKED => {
                        ui(|s| {
                            if let Some(Control::Button(action)) =
                                s.children.iter().find(|c| c.hwnd == child).map(|c| c.kind)
                            {
                                s.go(hw, Request::Act(action));
                            }
                        });
                    }
                    BN_SETFOCUS | EN_SETFOCUS => {
                        // Focus notifications can fire synchronously inside layout/SetFocus.
                        let _ = PostMessageW(Some(hw), FOCUS, WPARAM(0), lp);
                    }
                    _ => (),
                }
                return LRESULT(0);
            }
            FOCUS => {
                let child = HWND(lp.0 as _);
                if GetFocus() == child {
                    ui(|s| s.ensure(hw, child));
                }
                return LRESULT(0);
            }
            WM_DRAWITEM if lp.0 != 0 => {
                let draw = &*(lp.0 as *const DRAWITEMSTRUCT);
                let painted = ui(|s| {
                    let Some(Control::Button(a)) = s.children.iter().find(|c| c.hwnd == draw.hwndItem).map(|c| c.kind)
                    else {
                        return false;
                    };
                    let Some((caption, selected, primary)) = s.scene.items.iter().find_map(|item| match item {
                        Item::Button(_, action, label, selected, primary) if *action == a => {
                            Some((label, *selected, *primary))
                        }
                        _ => None,
                    }) else {
                        return false;
                    };
                    let flags = draw.itemState;
                    button_paint(
                        draw.hDC,
                        &s.fonts,
                        &s.p,
                        s.dpi,
                        draw.rcItem,
                        caption,
                        (
                            selected,
                            primary || flags.0 & ODS_HOTLIGHT.0 != 0,
                            flags.0 & ODS_SELECTED.0 != 0,
                            flags.0 & ODS_FOCUS.0 != 0,
                        ),
                    );
                    true
                });
                if painted == Some(true) {
                    return LRESULT(1);
                }
            }
            WM_CTLCOLORSTATIC | WM_CTLCOLOREDIT => {
                let result = ui(|s| {
                    let child = HWND(lp.0 as _);
                    let kind = s.children.iter().find(|c| c.hwnd == child).map(|c| c.kind);
                    let i = match kind {
                        Some(Control::Edit(_)) => 1,
                        Some(Control::Status) => 2,
                        _ => 0,
                    };
                    let dc = HDC(wp.0 as _);
                    SetTextColor(dc, if i == 2 { s.p.dim } else { s.p.ink });
                    SetBkColor(dc, [s.p.panel, s.p.field, s.p.bg][i]);
                    LRESULT(s.brushes[i].0 as isize)
                });
                if let Some(brush) = result {
                    return brush;
                }
            }
            WM_VSCROLL => {
                let command = SCROLLBAR_COMMAND((wp.0 & 0xffff) as i32);
                ui(|s| {
                    let line = scale(38, s.dpi);
                    let page = (s.viewport - line).max(1);
                    let y = match command {
                        SB_LINEUP => s.scroll - line,
                        SB_LINEDOWN => s.scroll + line,
                        SB_PAGEUP => s.scroll - page,
                        SB_PAGEDOWN => s.scroll + page,
                        SB_TOP => 0,
                        SB_BOTTOM => s.scene.h,
                        SB_THUMBTRACK | SB_THUMBPOSITION => {
                            let mut info = SCROLLINFO {
                                cbSize: std::mem::size_of::<SCROLLINFO>() as u32,
                                fMask: SIF_TRACKPOS,
                                ..Default::default()
                            };
                            if GetScrollInfo(hw, SB_VERT, &mut info).is_err() {
                                return;
                            }
                            info.nTrackPos
                        }
                        _ => return,
                    };
                    s.scroll_to(hw, y, false);
                });
                return LRESULT(0);
            }
            WM_MOUSEWHEEL => {
                ui(|s| {
                    let mut lines = 3u32;
                    let _ = SystemParametersInfoW(
                        SPI_GETWHEELSCROLLLINES,
                        0,
                        Some((&mut lines as *mut u32).cast()),
                        SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
                    );
                    s.wheel += (wp.0 >> 16) as i16 as i32;
                    let detents = s.wheel / WHEEL_DELTA as i32;
                    s.wheel %= WHEEL_DELTA as i32;
                    let step = if lines == u32::MAX {
                        s.viewport
                    } else {
                        scale(18, s.dpi) * lines.min(100) as i32
                    };
                    s.scroll_to(hw, s.scroll - detents * step, false);
                });
                return LRESULT(0);
            }
            WM_ERASEBKGND => return LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(hw, &mut ps);
                ui(|s| {
                    fill(dc, ps.rcPaint, s.p.bg);
                    fill(dc, rect(0, s.viewport, s.scene.w, scale(1, s.dpi)), s.p.rule);
                });
                let _ = EndPaint(hw, &ps);
                return LRESULT(0);
            }
            WAKE => {
                drain(hw);
                return LRESULT(0);
            }
            WM_TIMER if wp.0 == TIMER => {
                crate::tick();
                drain(hw);
                ui(|s| {
                    s.ticks += 1;
                    if s.ticks == 40 {
                        s.ticks = 0;
                        if !s.tray {
                            s.tray = add_tray(hw, s.icon);
                        }
                        let installed = crate::pack().is_ok();
                        if s.installed != installed {
                            s.installed = installed;
                            s.layout(hw);
                        }
                    }
                });
                return LRESULT(0);
            }
            TRAY => {
                let event = (lp.0 & 0xffff) as u32;
                match event {
                    NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONUP | WM_LBUTTONDBLCLK => show(hw),
                    WM_CONTEXTMENU | WM_RBUTTONUP => tray_menu(hw, ui(|s| english(&s.cfg)).unwrap_or(true), wp, event),
                    _ => (),
                }
                return LRESULT(0);
            }
            WM_CLOSE => {
                if ui(|s| {
                    s.forget_key_edits();
                    s.tray
                })
                .unwrap_or(false)
                {
                    let _ = ShowWindow(hw, SW_HIDE);
                    return LRESULT(0);
                }
            }
            WM_DESTROY => {
                WINDOW.store(0, Ordering::Release);
                let _ = KillTimer(Some(hw), TIMER);
                let _ = Shell_NotifyIconW(NIM_DELETE, &tray_data(hw));
                PostQuitMessage(0);
                return LRESULT(0);
            }
            _ => {
                if msg >= 0xc000
                    && ui(|s| {
                        if msg == s.taskbar {
                            s.tray = add_tray(hw, s.icon);
                            true
                        } else {
                            false
                        }
                    }) == Some(true)
                {
                    return LRESULT(0);
                }
            }
        }
        DefWindowProcW(hw, msg, wp, lp)
    }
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
        if RegisterClassW(&viewport) == 0 {
            return Err(WinError::from_thread().into());
        }
        let class = WNDCLASSW {
            lpfnWndProc: Some(window_proc),
            hInstance: instance,
            hCursor: cursor,
            hIcon: icon,
            lpszClassName: CLASS,
            ..Default::default()
        };
        if RegisterClassW(&class) == 0 {
            let error = WinError::from_thread();
            let _ = UnregisterClassW(VIEWPORT_CLASS, Some(instance));
            return Err(error.into());
        }
        let dpi = GetDpiForSystem().max(96);
        let mut work = rect(0, 0, scale(1060, dpi), scale(760, dpi));
        let _ = SystemParametersInfoW(
            SPI_GETWORKAREA,
            0,
            Some((&mut work as *mut RECT).cast()),
            SYSTEM_PARAMETERS_INFO_UPDATE_FLAGS(0),
        );
        let hw = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            CLASS,
            TITLE,
            STYLE,
            CW_USEDEFAULT,
            CW_USEDEFAULT,
            scale(1060, dpi).min(width(work)),
            scale(760, dpi).min(height(work)),
            None,
            None,
            Some(instance),
            None,
        );
        let result = hw.map_err(Into::into).and_then(|hw| {
            let result = pump(hw, instance, icon);
            if IsWindow(Some(hw)).as_bool() {
                let _ = DestroyWindow(hw);
            }
            UI.with(|s| s.replace(None));
            // Discard queued commands from a previous GUI lifetime without applying them on restart.
            if let Ok(rx) = mailbox().1.lock() {
                while rx.try_recv().is_ok() {}
            }
            result
        });
        let _ = UnregisterClassW(CLASS, Some(instance));
        let _ = UnregisterClassW(VIEWPORT_CLASS, Some(instance));
        result
    }
}

fn pump(hw: HWND, instance: HINSTANCE, icon: HICON) -> R {
    unsafe {
        SetWindowDisplayAffinity(hw, WDA_EXCLUDEFROMCAPTURE).or_else(|_| SetWindowDisplayAffinity(hw, WDA_MONITOR))?;
        let body = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            VIEWPORT_CLASS,
            w!(""),
            WS_CHILD | WS_VISIBLE | WS_CLIPCHILDREN,
            0,
            0,
            0,
            0,
            Some(hw),
            None,
            Some(instance),
            None,
        )?;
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
        for &(en, ru, a) in PHRASES {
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
    fn labels_fit_both_pages_at_all_scales() {
        let dc = unsafe { CreateCompatibleDC(None) };
        assert!(!dc.is_invalid());
        let p = Palette::new(false);
        for dpi in [96, 120, 144, 192] {
            let fonts = Fonts::new(dpi);
            for lang in ["en", "ru"] {
                let cfg = json!({"ui_lang":lang,"endpoint":config::PRESETS[0].1,"routes":{"native":true}});
                for page in [Page::Home, Page::Pro] {
                    let view = View {
                        cfg: &cfg,
                        voice: 0,
                        installed: false,
                        page,
                        step: Step::Provider,
                        draft: 0,
                        draft_saved: false,
                    };
                    let scene = compose(dc, &fonts, &p, dpi, scale(1060, dpi), view);
                    for item in scene.items {
                        let (r, font, s) = match item {
                            Item::Button(r, _, s, ..) => (
                                rect(r.left, r.top, width(r) - 2 * scale(14, dpi), height(r)),
                                Face::Button,
                                s,
                            ),
                            Item::Text(r, f, _, s) => (r, f, s),
                            Item::Input(mut r, _, s, _) => {
                                r.bottom -= scale(34, dpi);
                                (r, Face::Body, s)
                            }
                            _ => continue,
                        };
                        assert!(r.left >= 0 && r.top >= 0 && r.right <= scene.w && r.bottom <= scene.h);
                        let need = text(dc, fonts.0[font as usize], &s, r, p.ink, true);
                        assert!(
                            width(need) <= width(r) && height(need) <= height(r),
                            "{dpi} {lang} {s} {need:?} {r:?}"
                        );
                    }
                }
            }
        }
        let _ = unsafe { DeleteDC(dc) };
    }
}
