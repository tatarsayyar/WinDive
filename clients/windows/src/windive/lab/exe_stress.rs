//! Fresh-process checks on a private, noninteractive Win32 station. No tray, input or AI.
use crate::{memory, overlay::stress::Renderer, settings, settings_cmd};
use serde_json::{Value, json};
use std::{
    ffi::{OsStr, c_void},
    fs, io,
    os::windows::fs::MetadataExt,
    path::Path,
    sync::{
        atomic::{AtomicU32, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, HWND, LPARAM, POINT},
        System::Threading::*,
        UI::{Accessibility::*, WindowsAndMessaging::*},
    },
    core::{BOOL, HSTRING, w},
};

const RESTARTS: u32 = 10;
const REDRAWS: u32 = 300;
const POSITION: (i32, i32) = (410, 233);
const RULES: [&str; 3] = [
    "в программе блокнот не нажимать кнопку сохранить",
    "в программе калькулятор не нажимать кнопку очистить",
    "не нажимать кнопку отправить",
];

fn require(ok: bool, reason: &str) -> Result<(), String> {
    if ok { Ok(()) } else { Err(reason.into()) }
}

fn command(text: &str) -> Result<(), String> {
    let body = crate::addressed::command(text, true).ok_or("Wake command not recognized")?;
    let action = settings_cmd::parse(&body).ok_or("Settings command not recognized")?;
    crate::ui::request_setting(action).map(drop)
}

fn check_state(saved: bool, hints: bool) -> Result<(), String> {
    let audio = settings::audio();
    let voice = if saved {
        settings::TtsVoice::Male
    } else {
        settings::TtsVoice::Female
    };
    require(
        audio.tts_voice == voice && audio.hints == hints,
        "Unexpected voice or hint preference",
    )?;
    require(
        memory::position() == saved.then_some(POSITION),
        "Unexpected bubble position",
    )?;
    let rules = memory::laws();
    require(
        rules == if saved { RULES.as_slice() } else { &[] },
        "Unexpected prohibitions",
    )?;
    let deny = |title, exe, label| memory::button_denied(&rules, title, exe, Some(label));
    require(
        deny("Блокнот", "notepad.exe", "Сохранить") == saved
            && deny("Калькулятор", "calc.exe", "Очистить") == saved
            && deny("Other", "other.exe", "Отправить") == saved
            && !deny("Other", "other.exe", "Сохранить")
            && !deny("Блокнот", "notepad.exe", "Открыть"),
        "Unexpected prohibition match",
    )
}

fn plain(path: &Path, dir: bool, optional: bool) -> bool {
    match fs::symlink_metadata(path) {
        Ok(m) => m.file_attributes() & 0x400 == 0 && if dir { m.is_dir() } else { m.is_file() },
        Err(e) => optional && e.kind() == io::ErrorKind::NotFound,
    }
}

