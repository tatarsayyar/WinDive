//! Native msftedit.dll (RICHEDIT50W) separate-PID live harness for desktop-lab verification.
use crate::{drive::Drive, duplex, platform::win::{input, probe}};
use serde_json::{Value, json};
use std::{
    io::{BufRead, BufReader},
    os::windows::io::AsRawHandle,
    process::{Command, Stdio},
    sync::{Arc, atomic::AtomicBool},
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HANDLE, HWND, LPARAM, LRESULT, WPARAM},
        System::{
            JobObjects::*,
            LibraryLoader::{GetModuleHandleW, LoadLibraryW},
        },
        UI::{
            HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetProcessDpiAwarenessContext},
            Input::KeyboardAndMouse::SetFocus,
            WindowsAndMessaging::*,
        },
    },
    core::{PCWSTR, w},
};

const FOCUS_PW: u32 = WM_APP + 1;
const FOCUS_EDIT: u32 = WM_APP + 2;
const EM_SETPASSWORDCHAR: u32 = 0x00cc;

static EDIT_H: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static PW_H: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

unsafe extern "system" fn host_proc(hwnd: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    unsafe {
        match msg {
            FOCUS_PW => {
                let h = HWND(PW_H.load(std::sync::atomic::Ordering::Acquire) as *mut _);
                if !h.is_invalid() { let _ = SetFocus(Some(h)); }
                LRESULT(0)
            }
            FOCUS_EDIT => {
                let h = HWND(EDIT_H.load(std::sync::atomic::Ordering::Acquire) as *mut _);
                if !h.is_invalid() { let _ = SetFocus(Some(h)); }
                LRESULT(0)
            }
            WM_DESTROY => {
                PostQuitMessage(0);
                LRESULT(0)
            }
            _ => DefWindowProcW(hwnd, msg, wp, lp),
        }
    }
}

pub(crate) fn run_host() -> Result<(), String> {
    unsafe {
        let _ = SetProcessDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        LoadLibraryW(w!("msftedit.dll")).map_err(|e| format!("msftedit.dll: {e}"))?;
        let inst = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        let cls = w!("WinDive.RichEditHarness");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(host_proc),
            hInstance: inst.into(),
            lpszClassName: cls,
            hCursor: LoadCursorW(None, IDC_ARROW).unwrap_or_default(),
            ..Default::default()
        };
        if RegisterClassW(&wc) == 0 {
            return Err("RegisterClassW failed".into());
        }
        let host = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            cls,
            w!("WinDive RichEdit50W Harness"),
            WS_OVERLAPPEDWINDOW | WS_VISIBLE,
            120, 120, 720, 480,
            None, None, Some(inst.into()), None,
        ).map_err(|e| e.to_string())?;
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("RICHEDIT50W"),
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE | WS_BORDER | WS_VSCROLL
                | WINDOW_STYLE((ES_MULTILINE | ES_AUTOVSCROLL | ES_WANTRETURN) as u32),
            20, 20, 660, 260,
            Some(host), None, Some(inst.into()), None,
        ).map_err(|e| e.to_string())?;
        let pw = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("RICHEDIT50W"),
            PCWSTR::null(),
            WS_CHILD | WS_VISIBLE | WS_BORDER | WINDOW_STYLE(ES_PASSWORD as u32),
            20, 300, 660, 40,
            Some(host), None, Some(inst.into()), None,
        ).map_err(|e| e.to_string())?;
        SendMessageW(pw, EM_SETPASSWORDCHAR, Some(WPARAM('*' as usize)), None);
        EDIT_H.store(edit.0 as isize, std::sync::atomic::Ordering::Release);
        PW_H.store(pw.0 as isize, std::sync::atomic::Ordering::Release);
        let _ = ShowWindow(host, SW_SHOWNORMAL);
        let _ = SetFocus(Some(edit));
        println!("{}", json!({
            "pid": std::process::id(),
            "host_hwnd": host.0 as isize,
            "edit_hwnd": edit.0 as isize,
            "pw_hwnd": pw.0 as isize,
        }));
        let mut msg = MSG::default();
        while GetMessageW(&mut msg, None, 0, 0).0 > 0 {
            let _ = TranslateMessage(&msg);
            DispatchMessageW(&msg);
        }
    }
    Ok(())
}

