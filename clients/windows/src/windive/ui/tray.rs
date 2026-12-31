//! Single-instance tray icon, TaskbarCreated recovery, and quick-toggle context menu.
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
const MACHINE_ICON: GUID = GUID::from_u128(0x45510a47_11fb_44a5_8ff4_77f7fd2a58ad);
const USER_ICON: GUID = GUID::from_u128(0x17406f07_b644_49cd_b7cb_679395885cec);

thread_local! {
    static CREATED: Cell<u32> = const { Cell::new(0) };
    static ICON: Cell<HICON> = Cell::new(HICON::default());
    static IDENTITY: Cell<Option<GUID>> = const { Cell::new(None) };
    static ENABLED: Cell<bool> = const { Cell::new(false) };
    static PRESENT: Cell<bool> = const { Cell::new(false) };
    static WAITING: Cell<bool> = const { Cell::new(false) };
    static POPUP: Cell<bool> = const { Cell::new(false) };
    static PENDING_MENU: Cell<bool> = const { Cell::new(false) };
    static LAST_SYNC: std::cell::RefCell<Option<(isize, String)>> = const { std::cell::RefCell::new(None) };
}

fn identity(machine: bool, installed: bool) -> Option<GUID> { if machine { Some(MACHINE_ICON) } else { installed.then_some(USER_ICON) } }
fn icon_rect(hwnd: HWND, guid: Option<GUID>) -> windows::core::Result<RECT> {
    let id = shell::NOTIFYICONIDENTIFIER { cbSize: size_of::<shell::NOTIFYICONIDENTIFIER>() as u32, hWnd: hwnd, uID: ICON_ID, guidItem: guid.unwrap_or_default() };
    unsafe { shell::Shell_NotifyIconGetRect(&id) }
}
fn keep_in_view(hwnd: HWND) {
    unsafe {
        if !IsWindowVisible(hwnd).as_bool() || IsIconic(hwnd).as_bool() { return; }
        let mut frame = RECT::default();
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if GetWindowRect(hwnd, &mut frame).is_ok() && GetMonitorInfoW(MonitorFromRect(&frame, MONITOR_DEFAULTTONEAREST), &mut info).as_bool() {
            let a = info.rcWork;
            let x = frame.left.clamp(a.left, (a.right - (frame.right - frame.left)).max(a.left));
            let y = frame.top.clamp(a.top, (a.bottom - (frame.bottom - frame.top)).max(a.top));
            if (x, y) != (frame.left, frame.top) { let _ = SetWindowPos(hwnd, None, x, y, 0, 0, SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE); }
        }
    }
}

pub(super) struct Instance(HANDLE);
impl Drop for Instance { fn drop(&mut self) { unsafe { let _ = CloseHandle(self.0); } } }

pub(super) fn isolated() -> bool {
    if std::env::var_os("WINDIVE_NO_TRAY").as_deref() != Some(std::ffi::OsStr::new("1")) || crate::STORE || crate::install::installed_here() { return false; }
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetThreadDesktop(tid: u32) -> HANDLE;
        fn GetUserObjectInformationW(h: HANDLE, index: i32, dst: *mut std::ffi::c_void, n: u32, used: *mut u32) -> i32;
    }
    let (mut name, mut used) = ([0u16; 64], 0);
    unsafe {
        let h = GetThreadDesktop(windows::Win32::System::Threading::GetCurrentThreadId());
        GetUserObjectInformationW(h, 2, name.as_mut_ptr().cast(), 128, &mut used) != 0
            && name.iter().copied().take_while(|&c| c != 0).eq("WinDive.Isolated".encode_utf16())
    }
}

pub(super) fn claim(class: PCWSTR) -> windows::core::Result<Option<Instance>> {
    use std::time::{Duration, Instant};
    let deadline = Instant::now() + Duration::from_secs(12);
    unsafe {
        while Instant::now() < deadline {
            let name = if isolated() { w!("Local\\WinDive.Isolated.Tray") } else { w!("Local\\WinDive.Live.Tray") };
            let guard = Instance(CreateMutexW(None, false, name)?);
            if GetLastError() != ERROR_ALREADY_EXISTS { return Ok(Some(guard)); }
            drop(guard);
            if let Ok(hwnd) = FindWindowW(class, PCWSTR::null()) {
                let mut pid = 0;
                GetWindowThreadProcessId(hwnd, Some(&mut pid));
                if pid == 0 { continue; }
                let _ = AllowSetForegroundWindow(pid);
                let mine = std::env::current_exe().ok().and_then(|p| std::fs::canonicalize(p).ok());
                let other = crate::platform::win::probe::image_path(pid).and_then(|p| std::fs::canonicalize(p).ok());
                if mine.is_some() && other.is_some() && mine != other {
                    let _ = PostMessageW(Some(hwnd), WM_COMMAND, WPARAM(crate::ui::QUIT as usize), LPARAM(0));
                    thread::sleep(Duration::from_millis(120));
                    continue;
                }
                let installed = super::super::install::installed_here();
                if SendMessageTimeoutW(hwnd, RESTORE, WPARAM(installed as usize), LPARAM(0), SMTO_ABORTIFHUNG | SMTO_ERRORONEXIT, 5000, None).0 != 0 {
                    return Ok(None);
                }
                if crate::platform::win::probe::pid_of(hwnd) == pid { break; }
            }
            thread::sleep(Duration::from_millis(60));
        }
        Err(windows::core::Error::new(windows::core::HRESULT(0x800705B4u32 as i32), bi("WinDive is not responding.", "Открытая копия WinDive пока не отвечает.")))
    }
}

