//! First run, local installation and Windows notification-area preferences.
use super::*;
use crate::speech_setup::ModelState;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};
use std::time::{Duration, Instant};

static MIC: AtomicBool = AtomicBool::new(false);
static BROWSER: AtomicU8 = AtomicU8::new(0); // 0=None, 1=Chrome, 2=Edge
fn browser_name() -> Option<&'static str> {
    match BROWSER.load(Ordering::Acquire) {
        1 => Some("Chrome"),
        2 => Some("Edge"),
        _ => None,
    }
}

thread_local! {
    static INSTALLED: bool = super::super::install::installed_here();
    static FROM_PREFS: Cell<bool> = const {Cell::new(false)};
    static RESTART: Cell<bool> = const { Cell::new(false) };
    static SPEECH_READY: Cell<bool> = const { Cell::new(false) };
    static GIGA_SELECTED: Cell<bool> = const { Cell::new(false) };
    static KNOWN_GIGA: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
    static ASR_STATE: Cell<ModelState> = const { Cell::new(ModelState::Missing) };
    static TTS_STATE: Cell<ModelState> = const { Cell::new(ModelState::Missing) };
    static ONLINE_REV: Cell<Option<u64>> = const { Cell::new(None) };
    static REGISTRY_JOB: RefCell<Option<mpsc::Receiver<Option<u64>>>> = const { RefCell::new(None) };
    static NEXT_CHECK: Cell<Option<Instant>> = const { Cell::new(None) };
}
pub(super) fn speech_ready() -> bool {
    SPEECH_READY.get()
}
pub(super) fn needs_giga() -> bool {
    KNOWN_GIGA.with_borrow(Option::is_none)
}
pub(super) fn giga_path() -> Option<PathBuf> {
    KNOWN_GIGA.with_borrow(Clone::clone)
}

// Only check the layout on a page change. The worker verifies all hashes before use.
pub(super) fn giga_present(path: &Path) -> bool {
    super::super::speech_setup::selected(path)
        && [
            "network/window.npy",
            "network/mel.npy",
            "network/raw.json",
        ]
        .iter()
        .all(|part| path.join(part).is_file())
}

fn find_giga() -> Option<PathBuf> {
    use std::env;
    let local = env::var_os("LOCALAPPDATA").map(PathBuf::from);
    [
        local.as_ref().map(|p| crate::speech_setup::default_pack(&p.join(r"WinDive\Models"))),
        env::current_exe().ok().map(|p| p.with_file_name("gigaam-v4")),
    ]
    .into_iter()
    .flatten()
    .find(|p| giga_present(p))
}

pub(super) fn speech_label() -> &'static str {
    match () {
        _ if MODE.get() == Mode::Download && !VOICE_DOWNLOAD.get() => bi("Installing GigaAM v4", "Установка GigaAM v4"),
        _ if GIGA_SELECTED.get() => bi("GigaAM v4 selected", "Выбран GigaAM v4"),
        _ if !needs_giga() => bi("GigaAM v4 found", "GigaAM v4 найден"),
        _ => bi("No speech pack", "Нет пакета речи"),
    }
}

