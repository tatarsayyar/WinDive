//! First connection: fixed provider destinations and a protected key edit.
use super::*;

const PROVIDERS: [(&str, &str, &str); 3] = [
    ("RouterAI", crate::settings::ROUTER, "https://routerai.ru/settings/keys"),
    ("OpenRouter", crate::settings::OPENROUTER, "https://openrouter.ai/keys"),
    ("DeepSeek", crate::settings::DEEPSEEK, "https://platform.deepseek.com/api_keys"),
];
thread_local! { static SELECTED: Cell<usize> = const { Cell::new(0) }; }
#[cfg(test)]
pub(super) fn select_for_test(index: usize) { SELECTED.set(index); }

pub(super) fn labels(hwnd: HWND) {
    set(child(hwnd, CONNECT_PROVIDER), &format!("{}  ▾", PROVIDERS[SELECTED.get()].0));
}

pub(super) fn choose(hwnd: HWND) {
    let Some(choice) = popup(hwnd, CONNECT_PROVIDER, |menu| unsafe {
        for (i, (name, _, _)) in PROVIDERS.iter().enumerate() {
            let flags = if i == SELECTED.get() { MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, flags, i + 1, PCWSTR(wide(name).as_ptr()));
        }
    }) else { return };
    let Some(index) = usize::try_from(choice - 1).ok().filter(|&i| i < PROVIDERS.len()) else { return };
    if index == SELECTED.get() { return; }
    if !text(child(hwnd, CONNECT_KEY)).is_empty() {
        let question = bi("Discard the unsaved key and change provider?", "Удалить несохранённый ключ и сменить сервис?");
        if unsafe { MessageBoxW(Some(hwnd), PCWSTR(wide(question).as_ptr()), w!("WinDive"), MB_YESNO | MB_ICONQUESTION) } != IDYES { return; }
    }
    set(child(hwnd, CONNECT_KEY), "");
    unsafe { SendMessageW(child(hwnd, CONNECT_KEY), EM_EMPTYUNDOBUFFER, None, None); }
    SELECTED.set(index);
    labels(hwnd);
    unsafe { let _ = InvalidateRect(Some(hwnd), None, false); }
}

pub(super) fn link(hwnd: HWND) {
    let target = wide(PROVIDERS[SELECTED.get()].2);
    let result = unsafe { windows::Win32::UI::Shell::ShellExecuteW(
        Some(hwnd), w!("open"), PCWSTR(target.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL,
    ) };
    if result.0 as isize <= 32 { status(hwnd, bi("Could not open the provider website.", "Не удалось открыть сайт сервиса."), true); }
}

pub(super) fn save(hwnd: HWND) {
    let key = text(child(hwnd, CONNECT_KEY));
    if key.trim().is_empty() {
        return status(hwnd, bi("Paste the API key from your provider.", "Вставьте ключ API из кабинета сервиса."), true);
    }
    let (_, endpoint, _) = PROVIDERS[SELECTED.get()];
    let mut cfg = super::super::settings::for_endpoint(endpoint);
    cfg.speech = text(child(hwnd, SPEECH));
    cfg.light = LIGHT_MODE.get();
    cfg.lang = i18n::preferred();
    cfg.ui_lang = i18n::interface();
    cfg.key = key.trim().to_owned();
    if let Err(error) = super::super::settings::save_from_ui(&cfg) {
        return status(hwnd, &scrub(&error, &cfg.key), true);
    }
    set(child(hwnd, CONNECT_KEY), "");
    unsafe { SendMessageW(child(hwnd, CONNECT_KEY), EM_EMPTYUNDOBUFFER, None, None); }
    modes::saved(hwnd);
    fill(hwnd, &load());
    page(hwnd, false);
    status(hwnd, if endpoint == crate::settings::DEEPSEEK
        || endpoint == crate::settings::OPENROUTER && cfg.model == "deepseek/deepseek-chat" {
        bi("Key saved. This model is text-only; choose a vision model for screen control.", "Ключ сохранён. Эта модель работает с текстом; для управления экраном выберите модель с изображениями.")
    } else { bi("Key saved. You can now use AI.", "Ключ сохранён. Теперь можно использовать ИИ.") }, false);
}

pub(super) fn detail() -> &'static str {
    match SELECTED.get() {
        0 => bi("Russian cards / SBP · DeepSeek + Decision 2", "Карты РФ / СБП · DeepSeek + Decision 2"),
        1 => bi("OpenRouter · many model providers", "OpenRouter · модели разных сервисов"),
        _ => bi("DeepSeek direct · text only, no vision", "DeepSeek напрямую · текст без изображений"),
    }
}
