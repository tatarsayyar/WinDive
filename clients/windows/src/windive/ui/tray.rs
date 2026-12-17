//! One shell icon per interactive session. All callbacks run on the UI thread.
use super::*;
use windows::Win32::{
    Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, POINT},
    System::Threading::CreateMutexW,
    UI::Shell as shell,
};

const NIN_KEYSELECT: u32 = shell::NIN_SELECT | 1;
const EVENT: u32 = WM_APP + 51;
const RESTORE: u32 = WM_APP + 52;
const RETRY: usize = 3;
const ICON_ID: u32 = 1;
thread_local! {
    static CREATED: Cell<u32> = const { Cell::new(0) };
    static ICON: Cell<HICON> = Cell::new(HICON::default());
    static PRESENT: Cell<bool> = const { Cell::new(false) };
    static WAITING: Cell<bool> = const { Cell::new(false) };
    static V4: Cell<bool> = const { Cell::new(false) };
}

pub(super) struct Instance(HANDLE);
impl Drop for Instance {
    fn drop(&mut self) {
        unsafe {
            let _ = CloseHandle(self.0);
        }
    }
}
pub(super) fn claim(class: PCWSTR) -> windows::core::Result<Option<Instance>> {
    unsafe {
        let handle = CreateMutexW(None, false, w!("Local\\WinDive.Live.Tray"))?;
        let existing = GetLastError() == ERROR_ALREADY_EXISTS;
        let guard = Instance(handle);
        if !existing {
            return Ok(Some(guard));
        }
        // The other process may still be constructing its window.
        for _ in 0..60 {
            if let Ok(hwnd) = FindWindowW(class, PCWSTR::null()) {
                let mut pid = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                let _ = AllowSetForegroundWindow(pid);
                PostMessageW(Some(hwnd), RESTORE, WPARAM(0), LPARAM(0))?;
                return Ok(None);
            }
            thread::sleep(std::time::Duration::from_millis(40));
        }
        Err(windows::core::Error::new(
            windows::core::HRESULT(0x800705B4u32 as i32),
            "WinDive уже запускается.",
        ))
    }
}

pub(super) fn phase(message: &str) -> &'static str {
    if message.starts_with("Пауза ·") {
        "Пауза"
    } else if message.starts_with("Live · загружаю") || message.starts_with("Загружаю речь") || message == "Запускаю…"
    {
        "Загрузка"
    } else if message.starts_with("Повторите") || message.contains("Повторите команду") {
        "Повторите команду"
    } else if message.ends_with("· слушаю") {
        "Слушаю"
    } else {
        "Live"
    }
}

fn tip(mode: Mode, backup: bool) -> String {
    if mode.controls_desktop() {
        let current = if mode == Mode::Live {
            STATUS.with_borrow(|s| phase(&s.0))
        } else {
            "Задача"
        };
        let key = if backup { "F10" } else { "Space" };
        return format!("WinDive · {current} · Остановить Ctrl + Shift + {key}");
    }
    match mode {
        Mode::Idle => "WinDive · Готов к работе",
        Mode::Live | Mode::Task => "WinDive",
        Mode::Login => "WinDive · Вход",
        Mode::Probe => "WinDive · Проверка",
        Mode::Update => "WinDive · Обновление",
        Mode::Download => "WinDive · Установка GigaAM",
        Mode::Stopping => "WinDive · Останавливаю…",
    }
    .to_owned()
}

fn notify(hwnd: HWND, action: shell::NOTIFY_ICON_MESSAGE) -> bool {
    let mut data = shell::NOTIFYICONDATAW {
        cbSize: size_of::<shell::NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        hIcon: ICON.get(),
        uFlags: shell::NIF_ICON | shell::NIF_MESSAGE | shell::NIF_TIP | shell::NIF_SHOWTIP,
        uCallbackMessage: EVENT,
        Anonymous: shell::NOTIFYICONDATAW_0 {
            uVersion: shell::NOTIFYICON_VERSION_4,
        },
        ..Default::default()
    };
    let label = tip(MODE.get(), BACKUP.get());
    for (to, from) in data.szTip.iter_mut().take(127).zip(label.encode_utf16()) {
        *to = from;
    }
    unsafe { shell::Shell_NotifyIconW(action, &data).as_bool() }
}

