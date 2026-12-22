//! One shell icon per interactive session. All callbacks run on the UI thread.
use super::super::{install, update};
use super::*;
use crate::platform::win::probe::pid_of;
use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, POINT},
    System::Threading::{CreateMutexW, GetCurrentThreadId},
    UI::Shell as shell,
};
use windows::core::GUID;

const NIN_KEYSELECT: u32 = shell::NIN_SELECT | 1;
const EVENT: u32 = WM_APP + 51;
pub(crate) const RESTORE: u32 = WM_APP + 52;
const RETRY: usize = 3;
const MENU_TIMER: usize = 4;
const ICON_ID: u32 = 1;
// Explorer binds a GUID to its executable path. An unsigned portable download
// must never claim the identity of either stable installation.
const MACHINE_ICON: GUID = GUID::from_u128(0x45510a47_11fb_44a5_8ff4_77f7fd2a58ad);
const USER_ICON: GUID = GUID::from_u128(0x17406f07_b644_49cd_b7cb_679395885cec);
const CHECK_MS: u32 = 30_000;

#[derive(Clone, Copy)]
struct Registration {
    guid: Option<GUID>,
    taskbar_created: u32,
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MenuState {
    Closed,
    Pending,
    Open,
}

thread_local! {
    static REGISTRATION: Cell<Option<Registration>> = const { Cell::new(None) };
    // Borrowed from the window class or mark; the tray does not destroy it.
    static ICON: Cell<HICON> = Cell::new(HICON::default());
    static PRESENT: Cell<bool> = const { Cell::new(false) };
    static WAITING: Cell<bool> = const { Cell::new(false) };
    static MENU: Cell<MenuState> = const { Cell::new(MenuState::Closed) };
}

fn identity(machine: bool, installed: bool) -> Option<GUID> {
    if machine { Some(MACHINE_ICON) } else { installed.then_some(USER_ICON) }
}

fn icon_rect(hwnd: HWND, guid: Option<GUID>) -> windows::core::Result<RECT> {
    let id = shell::NOTIFYICONIDENTIFIER {
        cbSize: size_of::<shell::NOTIFYICONIDENTIFIER>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        guidItem: guid.unwrap_or_default(),
    };
    unsafe { shell::Shell_NotifyIconGetRect(&id) }
}

fn has_area(rect: &RECT) -> bool {
    rect.right > rect.left && rect.bottom > rect.top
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
        GetMonitorInfoW(monitor, &mut info).as_bool().then_some((frame, info.rcWork))
    }
}

#[cfg(feature = "desktop-lab")]
fn overlaps(frame: RECT, area: RECT) -> bool {
    frame.left.max(area.left) < frame.right.min(area.right) && frame.top.max(area.top) < frame.bottom.min(area.bottom)
}

fn fit_position(frame: RECT, area: RECT) -> (i32, i32) {
    let fit = |start: i32, end: i32, low: i32, high: i32| start.clamp(low, (high - (end - start)).max(low));
    (
        fit(frame.left, frame.right, area.left, area.right),
        fit(frame.top, frame.bottom, area.top, area.bottom),
    )
}

fn visible(hwnd: HWND) -> bool {
    unsafe { IsWindowVisible(hwnd).as_bool() }
}

fn minimized(hwnd: HWND) -> bool {
    unsafe { IsIconic(hwnd).as_bool() }
}

fn keep_in_view(hwnd: HWND) {
    if !visible(hwnd) || minimized(hwnd) {
        return;
    }
    let Some((frame, area)) = geometry(hwnd) else { return };
    let (x, y) = fit_position(frame, area);
    if (x, y) != (frame.left, frame.top) {
        unsafe { let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE); }
    }
}

