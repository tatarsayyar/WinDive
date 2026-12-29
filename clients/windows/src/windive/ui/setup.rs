//! First run, local installation and Windows notification-area preferences.
use super::*;
use std::sync::atomic::{AtomicBool, AtomicU8, Ordering};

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
}
pub(super) fn speech_ready()->bool {crate::voice::tiny::ready() || crate::settings::audio().google_speech}
pub(super) fn speech_label()->&'static str{
    if !crate::settings::audio().tiny_speech || crate::STORE {"Google · Transcribe Live"}
    else if modes::offline() || !crate::settings::audio().google_speech {"TinyASR · offline"}
    else {"Google + TinyASR"}
}
fn google_key(hwnd:HWND){
    page(hwnd,true);
    select_provider(hwnd,crate::settings::GOOGLE);
    unsafe {let _=SetFocus(Some(child(hwnd,KEY)));}
    status(hwnd,bi("Save your Google API key for speech.", "Сохраните ключ Google API для речи."),false);
}
pub(super) fn authorize(hwnd:HWND)->bool{
    if modes::offline(){
        status(hwnd,bi("Allow network access for Google speech.", "Разрешите доступ к сети для речи Google."),true);
        return false;
    }
    if crate::settings::for_endpoint(crate::settings::GOOGLE).key.is_empty(){
        google_key(hwnd);
        return false;
    }
    let mut a=crate::settings::audio();
    if a.google_speech {return true}
    let note=bi("Send microphone audio while listening, text for spoken replies and audio from files you ask to transcribe to Google? Free tier data may be used to improve Google services. Turn this off in Sound & shortcuts.",
        "Передавать Google звук микрофона во время диктовки и управления, текст озвучки и звук файлов при расшифровке? На бесплатном тарифе Google может использовать данные для улучшения сервисов. Отключить можно в меню «Звук и клавиши».");
    if unsafe{MessageBoxW(Some(hwnd),PCWSTR(wide(note).as_ptr()),w!("WinDive · Google"),MB_YESNO|MB_DEFBUTTON2)}!=IDYES{return false}
    a.google_speech=true;
    if let Err(e)=crate::settings::save_audio(&a){status(hwnd,&e,true);return false}
    labels(hwnd);
    status(hwnd,bi("Google speech enabled", "Речь через Google включена"),false);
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
    let br_ok = browser_name().is_some();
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

            (2usize, format!("Google Chrome  ·  {}", badge(br_ok))),
            (3, "Google · Transcribe Live".to_owned()),
            (4, "Google · Flash-Lite TTS".to_owned()),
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
    if (id!=HOME_DOWNLOAD || !crate::voice::tiny::ready()) && !authorize(hwnd){return}
    if id==VOICE {command(hwnd,TTS_PREVIEW)}
    else if id==DOWNLOAD {google_key(hwnd)}
    else {toggle_dictation(hwnd)}
}
pub(super) fn buttons(hwnd: HWND) {
    set(child(hwnd, HOME_DOWNLOAD),if speech_ready(){bi("Dictate", "Диктовать")}else{bi("Connect Google","Подключить Google")});
    set(child(hwnd, DOWNLOAD),bi("Google API key","Ключ Google API"));
    set(child(hwnd, VOICE),bi("Preview voice","Прослушать"));
    for id in [LIVE, DICTATE] {
        unsafe {let _=EnableWindow(child(hwnd,id),enabled(id,MODE.get()));}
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
    let state = if !speech_ready() {
        bi("Connect Google to dictate or enter a task below.","Подключите Google или включите TinyASR в меню «Звук и клавиши».")
    } else if !tray::available() {
        bi("Tray icon unavailable. The window will stay on the taskbar.", "Значок пока недоступен. Окно останется на панели задач.")
    } else {
        bi("Click W near the clock to open WinDive. Press Ctrl + Q to quit.", "Значок W рядом с часами открывает WinDive. Чтобы выйти из программы, нажмите Ctrl + Q.")
    };
    status(hwnd, state, false);
}
pub(super) fn labels(hwnd: HWND) {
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
            bi("Connect Google to enable speech.", "Для голоса подключите Google или выберите TinyASR в меню «Звук и клавиши».")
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
pub(super) fn model_folder(hwnd:HWND,id:i32){
    if id==SPEECH_FOLDER {google_key(hwnd)}else{model_action(hwnd,VOICE)}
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
            bi("App in Program Files. Settings in your profile.", "Программа в Program Files. Настройки в вашем профиле.")
        } else {
            bi("Windows will ask you to confirm installation in Program Files.", "Установка в Program Files требует подтверждения Windows.")
        },
        0,
        p.muted,
    );
    rounded(dc, rect([32, 211, 534, 1]), 0, p.edge);
    heading(224, speech_label());
    line([32,256,534,26],&format!("Google TTS   ·   {} {}",bi("Mic","Микрофон"),ready(MIC.load(Ordering::Acquire))),0,p.muted);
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
