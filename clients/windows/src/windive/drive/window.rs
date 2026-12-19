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
}

pub(super) fn command(task: &str) -> Option<Action> {
    use Action::*;
    let s = task.trim().trim_end_matches(['.', '!', '?']).trim().to_lowercase();
    Some(match s.as_str() {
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
    pub(super) fn window_action(&mut self, action: Action) -> Result<(), String> {
        use Action::*;
        self.check(true)?;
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
