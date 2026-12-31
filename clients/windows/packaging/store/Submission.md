# WinDive for Windows x64

Partner Center preparation · MSIX · Productivity · English (United States) and Russian (Russia)

Use the Store name only once Microsoft has reserved it. The listing below assumes a free desktop app, with separate third-party charges for optional AI services. Confirm category, age rating, markets, support contact and pricing before submission.

## English listing

**Short description**

Dictate in Russian, control Windows by voice and ask for on-screen guidance.

**Description**

Put your cursor in a text box and press Ctrl + Windows to start Russian dictation. Press the same keys again to finish. If no editable field is available, paste the result from the clipboard. Online speech requires a Google key, a network connection and microphone permission.

Open apps, switch windows and ask WinDive to point to a control. The floating panel shows progress. Move it out of the way or stop the session with the square button. Text commands work without a microphone.

In optional AI modes, generative AI creates answers and action plans in real time. Report inappropriate content via the Support link. Do not post private material. These features require internet access and your own connection to a supported provider. The provider may charge you separately. Tasks can send screen images, text and instructions to the configured service. Live conversation also sends microphone audio. Close confidential windows and check important results.

**Screenshot captions**

- en-home — Start voice control or enter a text command.
- en-setup — Check speech readiness and download an optional speech pack.
- en-settings — Choose a dictation shortcut and configure connections.

## Карточка на русском

**Краткое описание**

Диктуйте по-русски, управляйте Windows голосом и получайте подсказки на экране.

**Описание**

Поставьте курсор в текстовое поле и нажмите Ctrl + Windows. Продиктуйте текст и нажмите это сочетание ещё раз. Если подходящего поля нет, вставьте результат из буфера обмена. Для облачной диктовки нужны ключ Google, интернет и доступ к микрофону.

Открывайте программы, переключайте окна и просите WinDive показать нужную кнопку. Плавающую панель можно передвинуть. Квадратная кнопка останавливает сеанс. Текстовые команды доступны без микрофона.

В дополнительных режимах генеративный ИИ формирует ответы и планы действий в реальном времени. О неподходящем ответе сообщите через ссылку поддержки без публикации личных данных. Для этих функций нужны интернет и собственное подключение к поддерживаемому сервису. Провайдер может взимать отдельную плату. При выполнении задания сервис может получать команды, снимки экрана и текст. В режиме живого разговора передаётся и звук микрофона. Закройте окна с конфиденциальными данными и проверяйте важные результаты.

**Подписи к снимкам**

- ru-home — Запуск голосового управления и ввод текстовой команды.
- ru-setup — Проверка готовности и загрузка пакета речи.
- ru-settings — Настройка сочетания клавиш и подключений.

## Certification notes

**runFullTrust.** WinDive is a native Rust Win32 desktop application. It uses Windows UI Automation, screen capture, global input hooks for shortcuts and emergency stop, mouse and keyboard input, a tray icon, the clipboard and access to user-selected files. These actions support user-directed desktop tasks. It must interact with other normal desktop applications in the current user session. It does not request administrative privileges for Store installation or updates. Its own installer, uninstaller and executable updater are disabled for this channel.

**Microphone.** Required only for speech. Local speech uses downloaded models. Live conversation sends audio to the selected service. The app works with text alone.

**Live generative AI.** Declare this use in Partner Center. Provide the [report form](https://github.com/tatarsayyar/WinDive/issues/new?template=ai-report.md) to users, review incoming reports and address policy violations before continuing distribution. Confirm moderation coverage across enabled providers.

**Reviewer steps.** Start in a clean standard-user Windows desktop without the portable edition already running. Open the tour. Use a local text command such as "открой блокнот" to open an empty Notepad. Check that the Store update control opens Downloads and updates. For speech testing, connect a test Google account through Settings, allow microphone access, and dictate into the empty test document. Stop with the same shortcut. Exit WinDive with Ctrl + Q. Remove the package in Windows Settings.

**Network and dependencies.** Optional speech packs and ONNX Runtime download after a user request. A compatible Microsoft Visual C++ runtime may be needed. AI tasks require a configured external account. The managed browser uses an installed Chrome or Edge. Office features require the corresponding Office apps. Supply temporary review access through Partner Center if needed. Never include account credentials in this file, the package or public issues.

[Privacy policy](https://github.com/tatarsayyar/WinDive/blob/main/docs/PRIVACY.md) · [Support](https://github.com/tatarsayyar/WinDive/issues) · [Licenses](https://github.com/tatarsayyar/WinDive/blob/main/docs/THIRD_PARTY.md)
