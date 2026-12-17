//! Input. Background mode: window messages posted to the bound target only
//! (the window under the point, or the target's focused window), checked
//! against the target's pid and start time; the pointer never moves.
//! Drive mode: SendInput records tagged with EVENT_TAG in dwExtraInfo,
//! refused while the user holds a modifier (keys the agent holds aside), kept
//! on the target's window in Private mode; what the agent holds is tracked
//! and released (`keys::drive`, `Input::release_all`).

use std::time::Duration;

use freefall_client_core::backend::Input;
use freefall_client_core::plan::{Held, PlannedEvent};
use freefall_client_core::privacy::TargetBinding;
use freefall_client_core::protocol::Mode;
use windows::Win32::Foundation::{HWND, LPARAM, POINT, WPARAM};
use windows::Win32::Graphics::Gdi::ScreenToClient;
use windows::Win32::UI::Input::KeyboardAndMouse::{
    GetAsyncKeyState, GetKeyboardLayout, HKL, INPUT, INPUT_0, INPUT_KEYBOARD, INPUT_MOUSE, KEYBD_EVENT_FLAGS,
    KEYBDINPUT, MAPVK_VK_TO_VSC, MOUSE_EVENT_FLAGS, MOUSEINPUT, MapVirtualKeyW, SendInput, VIRTUAL_KEY, VkKeyScanExW,
};
use windows::Win32::UI::WindowsAndMessaging::{
    GUITHREADINFO, GetCursorPos, GetForegroundWindow, GetGUIThreadInfo, GetSystemMetrics, GetWindowThreadProcessId,
    PostMessageW, SM_CXVIRTUALSCREEN, SM_CYVIRTUALSCREEN, SM_XVIRTUALSCREEN, SM_YVIRTUALSCREEN, WindowFromPoint,
};

use super::{monitor, probe};
use crate::background::{self, Msg};
use crate::keys::{self, EXTRA_INFO, Record};
use crate::winlist;

/// Holds what the agent holds down in drive mode, so the modifier guard
/// skips it and `release_all` lets go of it.
#[derive(Default)]
pub struct WinInput {
    held: Held,
    /// The layout the keys in `held` went down with (public #1561).
    held_layout: keys::HeldLayout<HKL>,
}

fn err(what: &'static str) -> impl Fn(windows::core::Error) -> String {
    move |e| format!("input: {what}: {e}")
}

/// The window is the bound instance's (same pid, same start time).
fn owned_by(h: HWND, target: TargetBinding) -> bool {
    !h.0.is_null() && probe::pid_of(h) == target.pid && probe::start_time(target.pid) == Some(target.start_time)
}

/// The target's control that takes keys: the thread's focus window; when
/// that is null (the app is in the background, so Windows reports no
/// focus), the caret's window, then the thread's active window, then the
/// topmost window. Each candidate must belong to the target.
fn focus_window(target: TargetBinding) -> Result<HWND, String> {
    let windows = probe::windows();
    let top = winlist::paint_order(&windows, target)
        .last()
        .map(|(h, _)| probe::hwnd(*h))
        .ok_or("off_target_window")?;
    // A Store app's input thread is its CoreWindow's, not the frame host's.
    let top = probe::hwnd(probe::owner_of(top).1);
    // SAFETY: plain queries on a window of the target.
    unsafe {
        let thread = GetWindowThreadProcessId(top, None);
        let mut gui = GUITHREADINFO {
            cbSize: size_of::<GUITHREADINFO>() as u32,
            ..Default::default()
        };
        let candidates = if GetGUIThreadInfo(thread, &mut gui).is_ok() {
            [gui.hwndFocus, gui.hwndCaret, gui.hwndActive].map(|h| h.0 as isize)
        } else {
            [0; 3]
        };
        let h = probe::hwnd(winlist::first_window(&candidates, top.0 as isize));
        if !owned_by(h, target) {
            return Err("off_target_window".into());
        }
        Ok(h)
    }
}

