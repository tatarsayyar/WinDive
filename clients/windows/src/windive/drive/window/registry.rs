//! One snapshot per observation. Titles are display hints and never selectors.
use super::{Drive, Duration, Instant, apps, probe, thread};
use serde_json::{Value, json};
use windows::Win32::{
    Foundation::{LPARAM, WPARAM},
    UI::WindowsAndMessaging::*,
};

pub(in crate::drive) fn is_browser(hwnd: isize) -> bool {
    probe::image_path(probe::owner_of(probe::hwnd(hwnd)).0).is_some_and(|p| apps::is_browser_exe(&p))
}

pub(in crate::drive) fn explicit(task: &str) -> Option<(&'static str, &'static str)> {
    let task = task.trim().trim_end_matches(['.','!']).to_lowercase();
    let (verb, name) = task.split_once(' ')?;
    let action = match verb {
        "сверни" | "minimize" => "minimize_window",
        "восстанови" | "покажи" | "активируй" | "restore" | "focus" => "focus_window",
        "разверни" | "maximize" => "maximize_window",
        _ => return None,
    };
    let name = ["активное окно ", "текущее окно ", "окно браузера ", "окно ", "the active ", "the "]
        .iter().find_map(|p|name.strip_prefix(p)).unwrap_or(name).trim();
    apps::alias(name).map(|exe| (action, exe))
}

struct Window {
    hwnd: isize,
    pid: u32,
    birth: u64,
    exe: String,
    class: String,
    title: String,
    iconic: bool,
    foreground: bool,
}

impl Window {
    fn still_bound(&self) -> bool {
        let h = probe::hwnd(self.hwnd);
        probe::owner_of(h).0 == self.pid
            && probe::start_time(self.pid) == Some(self.birth)
            && probe::class_name(h) == self.class
            && unsafe { IsWindowVisible(h).as_bool() }
    }
    fn matches(&self, value: &str) -> bool {
        if let Ok(handle) = value.parse::<isize>() {
            return handle == self.hwnd;
        }
        self.exe.eq_ignore_ascii_case(value)
            || apps::alias(value).is_some_and(|name| Some(name) == apps::alias(&self.exe))
    }
}

pub(in crate::drive) struct WindowRegistry(Vec<Window>);

impl WindowRegistry {
    pub(in crate::drive) fn read() -> Self {
        let front = unsafe { GetForegroundWindow() };
        let mut windows = Vec::new();
        for w in probe::raw_windows() {
            if !w.visible || w.cloaked || w.tool || w.pid == std::process::id() || (!w.iconic && !w.on_screen()) {
                continue;
            }
            let h = probe::hwnd(w.hwnd);
            if unsafe { h == GetShellWindow() || h == GetDesktopWindow() } {
                continue;
            }
            let pid = probe::owner_of(h).0;
            let Some(path) = probe::image_path(pid) else { continue };
            let Some(birth) = probe::start_time(pid) else { continue };
            let Some(exe) = path.rsplit('\\').next() else { continue };
            if exe.eq_ignore_ascii_case("windive.exe")
                || exe.eq_ignore_ascii_case("explorer.exe")
                    && !matches!(w.class.as_str(), "CabinetWClass" | "ExploreWClass")
            {
                continue;
            }
            let mut buf = [0u16; 512];
            // SAFETY: only top-level captions of other processes, never control values.
            let n = unsafe { GetWindowTextW(h, &mut buf) };
            let title = String::from_utf16_lossy(&buf[..n.max(0) as usize]);
            windows.push(Window {
                hwnd: w.hwnd,
                pid,
                birth,
                exe: exe.to_owned(),
                class: w.class,
                title,
                iconic: w.iconic,
                foreground: h == front,
            });
        }
        windows.sort_by_key(|w| !w.foreground);
        Self(windows)
    }

    // Numeric handles are opaque OS identifiers only in a typed window action.
    pub(in crate::drive) fn window_id(&self, kind: &str, value: &str) -> bool {
        matches!(kind, "focus_window" | "minimize_window" | "maximize_window" | "restore_window" | "close_window")
            && value.parse::<isize>().is_ok_and(|id| id > 0 && self.0.iter().any(|w| w.hwnd == id))
    }

