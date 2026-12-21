//! Focus one writable editor, never click coordinates or inspect its value.
use super::*;
use windows::Win32::{System::Variant::VARIANT, UI::Accessibility::*};

fn safe_editor(el: &IUIAutomationElement, pid: u32, chat: bool) -> bool {
    let check = || unsafe {
        let kind = el.CurrentControlType().ok()?;
        if el.CurrentProcessId().ok()? as u32 != pid
            || el.CurrentIsPassword().ok()?.as_bool()
            || el.CurrentIsOffscreen().ok()?.as_bool()
            || !el.CurrentIsEnabled().ok()?.as_bool()
            || !el.CurrentIsKeyboardFocusable().ok()?.as_bool()
            || (kind != UIA_EditControlTypeId && kind != UIA_DocumentControlTypeId)
        {
            return None;
        }
        let class = el.CurrentClassName().ok()?.to_string().to_ascii_lowercase();
        let id = el.CurrentAutomationId().ok()?.to_string().to_ascii_lowercase();
        if chat
            && !class.contains("prosemirror")
            && !matches!(id.as_str(), "prompt-textarea" | "composer" | "chat-input")
        {
            return None;
        }
        if ["terminal", "xterm", "password", "search", "omnibox", "urlbar"]
            .iter()
            .any(|bad| class.contains(bad) || id.contains(bad))
        {
            return None;
        }
        let name = el.CurrentName().ok()?.to_string();
        if is_address_label(&name)
            || crate::drive::private_text(&name)
            || crate::drive::session::denied(&name, "")
            || ["search", "find", "поиск", "найти"]
                .iter()
                .any(|k| name.to_lowercase().starts_with(k))
        {
            return None;
        }
        let writable = match el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId) {
            Ok(p) => !p.CurrentIsReadOnly().ok()?.as_bool(),
            Err(_) => witness::writable_selection(el),
        };
        writable.then_some(())
    };
    check().is_some()
}

pub(crate) fn draft_field(owner: isize, valid: impl Fn() -> bool) -> Option<impl Fn(Option<&str>) -> bool> {
    let h = probe::hwnd(owner);
    let pid = probe::pid_of(h);
    if pid == 0 || pid == std::process::id() || !valid() {
        return None;
    }
    let birth = probe::start_time(pid)?;
    let path = probe::image_path(pid)?;
    let exe = path.rsplit('\\').next()?.to_ascii_lowercase();
    if matches!(
        exe.as_str(),
        "windowsterminal.exe" | "cmd.exe" | "powershell.exe" | "pwsh.exe" | "conhost.exe"
    ) {
        return None;
    }
    let chat = matches!(exe.as_str(), "codex.exe" | "chatgpt.exe");
    let field = if exe == "notepad.exe"
        && let Some(edit) = native_edit(pid).ok()?
    {
        Field::Native(edit)
    } else {
        let api = focus_api()?;
        // SAFETY: private COM objects on the owning thread. Confirm focus by
        // element identity after SetFocus, and again for every bounded packet.
        let chosen = if let Some(e) = Field::focused(&api, pid, true).filter(|e| safe_editor(e, pid, chat)) {
            e
        } else {
            unsafe {
                let root = api.ElementFromHandle(h).ok()?;
                let cond = api
                    .CreatePropertyCondition(UIA_ControlTypePropertyId, &VARIANT::from(UIA_EditControlTypeId.0))
                    .ok()?;
                let list = root.FindAll(TreeScope_Descendants, &cond).ok()?;
                let count = list.Length().ok()?;
                if !(1..=32).contains(&count) {
                    return None;
                }
                let mut selected = None;
                for i in 0..count {
                    let el = list.GetElement(i).ok()?;
                    if safe_editor(&el, pid, chat) && selected.replace(el).is_some() {
                        return None;
                    }
                }
                let el = selected?;
                if !valid() || probe::pid_of(h) != pid || probe::start_time(pid) != Some(birth) {
                    return None;
                }
                el.SetFocus().ok()?;
                el
            }
        };
        Field::Automation(api, chosen, true)
    };
    let current = move |expected: Option<&str>| {
        crate::scene::window() == owner
            && probe::pid_of(h) == pid
            && probe::start_time(pid) == Some(birth)
            && field.current(pid)
            && expected.is_none_or(|s| field.equals(s))
    };
    let start = Instant::now();
    while valid() && start.elapsed() < Duration::from_millis(400) {
        if current(None) {
            return Some(current);
        }
        std::thread::sleep(Duration::from_millis(15));
    }
    None
}
