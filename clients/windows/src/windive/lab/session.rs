//! Attended desktop check. Only synthetic pixels and the fixed questions below can reach the planner.
//! The returned answer is checked as data; model actions are never dispatched by this check.
use super::*;
use freefall_windows::win::probe;
use std::{thread, time::Duration};
use windows::{
    Win32::{Foundation::*, UI::WindowsAndMessaging::*},
    core::{PCWSTR, w},
};

pub(super) fn run() -> Result<(), String> {
    let class = w!("WinDiveLiveRust.Tray");
    if unsafe { FindWindowW(class, PCWSTR::null()) }.is_ok() {
        return Err("Close WinDive before testing.".into());
    }
    let gui = thread::spawn(crate::ui::run);
    let start = Instant::now();
    let h = loop {
        if let Ok(h) = unsafe { FindWindowW(class, PCWSTR::null()) }
            && probe::pid_of(h) == std::process::id()
            && unsafe { IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool() }
        {
            break h;
        }
        if start.elapsed().as_secs() > 8 || gui.is_finished() {
            return Err("GUI unavailable".into());
        }
        thread::sleep(Duration::from_millis(20));
    };
    println!("gui_ms={}", start.elapsed().as_millis());
    let result = check();
    if probe::pid_of(h) == std::process::id() {
        unsafe { PostMessageW(Some(h), WM_COMMAND, WPARAM(crate::ui::QUIT as usize), LPARAM(0)) }
            .map_err(|_| "GUI cleanup")?;
        gui.join().map_err(|_| "GUI thread")??;
    }
    result
}

fn check() -> Result<(), String> {
    let mut d = drive::Drive::new(Default::default())?;
    let cfg = load();
    d.local_only = !drive::ai_configured(&cfg);
    crate::apps::init();
    for (tag, task) in [
        ("hide", "сверни виндайв"),
        ("show", "покажи виндайв"),
        ("reset", "сброс"),
        ("browser", "открой браузер"),
    ] {
        let start = Instant::now();
        d.execute_task(&cfg, task, &mut |_| {})?;
        println!("{tag}_ms={}", start.elapsed().as_millis());
        if tag == "browser" {
            loop {
                let h = unsafe { GetForegroundWindow() };
                if let Some(path) = probe::image_path(probe::pid_of(h))
                    && let Some(exe) = Path::new(&path).file_name().and_then(|f| f.to_str())
                    && matches!(
                        exe.to_lowercase().as_str(),
                        "chrome.exe" | "msedge.exe" | "firefox.exe" | "browser.exe" | "brave.exe" | "opera.exe"
                    )
                {
                    println!("foreground={exe} visible_ms={}", start.elapsed().as_millis());
                    break;
                }
                if start.elapsed().as_secs() >= 5 {
                    return Err("Browser did not take focus".into());
                }
                thread::sleep(Duration::from_millis(5));
            }
        }
    }
    let input = d.observation(
        "Какое приложение я попросил открыть? Ответь одним словом.",
        vec![],
        vec![],
        fixture()?,
        None,
    );
    let payload: Value = serde_json::from_str(&input.prompt(&json!([]))).map_err(|_| "context")?;
    if payload["session_memory"].as_array().map(Vec::len) != Some(1)
        || payload["session_memory"][0]["user"] != "открой браузер"
        || payload["session_memory"][0]["result"] != "opened"
    {
        return Err("missing browser turn".into());
    }
    println!("second_request_context=ok");
    for task in ["pay", "оплатить"] {
        let now = Instant::now();
        if !d
            .execute_task(&cfg, task, &mut |_| {})
            .is_err_and(|s| s.contains("заблокировано"))
        {
            return Err("block failed".into());
        }
        println!("blocked={task} us={}", now.elapsed().as_micros());
    }
    d.execute_task(&cfg, "новая задача", &mut |_| {})?;
    if !d
        .observation("", vec![], vec![], vec![], None)
        .session_memory
        .is_empty()
    {
        return Err("reset".into());
    }
    println!("reset=ok");
    if drive::ai_configured(&cfg) {
        let (_, planner) = brain::Cascade::new(&cfg)?.pick().ok_or("no planner")?;
        let start = Instant::now();
        let steps = brain::plan_steps(&planner, None, input, &false.into(), &mut |_| {})?;
        let answer = steps[0]["value"].as_str().unwrap_or("").to_lowercase();
        if !answer.contains("браузер") && !answer.contains("browser") {
            return Err("context answer failed".into());
        }
        println!("answer_browser_ms={}", start.elapsed().as_millis());
    }
    Ok(())
}
