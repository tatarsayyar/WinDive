//! A single native tooltip window. Resolve descriptions at hover time.
use super::*;
use windows::{Win32::UI::Controls::*, core::PWSTR};
thread_local! {static BUFFER:RefCell<Vec<u16>>=const{RefCell::new(Vec::new())};}

fn description(id: i32) -> String {
    if (FIRST..=LAST).contains(&id) {
        return catalog::row(id).unwrap_or_default();
    }
    let lang = i18n::hints();
    if let Some((en,ru))=match id {
        HOME_MODE|PREF_MODE=>Some(("Choose a mode and check provider response times.","Выберите режим и проверьте задержку подключённых сервисов.")),
        FAST=>Some(("Go Fast, Terra and RouterAI use your saved keys. Tasks may reach more than one service.","Go Fast, Terra и RouterAI используют ваши ключи. Задачу могут получить несколько сервисов.")),
        ACCURATE=>Some(("Use GPT-6.1 Terra via OpenAI for planning.","Планирует GPT-6.1 Terra напрямую через OpenAI.")),
        RU_FAST=>Some(("Use DeepSeek Flash via RouterAI for planning.","Планирует DeepSeek Flash через RouterAI.")),
        LOCAL=>Some(("Local commands and dictation. No screen or speech upload.","Локальные команды и диктовка без передачи экрана или речи.")),
        CUSTOM=>Some(("Use the provider saved in Settings.","Использовать провайдера, сохранённого в настройках.")),
        CONFIGURE=>Some(("Manage API keys and voice models.","Настроить ключи API и голосовые модели.")),
        _=>None,
    } { return (if lang==Lang::Ru {ru}else{en}).into(); }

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
            RUN | PLAN | OPEN_CODE => Key::AiTip,
            CONVERSE => Key::Share,
            TASK => Key::Task,
            API | KEY => Key::KeyTip,
            ROUTES => Key::Routes,
            LOGIN => Key::Login,
            CHOOSE => Key::Choose,
            ENDPOINT => Key::Address,
            SEARCH => Key::Model,
            OC_MODELS | MODELS => Key::Find,
            MODEL | OC_MODEL => Key::Vision,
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
        ROUTES => "Выберите модели проверки, исполнения и живого разговора.",
        SETUP_BTN if SETUP.get() => "Вернуться к командам или настройкам.",
        SETUP_BTN => "Установка в Program Files, модели речи, значок у часов и выход.",
        THEME_BTN => "Сменить светлую или тёмную тему. Выбор останется на этом компьютере.",
        TAB if catalog::open() => "Вернуться к настройкам без изменения модели.",
        TAB if PREFS.get() => "Закрыть настройки. Несохранённые изменения будут отменены.",
        TAB => "Выбрать сервис для сложных команд, проверить модель или обновить WinDive.",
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
            "Быстрые команды выполняются локально. Если ИИ подключён, для сложных задач он получает команду, контекст сеанса и снимок экрана."
        }
        DICTATE => {
            "Когда окно скроется, щёлкните в поле ввода и говорите. WinDive сам напечатает ваши слова. Чтобы закончить, скажите «Компьютер, остановись». Интернет не нужен."
        }
        TASK => "Введите команду без микрофона, например «Покажи номера». Для запуска нажмите Enter.",
        RUN => {
            "Выполнить введённую команду в предыдущем окне. Для сложных задач возможна отправка снимка выбранному сервису."
        }
        API => "Подключить совместимый с OpenAI API. Оплата и ключ у вашего провайдера, отдельно от ChatGPT.",
        PLAN => {
            "WinDive запускает Codex CLI в фоновом режиме через ваш вход в ChatGPT. Для сложной команды может передаваться снимок экрана."
        }
        OPEN_CODE => {
            "Запускает установленный OpenCode в фоне. Используется подключение из OpenCode, без ключа из вкладки «Ключ API»."
        }
        OC_MODEL => {
            "Укажите название из opencode models в формате провайдер/модель. Выберите вариант, который понимает изображения."
        }
        LOGIN => "Проверить вход в Codex CLI. Если вы уже вошли через ChatGPT, повторный вход не понадобится.",
        CHOOSE => "Выберите провайдера или свой сервер. Ключ привязан к адресу и не переносится на другой сервер.",
        ENDPOINT => {
            "Укажите базовый URL OpenAI-совместимого API из документации сервера, например https://example.org/v1. Не добавляйте /chat/completions."
        }
        KEY => {
            "Ключ из кабинета провайдера. Хранится в защищённом профиле Windows. Для локального сервера можно оставить пустым."
        }
        OC_MODELS => "Показать модели, доступные в OpenCode. Ключи из WinDive не используются.",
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
        SPEECH_DIR => "Выбрать папку уже загруженного пакета GigaAM v4 или совместимого Vosk.",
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
