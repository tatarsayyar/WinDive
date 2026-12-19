**English** · [Русский](PORTABLE.ru.md)　/　[WinDive on GitHub](../../README.md)

# WinDive for Windows x64

**[Download WinDive.exe](https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive.exe)** · [Release history](https://github.com/tatarsayyar/WinDive/releases) · [Checksums](https://github.com/tatarsayyar/WinDive/releases/latest/download/SHA256SUMS.txt)

WinDive controls Windows apps by voice or text. The interface is available in English and Russian. **Built-in local speech recognition and local command examples use Russian.** For speech in English or another language, use a compatible Live WS service.

## Start with one command

1. Download the EXE to a writable folder. Compare its SHA-256 with the checksum for the same release. The update manifest is signed separately. The EXE does not have a Windows Authenticode signature.
2. Run the file directly or choose **Setup and tray → Install in Program Files** and approve the Windows prompt. An installation adds **WinDive Live** to Start. Speech packs and preferences belong to the Windows user.
3. Paste `Открой Калькулятор` (open Calculator) into **Text command** and press **Run**. This local test needs no microphone, model or API key. Check that Calculator opened.

## Set your language

Open **Settings → Language**. Auto uses Russian on a Russian Windows interface and English elsewhere. Choose a separate language for tips, the status bubble and replies. Options are English, Русский, 简体中文, हिन्दी, Español, Português, Français, Deutsch, 日本語 and 한국어. Tips work offline. In Auto, the cloud model is asked to reply in the language of the task.

## Choose a mode

| Mode | How to use it | Required |
| --- | --- | --- |
| Text command | Enter a command and press Enter. Check the target window first. | Local commands work immediately. Complex tasks can use a configured AI service. |
| Voice control | Wait for listening status and say one Russian command at a time. | Microphone and GigaAM v4 |
| Dictate text | Focus a normal editable field. Spoken phrases become text, including ordinary commands. | Microphone and GigaAM v4 |
| AI commands | Ask about the visible screen or request a sequence of actions. | Configured model with the necessary capabilities |
| Live WS conversation | Speak with the connected realtime model. Try “Show me the search box without clicking.” | Compatible realtime service and microphone |

### Install local speech

Select **Download** next to speech recognition. Reserve about 2 GB for setup. WinDive downloads about 486 MB of [GigaAM v4 weights](https://github.com/salute-developers/GigaAM) and [ONNX Runtime](https://pypi.org/project/onnxruntime/1.23.2/) components, verifies hashes and prepares local streaming recognition. It works without Python, Type, an account or a subscription. [Component hashes and file details](PORTABLE.ru.md#что-устанавливает-windive) are shared across both interface languages.

For spoken replies, download [GigaEdge TTS](https://huggingface.co/ai-sage/GigaEdge-Models) separately. Say “Компьютер, включи озвучку” to enable voice feedback. The first model load can take several seconds.

### Connect a service

Before sharing a screen, close sensitive windows. AI tasks can send commands, screen images and accessible UI labels to your chosen service. Live WS can also send microphone audio. Check the provider’s privacy policy, supported languages, model limits and pricing.

* **Live WS**. Open **Settings → API key → Connections**. In the Live WS row, choose a compatible realtime protocol, model and service endpoint. Enter the provider’s key, save and choose **Live WS conversation**. A text-only API key alone does not enable realtime audio.
* **API key**. Select the correct provider or enter its exact base URL, key and model ID. Check the host before testing. The model test sends a sample image and may incur a charge. Save after testing. WinDive protects one key per address with Windows DPAPI for the current user. Select the matching address to reuse it. Configure each computer separately.
* **ChatGPT via Codex CLI**. Install Codex CLI separately and use a Codex-enabled account. In Settings choose ChatGPT (Codex CLI), sign in through Codex if needed, test and save. Account limits apply.
* **OpenCode**. Install [OpenCode CLI](https://opencode.ai/docs/cli/) and configure your provider there. Select OpenCode in WinDive, test and save. OpenCode uses its own credentials and can retain requests and images in its history.

## Use the keyboard and tray

Select the EXE and press Enter. Use Tab or Shift + Tab to reach a button and Enter to activate it. After starting voice control, wait for the listening indicator. Try “Открой Калькулятор”, then “Умножь шесть на семь”. Look for **42**.

| Intent | Action |
| --- | --- |
| Cancel the task and keep listening in ordinary voice control | “Отмена” |
| End ordinary voice control | “Стоп” |
| End dictation or the Type session in WinDive | “Компьютер, остановись” in one phrase |
| Stop Live WS | “Stop” or “Стоп” |
| Stop the session from another window | **Ctrl + Shift + Space** or the alternate shortcut shown by WinDive, typically **Ctrl + Shift + F10** |
| Quit WinDive | **Ctrl + Q** in WinDive or the tray exit command |

**Closing or minimizing the window can leave the microphone active.** Look under the arrow beside the Windows clock for the W icon. Red W means Live is active. Click to restore or right-click for session controls. Launching the same EXE again restores the running window. If the icon is unavailable, check the taskbar.

## Work with apps

Use a blank draft to practice editing. The examples below are spoken in Russian. Window controls depend on what each app exposes through Windows UI Automation. An unconfirmed result may still have happened. Check before retrying.

| Goal | What to say | What to look for |
| --- | --- | --- |
| Find a control | “Дождись кнопки Продолжить”, then “Нажми” | WinDive highlights a match for review before the second command. |
| Choose another match | “Нет, другую” or “Нет, вторую” | The highlight moves. Refresh hints after switching windows. |
| Use numbered hints | “Покажи номера”, “Выбери номер пять”, “Нажми номер пять” | Up to 99 targets. Choose highlights, press activates. Substitute the visible number. |
| Drag within one window | “Перетащи номер два на номер семь” | Check both targets and confirm that the app supports dragging. |
| Clear hints | “Убери подсказки” | The numbers, frame or grid disappears. |
| Choose a monitor | “Экран два” or “Экран авто” | The active window stays in place. Auto uses the display containing most of it. |
| Edit a draft | “Напечатай слово маяк”, “Выдели всё”, “Замени на слово ветер” | Only “ветер” remains. Select all affects the whole field. |
| Search | “Найти”, “Напечатай слово доставка”, “Нажми ввод” | The browser finds a match if present. |
| Navigate | “Прокрути вниз”, “В начало документа”, “Переключись на Калькулятор” | Check the foreground app and scroll position. |
| Recall feedback | “Проверь результат” | Repeats the last control feedback without checking the window again. |

### Dictation and Type

In a normal text field say “Компьютер, включи диктовку”. Wait for confirmation and dictate. To return to commands say “Компьютер, режим команд”. In dictation, the single word “стоп” is text. To finish say “Компьютер, остановись”. Changing fields can pause input. Focus the new field and enable dictation again. Password input is blocked.

If Type is installed in its standard profile folder, use the dedicated commands-during-Type mode. WinDive uses its own GigaAM model. Start WinDive first and begin each command with “Компьютер”. Dictate ordinary text without the wake word. A command at the start of a fresh Type recording can trigger an attempt to cancel that recording with Esc before inserting text. Verify the result and restart Type for a new recording. For one-off use, leave Live off, dictate into **Text command** with Type, review and press Enter.

### Desktop Excel

Bring the correct workbook to the front and finish editing the current cell. Say “Компьютер, открой лист Сводка” using an existing sheet name. Say “Компьютер, выбери строку 11, столбец 5” for E11. Verify the selection before saying “Компьютер, введи число восемь”, then “Компьютер, подтверди ввод”. Single-cell addressing requires desktop Excel for Windows. Typing and saving affect the foreground window.

## Troubleshooting

Check Windows microphone permissions and the default input. In Remote Desktop, the microphone must be available inside the session. Another recorder can pause Live. Wait for the listening indicator before speaking again. Speech during a pause can be missed. If focus changed during an AI task, review completed actions before resuming. Network and model latency vary.

## Updates and rollback

WinDive checks stable GitHub releases in the background by default. After a successful check it waits six hours. After a network error it retries in 15 minutes. It verifies the signed manifest and SHA-256 before staging an update. Check manually in Settings. Right-click the update control for automatic update options.

Quit fully to apply an update in a writable portable folder. For Program Files choose **Update and restart** in the tray and approve the Windows prompt. One recognized `.previous` file is retained. Old signed packages are cleaned up and stale partial downloads are removed on a subsequent launch after 24 hours. To roll back, disable automatic updates, quit, back up the current EXE and rename the previous copy to `WinDive.exe`.

WinDive is an independent Windows project based on [Freefall](https://github.com/walidboulanouar/freefall). Upstream changes are reviewed separately. [MIT license](../../LICENSE) · [Component notices](../../docs/THIRD_PARTY.md) · [Security](../../.github/SECURITY.md)