fn post(h: HWND, msg: u32, wparam: usize, lparam: isize) -> Result<(), String> {
    // SAFETY: PostMessageW copies the values; the window was checked to be the target's.
    unsafe { PostMessageW(Some(h), msg, WPARAM(wparam), LPARAM(lparam)) }.map_err(err("post"))
}

fn background(events: &[PlannedEvent], target: TargetBinding) -> Result<&'static str, String> {
    let msgs = background::messages(events)?;
    let mut focus: Option<HWND> = None;
    for m in msgs {
        match m {
            Msg::Mouse { msg, x, y, wparam } => {
                let screen = POINT {
                    x: x.floor() as i32,
                    y: y.floor() as i32,
                };
                // SAFETY: plain queries; the result is checked before use.
                let h = unsafe { WindowFromPoint(screen) };
                if !owned_by(h, target) {
                    return Err("off_target_window".into());
                }
                let mut client = screen;
                // SAFETY: valid window and out pointer.
                unsafe {
                    let _ = ScreenToClient(h, &mut client);
                }
                post(h, msg, wparam, background::point_lparam(client.x, client.y))?;
            }
            Msg::Wheel { msg, x, y, delta } => {
                let screen = POINT {
                    x: x.floor() as i32,
                    y: y.floor() as i32,
                };
                // SAFETY: as above.
                let h = unsafe { WindowFromPoint(screen) };
                if !owned_by(h, target) {
                    return Err("off_target_window".into());
                }
                post(
                    h,
                    msg,
                    ((delta as u16) as usize) << 16,
                    background::point_lparam(screen.x, screen.y),
                )?;
            }
            Msg::Key { msg, vk } => {
                let h = match focus {
                    Some(h) => h,
                    None => *focus.insert(focus_window(target)?),
                };
                // SAFETY: a pure mapping call.
                let scan = unsafe { MapVirtualKeyW(vk as u32, MAPVK_VK_TO_VSC) };
                let extended = keys::EXTENDED_VKS.contains(&vk);
                post(h, msg, vk as usize, background::key_lparam(msg, scan, extended))?;
            }
            Msg::Char { unit } => {
                let h = match focus {
                    Some(h) => h,
                    None => *focus.insert(focus_window(target)?),
                };
                post(h, background::WM_CHAR, unit as usize, 1)?;
            }
            Msg::Sleep { ms } => std::thread::sleep(Duration::from_millis(ms)),
        }
    }
    Ok("pid-events")
}

fn input(r: &Record) -> Option<INPUT> {
    Some(match *r {
        Record::Mouse { dx, dy, data, flags } => INPUT {
            r#type: INPUT_MOUSE,
            Anonymous: INPUT_0 {
                mi: MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data as u32,
                    dwFlags: MOUSE_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: EXTRA_INFO,
                },
            },
        },
        Record::Key { vk, scan, flags } => INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: scan,
                    dwFlags: KEYBD_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: EXTRA_INFO,
                },
            },
        },
        Record::Sleep { .. } => return None,
    })
}

/// One SendInput call; returns how many records Windows accepted.
fn send(records: &[Record]) -> usize {
    let inputs: Vec<INPUT> = records.iter().filter_map(input).collect();
    if inputs.is_empty() {
        return records.len();
    }
    // SAFETY: a slice of fully initialized INPUT records.
    unsafe { SendInput(&inputs, size_of::<INPUT>() as i32) as usize }
}

/// The virtual screen and the foreground thread's keyboard layout.
fn screen_and_layout() -> (keys::VirtualScreen, HKL) {
    // SAFETY: system metrics and the foreground thread's layout are plain reads.
    unsafe {
        let screen = [
            GetSystemMetrics(SM_XVIRTUALSCREEN),
            GetSystemMetrics(SM_YVIRTUALSCREEN),
            GetSystemMetrics(SM_CXVIRTUALSCREEN),
            GetSystemMetrics(SM_CYVIRTUALSCREEN),
        ];
        let thread = GetWindowThreadProcessId(GetForegroundWindow(), None);
        (screen, GetKeyboardLayout(thread))
    }
}