// Read-only: do not claim the mutex, send messages, open or modify any window.
// Explorer may return an overflow anchor. This does not prove user pinning.
#[cfg(feature = "desktop-lab")]
pub(crate) fn tray_status() -> serde_json::Value {
    use crate::platform::win::probe::image_path;
    let Ok(hwnd) = (unsafe { FindWindowW(w!("WinDiveLiveRust.Tray"), PCWSTR::null()) }) else {
        return serde_json::json!({
            "running": false, "icon_rect_found": false,
            "window_rect": null, "work_area": null, "on_screen": false,
        });
    };
    let pid = pid_of(hwnd);
    let exe = image_path(pid).and_then(|p| std::fs::canonicalize(p).ok());
    let target = install::target().ok().and_then(|p| p.canonicalize().ok());
    let machine = install::machine_target().ok().and_then(|p| p.canonicalize().ok());
    let guid = exe.as_ref().and_then(|p| identity(Some(p) == machine.as_ref(), Some(p) == target.as_ref()));
    // Older releases registered by HWND + ID even from an installed path.
    let result = icon_rect(hwnd, guid).or_else(|e| if guid.is_some() { icon_rect(hwnd, None) } else { Err(e) });
    let bounds = |r: RECT| [r.left, r.top, r.right, r.bottom];
    let rect = result.as_ref().ok().copied().filter(has_area).map(bounds);
    let visible = visible(hwnd);
    let minimized = minimized(hwnd);
    let layout = geometry(hwnd);
    serde_json::json!({
        "running": pid != 0,
        "pid": pid,
        "installed": exe.map(|_| guid.is_some()),
        "window_visible": visible,
        "minimized": minimized,
        "window_rect": layout.map(|(frame, _)| bounds(frame)),
        "work_area": layout.map(|(_, area)| bounds(area)),
        "on_screen": visible && !minimized && layout.is_some_and(|(frame, area)| overlaps(frame, area)),
        "foreground": unsafe { GetForegroundWindow() == hwnd },
        "icon_rect_found": rect.is_some(),
        "rect": rect,
        "hresult": result.err().map(|e| format!("0x{:08X}", e.code().0)),
    })
}

pub(super) struct Instance(HANDLE);
impl Drop for Instance {
    fn drop(&mut self) {
        unsafe { let _ = CloseHandle(self.0); }
    }
}

fn tray_disabled() -> bool {
    std::env::var_os("WINDIVE_NO_TRAY").is_some_and(|value| value == "1")
}

// Portable automation may use a private Win32 desktop. Never forward
// that window to the installed tray, or take its hotkeys. A flag alone
// cannot create a second instance on the interactive desktop.
pub(super) fn isolated() -> bool {
    if !tray_disabled() || crate::STORE || install::installed_here() {
        return false;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetThreadDesktop(tid: u32) -> HANDLE;
        fn GetUserObjectInformationW(h: HANDLE, index: i32, dst: *mut c_void, n: u32, used: *mut u32) -> i32;
    }
    let mut name = [0u16; 64];
    let mut used = 0;
    // SAFETY: borrowed desktop handle, fixed writable buffer measured in bytes.
    unsafe {
        let h = GetThreadDesktop(GetCurrentThreadId());
        GetUserObjectInformationW(h, 2, name.as_mut_ptr().cast(), size_of_val(&name) as u32, &mut used) != 0
            && name.into_iter().take_while(|&c| c != 0).eq("WinDive.Isolated".encode_utf16())
    }
}

pub(super) fn try_claim() -> windows::core::Result<Option<Instance>> {
    let name = if isolated() { w!("Local\\WinDive.Isolated.Tray") } else { w!("Local\\WinDive.Live.Tray") };
    unsafe {
        let guard = Instance(CreateMutexW(None, false, name)?);
        Ok((GetLastError() != ERROR_ALREADY_EXISTS).then_some(guard))
    }
}

