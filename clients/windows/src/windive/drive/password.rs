//! Explicit, local password entry. No screen capture, clipboard, UIA value read or submit.
use super::*;
use windows::{
    Win32::{
        System::{Com::*, Variant::VARIANT},
        UI::Accessibility::*,
    },
    core::BSTR,
};

pub(super) enum Request<'a> {
    Focus,
    Fill(&'a str),
    Suggestions,
    Invalid,
}

pub(super) fn request(task: &str) -> Option<Request<'_>> {
    let text = task.trim();
    let lower = text.to_lowercase();
    let command = lower.trim_end_matches(['.', '!', '?']);
    for phrase in ["автозаполнение", "покажи автозаполнение", "autofill", "show autofill"] {
        if command == phrase {
            return Some(Request::Suggestions);
        }
        if command.strip_prefix(phrase).is_some_and(|tail| tail.starts_with([' ', ':', ','])) {
            return Some(Request::Invalid);
        }
    }
    if matches!(
        command,
        "поле пароля"
            | "выбери поле пароля"
            | "фокус на поле пароля"
            | "нажми на поле пароля"
            | "focus password"
            | "focus password field"
    ) {
        return Some(Request::Focus);
    }
    for prefix in [
        "введи пароль",
        "ввести пароль",
        "напечатай пароль",
        "enter password",
        "type password",
    ] {
        if let Some(rest) = lower.strip_prefix(prefix)
            && (rest.is_empty() || rest.starts_with([' ', ':']))
        {
            let value = text.get(prefix.len()..)?.trim_start_matches(':').trim_start();
            return Some(if value.is_empty() { Request::Focus } else { Request::Fill(value) });
        }
    }
    None
}

impl Drive {
    pub(super) fn password(&mut self, request: Request<'_>) -> Result<(), String> {
        const PICK: &str = "Выберите одно защищённое поле пароля в активном окне.";
        const FAIL: &str = "Проверьте поле пароля и повторите команду.";
        if matches!(request, Request::Invalid) {
            return Err("Скажите «покажи автозаполнение» без дополнительных слов.".into());
        }
        if let Request::Fill(value) = request
            && (value.len() > 1024 || value.chars().any(char::is_control)) {
            return Err(FAIL.into());
        }
        self.check(true)?;
        // SAFETY: all automation elements stay on this worker's COM apartment.
        // Providers can only receive the literal after the foreground and focus checks.
        unsafe {
            let h = GetForegroundWindow();
            let pid = crate::platform::win::probe::pid_of(h);
            if pid == 0 || pid == std::process::id() {
                return Err(PICK.into());
            }
            if matches!(request, Request::Suggestions) && !window::registry::is_browser(h.0 as isize) {
                return Err("Откройте форму входа в браузере и повторите команду.".into());
            }
            let api: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).map_err(|_| PICK)?;
            let root = api.ElementFromHandle(h).map_err(|_| PICK)?;
            let condition = api
                .CreatePropertyCondition(UIA_IsPasswordPropertyId, &VARIANT::from(true))
                .map_err(|_| PICK)?;
            let fields = root.FindAll(TreeScope_Descendants, &condition).map_err(|_| PICK)?;
            let mut candidates = Vec::new();
            let count = fields.Length().map_err(|_| PICK)?;
            if count > 32 { return Err(PICK.into()); }
            for i in 0..count {
                let field = fields.GetElement(i).map_err(|_| PICK)?;
                if field.CurrentIsOffscreen().map_or(true, |v| v.as_bool())
                    || !field.CurrentIsEnabled().is_ok_and(|v| v.as_bool())
                {
                    continue;
                }
                if field.CurrentHasKeyboardFocus().is_ok_and(|v| v.as_bool()) {
                    candidates.clear();
                    candidates.push(field);
                    break;
                }
                candidates.push(field);
            }
            if candidates.len() != 1 {
                return Err(PICK.into());
            }
            let field = &candidates[0];
            self.check(true)?;
            if h != GetForegroundWindow() || !field.CurrentIsPassword().is_ok_and(|v| v.as_bool()) {
                return Err(FAIL.into());
            }
            if !field.CurrentHasKeyboardFocus().is_ok_and(|v| v.as_bool()) {
                field.SetFocus().map_err(|_| FAIL)?;
            }
            for _ in 0..20 {
                self.check(true)?;
                if h != GetForegroundWindow() || self.physical != crate::platform::win::monitor::user_input_count() {
                    return Err(FAIL.into());
                }
                if let Ok(focused) = api.GetFocusedElement()
                    && api.CompareElements(field, &focused).is_ok_and(|v| v.as_bool())
                    && focused.CurrentIsPassword().is_ok_and(|v| v.as_bool())
                    && focused.CurrentHasKeyboardFocus().is_ok_and(|v| v.as_bool())
                {
                    if matches!(request, Request::Suggestions) {
                        // The browser owns the picker, account selection and sign-in.
                        // Never read suggestions or type a credential on this path.
                        self.check(true)?;
                        if h != GetForegroundWindow()
                            || self.physical != crate::platform::win::monitor::user_input_count()
                            || !focused.CurrentIsPassword().is_ok_and(|v| v.as_bool())
                            || !focused.CurrentHasKeyboardFocus().is_ok_and(|v| v.as_bool())
                        {
                            return Err(FAIL.into());
                        }
                        self.execute(&action("press", "down"), [0.; 4])?;
                        self.result = Some("Подсказки запрошены у браузера.".into());
                        return Ok(());
                    }
                    if let Request::Fill(value) = request {
                        let pattern: IUIAutomationValuePattern =
                            focused.GetCurrentPatternAs(UIA_ValuePatternId).map_err(|_| FAIL)?;
                        self.check(true)?;
                        if h != GetForegroundWindow()
                            || self.physical != crate::platform::win::monitor::user_input_count()
                            || !focused.CurrentHasKeyboardFocus().is_ok_and(|v| v.as_bool())
                        {
                            return Err(FAIL.into());
                        }
                        pattern.SetValue(&BSTR::from(value)).map_err(|_| FAIL)?;
                        self.sent_text = true;
                    }
                    self.result = Some(
                        if matches!(request, Request::Focus) {
                            "Поле пароля выбрано."
                        } else {
                            "Пароль введён локально."
                        }
                        .into(),
                    );
                    return Ok(());
                }
                thread::sleep(Duration::from_millis(10));
            }
        }
        Err(FAIL.into())
    }
}