fn model_state(id: i32) -> ModelState {
    if id == VOICE { TTS_STATE.get() } else { ASR_STATE.get() }
}
fn downloading(id: i32) -> bool {
    MODE.get() == Mode::Download && (id == VOICE) == VOICE_DOWNLOAD.get()
}
pub(super) fn model_status(id: i32) -> &'static str {
    use ModelState::*;
    if downloading(id) {
        return bi("Installing…", "Идёт установка…");
    }
    match model_state(id) {
        Missing if id == VOICE => bi("Not installed · optional", "Не установлено · по желанию"),
        Missing => bi("Not installed · Russian offline", "Не установлено · русский офлайн"),
        Choose => bi("Already on this PC", "Уже есть на компьютере"),
        Installed if id == VOICE => bi("Checking voice…", "Проверяю озвучку…"),
        Installed if REGISTRY_JOB.with_borrow(Option::is_some) =>
            bi("Checking for updates…", "Проверяю обновления…"),
        Installed if NEXT_CHECK.get().is_some() =>
            bi("Installed · update check failed", "Установлено · проверка не удалась"),
        Installed => bi("Installed · click to check", "Установлено · нажмите для проверки"),
        Current if id == VOICE => {
            if crate::settings::audio().spoken {
                bi("Spoken narration ON · click to mute", "Озвучка вкл. · нажмите чтобы выкл.")
            } else {
                bi("Spoken narration OFF · click to enable", "Озвучка выкл. · нажмите чтобы вкл.")
            }
        }
        Current => bi("Installed · up to date", "Установлено · обновлений нет"),
        Update => bi("Update available", "Доступно обновление"),
        Optional => bi("Ready · optional enhanced dictation", "Готово · можно улучшить диктовку"),
        Repair => bi("Files missing or outdated", "Файлы неполные или устарели"),
        Invalid => bi("Invalid model · choose a folder", "Пакет не проверен · смените папку"),
    }
}
fn caption(id: i32) -> &'static str {
    use ModelState::*;
    if downloading(id) {
        return i18n::tr(i18n::ui(), Key::Cancel);
    }
    match model_state(id) {
        Missing if id == VOICE => bi("Download · 201 MB", "Скачать · 201 МБ"),
        Missing => bi("Download · 486 MB", "Скачать · 486 МБ"),
        Choose => bi("Use GigaAM", "Выбрать GigaAM"),
        Installed if id != VOICE && NEXT_CHECK.get().is_some() =>
            bi("Check for updates", "Проверить версию"),
        Installed => bi("Installed", "Установлено"),
        Current => bi("Up to date", "Актуально"),
        Update => bi("Update", "Обновить"),
        Optional => bi("Improve dictation", "Улучшить диктовку"),
        Repair => bi("Repair", "Восстановить"),
        Invalid => bi("Choose folder", "Выбрать папку"),
    }
}
#[test]
fn model_controls_only_offer_updates_when_available() {
    let asr = ASR_STATE.replace(ModelState::Current);
    let tts = TTS_STATE.replace(ModelState::Current);
    for id in [DOWNLOAD, HOME_DOWNLOAD, VOICE] {
        assert_eq!(caption(id), bi("Up to date", "Актуально"));
    }
    ASR_STATE.set(ModelState::Optional);
    assert_eq!(caption(HOME_DOWNLOAD), bi("Improve dictation", "Улучшить диктовку"));
    ASR_STATE.set(ModelState::Update);
    assert_eq!(caption(DOWNLOAD), bi("Update", "Обновить"));
    assert_eq!(caption(VOICE), bi("Up to date", "Актуально"));
    ASR_STATE.set(asr);
    TTS_STATE.set(tts);
}
fn refresh_asr() {
    ASR_STATE.set(match giga_path() {
        None => ModelState::Missing,
        Some(_) if !GIGA_SELECTED.get() => ModelState::Choose,
        Some(path) => crate::speech_setup::pack_state(&path, ONLINE_REV.get()),
    });
}
fn refresh_voice() {
    if !crate::giga::edge::present() {
        let partial = std::env::var_os("LOCALAPPDATA").is_some_and(|p| {
            PathBuf::from(p).join(r"WinDive\Models\gigaedge-tts\model").exists()
        });
        TTS_STATE.set(if partial { ModelState::Repair } else { ModelState::Missing });
    } else { TTS_STATE.set(ModelState::Current);
    }
}