fn layout_fn(layout: HKL) -> impl Fn(char) -> Option<i16> {
    move |c| {
        let mut units = [0u16; 2];
        // SAFETY: VkKeyScanExW is a pure lookup in the layout.
        (c.encode_utf16(&mut units).len() == 1).then(|| unsafe { VkKeyScanExW(units[0], layout) })
    }
}

impl WinInput {
    fn drive(&mut self, events: &[PlannedEvent], target: Option<TargetBinding>) -> Result<&'static str, String> {
        // SAFETY: GetAsyncKeyState only reads key state.
        keys::modifier_guard(
            &|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0,
            &keys::held_vks(&self.held),
        )?;
        if let Some(target) = target {
            // Private mode: the pointer and the keys stay on the bound app,
            // as in background mode. Checked before anything is sent.
            let mut cursor = POINT::default();
            // SAFETY: plain reads; results are checked before use.
            let (cursor, front) = unsafe {
                let _ = GetCursorPos(&mut cursor);
                (cursor, GetForegroundWindow())
            };
            let on_target = |x: f64, y: f64| {
                // SAFETY: a plain query; the window is checked against the target.
                owned_by(
                    unsafe {
                        WindowFromPoint(POINT {
                            x: x.floor() as i32,
                            y: y.floor() as i32,
                        })
                    },
                    target,
                )
            };
            keys::require_on_target(
                events,
                (cursor.x as f64, cursor.y as f64),
                &on_target,
                owned_by(front, target),
            )?;
        }
        let (screen, front_layout) = screen_and_layout();
        let layout = self.held_layout.for_batch(front_layout);
        // Checked again before each typed character after the first (#939
        // review): Esc, a takeover, a held modifier or another window in
        // front stops the line within one pause.
        let user_input = monitor::user_input_count;
        // SAFETY: GetAsyncKeyState only reads key state.
        let modifiers =
            |held: &Held| keys::modifier_guard(&|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0, &keys::held_vks(held));
        // SAFETY: a plain read.
        let front = || unsafe { GetForegroundWindow() }.0 as isize;
        let on_target = |w: isize| target.is_none_or(|t| owned_by(HWND(w as *mut _), t));
        let mut watch = keys::TypingWatch::new(&user_input, &modifiers, &front, &on_target);
        let driven = keys::drive(
            events,
            screen,
            &layout_fn(layout),
            &mut self.held,
            &mut send,
            &mut |ms| std::thread::sleep(Duration::from_millis(ms)),
            &mut |ms, held| {
                std::thread::sleep(Duration::from_millis(ms));
                watch.check(held)
            },
        );
        self.held_layout.after_batch(&self.held, layout);
        driven?;
        Ok("hid-events")
    }
}

type Applications = std::collections::BTreeMap<String, String>;
static APPS: std::sync::OnceLock<Applications> = std::sync::OnceLock::new();

pub fn set_apps(apps: Applications) {
    let _ = APPS.set(apps);
}

fn lookup<'a>(apps: &'a Applications, name: &str) -> Result<(&'a str, &'a str), String> {
    let key = name.trim().to_lowercase();
    let key = key.strip_suffix(".exe").unwrap_or(&key);
    if key.is_empty() || key.contains(['/', '\\', ':', '"']) || key.chars().any(char::is_control) {
        return Err("bad_command: expected an application name".into());
    }
    let (label, path) = apps
        .get_key_value(key)
        // The same Windows accessory can be registered under both its
        // launcher and the actual executable, making the menu name ambiguous.
        .or_else(|| apps.get_key_value(accessory(key)?))
        .ok_or("open_not_found: no unambiguous Windows application")?;
    Ok((label, path))
}