    pub(in crate::drive) fn context(&self, key: &str) -> Value {
        let public = |s: &str| -> String {
            if (!key.is_empty() && s.contains(key)) || crate::drive::private_text(s) {
                return "[private]".into();
            }
            s.chars().filter(|c| !c.is_control()).take(100).collect()
        };
        Value::Array(
            self.0
                .iter()
                .map(|w| {
                    // Private chat captions must never leave the workstation.
                    let caption = match apps::alias(&w.exe) {
                        Some("codex.exe") => "Codex",
                        Some("chatgpt.exe") => "ChatGPT",
                        Some("antigravity.exe") => "Antigravity",
                        _ => w.title.as_str(),
                    };
                    json!({
                        "hwnd":w.hwnd,"pid":w.pid,"exe_name": public(&w.exe),"window_class": public(&w.class),
                        "title":public(caption),"is_iconic":w.iconic,"is_foreground":w.foreground
                    })
                })
                .collect(),
        )
    }

    // A model may choose the handle, but cannot substitute a different
    // executable for the one explicitly identified in a single-app request.
    fn named(&self, action:&str, value:&str, request:&str)->Result<&Window,String> {
        let w=self.find_for(action,value,request)?;
        let single_app_cmd = !request.contains(',') && request.split_whitespace().count() <= 5;
        let names=request.split(|ch:char| !ch.is_alphanumeric() && !matches!(ch,'.'|'-'|'_'))
            .filter_map(|s| apps::alias(s.trim_matches('.'))).collect::<std::collections::BTreeSet<_>>();
        if single_app_cmd && names.len()==1 && !names.iter().any(|name|w.matches(name)) {
            return Err("Выбранное окно принадлежит другой программе.".into());
        }
        Ok(w)
    }

    #[cfg(test)]
    fn find(&self, action:&str, value: &str) -> Result<&Window, String> {
        self.find_for(action, value, "")
    }

    fn find_for(&self, action:&str, value: &str, request: &str) -> Result<&Window, String> {
        let matched: Vec<&Window> = self.0.iter().filter(|w| w.matches(value.trim())).collect();
        let Some(&first) = matched.first() else {
            return Err("Нет такого окна. Обновите список окон.".into());
        };
        if matched.len() == 1 {
            return Ok(first);
        }
        // Disambiguate multiple windows of the same executable using explicit title words in the request.
        if !request.is_empty() {
            let req_words: Vec<String> = request
                .split(|c: char| !c.is_alphanumeric())
                .map(|w| w.to_lowercase())
                .filter(|w| w.chars().count() >= 4 && apps::alias(w).is_none())
                .collect();
            if !req_words.is_empty() {
                let scored: Vec<(&Window, usize)> = matched
                    .iter()
                    .map(|&w| {
                        let t = w.title.to_lowercase();
                        let hits = req_words.iter().filter(|rw| t.contains(rw.as_str())).count();
                        (w, hits)
                    })
                    .collect();
                let best = scored.iter().map(|&(_, h)| h).max().unwrap_or(0);
                if best > 0 {
                    let top: Vec<&Window> = scored.into_iter().filter(|&(_, h)| h == best).map(|(w, _)| w).collect();
                    if top.len() == 1 {
                        return Ok(top[0]);
                    }
                }
            }
        }
        if matches!(action, "minimize_window" | "maximize_window" | "restore_window") {
            let fg: Vec<&Window> = matched.iter().copied().filter(|w| w.foreground).collect();
            if fg.len() == 1 {
                return Ok(fg[0]);
            }
        }
        if action == "focus_window" {
            let bg: Vec<&Window> = matched.iter().copied().filter(|w| !w.foreground).collect();
            if bg.len() == 1 {
                return Ok(bg[0]);
            }
        }
        let preferred = |w:&Window| match action {
            "minimize_window" | "maximize_window" => w.foreground,
            "focus_window" | "restore_window" => w.iconic,
            _ => false,
        };
        let front_pid = self.0.iter().find(|window| window.foreground && window.matches(value))
            .map(|window| window.pid);
        let mut preferred = matched.into_iter()
            .filter(|window| preferred(window)
                && (!matches!(action, "focus_window" | "restore_window") || front_pid.is_none_or(|pid| pid == window.pid)));
        match (preferred.next(), preferred.next()) {
            (Some(window), None) => Ok(window),
            _ => Err("Несколько окон этого приложения. Уточните окно.".into()),
        }
    }
}