// Read only the signed registry in the background. Neither model installer
// is invoked by the timer. Offline or unsigned replies never imply "current".
fn check_registry() {
    if REGISTRY_JOB.with_borrow(Option::is_some) { return; }
    let (tx, rx) = mpsc::channel();
    if thread::Builder::new().spawn(move || {
        let rev = crate::giga::registry::Registry::online(&AtomicBool::new(false))
            .ok().flatten().map(|reg| reg.revision());
        let _ = tx.send(rev);
    }).is_ok() {
        REGISTRY_JOB.replace(Some(rx));
    }
}
pub(super) fn model_tick(hwnd: HWND) {
    if REGISTRY_JOB.with_borrow(Option::is_some) {
        let result = REGISTRY_JOB.with_borrow(|r| r.as_ref().map(mpsc::Receiver::try_recv));
        let rev = match result {
            Some(Ok(rev)) => rev,
            Some(Err(mpsc::TryRecvError::Disconnected)) => None,
            _ => return,
        };
        REGISTRY_JOB.replace(None);
        ONLINE_REV.set(rev);
        let seconds = if rev.is_some() { 6 * 3600 } else { 900 };
        NEXT_CHECK.set(Some(Instant::now() + Duration::from_secs(seconds)));
        refresh_asr();
    } else if GIGA_SELECTED.get() && !cfg!(test)
        && NEXT_CHECK.get().is_none_or(|at| Instant::now() >= at)
        && crate::update::auto_enabled()
    {
        check_registry();
    } else {
        return;
    }
    buttons(hwnd);
    unsafe { let _ = InvalidateRect(Some(hwnd), None, false); }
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
        MIC.store(
            crate::voice::microphones().iter().any(|(id, _)| mic.is_empty() || *id == mic),
            Ordering::Release,
        );
        let br = match crate::drive::browser_path() {
            Some(p) if p.ends_with("msedge.exe") => 2,
            Some(_) => 1,
            None => 0,
        };
        BROWSER.store(br, Ordering::Release);
    });
}

