//! First run, local installation and Windows notification-area preferences.
use super::*;
use std::path::{Path, PathBuf};

thread_local! {
    static INSTALLED: bool = super::super::install::installed_here();
    static FROM_PREFS: Cell<bool> = const {Cell::new(false)};
    static RESTART: Cell<bool> = const { Cell::new(false) };
    static SPEECH_READY: Cell<bool> = const { Cell::new(false) };
    static GIGA_SELECTED: Cell<bool> = const { Cell::new(false) };
    static TYPE_FOUND:Cell<bool>=const{Cell::new(false)};
    static KNOWN_GIGA: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}
pub(super) fn has_type() -> bool {
    TYPE_FOUND.get()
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
            "network/v4_ctc_160ms_stream_frontend.onnx",
            "network/v4_ctc_160ms_stream_step.onnx",
            "network/v4_ctc_160ms_raw_ctc.onnx",
        ]
        .iter()
        .all(|part| path.join(part).is_file())
}

fn find_giga() -> Option<PathBuf> {
    use std::env;
    let local = env::var_os("LOCALAPPDATA").map(PathBuf::from);
    [
        local.as_ref().map(|p| p.join(r"WinDive\Models\gigaam-v4")),
        env::current_exe().ok().map(|p| p.with_file_name("gigaam-v4")),
        local.map(|p| p.join(r"Freefall\Models\gigaam-v4")),
    ]
    .into_iter()
    .flatten()
    .find(|p| giga_present(p))
}

pub(super) fn speech_label() -> &'static str {
    match () {
        _ if MODE.get() == Mode::Download => bi("Installing GigaAM v4", "Установка GigaAM v4"),
        _ if GIGA_SELECTED.get() => bi("GigaAM v4 selected", "Выбран GigaAM v4"),
        _ if speech_ready() => bi("Vosk selected", "Выбран Vosk"),
        _ if !needs_giga() => bi("GigaAM v4 found", "GigaAM v4 найден"),
        _ => bi("No speech pack", "Нет пакета речи"),
    }
}

pub(super) fn buttons(hwnd: HWND) {
    let mode = MODE.get();
    let pending = mode == Mode::Download;
    let asr = if pending && !VOICE_DOWNLOAD.get() {
        i18n::tr(i18n::ui(), Key::Cancel)
    } else if GIGA_SELECTED.get() {
        bi("Downloaded · verify", "Скачано · проверить")
    } else if !needs_giga() {
        bi("Use GigaAM", "Выбрать GigaAM")
    } else {
        bi("Download · 486 MB", "Скачать · 486 МБ")
    };
    set(child(hwnd, HOME_DOWNLOAD), asr);
    set(
        child(hwnd, DOWNLOAD),
        if pending || !GIGA_SELECTED.get() {
            asr
        } else {
            bi("Verify GigaAM v4", "Проверить GigaAM v4")
        },
    );
    set(
        child(hwnd, VOICE),
        if pending && VOICE_DOWNLOAD.get() {
            i18n::tr(i18n::ui(), Key::Cancel)
        } else if super::super::giga::edge::present() {
            bi("Downloaded · verify", "Скачано · проверить")
        } else {
            bi("Download · 201 MB", "Скачать · 201 МБ")
        },
    );
    for id in [LIVE, DICTATE, CLOUD_LIVE, TYPE_LIVE] {
        unsafe {
            let _ = EnableWindow(child(hwnd, id), enabled(id, mode, speech_ready()));
        }
    }
}

pub(super) fn installed() -> bool {
    INSTALLED.with(|v| *v)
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
        bi("Local Russian speech needs 2 GB. Spoken replies are optional. For other languages use Live WS.", "Начните с распознавания речи. Для установки нужно 2 ГБ. Голосовые ответы можно скачать отдельно.")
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
    let path = text(child(hwnd, SPEECH));
    let speech = Path::new(&path);
    TYPE_FOUND.set(
        std::env::var_os("LOCALAPPDATA").is_some_and(|s| PathBuf::from(s).join(r"Programs\Type\Type.exe").is_file()),
    );
    let selected = giga_present(speech);
    GIGA_SELECTED.set(selected);
    SPEECH_READY.set(selected || is_pack(speech));
    KNOWN_GIGA.replace(if selected { Some(speech.to_owned()) } else { find_giga() });
    set(
        child(hwnd, INSTALL),
        if super::super::install::machine_here() {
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
    set(child(hwnd, TRAY_SETTINGS), tray_caption(tray::enabled()));
    buttons(hwnd);
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}
pub(super) fn open(hwnd: HWND) {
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
fn tray_caption(enabled: bool) -> &'static str {
    if enabled {
        bi("Open taskbar settings", "Открыть настройки панели задач")
    } else {
        bi("Show tray icon", "Показывать значок у часов")
    }
}
pub(super) fn taskbar(hwnd: HWND) {
    if !tray::enabled() {
        let visible = tray::enable(hwnd);
        set(child(hwnd, TRAY_SETTINGS), tray_caption(true));
        unsafe {
            let _ = InvalidateRect(Some(hwnd), None, false);
        }
        if visible {
            status(
                hwnd,
                bi("W will appear near the clock. Close hides the window. Ctrl + Q quits.", "Значок появится рядом с часами. Теперь × скрывает окно. Для выхода нажмите Ctrl + Q."),
                false,
            );
        } else {
            status(
                hwnd,
                bi("Tray icon unavailable. WinDive will retry automatically.", "Значок пока недоступен. WinDive повторит попытку автоматически."),
                true,
            );
        }
        return;
    }
    // Only open the system personalization page. Windows owns promotion of icons.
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
            base.join("gigaam-v4")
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
        if super::super::install::machine_here() {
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
        if needs_giga() {
            bi("GigaAM v4 by Sber and ONNX Runtime require 2 GB.", "GigaAM v4 от Сбера и ONNX Runtime. Для установки нужно 2 ГБ.")
        } else {
            bi("Verify the model or choose a speech folder.", "Можно проверить модель или выбрать другую папку речи.")
        },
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
