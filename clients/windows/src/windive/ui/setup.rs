//! First run, local installation, quick-setup links, and taskbar tray preferences.
use super::*;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

static MIC: AtomicBool = AtomicBool::new(false);
static BROWSER: AtomicU8 = AtomicU8::new(0);
thread_local! {
    static INSTALLED: bool = super::super::install::installed_here();
    static FROM_PREFS: Cell<bool> = const { Cell::new(false) };
    static RESTART: Cell<bool> = const { Cell::new(false) };
}

pub(super) fn speech_ready() -> bool { crate::voice::tiny::ready() || crate::settings::audio().google_speech }
pub(super) fn speech_label() -> &'static str {
    if !crate::settings::audio().tiny_speech || crate::STORE { "Google · Transcribe Live" }
    else if modes::offline() || !crate::settings::audio().google_speech { "TinyASR · offline" }
    else { "Google + TinyASR" }
}
fn google_key(hwnd: HWND) {
    page(hwnd, true); select_provider(hwnd, crate::settings::GOOGLE);
    unsafe { let _ = SetFocus(Some(child(hwnd, KEY))); }
    status(hwnd, bi("Save your Google API key for speech.", "Сохраните ключ Google API для речи."), false);
}
pub(super) fn authorize(hwnd: HWND) -> bool {
    if modes::offline() { status(hwnd, bi("Allow network access for Google speech.", "Разрешите доступ к сети для речи Google."), true); return false; }
    if crate::settings::for_endpoint(crate::settings::GOOGLE).key.is_empty() { google_key(hwnd); return false; }
    let mut a = crate::settings::audio();
    if a.google_speech { return true; }
    let note = bi("Send microphone audio while listening and text for spoken replies to Google? Turn off anytime in Sound & shortcuts.",
        "Передавать Google звук микрофона во время диктовки и текст озвучки? Отключить можно в меню «Звук и клавиши».");
    if unsafe { MessageBoxW(Some(hwnd), PCWSTR(wide(note).as_ptr()), w!("WinDive · Google"), MB_YESNO | MB_DEFBUTTON2) } != IDYES { return false; }
    a.google_speech = true;
    if let Err(e) = crate::settings::save_audio(&a) { status(hwnd, &e, true); return false; }
    labels(hwnd); status(hwnd, bi("Google speech enabled", "Речь через Google включена"), false);
    true
}

pub(super) fn refresh_devices() {
    if cfg!(test) { return; }
    static RUNNING: AtomicBool = AtomicBool::new(false);
    if RUNNING.swap(true, Ordering::AcqRel) { return; }
    let _ = std::thread::Builder::new().name("WinDive-Devices".into()).spawn(|| {
        struct Done;
        impl Drop for Done { fn drop(&mut self) { RUNNING.store(false, Ordering::Release); } }
        let _done = Done;
        let mic = crate::settings::audio().mic;
        MIC.store(crate::voice::microphones().iter().any(|(id, _)| mic.is_empty() || *id == mic), Ordering::Release);
        BROWSER.store(match crate::drive::browser_path() { Some(p) if p.ends_with("msedge.exe") => 2, Some(_) => 1, None => 0 }, Ordering::Release);
    });
}

fn open_system(hwnd: HWND, target: PCWSTR) {
    if unsafe { windows::Win32::UI::Shell::ShellExecuteW(Some(hwnd), w!("open"), target, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) }.0 as isize <= 32 {
        status(hwnd, bi("Could not open the link.", "Не удалось открыть ссылку."), true);
    }
}
pub(super) fn store_updates(hwnd: HWND) { open_system(hwnd, w!("ms-windows-store://downloadsandupdates")); }
pub(super) fn privacy(hwnd: HWND) { open_system(hwnd, w!("ms-settings:privacy-microphone")); }
pub(super) fn guide(hwnd: HWND) {
    let target = match (i18n::ui() == Lang::Ru, SETUP.get(), PREFS.get()) {
        (true, true, _) => w!("https://windive.sayyar.space/ru/#guide-install"),
        (true, _, true) => w!("https://windive.sayyar.space/ru/#guide-api"),
        (true, _, _) => w!("https://windive.sayyar.space/ru/#guide"),
        (false, true, _) => w!("https://windive.sayyar.space/en/#guide-install"),
        (false, _, true) => w!("https://windive.sayyar.space/en/#guide-api"),
        (false, _, _) => w!("https://windive.sayyar.space/en/#guide"),
    };
    open_system(hwnd, target);
}

