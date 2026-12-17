//! First run, local installation and Windows notification-area preferences.
use super::*;
use std::path::Path;

thread_local! {
    static INSTALLED: bool = super::super::install::installed_here();
    static FROM_PREFS: Cell<bool> = const {Cell::new(false)};
    static RESTART: Cell<bool> = const { Cell::new(false) };
    static SPEECH_READY: Cell<bool> = const { Cell::new(false) };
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
    let state = if !is_pack(Path::new(&text(child(hwnd, SPEECH)))) {
        "Текстовые команды доступны. Для голоса откройте «Установка и трей»."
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
    let ready = is_pack(speech);
    SPEECH_READY.set(ready);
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
    set(
        child(hwnd, DOWNLOAD),
        match MODE.get() {
            Mode::Download => "Отменить загрузку",
            Mode::Stopping => "Останавливаю…",
            _ if ready && speech.join("network/streaming.json").is_file() => "Проверить GigaAM",
            _ => "Скачать GigaAM · 486 МБ",
        },
    );
    unsafe {
        let _ = InvalidateRect(Some(hwnd), None, false);
    }
}
pub(super) fn open(hwnd: HWND) {
    FROM_PREFS.set(PREFS.get());
    SETUP.set(true);
    labels(hwnd);
    render_page(hwnd, false);
    status(
        hwnd,
        if installed() {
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
pub(super) fn taskbar(hwnd: HWND) {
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
    heading(
        224,
        if SPEECH_READY.get() {
            "Папка речи выбрана"
        } else {
            "Русская речь · GigaAM v4"
        },
    );
    line(
        [32, 256, 534, 26],
        "GigaAM v4 от Сбера и ONNX Runtime. Для установки нужно 2 ГБ.",
        0,
        p.muted,
    );
    rounded(dc, rect([32, 354, 534, 1]), 0, p.edge);
    heading(368, "Значок рядом с часами");
    line(
        [32, 401, 534, 26],
        "Откройте стрелку у часов и перетащите значок W на панель задач.",
        0,
        p.muted,
    );
}