pub(super) fn phase(message: &str) -> &'static str {
    if message.starts_with("Пауза ·") { i18n::tr(i18n::ui(), Key::Pause) }
    else if message == super::super::LOADING || message.starts_with("Загружаю речь") { bi("Loading", "Загрузка") }
    else if message.ends_with("· слушаю") { bi("Listening", "Слушаю") }
    else { bi("Voice control", "Голосовое управление") }
}

fn tip(mode: Mode, backup: bool) -> String {
    if mode.controls_desktop() {
        let cur = if mode == Mode::Live { STATUS.with_borrow(|s| phase(&s.0)) } else { bi("Task", "Задача") };
        let key = if backup { "F10" } else { "Space" };
        return if i18n::ui() == Lang::Ru { format!("WinDive · {cur} · Остановить Ctrl + Shift + {key}") } else { format!("WinDive · {cur} · Stop Ctrl + Shift + {key}") };
    }
    match mode {
        Mode::Idle => match hotkey::shortcut() {
            Some(k) => format!("WinDive · {k} {} · {}", bi("dictation", "диктовка"), bi("Ctrl+Alt+W open", "Ctrl+Alt+W открыть")),
            None => format!("WinDive · {}", bi("Ctrl+Alt+W open", "Ctrl+Alt+W открыть")),
        },
        Mode::Probe => bi("WinDive · Testing", "WinDive · Проверка").into(),
        Mode::Update => bi("WinDive · Updating", "WinDive · Обновление").into(),
        Mode::Download => bi("WinDive · Downloading model", "WinDive · Загрузка модели").into(),
        Mode::Stopping => bi("WinDive · Stopping…", "WinDive · Останавливаю…").into(),
        _ => "WinDive".into(),
    }
}

fn notify(hwnd: HWND, action: shell::NOTIFY_ICON_MESSAGE) -> bool {
    let mut data = shell::NOTIFYICONDATAW {
        cbSize: size_of::<shell::NOTIFYICONDATAW>() as u32, hWnd: hwnd, uID: ICON_ID,
        guidItem: IDENTITY.get().unwrap_or_default(),
        uFlags: if IDENTITY.get().is_some() { shell::NIF_GUID } else { Default::default() },
        Anonymous: shell::NOTIFYICONDATAW_0 { uVersion: shell::NOTIFYICON_VERSION_4 }, ..Default::default()
    };
    if action == shell::NIM_ADD || action == shell::NIM_MODIFY {
        data.hIcon = ICON.get(); data.uCallbackMessage = EVENT;
        data.uFlags = data.uFlags | shell::NIF_ICON | shell::NIF_MESSAGE | shell::NIF_TIP | shell::NIF_SHOWTIP;
        for (to, from) in data.szTip.iter_mut().take(127).zip(tip(MODE.get(), BACKUP.get()).encode_utf16()) { *to = from; }
    }
    unsafe { shell::Shell_NotifyIconW(action, &data).as_bool() }
}

pub(super) fn available() -> bool { PRESENT.get() }
pub(super) fn set_icon(icon: HICON) { ICON.set(icon); }
pub(super) fn enabled() -> bool { ENABLED.get() }
pub(super) fn invalidate() { LAST_SYNC.with_borrow_mut(|s| *s = None); }