pub(super) fn claim(class: PCWSTR) -> windows::core::Result<Option<Instance>> {
    let deadline = Instant::now() + Duration::from_secs(12);
    while Instant::now() < deadline {
        if let Some(guard) = try_claim()? {
            return Ok(Some(guard));
        }
        if let Ok(hwnd) = unsafe { FindWindowW(class, PCWSTR::null()) } {
            let pid = pid_of(hwnd);
            if pid == 0 {
                continue;
            }
            unsafe { let _ = AllowSetForegroundWindow(pid); }
            // Post even if the first process is still loading and not pumping messages.
            let source = WPARAM(install::installed_here() as usize);
            if let Err(error) = unsafe { PostMessageW(Some(hwnd), RESTORE, source, LPARAM(0)) } {
                // The previous instance may have destroyed its window. Retry ownership, not a stale HWND.
                if pid_of(hwnd) != pid {
                    continue;
                }
                return Err(error);
            }
            while Instant::now() < deadline && pid_of(hwnd) == pid {
                if visible(hwnd) && !minimized(hwnd) {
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
    match mode {
        Mode::Live | Mode::Task => {
            let current = if mode == Mode::Live { STATUS.with_borrow(|s| phase(&s.0)) } else { bi("Task", "Задача") };
            let key = if backup { "F10" } else { "Space" };
            let stop = bi("Stop", "Остановить");
            return format!("WinDive · {current} · {stop} Ctrl + Shift + {key}");
        }
        Mode::Idle => {
            let open = bi("Ctrl+Alt+W open", "Ctrl+Alt+W открыть");
            return match hotkey::shortcut() {
                Some(keys) => format!("WinDive · {keys} {} · {open}", bi("dictation", "диктовка")),
                None => format!("WinDive · {open}"),
            };
        }
        Mode::Probe => bi("WinDive · Testing", "WinDive · Проверка"),
        Mode::Update => bi("WinDive · Updating", "WinDive · Обновление"),
        Mode::Download => bi("WinDive · Downloading model", "WinDive · Загрузка модели"),
        Mode::Catalog => bi("WinDive · Model list", "WinDive · Список моделей"),
        Mode::Stopping => bi("WinDive · Stopping…", "WinDive · Останавливаю…"),
    }
    .to_owned()
}

fn notify(hwnd: HWND, guid: Option<GUID>, action: shell::NOTIFY_ICON_MESSAGE) -> bool {
    let mut data = shell::NOTIFYICONDATAW {
        cbSize: size_of::<shell::NOTIFYICONDATAW>() as u32,
        hWnd: hwnd,
        uID: ICON_ID,
        guidItem: guid.unwrap_or_default(),
        uFlags: if guid.is_some() { shell::NIF_GUID } else { Default::default() },
        Anonymous: shell::NOTIFYICONDATAW_0 { uVersion: shell::NOTIFYICON_VERSION_4 },
        ..Default::default()
    };
    if matches!(action, shell::NIM_ADD | shell::NIM_MODIFY) {
        data.hIcon = ICON.get();
        data.uCallbackMessage = EVENT;
        data.uFlags |= shell::NIF_ICON | shell::NIF_MESSAGE | shell::NIF_TIP | shell::NIF_SHOWTIP;
        for (to, from) in data.szTip.iter_mut().take(127).zip(tip(MODE.get(), BACKUP.get()).encode_utf16()) {
            *to = from;
        }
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
    REGISTRATION.get().is_some()
}
pub(super) fn prepare(hwnd: HWND, icon: HICON) {
    if ICON.get().is_invalid() {
        set_icon(icon);
    }
    let exe = std::env::current_exe().ok();
    let name = exe.as_ref().and_then(|p| p.file_name()?.to_str()).unwrap_or_default();
    if auto_tray(name, cfg!(test) || tray_disabled()) {
        enable(hwnd);
    }
}
fn auto_tray(name: &str, disabled: bool) -> bool {
    !disabled && name.as_bytes().last_chunk::<4>().is_some_and(|suffix| suffix.eq_ignore_ascii_case(b".exe"))
}
pub(super) fn enable(hwnd: HWND) -> bool {
    if !enabled() {
        REGISTRATION.set(Some(Registration {
            guid: identity(install::machine_here(), install::installed_here()),
            taskbar_created: unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) },
        }));
    }
    sync(hwnd)
}

pub(super) fn sync(hwnd: HWND) -> bool {
    let Some(Registration { guid, .. }) = REGISTRATION.get() else { return false };
    if ICON.get().is_invalid() {
        return false;
    }
    // TaskbarCreated also fires on DPI changes. Reattach a surviving icon before adding one.
    let modified = notify(hwnd, guid, shell::NIM_MODIFY);
    if modified && available() {
        return true;
    }
    let ok = modified || notify(hwnd, guid, shell::NIM_ADD);
    PRESENT.set(ok);
    if ok {
        notify(hwnd, guid, shell::NIM_SETVERSION);
    }
    // TaskbarCreated can be missed. Check without redrawing when the icon is present.
    unsafe {
        let _ = SetTimer(Some(hwnd), RETRY, if ok { CHECK_MS } else { 10_000 }, None);
        if !ok && !visible(hwnd) {
            let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE);
        }
    }
    ok
}
pub(super) fn remove(hwnd: HWND) {
    if let Some(reg) = REGISTRATION.take() {
        unsafe { let _ = KillTimer(Some(hwnd), RETRY); }
        cancel_menu(hwnd);
        PRESENT.set(false);
        notify(hwnd, reg.guid, shell::NIM_DELETE);
    }
    set_icon(HICON::default());
}
pub(super) fn show(hwnd: HWND) {
    WAITING.set(false);
    unsafe {
        if minimized(hwnd) {
            let _ = ShowWindow(hwnd, SW_RESTORE);
        } else if !visible(hwnd) {
            let _ = ShowWindow(hwnd, SW_SHOW);
        }
        keep_in_view(hwnd);
        let popup = GetLastActivePopup(hwnd);
        let target = if popup != hwnd && visible(popup) { popup } else { hwnd };
        let _ = BringWindowToTop(target);
        let _ = SetForegroundWindow(target);
    }
}
fn conceal(hwnd: HWND, registered: bool) {
    WAITING.set(false);
    unsafe { let _ = ShowWindow(hwnd, if registered { SW_HIDE } else { SW_MINIMIZE }); }
}
pub(super) fn wait_for_audio(hwnd: HWND, hide_when_ready: bool) {
    // A tray command may start while the main window is already hidden.
    WAITING.set(hide_when_ready && visible(hwnd));
}
pub(super) fn ready(hwnd: HWND) {
    // Explicit restore cancels hiding on a later reconnect.
    if WAITING.replace(false) && MODE.get() == Mode::Live {
        conceal(hwnd, sync(hwnd));
    }
}

const OPEN_ITEM: i32 = 1;
const VOICE_ITEM: i32 = 2;
const STOP_ITEM: i32 = 4;
const QUIT_ITEM: i32 = 5;
const DICTATE_ITEM: i32 = 6;
const CHECK_ITEM: i32 = 7;
const _: () = assert!(RESTART_ITEM > CHECK_ITEM as usize);

fn popup(hwnd: HWND, wp: WPARAM, modern: bool) {
    let choice = unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            show(hwnd);
            return;
        };
        let russian = i18n::ui() == Lang::Ru;
        let item = |flags, id: i32, en, ru| {
            let _ = AppendMenuW(menu, flags, id as usize, if russian { ru } else { en });
        };
        let separator = || { let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()); };
        item(MF_STRING, OPEN_ITEM, w!("Open WinDive"), w!("Открыть WinDive"));
        separator();
        match MODE.get() {
            Mode::Idle => {
                item(MF_STRING, VOICE_ITEM, w!("Voice control"), w!("Управлять голосом"));
                item(MF_STRING, DICTATE_ITEM, w!("Dictate text"), w!("Диктовать текст"));
                if update::pending_version().is_some() {
                    append_restart(menu);
                } else {
                    item(MF_STRING, CHECK_ITEM, w!("Check for updates"), w!("Проверить обновления"));
                }
            }
            Mode::Live => item(MF_STRING, STOP_ITEM, w!("Stop voice session"), w!("Остановить голосовой сеанс")),
            Mode::Stopping => item(MF_GRAYED, 0, w!("Stopping…"), w!("Останавливаю…")),
            _ => item(MF_STRING, STOP_ITEM, w!("Stop"), w!("Остановить")),
        }
        separator();
        item(MF_STRING, QUIT_ITEM, w!("Quit WinDive"), w!("Выйти из WinDive"));
        let mut pt = POINT { x: wp.0 as i16 as i32, y: (wp.0 >> 16) as i16 as i32 };
        if !modern || (pt.x == -1 && pt.y == -1) {
            let _ = GetCursorPos(&mut pt);
        }
        let _ = SetForegroundWindow(hwnd);
        let flags = TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON;
        let result = TrackPopupMenu(menu, flags, pt.x, pt.y, None, hwnd, None).0;
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        result
    };
    match choice {
        0 => {
            notify(hwnd, REGISTRATION.get().and_then(|r| r.guid), shell::NIM_SETFOCUS);
        }
        OPEN_ITEM => show(hwnd),
        VOICE_ITEM | DICTATE_ITEM if MODE.get() == Mode::Idle => {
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
            command(hwnd, if choice == DICTATE_ITEM { DICTATE } else { LIVE });
            if MODE.get() == Mode::Idle {
                show(hwnd);
            }
        }
        STOP_ITEM => stop(hwnd),
        QUIT_ITEM => quit(hwnd),
        CHECK_ITEM if MODE.get() == Mode::Idle => {
            show(hwnd);
            ACTION.set("update");
            start(hwnd, Mode::Update, "::update".into());
        }
        id if id == RESTART_ITEM as i32 => restart_update(hwnd),
        _ => {}
    }
}

