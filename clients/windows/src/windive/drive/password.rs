//! Explicit, local password entry. No screen capture, clipboard, UIA value read or submit.
use super::*;
use windows::{
    Win32::{
        System::{Com::*, Variant::VARIANT},
        UI::Accessibility::*,
    },
    core::BSTR,
};

pub(super) fn request(task: &str) -> Option<&str> {
    let text = task.trim();
    let lower = text.to_lowercase();
    if matches!(
        lower.trim_end_matches(['.', '!', '?']),
        "поле пароля"
            | "выбери поле пароля"
            | "фокус на поле пароля"
            | "нажми на поле пароля"
            | "focus password"
            | "focus password field"
    ) {
        return Some("");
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
            return Some(text.get(prefix.len()..)?.trim_start_matches(':').trim_start());
        }
    }
    None
}

impl Drive {
    pub(super) fn password(&mut self, value: &str) -> Result<(), String> {
        const PICK: &str = "Выберите одно защищённое поле пароля в активном окне.";
        const FAIL: &str = "Поле пароля не подтвердило фокус. Введите пароль вручную.";
        if value.len() > 1024 || value.chars().any(char::is_control) {
            return Err(FAIL.into());
        }
        self.check(true)?;
        // SAFETY: all automation elements stay on this worker's COM apartment.
        // Providers can only receive the literal after the foreground and focus checks.
        unsafe {
            let h = GetForegroundWindow();
            let pid = freefall_windows::win::probe::pid_of(h);
            if pid == 0 || pid == std::process::id() {
                return Err(PICK.into());
            }
            let api: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).map_err(|_| PICK)?;
            let root = api.ElementFromHandle(h).map_err(|_| PICK)?;
            let condition = api
                .CreatePropertyCondition(UIA_IsPasswordPropertyId, &VARIANT::from(true))
                .map_err(|_| PICK)?;
            let fields = root.FindAll(TreeScope_Descendants, &condition).map_err(|_| PICK)?;
            let mut candidates = Vec::new();
            for i in 0..fields.Length().map_err(|_| PICK)?.min(32) {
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
            field.SetFocus().map_err(|_| FAIL)?;
            for _ in 0..20 {
                self.check(true)?;
                if h != GetForegroundWindow() || self.physical != freefall_windows::win::monitor::user_input_count() {
                    return Err(FAIL.into());
                }
                if let Ok(focused) = api.GetFocusedElement()
                    && api.CompareElements(field, &focused).is_ok_and(|v| v.as_bool())
                    && focused.CurrentIsPassword().is_ok_and(|v| v.as_bool())
                    && focused.CurrentHasKeyboardFocus().is_ok_and(|v| v.as_bool())
                {
                    if !value.is_empty() {
                        let pattern: IUIAutomationValuePattern =
                            focused.GetCurrentPatternAs(UIA_ValuePatternId).map_err(|_| FAIL)?;
                        self.check(true)?;
                        if h != GetForegroundWindow()
                            || self.physical != freefall_windows::win::monitor::user_input_count()
                            || !focused.CurrentHasKeyboardFocus().is_ok_and(|v| v.as_bool())
                        {
                            return Err(FAIL.into());
                        }
                        pattern.SetValue(&BSTR::from(value)).map_err(|_| FAIL)?;
                        self.sent_text = true;
                    }
                    self.result = Some(
                        if value.is_empty() {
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
