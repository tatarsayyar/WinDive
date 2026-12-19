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
const MENU_TIMER: usize = 4;
const ICON_ID: u32 = 1;
const CHECK_MS: u32 = 30_000;
thread_local! {
    static CREATED: Cell<u32> = const { Cell::new(0) };
    static ICON: Cell<HICON> = Cell::new(HICON::default());
    // Explorer remembers each EXE path even after NIM_DELETE. Do not register
    // a portable download or a test binary unless explicitly requested.
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    static PRESENT: Cell<bool> = const { Cell::new(false) };
    static WAITING: Cell<bool> = const { Cell::new(false) };
    static V4: Cell<bool> = const { Cell::new(false) };
    static POPUP: Cell<bool> = const { Cell::new(false) };
    static PENDING_MENU: Cell<bool> = const { Cell::new(false) };
}

fn icon_rect(hwnd: HWND) -> windows::core::Result<RECT> {
    let id = shell::NOTIFYICONIDENTIFIER {
        cbSize: size_of::<shell::NOTIFYICONIDENTIFIER>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        ..Default::default()
    };
    unsafe { shell::Shell_NotifyIconGetRect(&id) }
}

fn geometry(hwnd: HWND) -> Option<(RECT, RECT)> {
    let mut frame = RECT::default();
    let mut info = MONITORINFO {
        cbSize: size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    unsafe {
        GetWindowRect(hwnd, &mut frame).ok()?;
        let monitor = MonitorFromRect(&frame, MONITOR_DEFAULTTONEAREST);
        GetMonitorInfoW(monitor, &mut info)
            .as_bool()
            .then_some((frame, info.rcWork))
    }
}

fn overlaps(frame: RECT, area: RECT) -> bool {
    frame.left.max(area.left) < frame.right.min(area.right) && frame.top.max(area.top) < frame.bottom.min(area.bottom)
}

fn fit_position(frame: RECT, area: RECT) -> (i32, i32) {
    let x = frame
        .left
        .clamp(area.left, (area.right - (frame.right - frame.left)).max(area.left));
    let y = frame
        .top
        .clamp(area.top, (area.bottom - (frame.bottom - frame.top)).max(area.top));
    (x, y)
}

fn keep_in_view(hwnd: HWND) {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() {
            return;
        }
        if let Some((frame, area)) = geometry(hwnd) {
            let (x, y) = fit_position(frame, area);
            if (x, y) != (frame.left, frame.top) {
                let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE);
            }
        }
    }
}

