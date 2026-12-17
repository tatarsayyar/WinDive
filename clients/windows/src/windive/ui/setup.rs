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
    static TYPE_SELECTED:Cell<bool>=const{Cell::new(false)};
    static KNOWN_GIGA: RefCell<Option<PathBuf>> = const { RefCell::new(None) };
}
pub(super) fn has_type() -> bool {
    TYPE_FOUND.get()
}
pub(super) fn using_type() -> bool {
    TYPE_SELECTED.get()
}
pub(super) fn is_type(path: &Path) -> bool {
    path.ends_with(r"asr\model") && super::super::giga::local_asr::installed().as_deref() == Some(path)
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
        _ if MODE.get() == Mode::Download => "Установка GigaAM v4",
        _ if using_type() => "Выбран GigaAM из Type",
        _ if GIGA_SELECTED.get() => "Выбран GigaAM v4",
        _ if speech_ready() => "Выбран Vosk",
        _ if !needs_giga() => "GigaAM v4 найден",
        _ => "Нет пакета речи",
    }
}

fn caption(mode: Mode, selected: bool, found: bool) -> &'static str {
    match mode {
        Mode::Download => "Отменить загрузку",
        Mode::Stopping => "Останавливаю…",
        _ if selected => "Проверить GigaAM",
        _ if found => "Выбрать GigaAM v4",
        _ => "Скачать GigaAM · 486 МБ",
    }
}