fn callback(wp: WPARAM, lp: LPARAM) -> Option<(u32, bool)> {
    // A legacy callback can arrive just after Explorer restarts. Check the ID in either layout.
    let packed = lp.0 as u32;
    match packed >> 16 {
        ICON_ID => Some((packed & 0xffff, true)),
        0 if wp.0 == ICON_ID as usize => Some((packed, false)),
        _ => None,
    }
}

fn minimize_requested(msg: u32, wp: WPARAM, registered: bool) -> bool {
    match msg {
        WM_SYSCOMMAND => wp.0 & 0xfff0 == SC_MINIMIZE as usize,
        // Fallback ShowWindow can send WM_SIZE synchronously; leave recovery to the timer.
        WM_SIZE => registered && wp.0 == SIZE_MINIMIZED as usize,
        _ => false,
    }
}

fn cancel_menu(hwnd: HWND) {
    if MENU.get() == MenuState::Pending {
        MENU.set(MenuState::Closed);
    }
    unsafe { let _ = KillTimer(Some(hwnd), MENU_TIMER); }
}

fn open_menu(hwnd: HWND, wp: WPARAM, modern: bool) {
    cancel_menu(hwnd);
    if MENU.replace(MenuState::Open) != MenuState::Open {
        popup(hwnd, wp, modern);
        MENU.set(MenuState::Closed);
    }
}