pub(crate) fn run_test() -> Result<(), String> {
    let exe = std::env::current_exe().map_err(|e| e.to_string())?;
    let mut child = Command::new(exe)
        .arg("--lab-richedit-host")
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|e| format!("spawn host: {e}"))?;
    // Bind host to KILL_ON_JOB_CLOSE so no orphan window can ever survive a panic/abort.
    let job = unsafe {
        let j = CreateJobObjectW(None, None).map_err(|e| e.to_string())?;
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        SetInformationJobObject(
            j,
            JobObjectExtendedLimitInformation,
            (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(),
            std::mem::size_of_val(&info) as u32,
        ).map_err(|e| e.to_string())?;
        AssignProcessToJobObject(j, HANDLE(child.as_raw_handle())).map_err(|e| e.to_string())?;
        j
    };
    struct JobDrop(HANDLE);
    impl Drop for JobDrop {
        fn drop(&mut self) { unsafe { let _ = windows::Win32::Foundation::CloseHandle(self.0); } }
    }
    let _job_guard = JobDrop(job);

    let stdout = child.stdout.take().ok_or("no host stdout")?;
    let mut line = String::new();
    BufReader::new(stdout).read_line(&mut line).map_err(|e| e.to_string())?;
    let info: Value = serde_json::from_str(line.trim()).map_err(|e| format!("handshake: {e}"))?;
    let host_hwnd = info["host_hwnd"].as_i64().ok_or("host_hwnd")? as isize;
    let edit_hwnd = info["edit_hwnd"].as_i64().ok_or("edit_hwnd")? as isize;
    let pw_hwnd = info["pw_hwnd"].as_i64().ok_or("pw_hwnd")? as isize;

    let result = (|| -> Result<(), String> {
        let host = probe::hwnd(host_hwnd);
        let edit = probe::hwnd(edit_hwnd);
        let pw = probe::hwnd(pw_hwnd);
        input::activate_window(host);
        let until = Instant::now() + Duration::from_secs(3);
        while unsafe { GetForegroundWindow() } != host {
            if Instant::now() >= until { return Err("host never gained foreground".into()); }
            thread::sleep(Duration::from_millis(20));
        }
        let _ = unsafe { PostMessageW(Some(host), FOCUS_EDIT, WPARAM(0), LPARAM(0)) };
        thread::sleep(Duration::from_millis(80));

        // Case 1: Verify focused_edit & TextWitness bind RICHEDIT50W with TypingMode::RichEdit.
        if duplex::focused_edit(host_hwnd).is_none() {
            return Err("focused_edit returned None on RICHEDIT50W".into());
        }
        let cls = probe::class_name(edit);
        if !cls.eq_ignore_ascii_case("RICHEDIT50W") {
            return Err(format!("unexpected class: {cls}"));
        }

        // Case 2: Type Cyrillic + Punctuation via verified Drive + TypingMode::RichEdit.
        let sample = "Привет, мир! Тест — 123.";
        let stop = Arc::new(AtomicBool::new(false));
        let mut engine = Drive::new(stop)?;
        engine.local_only = true;
        thread::sleep(Duration::from_millis(60));
        let witness = duplex::TextWitness::begin(sample, false)?;
        let pace = witness.dictation_mode();
        if pace != input::TypingMode::RichEdit {
            return Err(format!("expected TypingMode::RichEdit, got {pace:?}"));
        }
        engine.origin = Some(crate::voice::Origin::current_for_check());
        let pre_input = crate::platform::win::monitor::user_input_count();
        if let Err(e) = engine.insert_literal(sample) {
            let post_input = crate::platform::win::monitor::user_input_count();
            let fg = unsafe { GetForegroundWindow().0 as isize };
            let got = super::field(edit);
            return Err(format!(
                "{e} [fg={fg} host={host_hwnd} in={pre_input}->{post_input} w_valid={} o_valid={} got={got:?}]",
                witness.valid(),
                engine.origin.as_ref().is_some_and(|o| o.valid()),
            ));
        }
        let actual = super::field(edit);
        if actual.trim_end_matches(['\r', '\n']) != sample {
            return Err(format!("RICHEDIT50W text mismatch: got={actual:?} want={sample:?}"));
        }
        let verified_note = engine.verified_note;
        if !verified_note {
            return Err("EM_GETSEL readback was not verified on RICHEDIT50W".into());
        }
        if engine.held_count() != 0 {
            return Err(format!("held={} after RICHEDIT50W insert", engine.held_count()));
        }

        // Case 3: Live 2-step Voice Undo x16 stack (VK_BACK) via duplex::Session::undo_last on RICHEDIT50W.
        // Place caret at end, dictate two sequential phrases, then undo twice and verify exact text after each step.
        let _ = super::message(edit, 0x00B1 /* EM_SETSEL */, usize::MAX, -1);
        let base_trimmed = super::field(edit).trim_end_matches(['\r', '\n']).to_owned();
        let mut session = duplex::Session::default();
        crate::dictation::observe(true);
        let t1 = Instant::now();
        thread::sleep(Duration::from_millis(5));
        engine.origin = Some(crate::voice::Origin::current_for_check());
        session.dictate(&mut engine, "Первая фраза.", Instant::now(), t1)?;
        let after_p1 = super::field(edit).trim_end_matches(['\r', '\n']).to_owned();
        if !after_p1.contains("Первая фраза.") {
            return Err(format!("Voice Undo phrase 1 missing: got={after_p1:?}"));
        }
        let t2 = Instant::now();
        thread::sleep(Duration::from_millis(5));
        engine.origin = Some(crate::voice::Origin::current_for_check());
        session.dictate(&mut engine, "Вторая фраза.", Instant::now(), t2)?;
        let after_p2 = super::field(edit).trim_end_matches(['\r', '\n']).to_owned();
        if !after_p2.contains("Вторая фраза.") {
            return Err(format!("Voice Undo phrase 2 missing: got={after_p2:?}"));
        }
        let undone2 = session.undo_last(&mut engine)?;
        let _ = super::wait(|| super::field(edit).trim_end_matches(['\r', '\n']) == after_p1);
        let mid = super::field(edit).trim_end_matches(['\r', '\n']).to_owned();
        if mid != after_p1 {
            return Err(format!("Voice Undo step 1 mismatch (chars={undone2}): got={mid:?} want={after_p1:?}"));
        }
        let undone1 = session.undo_last(&mut engine)?;
        let _ = super::wait(|| super::field(edit).trim_end_matches(['\r', '\n']) == base_trimmed);
        let final_txt = super::field(edit).trim_end_matches(['\r', '\n']).to_owned();
        if final_txt != base_trimmed {
            return Err(format!("Voice Undo step 2 mismatch (chars={undone1}): got={final_txt:?} want={base_trimmed:?}"));
        }
        if engine.held_count() != 0 {
            return Err(format!("held={} after 2-step Voice Undo", engine.held_count()));
        }

        // Case 4: Password RICHEDIT50W MUST fail closed.
        let _ = unsafe { PostMessageW(Some(host), FOCUS_PW, WPARAM(0), LPARAM(0)) };
        thread::sleep(Duration::from_millis(120));
        engine.origin = Some(crate::voice::Origin::current_for_check());
        if duplex::bridge_safe(host_hwnd) {
            return Err("bridge_safe returned true on ES_PASSWORD RICHEDIT50W".into());
        }
        if engine.insert_literal("secret").is_ok() {
            return Err("insert_literal succeeded on ES_PASSWORD RICHEDIT50W".into());
        }
        let pw_text = super::field(pw);
        if !pw_text.is_empty() {
            return Err(format!("password field received text: len={}", pw_text.len()));
        }
        if engine.held_count() != 0 {
            return Err(format!("held={} after password reject", engine.held_count()));
        }
        println!("{}", json!({
            "richedit_class": cls,
            "typing_mode": format!("{pace:?}"),
            "typed_exact": true,
            "verified_note": verified_note,
            "voice_undo_steps": 2,
            "voice_undo_chars": [undone2, undone1],
            "voice_undo_exact": true,
            "password_blocked": true,
            "held": engine.held_count(),
            "verdict": "PASS"
        }));
        Ok(())
    })();

    let _ = unsafe { PostMessageW(Some(probe::hwnd(host_hwnd)), WM_CLOSE, WPARAM(0), LPARAM(0)) };
    let _ = child.wait();
    result
}