pub(super) fn components_menu(hwnd: HWND, anchor_id: i32) {
    use crate::settings::{DEEPSEEK, GO, GOOGLE, KIMI, OPENAI, OPENROUTER, ROUTER};
    let providers = [
        ("OpenCode Go (подписка · DeepSeek / Kimi)", GO, "https://opencode.ai"),
        ("OpenRouter (единый API-ключ)", OPENROUTER, "https://openrouter.ai/keys"),
        ("RouterAI (API · оплата из РФ)", ROUTER, "https://routerai.ru"),
        ("DeepSeek (прямой API-ключ)", DEEPSEEK, "https://platform.deepseek.com/api_keys"),
        ("Kimi · Moonshot AI (API-ключ)", KIMI, "https://platform.moonshot.ai/console/api-keys"),
        ("Google Gemini (AI Studio ключ)", GOOGLE, "https://aistudio.google.com/apikey"),
        ("OpenAI (API-ключ)", OPENAI, "https://platform.openai.com/api-keys"),
    ];
    let choice = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return };
        let _ = AppendMenuW(menu, MF_STRING, 2, PCWSTR(wide(&format!("Google Chrome · {}", if BROWSER.load(Ordering::Acquire) != 0 { bi("✓ installed", "✓ установлено") } else { bi("Download", "Скачать") })).as_ptr()));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        for (i, &(label, ep, _)) in providers.iter().enumerate() {
            let txt = if !crate::settings::for_endpoint(ep).key.is_empty() { format!("{label} · ✓") } else { format!("{label} · {}", bi("Get key ↗", "Получить ключ ↗")) };
            let _ = AppendMenuW(menu, MF_STRING, 10 + i, PCWSTR(wide(&txt).as_ptr()));
        }
        let mut r = RECT::default();
        let _ = GetWindowRect(child(hwnd, anchor_id), &mut r);
        let idx = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, r.left, r.bottom, None, hwnd, None).0;
        let _ = DestroyMenu(menu);
        idx
    };
    if choice == 2 { open_system(hwnd, w!("https://www.google.com/chrome/")); }
    else if choice >= 10 && let Some(&(label, ep, url)) = providers.get((choice - 10) as usize) {
        open_system(hwnd, PCWSTR(wide(url).as_ptr()));
        page(hwnd, true); select_provider(hwnd, ep);
        unsafe { let _ = SetFocus(Some(child(hwnd, KEY))); }
        status(hwnd, &format!("{}: {label}", bi("Opened key page", "Открыт сайт ключа")), false);
    }
}