pub(super) fn handle(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> bool {
    match msg {
        RESTORE => {
            show(hwnd);
            sync(hwnd);
            if wp.0 == 1 && !install::installed_here() && MODE.get() == Mode::Idle {
                status(
                    hwnd,
                    bi("A portable copy is running. Choose Quit WinDive, then launch from Start.", "Открыта переносная копия. Выберите «Выйти из WinDive», затем запустите программу из «Пуска»."),
                    false,
                );
            }
        }
        WM_DISPLAYCHANGE => {
            keep_in_view(hwnd);
            return false;
        }
        WM_CLOSE if !enabled() => quit(hwnd),
        WM_CLOSE => conceal(hwnd, sync(hwnd)),
        WM_SIZE | WM_SYSCOMMAND if minimize_requested(msg, wp, available()) && sync(hwnd) => conceal(hwnd, true),
        WM_TIMER if wp.0 == RETRY => {
            let Some(reg) = REGISTRATION.get() else { return false };
            // A closed overflow flyout may not have a rectangle. NIM_MODIFY
            // distinguishes that case from a genuinely missing registration.
            if !available() || !icon_rect(hwnd, reg.guid).is_ok_and(|r| has_area(&r)) {
                sync(hwnd);
            }
        }
        WM_TIMER if wp.0 == MENU_TIMER && MENU.get() == MenuState::Pending => open_menu(hwnd, WPARAM(0), false),
        id if id != 0 && REGISTRATION.get().is_some_and(|r| r.taskbar_created == id) => {
            PRESENT.set(false);
            sync(hwnd);
        }
        // Accept callbacks from a surviving icon during retry, but never after remove().
        EVENT if enabled() => match callback(wp, lp) {
            Some((shell::NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONUP | WM_LBUTTONDBLCLK, _)) => show(hwnd),
            Some((WM_RBUTTONUP, true)) if MENU.get() != MenuState::Open => {
                // V4 normally follows with WM_CONTEXTMENU. Fall back once if it doesn't.
                MENU.set(MenuState::Pending);
                if unsafe { SetTimer(Some(hwnd), MENU_TIMER, 120, None) } == 0 {
                    open_menu(hwnd, WPARAM(0), false);
                }
            }
            Some((WM_CONTEXTMENU | WM_RBUTTONUP, modern)) => open_menu(hwnd, wp, modern),
            _ => {}
        },
        _ => return false,
    }
    true
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renamed_downloads_register_unless_disabled() {
        for name in ["WinDive.exe", "WINDIVE.EXE", "WinDive (2).exe", "WinDive-test.exe", "portable.exe", ".exe", "ВинДайв.ExE"] {
            assert!(auto_tray(name, false));
            assert!(!auto_tray(name, true));
        }
        for name in ["other.txt", "", "exe", "WinDive.exe.txt"] {
            assert!(!auto_tray(name, false));
        }
    }

    #[test]
    fn installed_identities_are_stable_and_not_claimed_by_downloads() {
        assert_eq!(identity(false, false), None);
        assert_eq!(identity(true, true), Some(MACHINE_ICON));
        assert_eq!(identity(false, true), Some(USER_ICON));
        assert_ne!(MACHINE_ICON, USER_ICON);
    }

    #[test]
    fn fit_position_keeps_restored_windows_in_the_work_area() {
        let area = RECT { left: -1000, top: 20, right: 0, bottom: 620 };
        let inside = RECT { left: -700, top: 60, right: -300, bottom: 400 };
        let offscreen = RECT { left: -200, top: -80, right: 200, bottom: 260 };
        let oversized = RECT { left: -900, top: 60, right: 200, bottom: 760 };
        assert_eq!(fit_position(inside, area), (-700, 60));
        assert_eq!(fit_position(offscreen, area), (-400, 20));
        assert_eq!(fit_position(oversized, area), (-1000, 20));
    }

    #[test]
    fn fallback_minimize_does_not_reenter_registration() {
        let minimized = WPARAM(SIZE_MINIMIZED as usize);
        assert!(!minimize_requested(WM_SIZE, minimized, false));
        assert!(minimize_requested(WM_SIZE, minimized, true));
        assert!(!minimize_requested(WM_SIZE, WPARAM(SIZE_RESTORED as usize), true));
        assert!(minimize_requested(WM_SYSCOMMAND, WPARAM(SC_MINIMIZE as usize), false));
    }

    #[test]
    fn surviving_icon_callbacks_are_received_during_retry_only_while_enabled() {
        let event = || handle(HWND::default(), EVENT, WPARAM(ICON_ID as usize), LPARAM(WM_MOUSEMOVE as isize));
        assert!(!available());
        assert!(!event());
        let old = REGISTRATION.replace(Some(Registration { guid: None, taskbar_created: 0 }));
        let received = event();
        REGISTRATION.set(old);
        assert!(received);
        assert!(!event());
    }

    #[test]
    fn callback_rejects_another_icon_in_either_shell_layout() {
        let menu = |id: u32| LPARAM(((id << 16) | WM_CONTEXTMENU) as isize);
        assert_eq!(callback(WPARAM(0), menu(ICON_ID)), Some((WM_CONTEXTMENU, true)));
        assert_eq!(callback(WPARAM(ICON_ID as usize), menu(0)), Some((WM_CONTEXTMENU, false)));
        assert_eq!(callback(WPARAM(2), menu(0)), None);
        assert_eq!(callback(WPARAM(ICON_ID as usize), menu(2)), None);
    }
}