pub(super) fn run(token: &OsStr, round: &OsStr) -> Result<(), String> {
    let token = token
        .to_str()
        .filter(|s| s.len() == 32 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("Invalid stress token")?;
    let round = round
        .to_str()
        .and_then(|s| s.parse::<u32>().ok())
        .filter(|n| *n <= RESTARTS)
        .ok_or("Invalid stress round")?;
    let root = std::env::current_dir().map_err(|e| e.to_string())?;
    let marker = root.join("stress-token");
    require(
        root.ends_with(format!("windive-exe-stress-{token}"))
            && root.ancestors().all(|p| plain(p, true, false))
            && plain(&marker, false, false)
            && fs::read(marker).is_ok_and(|b| b == token.as_bytes()),
        "Use Invoke-WinDiveExeStress.ps1 with a fresh sandbox",
    )?;
    for name in ["LOCALAPPDATA", "APPDATA", "USERPROFILE", "PROGRAMDATA", "TEMP", "TMP"] {
        let path = root.join(if name == "TMP" { "TEMP" } else { name });
        require(
            plain(&path, true, false)
                && std::env::var_os(name).is_some_and(|p| {
                    Path::new(&p).eq(&path)
                        || p.to_str()
                            .zip(path.to_str())
                            .is_some_and(|(a, b)| a.eq_ignore_ascii_case(b))
                }),
            "Unsafe stress environment",
        )?;
    }
    let app = root.join("LocalAppData/WinDive");
    let file = app.join("memory-v1.json");
    require(
        plain(&app, true, round == 0) && plain(&file, false, round == 0) && !crate::giga::edge::present(),
        "Unsafe stress profile",
    )?;
    let desktop = private_desktop(token, round)?;
    let _com = super::Apartment::new()?;
    let fixture = Fixture::new()?;
    let (stop, watch) = watch(desktop, fixture.0)?;
    let start = Instant::now();
    let result = round_trip(round, fixture.0, &file);
    // Drain queued events even for an immediate settings failure.
    thread::sleep(Duration::from_millis(80));
    drop(stop);
    let unexpected = watch.join().map_err(|_| "Modal watcher panicked")??;
    let dialogs = DIALOGS.load(Ordering::Relaxed);
    println!(
        "{}",
        json!({"round":round,"pid":std::process::id(),"ms":start.elapsed().as_millis(),
        "dialog_events":dialogs,"unexpected_window":unexpected,"private_station":true})
    );
    require(dialogs == 0 && !unexpected, "Unexpected dialog or top-level window")?;
    result
}

fn round_trip(round: u32, h: HWND, file: &Path) -> Result<(), String> {
    check_state(round != 0 && round < RESTARTS, round != 0)?;
    if round == 0 {
        require(
            !file.try_exists().map_err(|e| e.to_string())?,
            "Fresh read unexpectedly wrote memory",
        )?;
        command("Компьютер, покажи подсказки на экране")?;
        command("Компьютер, включи мужской голос")?;
        for text in [
            "в окне Блокнот не нажимать сохранить",
            "в окне Калькулятор не нажимать очистить",
            "не нажимать отправить",
        ] {
            command(&format!("Компьютер, запомни правило {text}"))?;
        }
        // Production persistence entry point, not a simulated mouse drag.
        memory::set_position(POSITION.0, POSITION.1, memory::generation());
        check_state(true, true)?;
    } else if round == 1 {
        redraws(h)?;
    } else if round == RESTARTS - 1 {
        let stale = memory::generation();
        command("Компьютер, сбрось память")?;
        memory::set_position(POSITION.0, POSITION.1, stale);
        check_state(false, true)?;
    }
    let persisted = round < RESTARTS - 1;
    let disk: Value = serde_json::from_slice(&fs::read(file).map_err(|e| e.to_string())?).map_err(|e| e.to_string())?;
    let rules = disk["laws"].as_array().ok_or("Invalid prohibition file")?;
    require(
        disk["voice"] == if persisted { "voice_2" } else { "voice_1" }
            && disk["position"] == if persisted { json!(POSITION) } else { Value::Null }
            && rules.iter().map(|e| e[0].as_str()).eq(RULES
                .iter()
                .take(if persisted { RULES.len() } else { 0 })
                .copied()
                .map(Some)),
        "Isolated memory file does not match the verified state",
    )
}

// Match the raw USER32 declarations used by the private clipboard test.
type Handle = *mut c_void;
#[link(name = "user32")]
unsafe extern "system" {
    fn CreateWindowStationW(name: *const u16, flags: u32, access: u32, security: Handle) -> Handle;
    fn SetProcessWindowStation(station: Handle) -> i32;
    fn CreateDesktopW(
        name: *const u16,
        device: Handle,
        mode: Handle,
        flags: u32,
        access: u32,
        security: Handle,
    ) -> Handle;
    fn SetThreadDesktop(desktop: Handle) -> i32;
    fn EnumDesktopWindows(desktop: HANDLE, callback: WNDENUMPROC, data: LPARAM) -> BOOL;
}

fn private_desktop(token: &str, round: u32) -> Result<HANDLE, String> {
    // Keep both handles open for this dedicated child. Windows closes them at exit.
    // Use a unique noninteractive station; never open/switch the input desktop.
    unsafe {
        let name = HSTRING::from(format!("WinDive.ExeStress.{token}.{round}"));
        let station = CreateWindowStationW(name.as_ptr(), 0, 0x000f037f, std::ptr::null_mut());
        require(
            !station.is_null() && SetProcessWindowStation(station) != 0,
            "Cannot attach to private window station",
        )?;
        let desktop = CreateDesktopW(
            w!("Default").as_ptr(),
            std::ptr::null_mut(),
            std::ptr::null_mut(),
            0,
            0x01ff,
            std::ptr::null_mut(),
        );
        require(
            !desktop.is_null() && SetThreadDesktop(desktop) != 0,
            "Cannot attach to private desktop",
        )?;
        Ok(HANDLE(desktop))
    }
}

static DIALOGS: AtomicU32 = AtomicU32::new(0);
unsafe extern "system" fn dialog(_: HWINEVENTHOOK, _: u32, _: HWND, _: i32, _: i32, _: u32, _: u32) {
    DIALOGS.fetch_add(1, Ordering::Relaxed);
}
struct Windows {
    fixture: usize,
    seen: bool,
    unexpected: bool,
}
unsafe extern "system" fn inspect(hwnd: HWND, data: LPARAM) -> BOOL {
    unsafe {
        let state = &mut *(data.0 as *mut Windows);
        if hwnd.0 as usize == state.fixture {
            state.seen = true;
            state.unexpected |= GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0;
        } else if crate::platform::win::probe::pid_of(hwnd) == std::process::id() {
            let mut class = [0; 64];
            let n = GetClassNameW(hwnd, &mut class) as usize;
            // IsWindowVisible also checks ancestors, which are not visible on this station.
            state.unexpected |= GetWindowLongPtrW(hwnd, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0
                || class[..n].iter().copied().eq("#32770".encode_utf16());
        }
    }
    BOOL(1)
}

type ModalWatch = (mpsc::Sender<()>, thread::JoinHandle<Result<bool, String>>);

fn watch(desktop: HANDLE, fixture: HWND) -> Result<ModalWatch, String> {
    let (desktop, fixture) = (desktop.0 as usize, fixture.0 as usize);
    let (stop, done) = mpsc::channel();
    let (ready, wait) = mpsc::sync_channel(0);
    let worker = thread::spawn(move || unsafe {
        let desktop = HANDLE(desktop as *mut _);
        require(
            SetThreadDesktop(desktop.0) != 0,
            "Modal watcher could not attach to desktop",
        )?;
        let hook = SetWinEventHook(
            EVENT_SYSTEM_DIALOGSTART,
            EVENT_SYSTEM_DIALOGSTART,
            None,
            Some(dialog),
            std::process::id(),
            0,
            WINEVENT_OUTOFCONTEXT,
        );
        require(!hook.is_invalid(), "Cannot observe dialog events")?;
        let _ = ready.send(());
        let mut state = Windows {
            fixture,
            seen: false,
            unexpected: false,
        };
        let mut msg = MSG::default();
        let result = loop {
            let stopping = done.recv_timeout(Duration::from_millis(10)) != Err(mpsc::RecvTimeoutError::Timeout);
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                DispatchMessageW(&msg);
            }
            if !EnumDesktopWindows(desktop, Some(inspect), LPARAM((&mut state as *mut Windows) as isize)).as_bool() {
                break Err("Desktop window enumeration failed".into());
            }
            if stopping {
                break require(state.seen, "Modal watcher did not see its private fixture").map(|()| state.unexpected);
            }
        };
        let _ = UnhookWinEvent(hook);
        result
    });
    if wait.recv().is_err() {
        return Err(worker
            .join()
            .map_err(|_| "Modal watcher panicked")?
            .err()
            .unwrap_or_else(|| "Modal watcher did not signal readiness".into()));
    }
    Ok((stop, worker))
}

struct Fixture(HWND);
impl Fixture {
    fn new() -> Result<Self, String> {
        unsafe {
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                w!("STATIC"),
                w!("WinDive stress layered fixture"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                None,
                None,
            )
            .map(Self)
            .map_err(|e| e.to_string())
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

fn redraws(h: HWND) -> Result<(), String> {
    let renderer = Renderer::start()?;
    let resources = |g, u| unsafe {
        let p = GetCurrentProcess();
        [GetGuiResources(p, g), GetGuiResources(p, u)]
    };
    let current = || resources(GR_GDIOBJECTS, GR_USEROBJECTS);
    let anchor = POINT { x: POSITION.0, y: POSITION.1 };
    let redraw = |serial| renderer.redraw(h, anchor, serial);
    // Warm each renderer once. Current counts are sampled after each frame is
    // dropped; the process peaks include transient GDI/USER allocations.
    for i in 0..3 {
        redraw(i)?;
    }
    let before = current();
    let mut sampled = before;
    let start = Instant::now();
    let mut verified = 0;
    for i in 3..3 + REDRAWS {
        redraw(i)?;
        verified += 1;
        let now = current();
        for k in 0..2 {
            sampled[k] = sampled[k].max(now[k]);
        }
    }
    let ms = start.elapsed().as_millis();
    let after = current();
    let peak = resources(GR_GDIOBJECTS_PEAK, GR_USEROBJECTS_PEAK);
    println!(
        "{}",
        // Keep the fixture identifier expected by Invoke-WinDiveExeStress.ps1.
        json!({"redraw_path":"private_layered_fixture","renderer":"production_overlay",
        "frame_types":["answer_bubble","target_arrow","session_meter"],"warmup_uploads":3,
        "redraw_requests":REDRAWS,"verified_uploads":verified,"ms":ms,"gdi_user_before":before,
        "gdi_user_after":after,"gdi_user_sampled_max":sampled,"gdi_user_process_peak":peak})
    );
    require(
        before[1] > 0 && peak[0] > 0 && before == after && before == sampled,
        "Overlay GUI resources grew after a frame or counts are unavailable",
    )
}
