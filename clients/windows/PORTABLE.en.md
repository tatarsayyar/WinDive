**English** · [Русский](PORTABLE.ru.md)　/　[WinDive on GitHub](../../README.md)

# WinDive for Windows x64

**[Download WinDive.exe](https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive.exe)** · [Release history](https://github.com/tatarsayyar/WinDive/releases) · [Checksums](https://github.com/tatarsayyar/WinDive/releases/latest/download/SHA256SUMS.txt) · [Walk through the screens](https://windive.sayyar.space/en/#guide)

## First launch

1. Open **WinDive.exe** from Downloads. It is the only file you need from the release. Skip the JSON files, checksums and source archives.
2. Choose **Setup and tray → Open without installing**. For a Start menu shortcut choose **Install in Program Files** and approve the Windows prompt.
3. Try the built-in Russian command **Открой браузер** (open the browser) under **Text command → Run**. No microphone or API key needed.

## Which button do I use?

| Goal | In WinDive | Requires |
| --- | --- | --- |
| [Dictate an email](https://windive.sayyar.space/en/#guide-dictate) | Focus a draft and press **Ctrl + Win** once. Speak Russian, then press again. With no field active, paste the result with **Ctrl + V**. | Google / TinyASR |
| [Use voice commands](https://windive.sayyar.space/en/#guide-voice) | **Voice control** → “Компьютер, покажи номера” (show numbers). Wait for the labels and choose a number. | Google / TinyASR |
| [Hear replies](https://windive.sayyar.space/en/#guide-replies) | **Settings → Sound and shortcuts → Spoken replies**. This menu also sets your microphone and dictation shortcut. | Gemini TTS |
| [Get a visual hint](https://windive.sayyar.space/en/#guide-key) | Under **Text command**, enter “Show me where to search without clicking” and click **Run**. | A vision model |
| [Discuss your screen in English](https://windive.sayyar.space/en/#guide-live) | Choose a service under **Settings → Conversation**. Return home and click **Live WS conversation**. | Google Gemini or OpenAI Realtime |

**To stop a task**, press **Esc** twice. Minimizing can leave the microphone active. Press **Ctrl + Q** inside WinDive to quit.

## Hybrid dictation

In **Settings → Sound and shortcuts**, enable **TinyASR**. WinDive for Windows x64 downloads the Russian language pack (34.4 MiB) from GitHub and checks its SHA-256. Turn off Google speech for offline dictation. Enable Google speech with a saved API key for hybrid mode. Press **Ctrl + Win** in an editable field.

When Google is available, the local recognizer stays on disk. If the connection fails, TinyASR can pick up up to 16 seconds of unfinished speech. Check the text if the recognizers disagree about an already typed prefix. The local process exits when the session ends.

[TinyASR](https://huggingface.co/TelegramMessenger/TinyASR) handles Russian speech recognition. Spoken replies require Google. Conversation and complex tasks require an AI provider. Package updates are pinned by signed WinDive releases. The archive includes the standalone recognizer's source and GPL license. Microsoft Store builds do not download external executables.

## Google speech

Save a [Google AI Studio key](https://aistudio.google.com/apikey) in **Settings**. Allow Google speech under **Sound and shortcuts** or at the first dictation prompt. Focus a text field and press **Ctrl + Win**.

Google receives microphone audio during a session, the audio you ask to transcribe and text for spoken replies. Free tier data may be used to improve Google services. Avoid sensitive content. Revoke access from the same menu.
Google speech requires internet access. Basic keyboard commands work offline. [Limits](https://aistudio.google.com/docs/rate-limits) apply per Google project.

If Windows reports a missing VCRUNTIME140.dll or MSVCP140.dll, install [Visual C++ Redistributable x64](https://aka.ms/vc14/vc_redist.x64.exe) from [Microsoft](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist?view=msvc-170) and reopen WinDive.

## Connect an API key

Other model providers use their own credentials.

WinDive natively accepts **OpenCode Go** (`deepseek-v4.1-flash`, `kimi-k3.1-pro`, `glm-5.3-flash`), **RouterAI** (Russian bank cards / SBP), **DeepSeek**, **OpenRouter**, **Google Gemini**, **OpenAI**, and local **LM Studio** keys. Users in Russia can pay for OpenCode Go, DeepSeek, Kimi, and OpenRouter directly via major Russian retail bank apps. Every key is encrypted locally with **Windows DPAPI** separately per provider.

1. Choose one provider below, open **API Keys** in its console, create a key and copy it.
2. In **Settings**, click a top provider tab (**OpenCode Go**, **Google**, **OpenAI**, **RouterAI**) or open the preset dropdown below (**DeepSeek**, **OpenRouter**, **LM Studio**). Keep the preset **API address** and paste your code into **API key**.
3. Preset providers select a vision model automatically (or click **Browse models**). Click **Test model → Save** and confirm **AI enabled** is active.

[OpenCode Go](https://opencode.ai/console) · [RouterAI](https://routerai.ru/settings/keys) · [DeepSeek](https://platform.deepseek.com/api_keys) · [OpenRouter](https://openrouter.ai/keys) · [Google AI Studio](https://aistudio.google.com/apikey) · [OpenAI](https://platform.openai.com/api-keys) · [Show the steps](https://windive.sayyar.space/en/#guide-api)

## Language and live conversation

**Settings → Language** changes the interface between English and Russian. Built-in hints are available offline in ten languages.

For a live discussion, choose **Settings → Conversation → Google Gemini** or **OpenAI Realtime**. Save a key with realtime access in the matching provider tab. On the main screen select **Live WS conversation**. The provider receives microphone audio, screen images and control labels. Close private windows first. Say “Stop” to end the session.

## Files and audio

Enter a command and a full path to a local file in **Text command**, for example `/trim "D:\Audio\Interview.wav"`. WinDive detects long pauses and saves a separate result next to the original. Use `/transcribe` with Gemini Transcribe for Russian transcription.

## Use the keyboard and tray

Launch WinDive. Use Tab and Shift + Tab to move between controls. Press Enter to select. Under **Settings → Sound and shortcuts**, choose your microphone, check Windows microphone permissions or change the dictation shortcut to Ctrl + Alt + D.

| Intent | Action |
| --- | --- |
| Cancel the task and keep listening in ordinary voice control | “Отмена” |
| End ordinary voice control | “Стоп” |
| End dictation in WinDive | “Компьютер, остановись” in one phrase |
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
| Navigate | “Прокрути вниз”, “В начало документа”, “Переключись на Excel” | Check the foreground window after each command. |
| Recall feedback | “Проверь результат” | Repeats the last control feedback without checking the window again. |

### Dictation

In a normal text field say “Компьютер, включи диктовку”. Wait for confirmation and dictate. To return to commands say “Компьютер, режим команд”. In dictation, the single word “стоп” is text. To finish say “Компьютер, остановись”. Changing fields can pause input. Focus the new field and enable dictation again. Password input is blocked.

For dictation alone, select **Dictate text** and focus the field where your words should appear.

### Desktop Excel

Bring the correct workbook to the front and finish editing the current cell. Say “Компьютер, открой лист Сводка” using an existing sheet name. Say “Компьютер, выбери строку 11, столбец 5” for E11. Verify the selection before saying “Компьютер, введи число восемь”, then “Компьютер, подтверди ввод”. Single-cell addressing requires desktop Excel for Windows. Typing and saving affect the foreground window.

## Troubleshooting

Check Windows microphone permissions and the default input. In Remote Desktop, the microphone must be available inside the session. Another recorder can pause Live. Wait for the listening indicator before speaking again. Speech during a pause can be missed. If focus changed during an AI task, review completed actions before resuming. Network and model latency vary.

## Updates and rollback

WinDive checks stable GitHub releases in the background by default. After a successful check it waits six hours. After a network error it retries in 15 minutes. It verifies the signed manifest and SHA-256 before staging an update. Check manually in Settings. Right-click the update control for automatic update options.

Quit fully to apply an update in a writable portable folder. For Program Files choose **Update and restart** in the tray and approve the Windows prompt. One recognized `.previous` file is retained. Old signed packages are cleaned up and stale partial downloads are removed on a subsequent launch after 24 hours. To roll back, disable automatic updates, quit, back up the current EXE and rename the previous copy to `WinDive.exe`.

[MIT license](../../LICENSE) · [Component notices](../../docs/THIRD_PARTY.md) · [Security](../../.github/SECURITY.md)