// Read-only: do not claim the mutex, send messages, open or modify any window.
// Explorer may return an overflow anchor. This does not prove user pinning.
pub(crate) fn tray_status() -> serde_json::Value {
    use freefall_windows::win::probe::{image_path, pid_of};
    let Ok(hwnd) = (unsafe { FindWindowW(w!("WinDiveLiveRust.Tray"), PCWSTR::null()) }) else {
        return serde_json::json!({
            "running": false, "icon_rect_found": false,
            "window_rect": null, "work_area": null, "on_screen": false,
        });
    };
    let pid = pid_of(hwnd);
    let exe = image_path(pid).and_then(|p| std::fs::canonicalize(p).ok());
    let target = super::super::install::target().ok().and_then(|p| p.canonicalize().ok());
    let machine = super::super::install::machine_target()
        .ok()
        .and_then(|p| p.canonicalize().ok());
    let installed = exe.map(|a| Some(&a) == target.as_ref() || Some(&a) == machine.as_ref());
    let result = icon_rect(hwnd);
    let rect = result
        .as_ref()
        .ok()
        .filter(|r| r.right > r.left && r.bottom > r.top)
        .map(|r| [r.left, r.top, r.right, r.bottom]);
    let code = result.err().map(|e| format!("0x{:08X}", e.code().0));
    let visible = unsafe { IsWindowVisible(hwnd).as_bool() };
    let minimized = unsafe { IsIconic(hwnd).as_bool() };
    let layout = geometry(hwnd);
    let bounds = |r: RECT| [r.left, r.top, r.right, r.bottom];
    let on_screen = visible && !minimized && layout.is_some_and(|(frame, area)| overlaps(frame, area));
    serde_json::json!({
        "running": pid != 0,
        "pid": pid,
        "installed": installed,
        "window_visible": visible,
        "minimized": minimized,
        "window_rect": layout.map(|(frame, _)| bounds(frame)),
        "work_area": layout.map(|(_, area)| bounds(area)),
        "on_screen": on_screen,
        "foreground": unsafe { GetForegroundWindow() == hwnd },
        "icon_rect_found": rect.is_some(),
        "rect": rect,
        "hresult": code,
    })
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
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(12);
    unsafe {
        while Instant::now() < deadline {
            let handle = CreateMutexW(None, false, w!("Local\\WinDive.Live.Tray"))?;
            let existing = GetLastError() == ERROR_ALREADY_EXISTS;
            let guard = Instance(handle);
            if !existing {
                return Ok(Some(guard));
            }
            // Do not keep the old instance alive if it exits while we wait.
            drop(guard);
            if let Ok(hwnd) = FindWindowW(class, PCWSTR::null()) {
                let mut pid = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid == 0 {
                    continue;
                }
                let _ = AllowSetForegroundWindow(pid);
                // Preserve the posted request even if the first process is
                // still loading its profile and has no message pump yet.
                let launched_installed = super::super::install::installed_here();
                if let Err(error) = PostMessageW(Some(hwnd), RESTORE, WPARAM(launched_installed as usize), LPARAM(0)) {
                    // The previous instance may have destroyed its window
                    // after FindWindowW. Retry ownership, not a stale HWND.
                    if freefall_windows::win::probe::pid_of(hwnd) != pid {
                        continue;
                    }
                    return Err(error);
                }
                while Instant::now() < deadline && freefall_windows::win::probe::pid_of(hwnd) == pid {
                    if IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() {
                        return Ok(None);
                    }
                    thread::sleep(Duration::from_millis(40));
                }
            }
            thread::sleep(Duration::from_millis(60));
        }
        Err(windows::core::Error::new(
            windows::core::HRESULT(0x800705B4u32 as i32),
            bi("WinDive is not responding. Try again in a few seconds.", "Открытая копия WinDive пока не отвечает. Повторите запуск через несколько секунд."),
        ))
    }
}

pub(super) fn phase(message: &str) -> &'static str {
    if message.starts_with("Пауза ·") {
        i18n::tr(i18n::ui(), Key::Pause)
    } else if message == super::super::LOADING || message.starts_with("Загружаю речь") || message.starts_with("Loading speech") || message == bi("Starting…", "Запускаю…")
    {
        bi("Loading", "Загрузка")
    } else if message.starts_with("Повторите") || message.contains("Повторите команду") {
        bi("Repeat the command", "Повторите команду")
    } else if message.ends_with("· слушаю") {
        bi("Listening", "Слушаю")
    } else {
        bi("Voice control", "Голосовое управление")
    }
}

fn tip(mode: Mode, backup: bool) -> String {
    if mode.controls_desktop() {
        let current = if mode == Mode::Live {
            STATUS.with_borrow(|s| phase(&s.0))
        } else {
            bi("Task", "Задача")
        };
        let current = if SHARED_ACTIVE.get() && current == i18n::tr(i18n::ui(), Key::Listening).trim_end_matches('…') {
            bi("With Type · use the Russian wake word", "С Type · скажите «Компьютер»")
        } else {
            current
        };
        let key = if backup { "F10" } else { "Space" };
        return if i18n::ui() == Lang::Ru { format!("WinDive · {current} · Остановить Ctrl + Shift + {key}") } else { format!("WinDive · {current} · Stop Ctrl + Shift + {key}") };
    }
    match mode {
        Mode::Idle => bi("WinDive · Ready", "WinDive · Готов к работе"),
        Mode::Live | Mode::Task => "WinDive",
        Mode::Login => bi("WinDive · Signing in", "WinDive · Вход"),
        Mode::Probe => bi("WinDive · Testing", "WinDive · Проверка"),
        Mode::Update => bi("WinDive · Updating", "WinDive · Обновление"),
        Mode::Download => bi("WinDive · Downloading model", "WinDive · Загрузка модели"),
        Mode::Catalog => bi("WinDive · Model list", "WinDive · Список моделей"),
        Mode::Stopping => bi("WinDive · Stopping…", "WinDive · Останавливаю…"),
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
pub(super) fn enabled() -> bool {
    ENABLED.get()
}
pub(super) fn prepare(hwnd: HWND, icon: HICON) {
    if ICON.get().is_invalid() {
        set_icon(icon);
    }
    enable(hwnd);
}
pub(super) fn enable(hwnd: HWND) -> bool {
    ENABLED.set(true);
    CREATED.set(unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) });
    sync(hwnd)
}

