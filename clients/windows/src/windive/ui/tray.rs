//! One shell icon per interactive session. All callbacks run on the UI thread.
use super::*;
use windows::core::GUID;
use windows::Win32::{
    Foundation::{CloseHandle, ERROR_ALREADY_EXISTS, GetLastError, HANDLE, POINT},
    System::Threading::CreateMutexW,
    UI::Shell as shell,
};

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
thread_local! {
    static CREATED: Cell<u32> = const { Cell::new(0) };
    static ICON: Cell<HICON> = Cell::new(HICON::default());
    static IDENTITY: Cell<Option<GUID>> = const { Cell::new(None) };
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    static PRESENT: Cell<bool> = const { Cell::new(false) };
    static WAITING: Cell<bool> = const { Cell::new(false) };
    static V4: Cell<bool> = const { Cell::new(false) };
    static POPUP: Cell<bool> = const { Cell::new(false) };
    static PENDING_MENU: Cell<bool> = const { Cell::new(false) };
}

fn identity(machine: bool, installed: bool) -> Option<GUID> {
    if machine {
        Some(MACHINE_ICON)
    } else {
        installed.then_some(USER_ICON)
    }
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

#[cfg(feature="desktop-lab")]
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
#[cfg(feature="desktop-lab")]
pub(crate) fn tray_status() -> serde_json::Value {
    use crate::platform::win::probe::{image_path, pid_of};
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
    let guid = exe.as_ref().and_then(|a| identity(Some(a) == machine.as_ref(), Some(a) == target.as_ref()));
    let installed = exe.map(|_| guid.is_some());
    // Older releases registered by HWND + ID even from an installed path.
    let result = icon_rect(hwnd, guid).or_else(|e| if guid.is_some() { icon_rect(hwnd, None) } else { Err(e) });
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
// Portable automation may use a private Win32 desktop. Never forward
// that window to the installed tray, or take its hotkeys. A flag alone
// cannot create a second instance on the interactive desktop.
pub(super) fn isolated() -> bool {
    if std::env::var_os("WINDIVE_NO_TRAY").as_deref() != Some(std::ffi::OsStr::new("1"))
        || crate::STORE || crate::install::installed_here() {
        return false;
    }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetThreadDesktop(tid: u32) -> HANDLE;
        fn GetUserObjectInformationW(h: HANDLE, index: i32, dst: *mut std::ffi::c_void, n: u32, used: *mut u32) -> i32;
    }
    let mut name = [0u16; 64];
    let mut used = 0;
    // SAFETY: borrowed desktop handle, fixed writable buffer measured in bytes.
    unsafe {
        let h = GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId());
        GetUserObjectInformationW(h, 2, name.as_mut_ptr().cast(), 128, &mut used) != 0
            && name.iter().copied().take_while(|&c| c != 0).eq("WinDive.Isolated".encode_utf16())
    }
}