fn accessory(name: &str) -> Option<&'static str> {
    match name {
        "notepad" | "блокнот" => Some("notepad"),
        "calculator" | "калькулятор" | "calc" | "win32calc" | "calculatorapp" => Some("calc"),
        "paint" | "рисование" | "mspaint" => Some("mspaint"),
        "explorer" | "проводник" | "file explorer" => Some("explorer"),
        "word" | "ворд" | "winword" | "microsoft word" => Some("winword"),
        "excel" | "эксель" | "microsoft excel" => Some("excel"),
        "powerpoint" | "powerpnt" | "microsoft powerpoint" => Some("powerpnt"),
        "chrome" | "хром" | "гугл" | "гугл хром" | "google" | "google chrome" => Some("chrome"),
        "edge" | "эдж" | "msedge" | "microsoft edge" => Some("msedge"),
        "firefox" | "фаерфокс" | "mozilla firefox" => Some("firefox"),
        "yandex" | "яндекс" | "яндекс браузер" => Some("browser"),
        "code" | "vscode" | "vs code" | "visual studio code" => Some("code"),
        "telegram" | "телеграм" | "телеграмм" => Some("telegram"),
        _ => None,
    }
}

fn app_matches(key: &str, path: Option<&str>, image: &str) -> bool {
    let Some(stem) = std::path::Path::new(image).file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    let stem = stem.to_lowercase();
    if let Some(path) = path {
        if image.to_lowercase() == path.to_lowercase() {
            return true;
        }
        // AppX processes live in a package directory with a version and
        // architecture between the package name and its publisher id.
        if let Some((family, _)) = path.strip_prefix("appx:").and_then(|id| id.split_once('!'))
            && let Some((package, publisher)) = family.to_lowercase().rsplit_once('_')
            && image.to_lowercase().split('\\').any(|part| {
                part.starts_with(&format!("{package}_")) && part.ends_with(&format!("_{publisher}"))
            })
        {
            return true;
        }
    }
    // Windows Server calc.exe forwards to win32calc.exe, while client
    // editions may host CalculatorApp inside an ApplicationFrameWindow.
    stem == key || accessory(key).is_some_and(|alias| accessory(&stem) == Some(alias))
}

fn unchanged(before: u64) -> Result<(), String> {
    if before == u64::MAX || monitor::user_input_count() != before {
        return Err("interrupted: user input during app change".into());
    }
    Ok(())
}

fn wait_window(before: u64, ms: u64, ready: impl Fn() -> bool) -> Result<(), String> {
    let deadline = std::time::Instant::now() + Duration::from_millis(ms);
    while !ready() && std::time::Instant::now() < deadline {
        unchanged(before)?;
        std::thread::sleep(Duration::from_millis(10));
    }
    unchanged(before)
}

/// Reliably bring a top-level window to the foreground even when Windows'
/// foreground lock would reject a bare `SetForegroundWindow` from a worker.
pub(super) fn activate_window(h: HWND) {
    use windows::Win32::System::Threading::{AttachThreadInput, GetCurrentThreadId};
    use windows::Win32::UI::WindowsAndMessaging::{
        BringWindowToTop, SW_RESTORE, SetForegroundWindow, ShowWindowAsync,
    };
    // SAFETY: standard Win32 foreground activation; thread attachment is always paired.
    unsafe {
        if windows::Win32::UI::WindowsAndMessaging::IsIconic(h).as_bool() {
            let _ = ShowWindowAsync(h, SW_RESTORE);
        }
        if SetForegroundWindow(h).as_bool() && GetForegroundWindow() == h {
            return;
        }
        let fg = GetForegroundWindow();
        let fg_tid = if !fg.is_invalid() {
            GetWindowThreadProcessId(fg, None)
        } else {
            0
        };
        let target_tid = GetWindowThreadProcessId(h, None);
        let cur_tid = GetCurrentThreadId();
        let attach_fg = fg_tid != 0 && fg_tid != cur_tid && AttachThreadInput(cur_tid, fg_tid, true).as_bool();
        let attach_target =
            target_tid != 0 && target_tid != cur_tid && target_tid != fg_tid && AttachThreadInput(cur_tid, target_tid, true).as_bool();
        let _ = BringWindowToTop(h);
        let _ = SetForegroundWindow(h);
        if attach_target {
            let _ = AttachThreadInput(cur_tid, target_tid, false);
        }
        if attach_fg {
            let _ = AttachThreadInput(cur_tid, fg_tid, false);
        }
    }
}