pub(super) fn sync(hwnd: HWND) -> bool {
    if !enabled() || ICON.get().is_invalid() {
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
            // TaskbarCreated can be missed during shell startup/reconnection.
            // Query the icon infrequently without redrawing the taskbar.
            let _ = SetTimer(Some(hwnd), RETRY, CHECK_MS, None);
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
    if !ENABLED.replace(false) {
        ICON.set(HICON::default());
        return;
    }
    unsafe {
        let _ = KillTimer(Some(hwnd), RETRY);
        let _ = KillTimer(Some(hwnd), MENU_TIMER);
    }
    PENDING_MENU.set(false);
    ICON.set(HICON::default());
    PRESENT.set(false);
    notify(hwnd, shell::NIM_DELETE);
}
pub(super) fn show(hwnd: HWND) {
    WAITING.set(false);
    unsafe {
        if IsIconic(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else if !IsWindowVisible(hwnd).as_bool() {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        keep_in_view(hwnd);
        let popup = GetLastActivePopup(hwnd);
        let target = if popup != hwnd && IsWindowVisible(popup).as_bool() {
            popup
        } else {
            hwnd
        };
        let _ = BringWindowToTop(target);
        let _ = SetForegroundWindow(target);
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
        if sync(hwnd) {
            hide(hwnd);
        } else {
            unsafe {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
        }
    }
}

const DICTATE_ITEM: i32 = 6;
const TYPE_ITEM: i32 = 7;
const _: () = assert!(RESTART_ITEM > TYPE_ITEM as usize);

fn popup(hwnd: HWND, wp: WPARAM, modern: bool) {
    let choice = unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            show(hwnd);
            return;
        };
        let _ = AppendMenuW(menu, MF_STRING, 1, if i18n::ui() == Lang::Ru { w!("Открыть WinDive") } else { w!("Open WinDive") });
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        match MODE.get() {
            Mode::Idle => {
                let _ = AppendMenuW(menu, MF_STRING, 2, if i18n::ui() == Lang::Ru { w!("Управлять голосом") } else { w!("Voice control") });
                let _ = AppendMenuW(menu, MF_STRING, DICTATE_ITEM as usize, if i18n::ui() == Lang::Ru { w!("Диктовать текст") } else { w!("Dictate text") });
                let _ = AppendMenuW(menu, MF_STRING, 3, if i18n::ui() == Lang::Ru { w!("Команды с ИИ") } else { w!("AI commands") });
                if setup::has_type() {
                    let _ = AppendMenuW(
                        menu,
                        MF_STRING,
                        TYPE_ITEM as usize,
                        if i18n::ui() == Lang::Ru { w!("Команды во время диктовки в Type") } else { w!("Commands during Type dictation") },
                    );
                }
                append_restart(menu);
            }
            Mode::Live => {
                let _ = AppendMenuW(menu, MF_STRING, 4, if i18n::ui() == Lang::Ru { w!("Остановить голосовой сеанс") } else { w!("Stop voice session") });
            }
            Mode::Stopping => {
                let _ = AppendMenuW(menu, MF_GRAYED, 0, if i18n::ui() == Lang::Ru { w!("Останавливаю…") } else { w!("Stopping…") });
            }
            _ => {
                let _ = AppendMenuW(menu, MF_STRING, 4, if i18n::ui() == Lang::Ru { w!("Остановить") } else { w!("Stop") });
            }
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        let _ = AppendMenuW(menu, MF_STRING, 5, if i18n::ui() == Lang::Ru { w!("Выйти из WinDive") } else { w!("Quit WinDive") });
        let mut pt = POINT {
            x: wp.0 as i16 as i32,
            y: (wp.0 >> 16) as i16 as i32,
        };
        if !modern || (pt.x == -1 && pt.y == -1) {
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
        2 | 3 | DICTATE_ITEM | TYPE_ITEM if MODE.get() == Mode::Idle => {
            if PREFS.get() || setup::editing() {
                // Only dispatch from saved settings. Never discard a draft key.
                show(hwnd);
                status(
                    hwnd,
                    bi("Save your settings or go back to commands before turning on the microphone.", "Сохраните настройки или вернитесь к командам перед включением микрофона."),
                    true,
                );
                return;
            }
            if SETUP.get() {
                page(hwnd, false);
            }
            command(
                hwnd,
                match choice {
                    2 => LIVE,
                    DICTATE_ITEM => DICTATE,
                    TYPE_ITEM => TYPE_LIVE,
                    _ => CLOUD_LIVE,
                },
            );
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

fn callback(wp: WPARAM, lp: LPARAM) -> Option<(u32, bool)> {
    // Explorer can still deliver a legacy callback immediately after a
    // restart. Only accept messages carrying our icon ID in either layout.
    let packed = lp.0 as u32;
    let id = packed >> 16;
    if id == ICON_ID {
        Some((packed & 0xffff, true))
    } else if id == 0 && wp.0 == ICON_ID as usize {
        Some((packed, false))
    } else {
        None
    }
}

fn open_menu(hwnd: HWND, wp: WPARAM, modern: bool) {
    PENDING_MENU.set(false);
    unsafe {
        let _ = KillTimer(Some(hwnd), MENU_TIMER);
    }
    if !POPUP.replace(true) {
        popup(hwnd, wp, modern);
        POPUP.set(false);
    }
}

pub(super) fn handle(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> bool {
    match msg {
        RESTORE => {
            show(hwnd);
            sync(hwnd);
            if wp.0 == 1 && !enabled() && MODE.get() == Mode::Idle {
                status(
                    hwnd,
                    bi("A portable copy is running. Close it and open WinDive from Start.", "Открыта переносная копия. Закройте её и запустите WinDive из «Пуска»."),
                    false,
                );
            }
        }
        WM_DISPLAYCHANGE => {
            keep_in_view(hwnd);
            return false;
        }
        WM_CLOSE if sync(hwnd) => hide(hwnd),
        WM_CLOSE => {
            WAITING.set(false);
            unsafe {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
        }
        WM_SIZE if wp.0 == SIZE_MINIMIZED as usize && sync(hwnd) => hide(hwnd),
        WM_SYSCOMMAND if wp.0 & 0xfff0 == SC_MINIMIZE as usize && sync(hwnd) => hide(hwnd),
        WM_TIMER if wp.0 == RETRY && enabled() => {
            // A closed overflow flyout may not have a rectangle. NIM_MODIFY
            // distinguishes that case from a genuinely missing registration.
            if !available() || !icon_rect(hwnd).is_ok_and(|r| r.right > r.left && r.bottom > r.top) {
                sync(hwnd);
            }
        }
        WM_TIMER if wp.0 == MENU_TIMER && PENDING_MENU.get() => open_menu(hwnd, WPARAM(0), false),
        id if id != 0 && id == CREATED.get() => {
            PRESENT.set(false);
            sync(hwnd);
        }
        EVENT if PRESENT.get() => {
            if let Some((event, modern)) = callback(wp, lp) {
                match event {
                    shell::NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONUP | WM_LBUTTONDBLCLK => show(hwnd),
                    WM_RBUTTONUP if modern && !POPUP.get() => {
                        // V4 normally follows with WM_CONTEXTMENU. Fall back
                        // once if only the raw mouse callback arrives.
                        PENDING_MENU.set(true);
                        if unsafe { SetTimer(Some(hwnd), MENU_TIMER, 120, None) } == 0 {
                            open_menu(hwnd, WPARAM(0), false);
                        }
                    }
                    WM_CONTEXTMENU | WM_RBUTTONUP => open_menu(hwnd, wp, modern),
                    _ => {}
                }
            }
        }
        _ => return false,
    }
    true
}
