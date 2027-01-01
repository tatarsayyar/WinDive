[English](../README.md) · [Русский](README.ru.md)　/　[sayyar.](https://sayyar.space/)

[![WinDive — Голосовое управление Windows](ru/share.png)](https://windive.sayyar.space/ru/)

# WinDive · Голосовое управление Windows

Управляйте окнами голосом и текстом, находите данные в браузере и диктуйте по-русски без интернета с TinyASR.

**[Скачать WinDive 7.0.0 (`WinDive.exe`, 7,4 МБ)](https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive.exe)**　·　[ZIP](https://github.com/tatarsayyar/WinDive/releases/latest)　·　[Интерактивная инструкция](https://windive.sayyar.space/ru/#guide)

Windows x64 · [SHA-256](https://github.com/tatarsayyar/WinDive/releases/latest/download/SHA256SUMS.txt) · [Подпись обновлений](SIGNING.md) · [Конфиденциальность](PRIVACY.md)

## Первый запуск

1. Откройте WinDive.exe. В разделе «Установка» выберите «Открыть без установки». Для постоянной установки в Program Files подтвердите запрос Windows.
2. Введите «Открой браузер» в поле «Что сделать или показать?» и нажмите «Выполнить». Эта команда работает без микрофона и ключа ИИ.
3. Для русской речи без интернета откройте «Настройки» → «Звук и клавиши» и включите TinyASR. Один раз скачайте пакет 34,4 МиБ. Для облачной речи подключите Google со своим ключом.

## Что вы хотите сделать?

| Задача | Как выполнить |
| --- | --- |
| [Надиктуйте черновик](https://windive.sayyar.space/ru/#guide-dictate) | Поставьте курсор в черновик. Нажмите **Ctrl + Win**, при запросе выберите диктовку. Продиктуйте текст и нажмите сочетание ещё раз. Если поля ввода нет, вставьте текст через **Ctrl + V**. |
| [Управляйте окном](https://windive.sayyar.space/ru/#guide-voice) | Выберите «Управлять голосом». Скажите «Компьютер, покажи номера». Для сложных задач между окнами подключите ИИ со зрением. Чтобы прервать выполнение, дважды нажмите Esc. |
| [Попросите подсказку](https://windive.sayyar.space/ru/#guide-talk) | Введите «Покажи, где включить фильтр в этой таблице» и выберите «Показать без клика». Проверьте подсвеченную кнопку и нажмите её сами. |
| [Послушайте голос](https://windive.sayyar.space/ru/#guide-replies) | Сохраните ключ Google и выберите голос. Нажмите «Прослушать голос». Для ответов вслух выключите «Тихий режим». Текст для озвучки передаётся Google. |
| [Проверьте микрофон](https://windive.sayyar.space/ru/#guide-sound) | Откройте «Звук и клавиши». Выберите микрофон и сочетание для диктовки. Если звука нет, проверьте разрешение Windows на доступ классических приложений к микрофону. |

## Подключение ИИ

Ключ API даёт программе доступ к сервису от вашего имени. Создайте ключ в кабинете провайдера. Перед этим проверьте тариф и условия обработки данных.

[Google](https://aistudio.google.com/apikey) · [OpenAI](https://platform.openai.com/api-keys) · [OpenCode Go](https://opencode.ai/console) · [RouterAI](https://routerai.ru/settings/keys)

Выберите провайдера, оставьте предложенный адрес API и вставьте ключ в поле «Ключ API». Нажмите «Сохранить». Windows защищает ключи отдельно для каждого сервиса. Для работы с экраном нужна модель, которая принимает изображения. Нажмите «Проверить модель», разрешите ИИ и сохраните настройки. Закройте личные окна.

[Показать поле для ключа](https://windive.sayyar.space/ru/#guide-key) · [Живой разговор](https://windive.sayyar.space/ru/#guide-live)

## Как выглядит WinDive

<a href="https://windive.sayyar.space/ru/#guide-text"><img src="screens/ru-home.png" width="32%" alt="Главная"></a>
<a href="https://windive.sayyar.space/ru/#guide-install"><img src="screens/ru-setup.png" width="32%" alt="Установка"></a>
<a href="https://windive.sayyar.space/ru/#guide-key"><img src="screens/ru-settings.png" width="32%" alt="Настройки"></a>

Дважды нажмите Esc для остановки задачи. После закрытия окна WinDive может остаться в трее. Для полного выхода нажмите Ctrl + Q.

Для локальной русской диктовки нужен пакет TinyASR. Провайдеры могут брать плату за облачную речь, анализ экрана и озвучку. Для задач с ИИ данные экрана могут передаваться резервному провайдеру.

[Текущий выпуск](https://github.com/tatarsayyar/WinDive/releases/latest) · [Компоненты](THIRD_PARTY.md) · [Rust](../clients/windows/src/windive/) · [MIT](../LICENSE) · [@tatarsayyar](https://github.com/tatarsayyar)
