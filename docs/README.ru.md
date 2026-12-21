[English](../README.md)　/　**Русский**　·　[Сайт WinDive](https://windive.sayyar.space/ru/)　·　[Инструкция](../clients/windows/PORTABLE.ru.md)　·　[Что нового](https://github.com/tatarsayyar/WinDive/releases/latest)

[![WinDive 2.0 для Windows — управляйте приложениями голосом](github/ru-banner.png)](https://windive.sayyar.space/ru/)

<a href="https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive.exe"><img src="github/ru-download.png" width="277" alt="Скачать WinDive.exe для Windows x64"></a> <a href="https://windive.sayyar.space/ru/#guide"><img src="github/ru-guide.png" width="209" alt="Как работает WinDive — интерактивная инструкция"></a>

# WinDive — голосовое управление Windows и офлайн-диктовка

Попросите WinDive построить диаграмму в Excel и перенести итог на слайд PowerPoint. Задайте вопрос об открытой странице Chrome или Edge. Продиктуйте письмо, не переключаясь из почтового приложения.

**[Скачать WinDive.exe](https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive.exe)** · Windows x64 · Бесплатно · [Открыть пошаговое обучение](https://windive.sayyar.space/ru/#guide)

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

**Остановить задачу** — дважды нажмите **Esc**. Сворачивание окна может оставить микрофон активным. Для полного выхода нажмите **Ctrl + Q** в WinDive.

## Модели речи от Сбера

Скачивайте пакеты на главном экране WinDive. Ссылки ниже ведут к описанию моделей.

- **Распознавание речи → Скачать · 486 МБ** — [GigaAM v4](https://huggingface.co/ai-sage/GigaAM-v4) распознаёт русские команды и диктовку на компьютере. Оставьте около 2 ГБ для установки.
- **Голосовые ответы → Скачать · 201 МБ** — [GigaEdge TTS](https://huggingface.co/ai-sage/GigaEdge-Models) читает ответы по-русски. Этот пакет можно пропустить.

Если не хватает VCRUNTIME140.dll или MSVCP140.dll, установите [Visual C++ Redistributable x64](https://aka.ms/vc14/vc_redist.x64.exe) с сайта [Microsoft](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist?view=msvc-170) и перезапустите WinDive.

## Как добавить ключ API

Ключ API — секретный код, по которому сервис узнаёт ваше приложение и учитывает расходы. Для локальной диктовки он не нужен.

1. Выберите один сервис. В его кабинете откройте **API Keys**, создайте ключ и скопируйте его. Проверьте тариф и лимиты.
2. В **Настройках** выберите вкладку этого сервиса. Оставьте предложенный адрес API. Вставьте код в **Ключ API**. Не отправляйте его в чаты или GitHub.
3. Нажмите **Найти и выбрать**. Выберите модель с поддержкой изображений → **Проверить модель** → **Сохранить**. Убедитесь, что указано **ИИ разрешён**.

[Google AI Studio](https://aistudio.google.com/apikey) · [OpenAI](https://platform.openai.com/api-keys) · [OpenCode Go](https://opencode.ai/console) · [RouterAI](https://routerai.ru/settings/keys) · [Показать на экране](https://windive.sayyar.space/ru/#guide-api)

<details>
<summary>Открыть снимки главного окна, установки и настроек</summary>

<p>
<img alt="Главное окно" width="31%" src="walkthrough/ru-home.png">
<img alt="Установка" width="31%" src="walkthrough/ru-setup.png">
<img alt="Настройки" width="31%" src="walkthrough/ru-settings.png">
</p>

![Подсказки на десяти языках](languages.png)

</details>

## Что под капотом

WinDive написан на Rust. Windows UI Automation помогает находить кнопки и поля. Для публичных страниц используется отдельный профиль Chrome или Edge. ONNX Runtime запускает локальные речевые модели. Для обработки записи используйте текстовую команду `/trim` с путём к файлу.

Облачный ИИ может получить запрос, снимок экрана и названия элементов. Живой разговор также передаёт звук. Перед сеансом закройте окна с конфиденциальной информацией.

Для обновления нажмите **Проверить обновления**. Установленная версия предлагает **Обновить и перезапустить** в трее. WinDive проверяет подпись манифеста и SHA-256. EXE не подписан Windows Authenticode.

[Руководство](../clients/windows/PORTABLE.ru.md) · [История](HISTORY.md) · [Исходный код](../clients/windows/src/windive/) · [Безопасность](../.github/SECURITY.md) · [MIT](../LICENSE) · [Компоненты](THIRD_PARTY.md)

WinDive создан на основе [Freefall](https://github.com/walidboulanouar/freefall).