pub(super) fn prepare(hwnd: HWND, icon: HICON) {
    if ICON.get().is_invalid() { set_icon(icon); }
    let disabled = cfg!(test) || std::env::var_os("WINDIVE_NO_TRAY").as_deref() == Some(std::ffi::OsStr::new("1"));
    if !disabled && std::env::current_exe().ok().and_then(|p| p.file_name()?.to_str().map(|s| s.to_ascii_lowercase().ends_with(".exe"))).unwrap_or(false) {
        enable(hwnd);
    }
}
pub(super) fn enable(hwnd: HWND) -> bool {
    if !ENABLED.replace(true) {
        use super::super::install;
        IDENTITY.set(identity(install::machine_here(), install::installed_here()));
        CREATED.set(unsafe { RegisterWindowMessageW(w!("TaskbarCreated")) });
    }
    sync(hwnd)
}
pub(super) fn sync(hwnd: HWND) -> bool {
    if !enabled() || ICON.get().is_invalid() { return false; }
    let key = (ICON.get().0 as isize, tip(MODE.get(), BACKUP.get()));
    if PRESENT.get() && LAST_SYNC.with_borrow(|s| s.as_ref() == Some(&key)) { return true; }
    let modified = notify(hwnd, shell::NIM_MODIFY);
    let ok = modified || notify(hwnd, shell::NIM_ADD);
    PRESENT.set(ok);
    if ok { LAST_SYNC.with_borrow_mut(|s| *s = Some(key)); } else { invalidate(); }
    unsafe {
        if ok {
            let _ = notify(hwnd, shell::NIM_SETVERSION);
            let _ = SetTimer(Some(hwnd), RETRY, 30_000, None);
        } else {
            let _ = SetTimer(Some(hwnd), RETRY, 10_000, None);
            if !IsWindowVisible(hwnd).as_bool() { let _ = ShowWindow(hwnd, SW_SHOWMINNOACTIVE); }
        }
    }
    ok
}
pub(super) fn remove(hwnd: HWND) {
    if !ENABLED.replace(false) { ICON.set(HICON::default()); return; }
    unsafe { let _ = KillTimer(Some(hwnd), RETRY); let _ = KillTimer(Some(hwnd), MENU_TIMER); }
    PENDING_MENU.set(false); PRESENT.set(false); invalidate();
    notify(hwnd, shell::NIM_DELETE); IDENTITY.set(None); ICON.set(HICON::default());
}
pub(super) fn show(hwnd: HWND) {
    WAITING.set(false);
    unsafe {
        if IsIconic(hwnd).as_bool() { let _ = ShowWindow(hwnd, SW_RESTORE); }
        else if !IsWindowVisible(hwnd).as_bool() { let _ = ShowWindow(hwnd, SW_SHOW); }
        keep_in_view(hwnd);
        let popup = GetLastActivePopup(hwnd);
        let target = if popup != hwnd && IsWindowVisible(popup).as_bool() { popup } else { hwnd };
        let _ = BringWindowToTop(target); let _ = SetForegroundWindow(target);
    }
}
fn hide(hwnd: HWND) { WAITING.set(false); unsafe { let _ = ShowWindow(hwnd, SW_HIDE); } }
pub(super) fn wait_for_audio(hwnd: HWND, hide_when_ready: bool) { WAITING.set(hide_when_ready && unsafe { IsWindowVisible(hwnd).as_bool() }); }
pub(super) fn ready(hwnd: HWND) {
    if WAITING.replace(false) && MODE.get() == Mode::Live {
        if sync(hwnd) { hide(hwnd); } else { unsafe { let _ = ShowWindow(hwnd, SW_MINIMIZE); } }
    }
}

fn popup(hwnd: HWND, wp: WPARAM, modern: bool) {
    let ru = i18n::ui() == Lang::Ru;
    let choice = unsafe {
        let Ok(menu) = CreatePopupMenu() else { show(hwnd); return; };
        let add = |id: usize, f, s: &str| { let _ = AppendMenuW(menu, f, id, PCWSTR(wide(s).as_ptr())); };
        add(1, MF_STRING, if ru { "Открыть WinDive" } else { "Open WinDive" });
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        match MODE.get() {
            Mode::Idle => {
                add(2, MF_STRING, if ru { "Управлять голосом" } else { "Voice control" });
                add(6, MF_STRING, if ru { "Диктовать текст" } else { "Dictate text" });
                if super::super::update::pending_version().is_some() { append_restart(menu); }
                else { add(7, MF_STRING, if ru { "Проверить обновления" } else { "Check for updates" }); }
            }
            Mode::Stopping => add(0, MF_GRAYED, if ru { "Останавливаю…" } else { "Stopping…" }),
            _ => add(4, MF_STRING, if ru { "Остановить" } else { "Stop" }),
        }
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add(9, if crate::settings::audio().spoken { MF_STRING | MF_CHECKED } else { MF_STRING }, if ru { "Озвучка действий" } else { "Spoken narration" });
        add(10, if !crate::settings::quiet() { MF_STRING | MF_CHECKED } else { MF_STRING }, if ru { "Подсветка на экране" } else { "On-screen highlights" });
        add(11, if crate::settings::autostart_enabled() { MF_STRING | MF_CHECKED } else { MF_STRING }, if ru { "Запускать с Windows" } else { "Start with Windows" });
        let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        add(5, MF_STRING, if ru { "Выйти из WinDive" } else { "Quit WinDive" });
        let mut pt = POINT { x: wp.0 as i16 as i32, y: (wp.0 >> 16) as i16 as i32 };
        if !modern || (pt.x == -1 && pt.y == -1) { let _ = GetCursorPos(&mut pt); }
        let _ = SetForegroundWindow(hwnd);
        let res = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY | TPM_RIGHTBUTTON, pt.x, pt.y, None, hwnd, None).0;
        let _ = PostMessageW(Some(hwnd), WM_NULL, WPARAM(0), LPARAM(0));
        let _ = DestroyMenu(menu);
        res
    };
    match choice {
        0 => { notify(hwnd, shell::NIM_SETFOCUS); }
        1 => show(hwnd),
        2 | 6 if MODE.get() == Mode::Idle => {
            if PREFS.get() || setup::editing() { show(hwnd); return status(hwnd, bi("Save settings first.", "Сначала сохраните настройки."), true); }
            if SETUP.get() { page(hwnd, false); }
            command(hwnd, if choice == 6 { DICTATE } else { LIVE });
            if MODE.get() == Mode::Idle { show(hwnd); }
        }
        9 => apply_ui_setting(hwnd, Setting::Spoken(!crate::settings::audio().spoken)),
        10 => apply_ui_setting(hwnd, Setting::Quiet(!crate::settings::quiet())),
        11 => {
            let next = !crate::settings::autostart_enabled();
            if let Err(e) = crate::settings::set_autostart(next) { status(hwnd, &e, true); }
        }
        4 if MODE.get() == Mode::Live && DICTATING.get() => toggle_dictation(hwnd),
        4 => stop(hwnd),
        5 => quit(hwnd),
        7 if MODE.get() == Mode::Idle => { show(hwnd); ACTION.set("update"); start(hwnd, Mode::Update, "::update".into()); }
        id if id == RESTART_ITEM as i32 => restart_update(hwnd),
        _ => {}
    }
}