impl Drive {
    pub(in crate::drive) fn window_tool(
        &mut self,
        registry: &WindowRegistry,
        action: &str,
        value: &str,
        task: &str,
    ) -> Result<(), String> {
        self.check(true)?;
        if action == "list_windows" {
            return Ok(());
        }
        let w = registry.named(action,value,task)?;
        let h = probe::hwnd(w.hwnd);
        if !w.still_bound() {
            return Err("Выбранное окно изменилось.".into());
        }
        crate::diagnostic::effect(crate::diagnostic::Effect::WindowPending);
        // SAFETY: we use the handle from our own process-verified snapshot, not an
        // arbitrary number supplied by the model. Never close dialogs or processes.
        unsafe {
            match action {
                "focus_window" => crate::platform::win::input::activate_window(h),
                "minimize_window" => {
                    let _ = ShowWindowAsync(h, SW_MINIMIZE);
                }
                "maximize_window" => {
                    let _ = ShowWindowAsync(h, SW_MAXIMIZE);
                }
                "restore_window" => {
                    let _ = ShowWindowAsync(h, SW_SHOWNORMAL);
                    crate::platform::win::input::activate_window(h);
                }
                "close_window" if w.class != "#32770" => PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0))
                    .map_err(|_| "Окно не приняло запрос на закрытие.")?,
                _ => return Err("Недопустимое действие с окном.".into()),
            }
        }
        let start = Instant::now();
        let until = start + Duration::from_millis(950);
        let mut retried = false;
        loop {
            self.check(true)?;
            let bound = w.still_bound();
            let done = unsafe {
                match action {
                    "focus_window" => bound && GetForegroundWindow() == h && !IsIconic(h).as_bool(),
                    "minimize_window" => bound && IsIconic(h).as_bool(),
                    "maximize_window" => bound && IsZoomed(h).as_bool(),
                    "restore_window" => bound && !IsIconic(h).as_bool() && !IsZoomed(h).as_bool() && GetForegroundWindow() == h,
                    "close_window" => !IsWindow(Some(h)).as_bool() || !IsWindowVisible(h).as_bool(),
                    _ => false,
                }
            };
            if done {
                self.check(true)?;
                crate::diagnostic::effect(crate::diagnostic::Effect::WindowVerified);
                return Ok(());
            }
            if !retried && bound && start.elapsed() >= Duration::from_millis(180)
                && matches!(action, "focus_window" | "restore_window") {
                retried = true;
                if action == "restore_window" {
                    unsafe { let _ = ShowWindowAsync(h, SW_SHOWNORMAL); }
                }
                crate::platform::win::input::activate_window(h);
            }
            if !bound || Instant::now() >= until {
                return Err("Изменение окна не подтверждено. Проверьте состояние.".into());
            }
            thread::sleep(Duration::from_millis(12));
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn win(hwnd: isize, exe: &str) -> Window {
        Window {
            hwnd,
            pid: 1,
            birth: 1,
            exe: exe.to_owned(),
            class: "Chrome_WidgetWin_1".into(),
            title: "Codex.exe".into(),
            iconic: false,
            foreground: false,
        }
    }
    #[test]
    fn title_and_class_are_not_identifiers() {
        let registry = WindowRegistry(vec![win(1, "ChatGPT.exe"), win(2, "Antigravity.exe")]);
        assert!(registry.find("","кодекс").is_err());
        assert!(registry.named("","2","сверни кодекс").is_err());
        assert!(registry.named("","1","покажи Codex.exe").is_err());
        assert_eq!(registry.named("","2","переключись на антигравити").unwrap().hwnd,2);
        assert!(registry.find("","Codex.exe").is_err());
        assert_eq!(registry.find("","чат гпт").unwrap().hwnd, 1);
        assert_eq!(registry.find("","антигравити").unwrap().hwnd, 2);
        assert!(registry.find("","Chrome_WidgetWin_1").is_err());
        assert!(registry.find("","3").is_err());
        assert_eq!(registry.context("")[0]["title"], "ChatGPT");
        assert_eq!(registry.context("")[1]["title"], "Antigravity");
        let other = WindowRegistry(vec![win(3, "Notepad.exe"), win(4, "Codex.exe")]);
        assert_eq!(other.context("Codex.exe")[0]["title"], "[private]");
        assert_eq!(other.context("")[1]["title"], "Codex");
    }
    #[test]
    fn numeric_handles_are_scoped_to_window_actions() {
        let registry = WindowRegistry(vec![win(123456789, "explorer.exe")]);
        assert!(crate::drive::private_text("123456789"));
        assert!(registry.window_id("restore_window", "123456789"));
        assert!(!registry.window_id("type", "123456789"));
        assert!(!registry.window_id("minimize_window", "123456780"));
    }

    #[test]
    fn ambiguous_target_needs_a_handle() {
        let registry = WindowRegistry(vec![win(1, "CodeX.exe"), win(2, "Codex.exe")]);
        assert!(registry.find("","кодекс").is_err());
        assert_eq!(registry.named("","2","сверни кодекс").unwrap().hwnd,2);
        assert!(registry.named("","1","переключись на антигравити").is_err());
        assert_eq!(registry.find("","2").unwrap().hwnd, 2);
    }
}