pub(super) fn store_updates(hwnd: HWND) {
    open_system(hwnd, w!("ms-windows-store://downloadsandupdates"));
}
fn open_system(hwnd: HWND, target: PCWSTR) {
    let opened = unsafe { windows::Win32::UI::Shell::ShellExecuteW(
        Some(hwnd), w!("open"), target, PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if opened.0 as isize <= 32 {
        status(hwnd, bi("Could not open the link.", "Не удалось открыть ссылку."), true);
    }
}

pub(super) fn guide(hwnd: HWND) {
    // Do not include the selected endpoint, model, key or any user text.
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

pub(super) fn privacy(hwnd: HWND) {
    open_system(hwnd, w!("ms-settings:privacy-microphone"));
}

pub(super) fn components_menu(hwnd: HWND, anchor_id: i32) {
    use crate::settings::{DEEPSEEK, GO, GOOGLE, KIMI, OPENAI, OPENROUTER, ROUTER};
    let vc_ok = crate::speech_setup::runtime_ready();
    let br_ok = browser_name().is_some();
    let asr_ok = speech_ready() && !matches!(ASR_STATE.get(), ModelState::Repair | ModelState::Invalid);
    let tts_ok = matches!(TTS_STATE.get(), ModelState::Installed | ModelState::Current);
    let badge = |ok: bool| if ok { bi("✓ installed", "✓ установлено") } else { bi("Download", "Скачать") };
    let providers: [(&str, &str, &str); 7] = [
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
        let hdr1 = wide(bi("Runtimes & components", "Среды и компоненты (1 клик)"));
        let _ = AppendMenuW(menu, MF_GRAYED, 0, PCWSTR(hdr1.as_ptr()));
        for (id, label) in [
            (1usize, format!("Microsoft Visual C++ x64  ·  {}", badge(vc_ok))),
            (2, format!("Google Chrome  ·  {}", badge(br_ok))),
            (3, format!("GigaAM v4 ({})  ·  {}", bi("speech", "речь"), badge(asr_ok))),
            (4, format!("GigaEdge TTS ({})  ·  {}", bi("voice", "озвучка"), badge(tts_ok))),
        ] {
            let _ = AppendMenuW(menu, MF_STRING, id, PCWSTR(wide(&label).as_ptr()));
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let hdr2 = wide(bi("AI Brains · subscriptions & API keys", "Мозги ИИ · подписки и API-ключи"));
        let _ = AppendMenuW(menu, MF_GRAYED, 0, PCWSTR(hdr2.as_ptr()));
        for (i, &(label, endpoint, _)) in providers.iter().enumerate() {
            let saved = !crate::settings::for_endpoint(endpoint).key.is_empty();
            let text = if saved {
                format!("{label}  ·  ✓")
            } else {
                format!("{label}  ·  {}", bi("Get key ↗", "Получить ключ ↗"))
            };
            let _ = AppendMenuW(menu, MF_STRING, 10 + i, PCWSTR(wide(&text).as_ptr()));
        }
        let mut r = RECT::default();
        let _ = GetWindowRect(child(hwnd, anchor_id), &mut r);
        let idx = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, r.left, r.bottom, None, hwnd, None).0;
        let _ = DestroyMenu(menu);
        idx
    };
    match choice {
        1 => {
            open_system(hwnd, w!("https://aka.ms/vc14/vc_redist.x64.exe"));
            status(hwnd, bi("Opening Microsoft Visual C++ x64 installer…", "Открываю загрузку Microsoft Visual C++ x64…"), false);
        }
        2 => {
            open_system(hwnd, w!("https://www.google.com/chrome/"));
            status(hwnd, bi("Opening Google Chrome download page…", "Открываю страницу загрузки Google Chrome…"), false);
        }
        3 => model_action(hwnd, DOWNLOAD),
        4 => model_action(hwnd, VOICE),
        n if n >= 10 => {
            if let Some(&(label, endpoint, url)) = providers.get((n - 10) as usize) {
                let target = wide(url);
                open_system(hwnd, PCWSTR(target.as_ptr()));
                page(hwnd, true);
                select_provider(hwnd, endpoint);
                unsafe { let _ = SetFocus(Some(child(hwnd, KEY))); }
                status(
                    hwnd,
                    &format!(
                        "{}: {label}. {}",
                        bi("Opened key page", "Открыт сайт ключа"),
                        bi("Paste the API key and click Save.", "Вставьте ключ API и нажмите «Сохранить».")
                    ),
                    false,
                );
            }
        }
        _ => {}
    }
}

pub(super) fn model_action(hwnd: HWND, id: i32) {
    use ModelState::*;
    match model_state(id) {
        Choose => {
            if let Some(path) = giga_path() {
                if let Err(error) = crate::settings::save_speech(&path) {
                    return status(hwnd, &error, true);
                }
                set(child(hwnd, SPEECH), &path.to_string_lossy());
                labels(hwnd);
                status(hwnd, bi("GigaAM selected.", "Выбрана модель GigaAM."), false);
            }
        }
        Installed if id != VOICE => {
            check_registry();
            unsafe { let _ = InvalidateRect(Some(hwnd), None, false); }
        }
        Installed | Current if id == VOICE => {
            apply_ui_setting(hwnd, Setting::Spoken(!crate::settings::audio().spoken));
            unsafe { let _ = InvalidateRect(Some(hwnd), None, false); }
        }
        Installed | Current => status(hwnd, model_status(id), false),
        Invalid => pick(hwnd),
        Missing | Update | Optional | Repair if id != VOICE && !crate::speech_setup::runtime_ready() => {
            let prompt = bi("GigaAM needs Microsoft Visual C++ x64. Open the Microsoft installer?",
                "Для GigaAM нужен Microsoft Visual C++ x64. Открыть установщик Microsoft?");
            status(hwnd, prompt, true);
            if unsafe { MessageBoxW(Some(hwnd), PCWSTR(wide(prompt).as_ptr()), w!("WinDive"), MB_YESNO | MB_ICONINFORMATION) } == IDYES {
                open_system(hwnd, w!("https://aka.ms/vc14/vc_redist.x64.exe"));
            }
        }
        Missing | Update | Optional | Repair => start(
            hwnd, Mode::Download, if id == VOICE { "::voice".into() } else { String::new() },
        ),
    }
}
pub(super) fn buttons(hwnd: HWND) {
    let mode = MODE.get();
    for id in [HOME_DOWNLOAD, DOWNLOAD, VOICE] {
        set(child(hwnd, id), caption(id));
    }
    for id in [LIVE, DICTATE] {
        unsafe {
            let _ = EnableWindow(child(hwnd, id), enabled(id, mode));
        }
    }
}

pub(super) fn installed() -> bool {
    crate::STORE || INSTALLED.with(|v| *v)
}
pub(super) fn restart_pending() -> bool {
    RESTART.get()
}

pub(super) fn editing() -> bool {
    SETUP.get() && FROM_PREFS.get()
}
pub(super) fn home(hwnd: HWND) {
    if editing() {
        page(hwnd, true);
        status(
            hwnd,
            bi("Click Save to apply connection changes.", "Чтобы применить изменения подключения, нажмите «Сохранить»."),
            false,
        );
        return;
    }
    page(hwnd, false);
    let state = if !speech_ready() && needs_giga() {
        bi("Type a task now. Download GigaAM for voice control (2 GB).", "Введите задачу или скачайте GigaAM для голосового управления. Нужно 2 ГБ.")
    } else if !speech_ready() {
        bi("Choose the existing GigaAM model to avoid downloading it again.", "Выберите скачанную модель GigaAM. Загружать её повторно не нужно.")
    } else if !tray::available() {
        bi("Tray icon unavailable. The window will stay on the taskbar.", "Значок пока недоступен. Окно останется на панели задач.")
    } else {
        bi("Click W near the clock to open WinDive. Press Ctrl + Q to quit.", "Значок W рядом с часами открывает WinDive. Чтобы выйти из программы, нажмите Ctrl + Q.")
    };
    status(hwnd, state, false);
}
pub(super) fn labels(hwnd: HWND) {
    static INIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
    let need_scan = SETUP.get() || !INIT.swap(true, std::sync::atomic::Ordering::AcqRel);
    if need_scan {
        let path = text(child(hwnd, SPEECH));
        let speech = Path::new(&path);
        let selected = giga_present(speech);
        GIGA_SELECTED.set(selected);
        SPEECH_READY.set(selected || is_pack(speech));
        KNOWN_GIGA.replace(if selected { Some(speech.to_owned()) } else { find_giga() });
        refresh_asr();
        refresh_voice();
    }
    set(
        child(hwnd, INSTALL),
        if crate::STORE {
            "Microsoft Store"
        } else if super::super::install::machine_here() {
            bi("Refresh Start shortcut", "Обновить ярлык в «Пуске»")
        } else {
            bi("Install in Program Files", "Установить в Program Files")
        },
    );
    set(
        child(hwnd, OPEN_HOME),
        if editing() {
            bi("Back to settings", "Вернуться к настройкам")
        } else if installed() {
            bi("Go to commands", "Перейти к командам")
        } else {
            bi("Open without installing", "Открыть без установки")
        },
    );
    set(child(hwnd, TRAY_SETTINGS), bi("Show in tray","Показать в трее"));
    buttons(hwnd);
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}
pub(super) fn open(hwnd: HWND) {
    refresh_devices();
    FROM_PREFS.set(PREFS.get());
    SETUP.set(true);
    render_page(hwnd, false);
    status(
        hwnd,
        if speech_ready() {
            bi("Speech is ready. Go to voice control.", "Распознавание готово. Перейдите к голосовым командам.")
        } else if installed() {
            bi("Text commands work without a microphone. Download GigaAM for Russian speech.", "Текстовые команды работают без микрофона. Для голосовых команд скачайте GigaAM.")
        } else {
            bi("Installation is optional. You can run WinDive directly.", "Установка не обязательна. WinDive можно запустить прямо из файла.")
        },
        false,
    );
}
pub(super) fn install(hwnd: HWND) {
    match super::super::install::install_machine() {
        Ok(msg) if super::super::install::machine_here() || editing() => status(hwnd, &msg, false),
        Ok(_) => {
            RESTART.set(true);
            if unsafe { DestroyWindow(hwnd) }.is_err() {
                RESTART.set(false);
                status(hwnd, bi("Installed. Open WinDive Live from Start.", "Установка завершена. Откройте WinDive Live через «Пуск»."), false);
            }
        }
        Err(err) => status(hwnd, &err, true),
    }
}
// Only on explicit user request. Explorer keeps a separate preference for
// each portable path. Never promote by filename or change system-wide policy.
fn pin_current_icon() -> bool {
    use windows::Win32::System::Registry::*;
    use windows::core::PWSTR;
    let Ok(exe) = std::env::current_exe() else {return false};
    unsafe {
        let mut root = HKEY::default();
        if RegOpenKeyExW(HKEY_CURRENT_USER,w!(r"Control Panel\NotifyIconSettings"),None,KEY_READ,&mut root).is_err() {
            return false;
        }
        let mut exact = None;
        for i in 0..4096 {
            let mut id=[0u16;64];
            let mut len=63;
            if RegEnumKeyExW(root,i,Some(PWSTR(id.as_mut_ptr())),&mut len,None,None,None,None).is_err() {break;}
            let mut buf=[0u16;1024];
            let mut bytes=size_of_val(&buf) as u32;
            if RegGetValueW(root,PCWSTR(id.as_ptr()),w!("ExecutablePath"),RRF_RT_REG_SZ|RRF_RT_REG_EXPAND_SZ,None,
                Some(buf.as_mut_ptr().cast()),Some(&mut bytes)).is_err() {continue;}
            let path=String::from_utf16_lossy(&buf[..bytes as usize/2]);
            if exe.to_string_lossy().eq_ignore_ascii_case(path.trim_end_matches('\0')) {
                if exact.is_some() {exact=None;break;}
                exact=Some(id);
            }
        }
        let ok=exact.is_some_and(|id| {
            let mut key=HKEY::default();
            if RegOpenKeyExW(root,PCWSTR(id.as_ptr()),None,KEY_SET_VALUE,&mut key).is_err(){return false;}
            let result=RegSetValueExW(key,w!("IsPromoted"),None,REG_DWORD,Some(&1u32.to_le_bytes())).is_ok();
            let _=RegCloseKey(key);
            result
        });
        let _=RegCloseKey(root);
        ok
    }
}
pub(super) fn taskbar(hwnd: HWND) {
    if tray::enable(hwnd) && pin_current_icon() {
        status(hwnd,bi("Show WinDive next to the clock is enabled.","Включён показ WinDive рядом с часами."),false);
        return;
    }
    // Older shells and ambiguous entries keep the Windows settings route.
    let action = unsafe {
        windows::Win32::UI::Shell::ShellExecuteW(
            Some(hwnd),
            w!("open"),
            w!("ms-settings:taskbar"),
            PCWSTR::null(),
            PCWSTR::null(),
            SW_SHOWNORMAL,
        )
    };
    if action.0 as isize <= 32 {
        status(hwnd, bi("Expand the arrow near the clock and drag W to the taskbar.", "Раскройте стрелку у часов и перетащите W на панель задач."), true);
    } else {
        status(
            hwnd,
            bi("Enable WinDive in taskbar notification area settings.", "В параметрах панели задач включите WinDive в списке значков области уведомлений."),
            false,
        );
    }
}
pub(super) fn model_folder(hwnd: HWND, id: i32) {
    let Some(base) = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    else {
        return status(hwnd, bi("Windows profile folder not found.", "Windows не нашла папку профиля."), true);
    };
    let base = base.join(r"WinDive\Models");
    let path = if id == VOICE_FOLDER {
        base.join("gigaedge-tts")
    } else {
        let selected = PathBuf::from(text(child(hwnd, SPEECH)));
        if is_pack(&selected) {
            selected
        } else {
            crate::speech_setup::default_pack(&base)
        }
    };
    let opened = (path.is_dir() || path.starts_with(&base) && std::fs::create_dir_all(&path).is_ok())
        && unsafe {
            windows::Win32::UI::Shell::ShellExecuteW(
                Some(hwnd),
                w!("open"),
                PCWSTR(wide(&path.to_string_lossy()).as_ptr()),
                PCWSTR::null(),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
            .0 as isize
                > 32
        };
    if opened {
        status(hwnd, &path.to_string_lossy(), false);
    } else {
        status(hwnd, bi("Could not open the model folder.", "Не удалось открыть папку модели."), true);
    }
}
fn ready(available: bool) -> &'static str {
    if available { "✓" } else { bi("no", "нет") }
}

pub(super) fn paint(dc: HDC, p: Palette, line: &impl Fn(Area, &str, usize, u32)) {
    let heading = |y, title: &str| {
        rounded(dc, rect([32, y + 7, 4, 17]), 2, p.red);
        line([48, y, 518, 31], title, 2, p.ink);
    };
    heading(
        82,
        if installed() {
            bi("WinDive installed", "WinDive установлен")
        } else {
            bi("Install on this PC", "Установка на этом компьютере")
        },
    );
    line(
        [32, 114, 534, 26],
        if crate::STORE {
            bi("Microsoft Store manages app updates.", "Приложение обновляется через Microsoft Store.")
        } else if super::super::install::machine_here() {
            bi("App in Program Files. Models and settings in your profile.", "Программа в Program Files. Модели и настройки в вашем профиле.")
        } else {
            bi("Windows will ask you to confirm installation in Program Files.", "Установка в Program Files требует подтверждения Windows.")
        },
        0,
        p.muted,
    );
    rounded(dc, rect([32, 211, 534, 1]), 0, p.edge);
    heading(224, speech_label());
    line(
        [32, 256, 534, 26],
        &format!("VC++ {}   GigaAM {}   GigaEdge {}   {} {}   {} {}   {} {}",
            ready(crate::speech_setup::runtime_ready()),
            ready(speech_ready() && !matches!(ASR_STATE.get(), ModelState::Repair | ModelState::Invalid)),
            ready(matches!(TTS_STATE.get(), ModelState::Installed | ModelState::Current)),
            bi("AI","ИИ"), ready(CLOUD.get()), browser_name().unwrap_or(bi("Browser","Браузер")),
            ready(browser_name().is_some()), bi("Mic","Микрофон"), ready(MIC.load(Ordering::Acquire))),
        0,
        p.muted,
    );
    rounded(dc, rect([32, 354, 534, 1]), 0, p.edge);
    heading(368, bi("System tray icon", "Значок рядом с часами"));
    line(
        [32, 401, 534, 26],
        if !tray::enabled() {
            bi("Show the icon near the clock until you quit WinDive.", "Можно показывать значок у часов до выхода из WinDive.")
        } else if !tray::available() && installed() {
            bi("Close minimizes to the taskbar. Press Ctrl + Q to quit.", "× сворачивает окно на панель задач. Для выхода нажмите Ctrl + Q.")
        } else if !tray::available() {
            bi("Tray unavailable. WinDive will minimize to the taskbar.", "Значок недоступен. Окно свернётся на панель задач.")
        } else {
            bi("Expand the arrow near the clock and drag W to the taskbar.", "Откройте стрелку у часов и перетащите значок W на панель задач.")
        },
        0,
        p.muted,
    );
}