pub(super) fn available() -> bool {
    PRESENT.get()
}
pub(super) fn set_icon(icon: HICON) {
    ICON.set(icon);
}
pub(super) fn install(hwnd: HWND, icon: HICON) {
    if ICON.get().is_invalid() {
        set_icon(icon);
    }
    CREATED.set(unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) });
    sync(hwnd);
}

pub(super) fn sync(hwnd: HWND) -> bool {
    if ICON.get().is_invalid() {
        return false;
    }
    if PRESENT.get() && notify(hwnd, shell::NIM_MODIFY) {
        return true;
    }
    // Explorer can restart or broadcast TaskbarCreated on a DPI change.
    let ok = notify(hwnd, shell::NIM_ADD) || notify(hwnd, shell::NIM_MODIFY);
    PRESENT.set(ok);
    unsafe {
        if ok {
            V4.set(notify(hwnd, shell::NIM_SETVERSION));
            let _ = KillTimer(Some(hwnd), RETRY);
        } else {
            let _ = SetTimer(Some(hwnd), RETRY, 10000, None);
            if !IsWindowVisible(hwnd).as_bool() {
                let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
            }
        }
    }
    ok
}
pub(super) fn remove(hwnd: HWND) {
    unsafe {
        let _ = KillTimer(Some(hwnd), RETRY);
    }
    ICON.set(HICON::default());
    PRESENT.set(false);
    notify(hwnd, shell::NIM_DELETE);
}
fn show(hwnd: HWND) {
    WAITING.set(false);
    unsafe {
        let _ = ShowWindow(hwnd, SW_RESTORE);
        let _ = SetForegroundWindow(hwnd);
    }
}
fn hide(hwnd: HWND) {
    WAITING.set(false);
    unsafe {
        let _ = ShowWindow(hwnd, SW_HIDE);
    }
}
pub(super) fn wait_for_audio(hwnd: HWND) {
    // A tray command may start while the main window is already hidden.
    WAITING.set(unsafe { IsWindowVisible(hwnd).as_bool() });
}
pub(super) fn ready(hwnd: HWND) {
    // A user who restored the window explicitly must never lose it on a
    // later Type hand-off or a reconnect.
    if WAITING.replace(false) && MODE.get() == Mode::Live {
        if PRESENT.get() {
            hide(hwnd);
        } else {
            unsafe {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
        }
    }
}

fn popup(hwnd: HWND, wp: WPARAM) {
    let choice = unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            show(hwnd);
            return;
        };
        let _ = AppendMenuW(menu, MF_STRING, 1, w!("Открыть WinDive"));
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        match MODE.get() {
            Mode::Idle => {
                let _ = AppendMenuW(menu, MF_STRING, 2, w!("Начать Live"));
                let _ = AppendMenuW(menu, MF_STRING, 3, w!("Live без облака"));
                append_restart(menu);
            }
            Mode::Live => {
                let _ = AppendMenuW(menu, MF_STRING, 4, w!("Остановить Live"));
            }
            Mode::Stopping => {
                let _ = AppendMenuW(menu, MF_GRAYED, 0, w!("Останавливаю…"));
            }
            _ => {
                let _ = AppendMenuW(menu, MF_STRING, 4, w!("Остановить"));
            }
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, 5, w!("Выйти из WinDive"));
        let mut pt = POINT {
            x: wp.0 as i16 as i32,
            y: (wp.0 >> 16) as i16 as i32,
        };
        if !V4.get() || (pt.x == -1 && pt.y == -1) {
            let _ = GetCursorPos(&mut pt);
        }
        let _ = SetForegroundWindow(hwnd);
        let result = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON,
            pt.x,
            pt.y,
            None,
            hwnd,
            None,
        )
        .0;
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        result
    };
    match choice {
        0 => {
            notify(hwnd, shell::NIM_SETFOCUS);
        }
        1 => show(hwnd),
        2 | 3 if MODE.get() == Mode::Idle => {
            if PREFS.get() || setup::editing() {
                // Only dispatch from saved settings. Never discard a draft key.
                show(hwnd);
                status(
                    hwnd,
                    "Сохраните настройки или вернитесь к командам перед запуском Live.",
                    true,
                );
                return;
            }
            if SETUP.get() {
                page(hwnd, false);
            }
            command(hwnd, if choice == 2 { LIVE } else { LOCAL_LIVE });
            if MODE.get() == Mode::Idle {
                show(hwnd);
            }
        }
        4 => stop(hwnd),
        5 => quit(hwnd),
        id if id == RESTART_ITEM as i32 => restart_update(hwnd),
        _ => {}
    }
}