fn callback(wp: WPARAM, lp: LPARAM) -> Option<(u32, bool)> {
    let (packed, id) = (lp.0 as u32, (lp.0 as u32) >> 16);
    if id == ICON_ID { Some((packed & 0xffff, true)) } else if id == 0 && wp.0 == ICON_ID as usize { Some((packed, false)) } else { None }
}
fn open_menu(hwnd: HWND, wp: WPARAM, modern: bool) {
    PENDING_MENU.set(false);
    unsafe { let _ = KillTimer(Some(hwnd), MENU_TIMER); }
    if !POPUP.replace(true) { popup(hwnd, wp, modern); POPUP.set(false); }
}

pub(super) fn handle(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> bool {
    match msg {
        RESTORE => { show(hwnd); sync(hwnd); }
        WM_DISPLAYCHANGE => { keep_in_view(hwnd); return false; }
        WM_CLOSE if !enabled() => quit(hwnd),
        WM_CLOSE if sync(hwnd) => hide(hwnd),
        WM_CLOSE => { WAITING.set(false); unsafe { let _ = ShowWindow(hwnd, SW_MINIMIZE); } }
        WM_SYSCOMMAND if wp.0 & 0xfff0 == SC_MINIMIZE as usize && sync(hwnd) => hide(hwnd),
        WM_SIZE if available() && wp.0 == SIZE_MINIMIZED as usize && sync(hwnd) => hide(hwnd),
        WM_TIMER if wp.0 == RETRY && enabled() => {
            if !available() || !icon_rect(hwnd, IDENTITY.get()).is_ok_and(|r| r.right > r.left && r.bottom > r.top) { invalidate(); sync(hwnd); }
        }
        WM_TIMER if wp.0 == MENU_TIMER && PENDING_MENU.get() => open_menu(hwnd, WPARAM(0), false),
        id if id != 0 && id == CREATED.get() => { PRESENT.set(false); invalidate(); sync(hwnd); }
        EVENT if enabled() => {
            if let Some((ev, modern)) = callback(wp, lp) {
                match ev {
                    shell::NIN_SELECT | NIN_KEYSELECT | WM_LBUTTONUP | WM_LBUTTONDBLCLK => show(hwnd),
                    WM_RBUTTONUP if modern && !POPUP.get() => {
                        PENDING_MENU.set(true);
                        if unsafe { SetTimer(Some(hwnd), MENU_TIMER, 120, None) } == 0 { open_menu(hwnd, WPARAM(0), false); }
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

#[test]
fn tray_identities_and_callbacks_are_scoped() {
    assert_eq!(identity(false, false), None);
    assert_ne!(identity(true, true), identity(false, true));
    let menu = |id: u32| LPARAM(((id << 16) | WM_CONTEXTMENU) as isize);
    assert_eq!(callback(WPARAM(0), menu(ICON_ID)), Some((WM_CONTEXTMENU, true)));
    assert_eq!(callback(WPARAM(2), menu(0)), None);
}
