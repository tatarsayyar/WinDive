//! A single native tooltip window. Resolve descriptions at hover time.
use super::*;
use windows::{Win32::UI::Controls::*, core::PWSTR};
thread_local! {
    static BUFFER:RefCell<Vec<u16>>=const{RefCell::new(Vec::new())};
    static TIP:Cell<Option<HWND>>=const{Cell::new(None)};
}

pub fn enabled(active: bool) {
    if let Some(tip) = TIP.get() {
        unsafe {
            if !active { SendMessageW(tip, TTM_POP, None, None); }
            SendMessageW(tip, TTM_ACTIVATE, Some(WPARAM(active as usize)), None);
        }
    }
}

fn description(id: i32) -> String {
    if crate::STORE && matches!(id, HOME_MODE | UPDATE | INSTALL) {
        return bi("Open updates in Microsoft Store.", "Открыть обновления в Microsoft Store.").into();
    }
    if (FIRST..=LAST).contains(&id) {
        return catalog::row(id).unwrap_or_default();
    }
    if id == tour::START {
        return bi(
            "Short interactive tour; Russian audio is optional.",
            "Короткий интерактивный урок; озвучка по желанию.",
        )
        .into();
    }
    if id == CONNECT_PROVIDER {
        return bi("Choose a service for your API key.", "Выберите сервис для ключа API.").into();
    }
    if id == CONNECT_LINK {
        return bi("Open the selected service website.", "Открыть сайт выбранного сервиса.").into();
    }
    if id == CONNECT_KEY {
        return bi(
            "Paste your API key; Windows protects it in your profile.",
            "Вставьте ключ API; Windows защитит его в вашем профиле.",
        )
        .into();
    }
    if id == CONNECT_SAVE {
        return bi("Save the key and connect this provider.", "Сохранить ключ и подключить сервис.").into();
    }
    if id == RESET_MEMORY {
        return bi(
            "Delete saved memory after confirmation.",
            "Удалить сохранённую память после подтверждения.",
        )
        .into();
    }
    if id == DIAGNOSTICS {
        return bi("Open the local diagnostics folder.", "Открыть папку локальной диагностики.").into();
    }
    if matches!(id, GUIDE_BTN | CONNECT_GUIDE) {
        return bi("WinDive 4.0 · Open the guide (F1)", "WinDive 4.0 · открыть инструкцию (F1)").into();
    }
    let lang = i18n::hints();
    if matches!(id, HOME_DOWNLOAD | DOWNLOAD | VOICE) && MODE.get() != Mode::Download {
        return setup::model_status(id).into();
    }
    if matches!(id, GO_TAB | GOOGLE_TAB | OPENAI_TAB | ROUTER_TAB | ROUTES | PREF_MODE | OFFLINE_TOGGLE | HOME_MODE) {
        return match id {

            PREF_MODE => return hotkey::hint(),
            OFFLINE_TOGGLE => bi("Allow AI for complex commands or stay offline.","Включить ИИ для сложных команд или работать без интернета."),
            HOME_MODE => bi("Check for WinDive updates.","Проверить обновления WinDive."),
            _ => bi("Edit the API key for this service.","Выбрать сервис и настроить ключ API."),
        }.into();
    }
    if lang != Lang::Ru {
        let key = match id {
            SETUP_BTN if SETUP.get() => Key::Back,
            SETUP_BTN => Key::Setup,
            THEME_BTN => Key::Theme,
            TAB if PREFS.get() => Key::Back,
            TAB => Key::Prefs,
            HOME_DOWNLOAD | DOWNLOAD | VOICE if MODE.get() == Mode::Download => Key::Cancel,
            HOME_DOWNLOAD | DOWNLOAD | DICTATE => Key::Speech,
            VOICE => Key::Voice,
            LIVE if MODE.get() != Mode::Idle => Key::StopTip,
            LIVE if CLOUD.get() => Key::AiTip,
            LIVE => Key::Mic,
            RUN => Key::AiTip,
            CONVERSE => Key::Share,
            TASK => Key::Task,
            KEY => Key::KeyTip,


            CHOOSE => Key::Choose,
            ENDPOINT => Key::Address,
            SEARCH => Key::Model,
            MODELS => Key::Find,
            MODEL => Key::Vision,
            PREVIOUS => Key::Back,
            NEXT => Key::Next,
            SPEECH | SPEECH_FOLDER | VOICE_FOLDER | SPEECH_DIR => Key::Folder,
            PROBE => Key::Test,
            UPDATE => Key::Update,
            SAVE => Key::Save,
            INSTALL => Key::Install,
            OPEN_HOME => Key::Back,
            TRAY_SETTINGS => Key::Tray,
            QUIT => Key::Exit,
            LANGUAGE => Key::Language,
            _ => return String::new(),
        };
        return i18n::tr(lang, key).into();
    }
    let message = match id {
        LANGUAGE => "Язык интерфейса, подсказок и ответов. Для речи на других языках выберите Live WS.",
        CONVERSE => i18n::hint(Key::Share),

        SETUP_BTN if SETUP.get() => "Вернуться к командам или настройкам.",
        SETUP_BTN => "Установка в Program Files, модели речи, значок у часов и выход.",
        THEME_BTN => "Сменить светлую или тёмную тему. Выбор останется на этом компьютере.",
        TAB if catalog::open() => "Вернуться к настройкам без изменения модели.",
        TAB if PREFS.get() => "Закрыть настройки. Несохранённые изменения будут отменены.",
        TAB => "Для профи: подключения ИИ, модели, клавиши, разговор и память.",
        HOME_DOWNLOAD | DOWNLOAD | VOICE if MODE.get() == Mode::Download => {
            "Отменить загрузку. Установленные модели останутся на месте."
        }
        HOME_DOWNLOAD | DOWNLOAD => {
            "GigaAM v4 преобразует речь в текст на этом компьютере. Загрузка около 486 МБ. Повторное нажатие проверяет файлы и обновляет совместимую версию."
        }
        VOICE => {
            "GigaEdge TTS произносит ответы без интернета. Модели около 201 МБ. После установки скажите «Компьютер, включи озвучку»."
        }
        LIVE if MODE.get() != Mode::Idle => {
            "Завершить текущую операцию. Чтобы выключить микрофон, скажите «Компьютер, остановись»."
        }
        LIVE => {
            "Начать голосовое управление. Простые команды выполняются локально; сложные задачи могут отправить команду и экран подключённому ИИ."
        }
        DICTATE => {
            "Нажмите «Диктовать текст», выберите поле и говорите после готовности. Русская речь распознаётся локально через GigaAM."
        }
        TASK => "Введите команду без микрофона, например «Покажи номера». Для запуска нажмите Enter.",
        RUN => {
            "Выполнить введённую команду в предыдущем окне. Для сложных задач возможна отправка снимка выбранному сервису."
        }
        CHOOSE => "Выберите провайдера или свой сервер. Ключ привязан к адресу и не переносится на другой сервер.",
        ENDPOINT => {
            "Укажите базовый URL OpenAI-совместимого API из документации сервера, например https://example.org/v1. Не добавляйте /chat/completions."
        }
        KEY => {
            "Ключ из кабинета провайдера. Хранится в защищённом профиле Windows. Для локального сервера можно оставить пустым."
        }

        MODELS => {
            "Запросить список моделей по адресу API с указанным ключом. Запрос не содержит снимков экрана и текста команды."
        }
        MODEL => "Выберите модель с поддержкой изображений из списка или введите точный ID из документации провайдера.",
        SEARCH => "Введите часть имени модели или издателя. Несколько слов можно разделить пробелами.",
        PREVIOUS => "Предыдущие модели.",
        NEXT => "Следующие модели.",
        SPEECH => "Папка локальной модели распознавания. Ключи API и модели хранятся отдельно от программы.",
        SPEECH_FOLDER => {
            "Открыть папку GigaAM v4 (Сбер). Она одна для распознавания голосовых команд и диктовки. Сменить её можно в разделе «Установка и значок»."
        }
        VOICE_FOLDER => {
            "Открыть папку GigaEdge TTS (Сбер). Сюда можно положить готовый пакет для озвучки действий. Затем проверьте файлы на главном экране."
        }
        SPEECH_DIR => "Выбрать папку уже загруженного пакета GigaAM v4.",
        PROBE => {
            "Отправить выбранной модели тестовую картинку с четырьмя цифрами. Рабочий стол не снимается. Провайдер может учитывать запрос в тарифе."
        }
        UPDATE if super::super::update::auto_enabled() => {
            "Автообновление включено. WinDive проверяет подписанные выпуски в фоне. Нажмите для проверки сейчас. Правой кнопкой откройте параметры."
        }
        UPDATE => "Автообновление выключено. Нажмите для проверки сейчас. Правой кнопкой откройте параметры.",
        SAVE => "Сохранить выбранную модель, источник подключения и папку речи в профиле Windows.",
        INSTALL => {
            "Установить WinDive в Program Files. Windows запросит права администратора. Настройки и модели останутся в вашем профиле."
        }
        OPEN_HOME => "Вернуться к работе. Можно пользоваться переносной копией без установки.",
        TRAY_SETTINGS => "Открыть настройки панели задач Windows. Значок W может быть под стрелкой рядом с часами.",
        QUIT => "Полностью закрыть WinDive и освободить микрофон. Сочетание клавиш Ctrl + Q.",
        _ => return String::new(),
    };
    message.into()
}
pub fn attach(hwnd: HWND) {
    unsafe {
        InitCommonControls();
        let Ok(tip) = CreateWindowExW(
            WS_EX_TOPMOST | WS_EX_NOACTIVATE,
            TOOLTIPS_CLASSW,
            PCWSTR::null(),
            WS_POPUP | WINDOW_STYLE(TTS_ALWAYSTIP | TTS_NOPREFIX),
            0,
            0,
            0,
            0,
            Some(hwnd),
            None,
            None,
            None,
        ) else {
            return;
        };
        TIP.set(Some(tip));
        SendMessageW(tip, TTM_SETMAXTIPWIDTH, None, Some(LPARAM(px(350) as isize)));
        SendMessageW(
            tip,
            TTM_SETDELAYTIME,
            Some(WPARAM(TTDT_INITIAL as usize)),
            Some(LPARAM(340)),
        );
        SendMessageW(
            tip,
            TTM_SETDELAYTIME,
            Some(WPARAM(TTDT_AUTOPOP as usize)),
            Some(LPARAM(15000)),
        );
        for &(id, _, _) in CONTROLS {
            let info = TTTOOLINFOW {
                cbSize: size_of::<TTTOOLINFOW>() as u32,
                hwnd,
                uId: child(hwnd, id).0 as usize,
                uFlags: TTF_SUBCLASS | TTF_IDISHWND | TTF_TRANSPARENT,
                lpszText: PWSTR((-1isize) as *mut u16),
                ..Default::default()
            };
            SendMessageW(tip, TTM_ADDTOOLW, None, Some(LPARAM((&raw const info) as isize)));
        }
    }
}
pub fn notify(lp: LPARAM) {
    // WM_NOTIFY belongs to our own UI thread. The buffer must outlive the callback.
    unsafe {
        let Some(header) = (lp.0 as *const NMHDR).as_ref() else {
            return;
        };
        if header.code != TTN_GETDISPINFOW {
            return;
        }
        let id = GetDlgCtrlID(HWND(header.idFrom as *mut _));
        let tip = &mut *(lp.0 as *mut NMTTDISPINFOW);
        BUFFER.with_borrow_mut(|buf| {
            *buf = wide(&description(id));
            tip.lpszText = PWSTR(buf.as_mut_ptr());
        });
    }
}