pub(super) fn handle(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> bool {
    match msg {
        RESTORE => show(hwnd),
        WM_CLOSE if sync(hwnd) => hide(hwnd),
        WM_SYSCOMMAND if wp.0 & 0xfff0 == SC_MINIMIZE as usize && sync(hwnd) => hide(hwnd),
        WM_TIMER if wp.0 == RETRY => {
            sync(hwnd);
        }
        id if id != 0 && id == CREATED.get() => {
            sync(hwnd);
        }
        EVENT if PRESENT.get() => {
            let event = lp.0 as u32 & 0xffff;
            let id = if V4.get() { lp.0 as u32 >> 16 } else { wp.0 as u32 };
            if id == ICON_ID {
                match (V4.get(), event) {
                    (true, shell::NIN_SELECT | NIN_KEYSELECT) | (false, WM_LBUTTONUP) => show(hwnd),
                    (true, WM_CONTEXTMENU) | (false, WM_RBUTTONUP) => popup(hwnd, wp),
                    _ => {}
                }
            }
        }
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn tooltip_matches_stop_shortcut() {
        assert_eq!(phase("Пауза · жду микрофон или подключение RDP"), "Пауза");
        assert_eq!(phase("Live без облака · слушаю"), "Слушаю");
        assert_eq!(phase("Напечатай личный текст"), "Live");
        assert!(tip(Mode::Live, false).contains("Space"));
        assert!(tip(Mode::Live, true).contains("F10"));
        assert!(!tip(Mode::Idle, false).contains("Live"));
    }
    #[test]
    #[ignore = "requires interactive Windows Explorer"]
    fn shell_lifecycle() {
        unsafe {
            let hwnd = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                w!("STATIC"),
                w!("WinDive tray test"),
                WS_OVERLAPPEDWINDOW,
                0,
                0,
                300,
                150,
                None,
                None,
                None,
                None,
            )
            .unwrap();
            let icon = LoadIconW(None, IDI_APPLICATION).unwrap();
            install(hwnd, icon);
            assert!(PRESENT.get());
            assert!(notify(hwnd, shell::NIM_MODIFY));
            let (wp, lp) = if V4.get() {
                (0, (ICON_ID << 16) | shell::NIN_SELECT)
            } else {
                (ICON_ID, WM_LBUTTONUP)
            };
            assert!(handle(hwnd, EVENT, WPARAM(wp as usize), LPARAM(lp as isize)));
            assert!(IsWindowVisible(hwnd).as_bool());
            assert!(handle(hwnd, WM_SYSCOMMAND, WPARAM(SC_MINIMIZE as usize), LPARAM(0)));
            assert!(!IsWindowVisible(hwnd).as_bool());
            assert!(handle(hwnd, RESTORE, WPARAM(0), LPARAM(0)));
            assert!(IsWindowVisible(hwnd).as_bool());
            assert!(handle(hwnd, WM_CLOSE, WPARAM(0), LPARAM(0)));
            assert!(!IsWindowVisible(hwnd).as_bool());
            assert!(notify(hwnd, shell::NIM_DELETE));
            assert!(handle(hwnd, CREATED.get(), WPARAM(0), LPARAM(0)));
            assert!(notify(hwnd, shell::NIM_MODIFY));
            remove(hwnd);
            assert!(!notify(hwnd, shell::NIM_MODIFY));
            DestroyWindow(hwnd).unwrap();
        }
    }
}