fn focus(name: &str, path: Option<&str>) -> Result<String, String> {
    use windows::Win32::UI::WindowsAndMessaging::{IsIconic, SW_RESTORE, ShowWindowAsync};
    let key = name.trim().to_lowercase();
    let key = key.strip_suffix(".exe").unwrap_or(&key);
    let mut exact = vec![];
    let mut titled = vec![];
    let input_before = monitor::user_input_count();
    let mut order = Vec::new();
    let current_fg = unsafe { GetForegroundWindow() }.0 as isize;
    for w in probe::raw_windows()
        .into_iter()
        .filter(|w| w.visible && !w.cloaked && !w.tool)
    {
        let (pid, _) = winlist::owner(&w);
        if w.on_screen() && !matches!(w.class.as_str(), "Shell_TrayWnd" | "Progman" | "WorkerW") {
            order.push(w.hwnd);
        }
        let Some(image) = probe::image_path(pid) else { continue };
        let Some(stem) = std::path::Path::new(&image).file_stem().and_then(|s| s.to_str()) else {
            continue;
        };
        if app_matches(key, path, &image) {
            exact.push((w, pid, stem.to_owned()));
        } else if key.chars().count() >= 3 {
            let title = probe::window_title(probe::hwnd(w.hwnd)).to_lowercase();
            if title.contains(key) {
                titled.push((w, pid, stem.to_owned()));
            }
        }
    }
    let mut matches = if !exact.is_empty() { exact } else { titled };
    if matches.is_empty() {
        return Err("open_not_found: select the intended window visually".into());
    }
    // Prefer the topmost matching window (switching away from an already-focused
    // duplicate if another matching window exists, otherwise activating the topmost).
    let chosen_idx = if matches.len() > 1 {
        matches.iter().position(|(w, _, _)| w.hwnd != current_fg).unwrap_or(0)
    } else {
        0
    };
    let (w, pid, stem) = matches.remove(chosen_idx);
    let h = probe::hwnd(w.hwnd);
    let same_window = || probe::pid_of(h) == w.pid && probe::owner_of(h).0 == pid;
    unchanged(input_before)?;
    if !same_window() {
        return Err("window changed".into());
    }
    // SAFETY: the window was enumerated on this desktop and its process checked.
    unsafe {
        if w.iconic {
            let _ = ShowWindowAsync(h, SW_RESTORE);
            wait_window(input_before, 150, || !IsIconic(h).as_bool())?;
            if !same_window() {
                return Err("window changed".into());
            }
        }
        unchanged(input_before)?;
        let before = GetForegroundWindow();
        if before == h {
            return Ok(stem);
        }
        activate_window(h);
        wait_window(input_before, 200, || GetForegroundWindow() == h)?;
        if GetForegroundWindow() != h
            && GetForegroundWindow() == before
            // Non-activating topmost overlays (e.g. Live) can precede the
            // foreground window. They are not the start of the Alt+Tab pair.
            && order.windows(2).any(|pair| pair == [before.0 as isize, w.hwnd])
            && same_window()
        {
            unchanged(input_before)?;
            // Fallback for locked foreground when target is the adjacent Z-order window.
            use PlannedEvent::{KeyDown, KeyUp};
            let mut input = WinInput::default();
            let switch = input.drive(
                &[
                    KeyDown { key: "alt".into() },
                    KeyDown { key: "tab".into() },
                    KeyUp { key: "tab".into() },
                    KeyUp { key: "alt".into() },
                ],
                None,
            );
            let _ = input.release_all();
            switch?;
            wait_window(input_before, 350, || GetForegroundWindow() == h)?;
        }
        unchanged(input_before)?;
        if GetForegroundWindow() != h || !same_window() {
            return Err("focus change refused".into());
        }
    }
    Ok(stem)
}