pub(super) fn model_action(hwnd: HWND, id: i32) {
    if (id != HOME_DOWNLOAD || !crate::voice::tiny::ready()) && !authorize(hwnd) { return; }
    if id == VOICE { command(hwnd, TTS_PREVIEW); } else if id == DOWNLOAD { google_key(hwnd); } else { toggle_dictation(hwnd); }
}
pub(super) fn buttons(hwnd: HWND) {
    set(child(hwnd, HOME_DOWNLOAD), if speech_ready() { bi("Dictate", "Диктовать") } else { bi("Connect Google", "Подключить Google") });
    set(child(hwnd, DOWNLOAD), bi("Google API key", "Ключ Google API"));
    set(child(hwnd, VOICE), bi("Preview voice", "Прослушать"));
    for id in [LIVE, DICTATE] { unsafe { let _ = EnableWindow(child(hwnd, id), enabled(id, MODE.get())); } }
}
pub(super) fn installed() -> bool { crate::STORE || INSTALLED.with(|v| *v) }
pub(super) fn restart_pending() -> bool { RESTART.get() }
pub(super) fn editing() -> bool { SETUP.get() && FROM_PREFS.get() }
pub(super) fn home(hwnd: HWND) {
    if editing() { page(hwnd, true); return status(hwnd, bi("Click Save to apply changes.", "Нажмите «Сохранить» для применения."), false); }
    page(hwnd, false);
    status(hwnd, if !speech_ready() { bi("Connect Google or enable TinyASR in Sound & shortcuts.", "Подключите Google или включите TinyASR в «Звук и клавиши».") }
        else { bi("Click W near the clock to open WinDive. Ctrl + Q to quit.", "Значок W у часов открывает WinDive. Выход — Ctrl + Q.") }, false);
}
pub(super) fn labels(hwnd: HWND) {
    set(child(hwnd, INSTALL), if crate::STORE { "Microsoft Store" } else if super::super::install::machine_here() { bi("Refresh Start shortcut", "Обновить ярлык в «Пуске»") } else { bi("Install in Program Files", "Установить в Program Files") });
    set(child(hwnd, OPEN_HOME), if editing() { bi("Back to settings", "Вернуться к настройкам") } else if installed() { bi("Go to commands", "Перейти к командам") } else { bi("Open without installing", "Открыть без установки") });
    set(child(hwnd, TRAY_SETTINGS), bi("Show in tray", "Показать в трее"));
    buttons(hwnd);
    unsafe { let _ = InvalidateRect(Some(hwnd), None, false); }
}
pub(super) fn open(hwnd: HWND) {
    refresh_devices(); FROM_PREFS.set(PREFS.get()); SETUP.set(true); render_page(hwnd, false);
    status(hwnd, if speech_ready() { bi("Speech is ready.", "Распознавание готово.") } else { bi("Connect Google or TinyASR for speech.", "Подключите Google или TinyASR для речи.") }, false);
}
pub(super) fn install(hwnd: HWND) {
    match super::super::install::install_machine() {
        Ok(msg) if super::super::install::machine_here() || editing() => status(hwnd, &msg, false),
        Ok(_) => { RESTART.set(true); if unsafe { DestroyWindow(hwnd) }.is_err() { RESTART.set(false); status(hwnd, bi("Installed.", "Установка завершена."), false); } }
        Err(err) => status(hwnd, &err, true),
    }
}
pub(super) fn taskbar(hwnd: HWND) {
    tray::enable(hwnd);
    open_system(hwnd, w!("ms-settings:taskbar"));
    status(hwnd, bi("Enable WinDive in taskbar notification area settings.", "Включите WinDive в списке значков области уведомлений."), false);
}
pub(super) fn model_folder(hwnd: HWND, id: i32) { if id == SPEECH_FOLDER { google_key(hwnd); } else { model_action(hwnd, VOICE); } }
pub(super) fn paint(dc: HDC, p: Palette, line: &impl Fn(Area, &str, usize, u32)) {
    let heading = |y, title: &str| { rounded(dc, rect([32, y + 7, 4, 17]), 2, p.red); line([48, y, 518, 31], title, 2, p.ink); };
    heading(82, if installed() { bi("WinDive installed", "WinDive установлен") } else { bi("Install on this PC", "Установка на этом компьютере") });
    line([32, 114, 534, 26], if super::super::install::machine_here() { bi("App in Program Files. Settings in your profile.", "Программа в Program Files. Настройки в профиле.") } else { bi("Windows will ask to confirm installation in Program Files.", "Установка в Program Files требует подтверждения Windows.") }, 0, p.muted);
    rounded(dc, rect([32, 211, 534, 1]), 0, p.edge);
    heading(224, speech_label());
    line([32, 256, 534, 26], &format!("Google TTS   ·   {} {}", bi("Mic", "Микрофон"), if MIC.load(Ordering::Acquire) { "✓" } else { bi("no", "нет") }), 0, p.muted);
    rounded(dc, rect([32, 354, 534, 1]), 0, p.edge);
    heading(368, bi("System tray icon", "Значок рядом с часами"));
    line([32, 401, 534, 26], bi("Expand the arrow near the clock and drag W to the taskbar.", "Откройте стрелку у часов и перетащите значок W на панель задач."), 0, p.muted);
}
