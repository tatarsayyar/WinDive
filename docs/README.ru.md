[English](../README.md)　/　**Русский**　·　[Сайт WinDive](https://windive.sayyar.space/ru/)　·　[Инструкция](../clients/windows/PORTABLE.ru.md)　·　[Что нового](https://github.com/tatarsayyar/WinDive/releases/latest)

[![WinDive 5.2 для Windows — управляйте приложениями голосом](github/ru-banner.png)](https://windive.sayyar.space/ru/)

<a href="https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive.exe"><img src="github/ru-download.png" width="277" alt="Скачать WinDive.exe для Windows x64"></a> <a href="https://windive.sayyar.space/ru/#guide"><img src="github/ru-guide.png" width="209" alt="Как работает WinDive — интерактивная инструкция"></a>

# WinDive — голосовое управление Windows и офлайн-диктовка

Управляйте любыми окнами Windows, вкладками браузера, таблицами, редакторами кода и холстами голосом или текстом — **без прикладного хардкода под конкретные программы**. Переносите данные между окнами (`Excel → PowerPoint`, `Chrome → Блокнот`), рисуйте плавные кривые, диктуйте по-русски офлайн с **GigaAM v4** и слушайте голосовые ответы локально через **GigaEdge TTS**.

**[Скачать WinDive 5.2.19 (`WinDive.exe`, 7,0 МБ)](https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive.exe)** · [Прямая ссылка с сайта](https://windive.sayyar.space/downloads/WinDive.exe) · Windows x64 · Бесплатно · [Пошаговое обучение](https://windive.sayyar.space/ru/#guide)

SHA-256 (`WinDive.exe`): `69803B2DDE4798E29068FA723CADE62F29A01685473D6BE0F59A2CF33361C672` · [Code signing policy](SIGNING.md) · [Конфиденциальность](PRIVACY.md)

## Что нового в WinDive 5.2

- **Универсальное ядро без хардкода:** работа в любых настольных окнах, вкладках браузера, редакторах кода и формул со скрытым `<textarea>` (Monaco, CodeMirror, Desmos, Mermaid) и на любых холстах (плавные кривые `stroke` с гарантированным отпусканием мыши).
- **Межоконные цепочки:** надёжное переключение фокуса (`focus_window`) и перенос данных между окнами (`Excel → PowerPoint`, `Chrome → Блокнот`).
- **Хоткеи при русской раскладке `РУС`:** односимвольные горячие клавиши инструментов (`r`, `a`, `b`, `d`, `v` и др.) срабатывают корректно без переключения системной раскладки пользователя.
- **Аккуратная работа в трее:** закрытие (`×`) и сворачивание (`_`) прячут окно в системный трей, оставляя голос и горячие клавиши активными; полный выход — через меню трея или `Ctrl + Q`.
- **Локальный голосовой контур:** подтверждённая офлайн-связка `GigaAM v4` + `GigaEdge TTS` на ONNX Runtime и подписанные автообновления через GitHub Releases.

## Первый запуск

1. Откройте **WinDive.exe** из «Загрузок». На странице выпуска нужен только этот файл. JSON, SHA256SUMS и архивы Source code для запуска не нужны.
2. Выберите **Установка и значок → Открыть без установки**. Если нужен ярлык в «Пуске», выберите **Установить в Program Files** и подтвердите установку в Windows.
3. Сначала можно обойтись без ключей и микрофона. Введите **Открой браузер** в поле **Текстовая команда** и нажмите **Выполнить**.

## Что нажать в программе

| Хочу | Что выбрать | Что понадобится |
| --- | --- | --- |
| [Диктовать письмо](https://windive.sayyar.space/ru/#guide-dictate) | Поставьте курсор в черновик и нажмите **Ctrl + Win**. Продиктуйте фразу и нажмите снова. Без поля ввода вставьте результат через **Ctrl + V**. | GigaAM v4 |
| [Управлять голосом](https://windive.sayyar.space/ru/#guide-voice) | **Управлять голосом** → «Компьютер, покажи номера». Дождитесь меток и назовите нужный номер. | GigaAM v4 для русских команд |
| [Слышать ответы](https://windive.sayyar.space/ru/#guide-replies) | **Настройки → Звук и клавиши → Голосовые ответы**. Там же выбирают микрофон и сочетание для диктовки. | GigaEdge TTS |
| [Разобраться в интерфейсе](https://windive.sayyar.space/ru/#guide-key) | Введите «Покажи, где здесь поиск, без нажатия» и нажмите **Выполнить**. | ИИ с поддержкой изображений |
| [Обсудить экран](https://windive.sayyar.space/ru/#guide-live) | **Настройки → Разговор** → выберите сервис. Вернитесь на главный экран и нажмите **Живой разговор**. | Google Gemini или OpenAI Realtime |

**Остановить задачу** — дважды нажмите **Esc**. Закрытие (`×`) и сворачивание (`_`) прячут WinDive в трей, оставляя голос активным. Для полного выхода нажмите **Ctrl + Q** в окне или выберите «Выйти» в трее.

## Модели речи от Сбера

Скачивайте пакеты на главном экране WinDive. Ссылки ниже ведут к описанию моделей.

- **Распознавание речи → Скачать · 486 МБ** — [GigaAM v4](https://huggingface.co/ai-sage/GigaAM-v4) распознаёт русские команды и диктовку на компьютере. Оставьте около 2 ГБ для установки.
- **Голосовые ответы → Скачать · 201 МБ** — [GigaEdge TTS](https://huggingface.co/ai-sage/GigaEdge-Models) читает ответы по-русски. Этот пакет можно пропустить.

Если не хватает VCRUNTIME140.dll или MSVCP140.dll, установите [Visual C++ Redistributable x64](https://aka.ms/vc14/vc_redist.x64.exe) с сайта [Microsoft](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist?view=msvc-170) и перезапустите WinDive.

## Как подключить ИИ за 30 секунд

![Куда вставить ключ API в настройках WinDive](github/ru-api-guide.png)

Для офлайн-диктовки (`GigaAM v4`) и озвучки (`GigaEdge TTS`) **ключ не нужен**. Для умного управления любыми окнами и сайтами выберите один из встроенных сервисов — WinDive нативно принимает их API-ключи и шифрует каждый локально через **Windows DPAPI** (раздельно по сервисам, без отправки куда-либо кроме выбранного провайдера).

> **Для пользователей из России:** **RouterAI** принимает карты РФ и СБП напрямую, а подписки и API **OpenCode Go** (включает **DeepSeek V4.1 Flash**, **Kimi K3.1 Pro**, **GLM 5.3 Flash**), **DeepSeek**, **Kimi** и **OpenRouter** сегодня уже можно оплачивать напрямую из приложений самых популярных розничных банков РФ.

| Сервис | Встроенные модели / особенности | Где взять ключ |
| --- | --- | --- |
| **RouterAI** | `deepseek/deepseek-v4.1-flash-1214` (по умолчанию), Decision 2 | [Кабинет RouterAI ↗](https://routerai.ru/settings/keys) · Карты РФ / СБП |
| **OpenCode Go** | `deepseek-v4.1-flash`, `kimi-k3.1-pro`, `glm-5.3-flash`, `gpt-6-luna` | [Кабинет OpenCode Go ↗](https://opencode.ai/console) · Единая подписка Go |
| **DeepSeek** | Прямой API (`api.deepseek.com/v1`) | [DeepSeek API Keys ↗](https://platform.deepseek.com/api_keys) |
| **OpenRouter** | Единый шлюз к сотням моделей (`openrouter.ai/api/v1`) | [OpenRouter Keys ↗](https://openrouter.ai/keys) |
| **Google Gemini** | `gemini-3.5-flash-lite`, `gemini-3.8-flash`, `gemini-4-live` | [Google AI Studio ↗](https://aistudio.google.com/apikey) · Поддерживает Live-разговор |
| **OpenAI** | `gpt-6-luna`, `gpt-6.1-terra`, `gpt-realtime` | [OpenAI API Keys ↗](https://platform.openai.com/api-keys) · Поддерживает Live-разговор |
| **LM Studio** | Локальные модели (`127.0.0.1:1234/v1`) | Полностью офлайн на вашем ПК |

1. На главном экране WinDive нажмите **«Настройки»**.
2. Выберите вкладку сервиса сверху (**OpenCode Go**, **Google**, **OpenAI**, **RouterAI**) или раскройте список пресетов ниже (**RouterAI · routerai.ru**, **DeepSeek**, **OpenRouter**, **LM Studio**).
3. Поле **«Адрес API»** заполнится само — вставьте ключ в **«Ключ API»**.
4. Модель для основных сервисов подбирается автоматически (при желании выберите другую через **«Найти и выбрать»**). Нажмите **«Проверить модель» → «Сохранить»** и убедитесь, что включено **«ИИ разрешён»**. · [Пошагово на сайте ↗](https://windive.sayyar.space/ru/#guide-api)

<details>
<summary>Открыть снимки главного окна, установки и настроек</summary>

<p>
<img alt="Главное окно" width="31%" src="screens/ru-home.png">
<img alt="Установка" width="31%" src="screens/ru-setup.png">
<img alt="Настройки" width="31%" src="screens/ru-settings.png">
</p>

![Подсказки на десяти языках](languages.png)

</details>

## Что под капотом

WinDive написан на Rust без хардкода под отдельные сайты и приложения. Windows UI Automation и зрение экрана помогают работать с любыми окнами, редакторами и холстами, а ONNX Runtime запускает локальные речевые модели. Для обработки записи используйте текстовую команду `/trim` с путём к файлу.

Облачный ИИ может получить запрос, снимок экрана и названия элементов. Живой разговор также передаёт звук. Перед сеансом закройте окна с конфиденциальной информацией.

Для обновления нажмите **Проверить обновления**. Установленная версия предлагает **Обновить и перезапустить** в трее. WinDive проверяет подпись манифеста RSA-2048 и SHA-256. EXE не подписан Windows Authenticode.

---

Создано по методу [Nonlinear AI Dev](https://github.com/tatarsayyar/nonlinear-ai-dev) · [sayyar.space](https://sayyar.space/)

[Руководство](../clients/windows/PORTABLE.ru.md) · [История](HISTORY.md) · [Исходный код](../clients/windows/src/windive/) · [Безопасность](../.github/SECURITY.md) · [MIT](../LICENSE) · [Компоненты](THIRD_PARTY.md)