#[test]
fn server_and_store_launchers_have_distinct_process_names() {
    let apps = Applications::from([("calc".into(), "calc.exe".into())]);
    assert_eq!(lookup(&apps, "Calculator").unwrap().1, "calc.exe");
    assert!(app_matches("calculator", Some("calc.exe"), r"C:\Windows\System32\win32calc.exe"));
    assert!(app_matches("калькулятор", None, "CalculatorApp.exe"));
    assert!(app_matches("paint", None, "mspaint.exe"));
    assert!(!app_matches("calculator", None, "MyCalculator.exe"));
    assert!(!app_matches("paint", None, "PaintDotNet.exe"));
    assert!(app_matches("example", Some("appx:Example.Family_abc!App"), r"C:\Apps\Example.Family_1.0_x64__abc\Host.exe"));
}

#[test]
fn native_names_are_exact_and_cannot_supply_arguments() {
    let apps = Applications::from([
        ("блокнот".into(), "notepad.exe".into()),
        ("paint".into(), "mspaint.exe".into()),
    ]);
    assert_eq!(lookup(&apps, "Блокнот").unwrap().1, "notepad.exe");
    assert_eq!(lookup(&apps, "Paint.exe").unwrap().1, "mspaint.exe");
    for arg in ["paint /m", "cmd", "C:\\paint", "https://example.com", "paint\"wait 2"] {
        assert!(lookup(&apps, arg).is_err());
    }
}