pub(super) fn buttons(hwnd: HWND) {
    let mode = MODE.get();
    let caption = if mode == Mode::Download && CHECK_TYPE.get() {
        "Отменить проверку"
    } else {
        caption(mode, GIGA_SELECTED.get(), !needs_giga())
    };
    set(
        child(hwnd, HOME_TYPE),
        if using_type() || SHARED_ACTIVE.get() {
            "✓ GigaAM из Type"
        } else {
            "GigaAM из Type"
        },
    );
    if has_type() && GIGA_SELECTED.get() && mode == Mode::Idle {
        set(child(hwnd, HOME_DOWNLOAD), "✓ GigaAM WinDive");
    } else {
        set(child(hwnd, HOME_DOWNLOAD), caption);
    }
    set(child(hwnd, DOWNLOAD), caption);
    for id in [LIVE, LOCAL_LIVE, TYPE_LIVE] {
        unsafe {
            let _ = EnableWindow(child(hwnd, id), enabled(id, mode, speech_ready() || id == TYPE_LIVE && has_type()));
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
            "Чтобы применить изменения подключения, нажмите «Сохранить».",
            false,
        );
        return;
    }
    page(hwnd, false);
    let state = if !speech_ready() && has_type() {
        "В Type найден GigaAM v4. Нажмите «GigaAM из Type» для работы без загрузки."
    } else if !speech_ready() && needs_giga() {
        "Нажмите «Скачать GigaAM». Нужно 2 ГБ свободного места."
    } else if !speech_ready() {
        "Нажмите «Выбрать GigaAM v4». Загружать пакет заново не нужно."
    } else if !tray::enabled() {
        "Кнопка × закрывает WinDive. Включить трей можно в «Установка и трей»."
    } else if !tray::available() {
        "Значок недоступен. Окно останется на панели задач."
    } else {
        "Значок W находится у часов или под стрелкой рядом с ними."
    };
    status(hwnd, state, false);
}
pub(super) fn labels(hwnd: HWND) {
    let path = text(child(hwnd, SPEECH));
    let speech = Path::new(&path);
    let compatible = super::super::giga::local_asr::installed();
    TYPE_FOUND.set(compatible.is_some());
    TYPE_SELECTED.set(compatible.as_deref() == Some(speech));
    let selected = giga_present(speech);
    GIGA_SELECTED.set(selected);
    SPEECH_READY.set(selected || is_pack(speech));
    KNOWN_GIGA.replace(if selected { Some(speech.to_owned()) } else { find_giga() });
    set(
        child(hwnd, INSTALL),
        if installed() {
            "Добавить в «Пуск»"
        } else {
            "Установить для меня"
        },
    );
    set(
        child(hwnd, OPEN_HOME),
        if editing() {
            "Вернуться к настройкам"
        } else if installed() {
            "Перейти к командам"
        } else {
            "Открыть без установки"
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
            "Пакет речи выбран. Для Live перейдите к командам."
        } else if installed() {
            "Текстовые команды работают без микрофона. Для Live нужен пакет речи."
        } else {
            "Установка не обязательна. WinDive можно запустить прямо из файла."
        },
        false,
    );
}
pub(super) fn install(hwnd: HWND) {
    match super::super::install::install() {
        Ok(msg) if installed() || editing() => status(hwnd, &msg, false),
        Ok(_) => {
            RESTART.set(true);
            if unsafe { DestroyWindow(hwnd) }.is_err() {
                RESTART.set(false);
                status(hwnd, "Установка завершена. Откройте WinDive Live через «Пуск».", false);
            }
        }
        Err(err) => status(hwnd, &err, true),
    }
}
fn tray_caption(enabled: bool) -> &'static str {
    if enabled {
        "Открыть настройки панели задач"
    } else {
        "Включить трей"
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
            status(hwnd, "Трей включён до выхода. Теперь × скрывает окно. Для выхода нажмите Ctrl + Q.", false);
        } else {
            status(hwnd, "Значок пока недоступен. WinDive повторит попытку автоматически.", true);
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
        status(hwnd, "Раскройте стрелку у часов и перетащите W на панель задач.", true);
    } else {
        status(
            hwnd,
            "В параметрах панели задач включите WinDive в списке значков области уведомлений.",
            false,
        );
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
            "WinDive установлен"
        } else {
            "Установка на этом компьютере"
        },
    );
    line(
        [32, 114, 534, 26],
        if installed() {
            "Ярлык «WinDive Live» в меню «Пуск» вернёт окно из трея."
        } else {
            "Программа и ярлык в меню «Пуск» появятся только в вашем профиле."
        },
        0,
        p.muted,
    );
    rounded(dc, rect([32, 211, 534, 1]), 0, p.edge);
    heading(224, speech_label());
    line(
        [32, 256, 534, 26],
        if needs_giga() {
            "GigaAM v4 от Сбера и ONNX Runtime. Для установки нужно 2 ГБ."
        } else {
            "Можно проверить модель или выбрать другую папку речи."
        },
        0,
        p.muted,
    );
    rounded(dc, rect([32, 354, 534, 1]), 0, p.edge);
    heading(368, "Значок рядом с часами");
    line(
        [32, 401, 534, 26],
        if !tray::enabled() {
            "Без установки трей можно включить до выхода из WinDive."
        } else if !tray::available() && installed() {
            "× сворачивает окно на панель задач. Для выхода нажмите Ctrl + Q."
        } else if !tray::available() {
            "Пока значок недоступен, кнопка × закрывает WinDive."
        } else {
            "Откройте стрелку у часов и перетащите значок W на панель задач."
        },
        0,
        p.muted,
    );
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn portable_tray_opt_in_precedes_taskbar_settings() {
        assert_eq!(tray_caption(false), "Включить трей");
        assert_eq!(tray_caption(true), "Открыть настройки панели задач");
    }
    #[test]
    fn download_action_matches_local_packages_and_worker() {
        assert_eq!(caption(Mode::Idle, false, false), "Скачать GigaAM · 486 МБ");
        assert_eq!(caption(Mode::Idle, false, true), "Выбрать GigaAM v4");
        assert_eq!(caption(Mode::Idle, true, true), "Проверить GigaAM");
        for selected in [false, true] {
            assert_eq!(caption(Mode::Download, selected, selected), "Отменить загрузку");
            assert_eq!(caption(Mode::Stopping, selected, selected), "Останавливаю…");
        }
    }
}