pub(super) fn try_claim() -> windows::core::Result<Option<Instance>> {
    unsafe {
        let name = if isolated() { w!("Local\\WinDive.Isolated.Tray") } else { w!("Local\\WinDive.Live.Tray") };
        let guard = Instance(CreateMutexW(None, false, name)?);
        Ok((GetLastError() != ERROR_ALREADY_EXISTS).then_some(guard))
    }
}
pub(super) fn claim(class: PCWSTR) -> windows::core::Result<Option<Instance>> {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(12);
    unsafe {
        while Instant::now() < deadline {
            if let Some(guard) = try_claim()? {
                return Ok(Some(guard));
            }
            if let Ok(hwnd) = FindWindowW(class, PCWSTR::null()) {
                let mut pid = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid == 0 {
                    continue;
                }
                let _ = AllowSetForegroundWindow(pid);
                // If an older or different WinDive binary holds the tray (e.g. right after
                // updating or launching a newly downloaded EXE), cleanly close the old copy
                // so global hooks never conflict; if it's the SAME binary, just restore it.
                let mine = std::env::current_exe().ok().and_then(|p| std::fs::canonicalize(p).ok());
                let other = crate::platform::win::probe::image_path(pid).and_then(|p| std::fs::canonicalize(p).ok());
                let different_binary = mine.is_some() && other.is_some() && mine != other;
                if different_binary {
                    let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(crate::ui::QUIT as usize), LPARAM(0));
                    thread::sleep(Duration::from_millis(120));
                    continue;
                }
                // Acknowledge the actual restore, even if the user immediately
                // minimizes again. Never infer delivery from a later visibility poll.
                let installed = super::super::install::installed_here();
                let delivered=SendMessageTimeoutW(hwnd, RESTORE, WPARAM(installed as usize),
                    LPARAM(0), SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT, 5000, None);
                if delivered.0 != 0 { return Ok(None); }
                if crate::platform::win::probe::pid_of(hwnd) == pid { break; }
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
        let key = if backup { "F10" } else { "Space" };
        return if i18n::ui() == Lang::Ru { format!("WinDive · {current} · Остановить Ctrl + Shift + {key}") } else { format!("WinDive · {current} · Stop Ctrl + Shift + {key}") };
    }
    match mode {
        Mode::Idle => {
            let open = bi("Ctrl+Alt+W open", "Ctrl+Alt+W открыть");
            return match hotkey::shortcut() {
                Some(keys) => format!("WinDive · {keys} {} · {open}", bi("dictation", "диктовка")),
                None => format!("WinDive · {open}"),
            };
        }
        Mode::Live | Mode::Task => "WinDive",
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
        guidItem: IDENTITY.get().unwrap_or_default(),
        uFlags: if IDENTITY.get().is_some() { shell::NIF_GUID } else { Default::default() },
        Anonymous: shell::NOTIFYICONDATAW_0 {
            uVersion: shell::NOTIFYICON_VERSION_4,
        },
        ..Default::default()
    };
    if action == shell::NIM_ADD || action == shell::NIM_MODIFY {
        data.hIcon = ICON.get();
        data.uCallbackMessage = EVENT;
        data.uFlags = data.uFlags | shell::NIF_ICON | shell::NIF_MESSAGE | shell::NIF_TIP | shell::NIF_SHOWTIP;
        let label = tip(MODE.get(), BACKUP.get());
        for (to, from) in data.szTip.iter_mut().take(127).zip(label.encode_utf16()) {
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
    ENABLED.get()
}
pub(super) fn prepare(hwnd: HWND, icon: HICON) {
    if ICON.get().is_invalid() {
        set_icon(icon);
    }
    let exe = std::env::current_exe().ok();
    let name = exe.as_ref().and_then(|p| p.file_name()?.to_str()).unwrap_or_default();
    let disabled = cfg!(test) || std::env::var_os("WINDIVE_NO_TRAY").as_deref() == Some(std::ffi::OsStr::new("1"));
    if auto_tray(name, disabled) {
        enable(hwnd);
    }
}
fn auto_tray(name: &str, disabled: bool) -> bool {
    if disabled {
        return false;
    }
    name.to_ascii_lowercase().ends_with(".exe")
}
pub(super) fn enable(hwnd: HWND) -> bool {
    if !ENABLED.replace(true) {
        use super::super::install;
        IDENTITY.set(identity(install::machine_here(), install::installed_here()));
        CREATED.set(unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) });
    }
    sync(hwnd)
}

thread_local! {
    static LAST_SYNC: std::cell::RefCell<Option<(isize, String)>> = const { std::cell::RefCell::new(None) };
}

pub(super) fn invalidate() {
    LAST_SYNC.with_borrow_mut(|s| *s = None);
}

pub(super) fn sync(hwnd: HWND) -> bool {
    if !enabled() || ICON.get().is_invalid() {
        return false;
    }
    let key = (ICON.get().0 as isize, tip(MODE.get(), BACKUP.get()));
    if PRESENT.get() && LAST_SYNC.with_borrow(|s| s.as_ref() == Some(&key)) {
        return true;
    }
    // TaskbarCreated also fires on DPI changes with the old icon intact.
    // Reattach that icon before considering a new registration.
    let modified = notify(hwnd, shell::NIM_MODIFY);
    if PRESENT.get() && modified {
        LAST_SYNC.with_borrow_mut(|s| *s = Some(key));
        return true;
    }
    let ok = modified || notify(hwnd, shell::NIM_ADD);
    PRESENT.set(ok);
    if ok {
        LAST_SYNC.with_borrow_mut(|s| *s = Some(key));
    } else {
        invalidate();
    }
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
    PRESENT.set(false);
    invalidate();
    notify(hwnd, shell::NIM_DELETE);
    IDENTITY.set(None);
    ICON.set(HICON::default());
    V4.set(false);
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
pub(super) fn wait_for_audio(hwnd: HWND, hide_when_ready: bool) {
    // A tray command may start while the main window is already hidden.
    WAITING.set(hide_when_ready && unsafe { IsWindowVisible(hwnd).as_bool() });
}
pub(super) fn ready(hwnd: HWND) {
    // A user who restored the window explicitly must never lose it on a
    // later reconnect.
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
const CHECK_ITEM: i32 = 7;
const SPOKEN_ITEM: i32 = 9;
const HINTS_ITEM: i32 = 10;
const AUTOSTART_ITEM: i32 = 11;
const _: () = assert!(RESTART_ITEM > CHECK_ITEM as usize && RESTART_ITEM != AUTOSTART_ITEM as usize);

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
                if super::super::update::pending_version().is_some() {
                    append_restart(menu);
                } else {
                    let _ = AppendMenuW(menu, MF_STRING, CHECK_ITEM as usize, if i18n::ui() == Lang::Ru { w!("Проверить обновления") } else { w!("Check for updates") });
                }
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
        let spoken_on = crate::settings::audio().spoken;
        let hints_on = !crate::settings::quiet();
        let _ = AppendMenuW(
            menu,
            if spoken_on { MF_STRING | MF_CHECKED } else { MF_STRING },
            SPOKEN_ITEM as usize,
            if i18n::ui() == Lang::Ru { w!("Озвучка действий") } else { w!("Spoken narration") },
        );
        let _ = AppendMenuW(
            menu,
            if hints_on { MF_STRING | MF_CHECKED } else { MF_STRING },
            HINTS_ITEM as usize,
            if i18n::ui() == Lang::Ru { w!("Подсветка на экране") } else { w!("On-screen highlights") },
        );
        let auto_on = crate::settings::autostart_enabled();
        let _ = AppendMenuW(
            menu,
            if auto_on { MF_STRING | MF_CHECKED } else { MF_STRING },
            AUTOSTART_ITEM as usize,
            if i18n::ui() == Lang::Ru { w!("Запускать с Windows") } else { w!("Start with Windows") },
        );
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
        2 | DICTATE_ITEM if MODE.get() == Mode::Idle => {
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
                    DICTATE_ITEM => DICTATE,
                    _ => LIVE,
                },
            );
            if MODE.get() == Mode::Idle {
                show(hwnd);
            }
        }
        SPOKEN_ITEM => apply_ui_setting(hwnd, Setting::Spoken(!crate::settings::audio().spoken)),
        HINTS_ITEM => apply_ui_setting(hwnd, Setting::Quiet(!crate::settings::quiet())),
        AUTOSTART_ITEM => {
            let next = !crate::settings::autostart_enabled();
            match crate::settings::set_autostart(next) {
                Ok(()) => status(
                    hwnd,
                    if next {
                        bi("Autostart with Windows enabled.", "Автозапуск с Windows включён.")
                    } else {
                        bi("Autostart with Windows disabled.", "Автозапуск с Windows выключен.")
                    },
                    false,
                ),
                Err(e) => status(hwnd, &e, true),
            }
        }
        4 if MODE.get() == Mode::Live && DICTATING.get() => toggle_dictation(hwnd),
        4 => stop(hwnd),
        5 => quit(hwnd),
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

fn minimize_requested(msg: u32, wp: WPARAM, registered: bool) -> bool {
    match msg {
        WM_SYSCOMMAND => wp.0 & 0xfff0 == SC_MINIMIZE as usize,
        // The fallback ShowWindow after a failed sync can synchronously send
        // WM_SIZE. Keep the taskbar button and leave recovery to the timer.
        WM_SIZE => registered && wp.0 == SIZE_MINIMIZED as usize,
        _ => false,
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
            if wp.0 == 1 && !super::super::install::installed_here() && MODE.get() == Mode::Idle {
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
        WM_CLOSE if sync(hwnd) => hide(hwnd),
        WM_CLOSE => {
            WAITING.set(false);
            unsafe {
                let _ = ShowWindow(hwnd, SW_MINIMIZE);
            }
        }
        WM_SIZE | WM_SYSCOMMAND if minimize_requested(msg, wp, available()) && sync(hwnd) => hide(hwnd),
        WM_TIMER if wp.0 == RETRY && enabled() => {
            // A closed overflow flyout may not have a rectangle. NIM_MODIFY
            // distinguishes that case from a genuinely missing registration.
            if !available() || !icon_rect(hwnd, IDENTITY.get()).is_ok_and(|r| r.right > r.left && r.bottom > r.top) {
                invalidate();
                sync(hwnd);
            }
        }
        WM_TIMER if wp.0 == MENU_TIMER && PENDING_MENU.get() => open_menu(hwnd, WPARAM(0), false),
        id if id != 0 && id == CREATED.get() => {
            PRESENT.set(false);
            invalidate();
            sync(hwnd);
        }
        // A failed update does not invalidate callbacks from a surviving icon.
        // Accept clicks during retry, but never after remove().
        EVENT if enabled() => {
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

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn renamed_downloads_register_unless_disabled() {
        for name in ["WinDive.exe", "WINDIVE.EXE", "WinDive (2).exe", "WinDive-test.exe", "portable.exe"] {
            assert!(auto_tray(name, false));
            assert!(!auto_tray(name, true));
        }
        for name in ["other.txt", ""] {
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
        ENABLED.set(true);
        let received = event();
        ENABLED.set(false);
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