impl Input for WinInput {
    fn open_app(&self, name: &str) -> Result<String, String> {
        use std::process::{Command, Stdio};
        let apps = APPS.get().ok_or("missing Windows app index")?;
        let name = name.trim();
        if let Some(prefix) = name.get(.."Switch to ".len())
            && prefix.eq_ignore_ascii_case("Switch to ")
        {
            let target = name[prefix.len()..].trim();
            return focus(target, lookup(apps, target).ok().map(|(_, p)| p));
        }
        let (app, target) = lookup(apps, name)?;
        let mut cmd;
        let display;
        if let Some(id) = target.strip_prefix("appx:") {
            if !id.contains('!') || !id.chars().all(|c| c.is_ascii_alphanumeric() || "._-!".contains(c)) {
                return Err("invalid Windows app id".into());
            }
            let root = std::env::var_os("SystemRoot").ok_or("missing Windows directory")?;
            cmd = Command::new(std::path::PathBuf::from(root).join("explorer.exe"));
            cmd.arg(format!(r"shell:AppsFolder\{id}"));
            display = app.to_owned();
        } else {
            let path = std::path::Path::new(target);
            if !path.is_absolute()
                || target.starts_with(r"\\")
                || !target.to_lowercase().ends_with(".exe")
                || !path.is_file()
            {
                return Err("open_not_found: local executable not found".into());
            }
            display = path.file_stem().unwrap().to_string_lossy().into_owned();
            cmd = Command::new(path);
            cmd.current_dir(path.parent().unwrap());
            match display.to_ascii_lowercase().as_str() {
                "excel" => {
                    cmd.arg("/x");
                }
                "winword" => {
                    cmd.arg("/w");
                }
                _ => {}
            }
        }
        use windows::Win32::Foundation::{HANDLE_FLAG_INHERIT, HANDLE_FLAGS, SetHandleInformation};
        use windows::Win32::System::Console::{GetStdHandle, STD_ERROR_HANDLE, STD_INPUT_HANDLE, STD_OUTPUT_HANDLE};
        // Applications outlive the session. Keep the owner and output pipes private.
        for stream in [STD_INPUT_HANDLE, STD_OUTPUT_HANDLE, STD_ERROR_HANDLE] {
            // SAFETY: change inheritance only on this client's own standard handles.
            unsafe {
                if let Ok(h) = GetStdHandle(stream)
                    && !h.is_invalid()
                {
                    SetHandleInformation(h, HANDLE_FLAG_INHERIT.0, HANDLE_FLAGS(0)).map_err(err("protect pipes"))?;
                }
            }
        }
        for (key, _) in std::env::vars_os() {
            let k = key.to_string_lossy().to_ascii_uppercase();
            if k.ends_with("_API_KEY") || k.starts_with("FREEFALL_") {
                cmd.env_remove(key);
            }
        }
        let input_before = monitor::user_input_count();
        unchanged(input_before)?;
        let child = cmd
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .map_err(|e| format!("open {app}: {e}"))?;
        // A successful spawn may just have started a launcher or forwarded to an
        // already-running browser/app instance. Poll briskly (20 ms), and if the
        // target window exists behind the foreground, activate it cleanly.
        let mut last = HWND::default();
        for tick in 0..300 {
            std::thread::sleep(Duration::from_millis(20));
            unchanged(input_before)?;
            // SAFETY: only querying foreground identity.
            let h = unsafe { GetForegroundWindow() };
            if !h.0.is_null() {
                let pid = probe::owner_of(h).0;
                if pid == child.id() {
                    return Ok(display);
                }
                if h == last
                    && probe::image_path(pid).is_some_and(|image| app_matches(app, Some(target), &image))
                {
                    return Ok(display);
                }
                last = h;
            }
            // Browsers (Chrome/Edge) and single-instance apps often open behind
            // or reuse an existing window without stealing Windows foreground lock.
            if tick >= 12 && tick % 12 == 0 {
                if let Some(existing) = probe::raw_windows()
                    .into_iter()
                    .filter(|w| w.visible && !w.cloaked && !w.tool)
                    .find(|w| {
                        let (pid, _) = winlist::owner(w);
                        probe::image_path(pid).is_some_and(|image| app_matches(app, Some(target), &image))
                    })
                {
                    activate_window(probe::hwnd(existing.hwnd));
                }
            }
        }
        Err("app started but focus unverified: inspect the screen before typing; do not launch again".into())
    }

    fn name(&self) -> &'static str {
        "win32"
    }

    fn post(
        &mut self,
        events: &[PlannedEvent],
        mode: Mode,
        target: Option<TargetBinding>,
    ) -> Result<&'static str, String> {
        match mode {
            Mode::Background => background(events, target.ok_or("no_target_app")?),
            Mode::Drive => self.drive(events, target),
            Mode::DryRun | Mode::Guide => Err("bad_command: nothing is posted in this mode".into()),
        }
    }

    fn held(&self) -> Vec<String> {
        self.held.names()
    }

    fn release_all(&mut self) -> Result<Vec<String>, String> {
        self.release_with(keys::release_records)
    }

    fn let_go(&mut self) -> Result<Vec<String>, String> {
        self.release_with(keys::let_go_records)
    }
}

type Records = fn(&Held, keys::VirtualScreen, &dyn Fn(char) -> Option<i16>) -> Vec<keys::Record>;

impl WinInput {
    fn release_with(&mut self, records_for: Records) -> Result<Vec<String>, String> {
        if self.held.is_empty() {
            return Ok(Vec::new());
        }
        let names = self.held.names();
        let (screen, front_layout) = screen_and_layout();
        let layout = self.held_layout.for_release(front_layout);
        let records = records_for(&self.held, screen, &layout_fn(layout));
        // Forget them either way: retrying a blocked release would only repeat.
        self.held.clear();
        if send(&records) < records.len() {
            return Err(format!("input: Windows blocked releasing {}", names.join(", ")));
        }
        Ok(names)
    }
}
