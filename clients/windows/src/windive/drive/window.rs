use super::*;
use freefall_windows::win::probe;
use std::time::Instant;
use windows::{
    Win32::{Foundation::*, UI::WindowsAndMessaging::*},
    core::{PCWSTR, w},
};

#[derive(Clone, Copy, PartialEq, Debug)]
pub(super) enum Action {
    Hide,
    Show,
    Minimize,
    Maximize,
    Close,
    Existing(&'static str),
}

pub(super) fn command(task: &str) -> Option<Action> {
    use Action::*;
    let s = task.trim().trim_end_matches(['.', '!', '?']).trim().to_lowercase();
    Some(match s.as_str() {
        "переключись на codex desktop" | "switch to codex desktop" => Existing("Codex.exe"),
        "переключись на antigravity" | "switch to antigravity" => Existing("Antigravity.exe"),
        "сверни виндайв"
        | "сверни вин дайв"
        | "сверни себя"
        | "сверни windive"
        | "спрячь виндайв"
        | "спрячь себя"
        | "спрячь windive"
        | "hide windive"
        | "minimize windive" => Hide,
        "покажи виндайв" | "покажи вин дайв" | "покажи windive" | "покажи себя" | "show windive" => {
            Show
        }
        "сверни окно" | "minimize window" => Minimize,
        "разверни окно" | "maximize window" => Maximize,
        "закрой окно" | "close window" => Close,
        _ => return None,
    })
}

impl Drive {
    // Match Electron by executable, not by the private conversation in its caption.
    fn existing_window(&mut self, exe: &str) -> Result<(), String> {
        let mut candidates = Vec::new();
        let mut count = 0;
        for w in probe::raw_windows() {
            let Some(path) = probe::image_path(w.pid) else { continue };
            if !std::path::Path::new(&path).file_name().and_then(|f| f.to_str())
                .is_some_and(|name| name.eq_ignore_ascii_case(exe)) {continue;}
            count += 1;
            if self.trace {
                println!("exe={exe} class={} visible={} cloaked={} tool={}",w.class,w.visible,w.cloaked,w.tool);
            }
            if w.visible && !w.cloaked && !w.tool && w.class.starts_with("Chrome_WidgetWin_") {
                candidates.push((probe::hwnd(w.hwnd),w.pid));
            }
        }
        if self.trace {println!("exe={exe} raw={count} candidates={}", candidates.len());}
        let [(h,pid)] = candidates.as_slice() else {
            return Err(if candidates.is_empty() {"Видимое окно приложения не найдено."}
                else {"Открыто несколько окон. Выберите нужное окно."}.into());
        };
        self.check(true)?;
        if probe::pid_of(*h)!=*pid {return Err("Окно изменилось.".into());}
        freefall_windows::win::input::activate_window(*h);
        let start=Instant::now();
        while start.elapsed()<Duration::from_millis(600) {
            self.check(false)?;
            // SAFETY: read-only queries, recheck ownership after activation.
            if unsafe {GetForegroundWindow()==*h && IsWindowVisible(*h).as_bool() && !IsIconic(*h).as_bool()}
                && probe::pid_of(*h)==*pid {
                if self.trace {
                    println!("exe={exe} foreground=true");
                    if exe=="Antigravity.exe" {
                        println!("title_contains_antigravity={}",agent::title_matches(*h,"Antigravity"));
                    }
                }
                return Ok(());
            }
            thread::sleep(Duration::from_millis(10));
        }
        Err("Активация окна не подтверждена.".into())
    }

    pub(super) fn window_action(&mut self, action: Action) -> Result<(), String> {
        use Action::*;
        self.check(true)?;
        if let Existing(exe) = action {return self.existing_window(exe);}
        let own = matches!(action, Hide | Show);
        // SAFETY: no handles are retained. Only the actual tray owner receives app messages.
        unsafe {
            let h = if own {
                FindWindowW(w!("WinDiveLiveRust.Tray"), PCWSTR::null()).map_err(|_| "Откройте WinDive.")?
            } else {
                GetForegroundWindow()
            };
            let pid = probe::pid_of(h);
            // A --task invocation is a different process from the tray owner.
            // Only allow local show/hide for the same executable and tray class.
            let sibling = own && self.trace && pid != std::process::id()
                && probe::image_path(pid).and_then(|p| std::fs::canonicalize(p).ok())
                    .is_some_and(|path| std::env::current_exe().and_then(|p| p.canonicalize()).ok().as_ref() == Some(&path));
            if h.is_invalid()
                || pid == 0
                || ((pid == std::process::id()) != own && !sibling)
                || probe::pid_of(h) != pid
                || h == GetShellWindow()
                || h == GetDesktopWindow()
            {
                return Err("Выберите окно приложения.".into());
            }
            match action {
                Show => PostMessageW(Some(h), crate::ui::RESTORE_MAIN, WPARAM(0), LPARAM(0))
                    .map_err(|_| "Не удалось показать WinDive.")?,
                Hide | Minimize => {
                    let _ = ShowWindowAsync(h, SW_MINIMIZE);
                }
                Maximize => {
                    let _ = ShowWindowAsync(h, SW_MAXIMIZE);
                }
                Existing(_) => unreachable!(),
                Close => {
                    return PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0))
                        .map_err(|_| "Окно не принимает команду закрытия.".into());
                }
            }
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(500) && probe::pid_of(h) == pid {
                if match action {
                    Show => IsWindowVisible(h).as_bool() && !IsIconic(h).as_bool(),
                    Maximize => IsZoomed(h).as_bool(),
                    _ => IsIconic(h).as_bool() || !IsWindowVisible(h).as_bool(),
                } {
                    return Ok(());
                }
                self.check(false)?;
                thread::sleep(Duration::from_millis(4));
            }
        }
        Err("Окно не подтвердило изменение.".into())
    }

    pub(super) fn leave_window(&mut self) -> Result<(), String> {
        let front = unsafe { GetForegroundWindow() };
        let own = probe::pid_of(front) == std::process::id();
        if !own && !front.is_invalid() {
            return Ok(());
        }
        if own {
            self.check(true)?;
            unsafe {
                let _ = ShowWindowAsync(front, SW_MINIMIZE);
            }
        }
        let start = Instant::now();
        while start.elapsed() < Duration::from_millis(480) {
            self.check(false)?;
            if self.physical != freefall_windows::win::monitor::user_input_count() {
                break;
            }
            let h = unsafe { GetForegroundWindow() };
            if !h.is_invalid() && probe::pid_of(h) != std::process::id() && unsafe { IsWindowVisible(h).as_bool() } {
                if let Some(origin) = self.origin.as_mut() {
                    origin.retarget(h.0 as isize)
                }
                return self.check(true);
            }
            thread::sleep(Duration::from_millis(8));
        }
        Err("Не удалось подтвердить фокус приложения.".into())
    }
}

#[test]
fn exact_window_commands() {
    for t in [
        "сверни себя",
        "спрячь виндайв",
        "hide windive",
        "minimize windive",
        "сверни виндайв!",
    ] {
        assert_eq!(command(t), Some(Action::Hide));
    }
    assert_eq!(command("покажи виндайв"), Some(Action::Show));
    assert_eq!(command("напечатай закрой окно"), None);
}
