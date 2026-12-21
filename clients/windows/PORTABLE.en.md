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
| [Dictate an email](https://windive.sayyar.space/en/#guide-dictate) | Focus a draft and press **Ctrl + Win** once. Speak Russian, then press again. With no field active, paste the result with **Ctrl + V**. | GigaAM v4 |
| [Use voice commands](https://windive.sayyar.space/en/#guide-voice) | **Voice control** → “Компьютер, покажи номера” (show numbers). Wait for the labels and choose a number. | GigaAM v4 for Russian |
| [Hear replies](https://windive.sayyar.space/en/#guide-replies) | **Settings → Sound and shortcuts → Spoken replies**. This menu also sets your microphone and dictation shortcut. | GigaEdge TTS |
| [Get a visual hint](https://windive.sayyar.space/en/#guide-key) | Under **Text command**, enter “Show me where to search without clicking” and click **Run**. | A vision model |
| [Discuss your screen in English](https://windive.sayyar.space/en/#guide-live) | Choose a service under **Settings → Conversation**. Return home and click **Live WS conversation**. | Google Gemini or OpenAI Realtime |

**To stop a task**, press **Esc** twice. Minimizing can leave the microphone active. Press **Ctrl + Q** inside WinDive to quit.

## Offline Russian speech from Sber

Download these optional packs inside WinDive. The links below are model descriptions.

- **Speech recognition → Download · 486 MB** — [GigaAM v4](https://huggingface.co/ai-sage/GigaAM-v4) turns Russian speech into text and commands on your computer. Allow about 2 GB for setup.
- **Spoken replies → Download · 201 MB** — [GigaEdge TTS](https://huggingface.co/ai-sage/GigaEdge-Models) reads replies aloud in Russian. Skip this if you only need dictation.

If Windows reports a missing VCRUNTIME140.dll or MSVCP140.dll, install [Visual C++ Redistributable x64](https://aka.ms/vc14/vc_redist.x64.exe) from [Microsoft](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist?view=msvc-170) and reopen WinDive.

## Connect an API key

An API key is a private code a provider uses to grant access and track usage. Offline dictation needs no key.

1. Choose one provider below. Open **API Keys** in its console, create a key and copy it. Check usage limits and pricing.
2. In **Settings**, pick the matching provider tab. Keep its preset address and paste into **API key**. Keep your key out of chats and GitHub.
3. Click **Browse models**, choose a vision model, then **Test model → Save**. Check that **AI enabled** is displayed.

[Google AI Studio](https://aistudio.google.com/apikey) · [OpenAI](https://platform.openai.com/api-keys) · [OpenCode Go](https://opencode.ai/console) · [RouterAI](https://routerai.ru/settings/keys) · [Show the steps](https://windive.sayyar.space/en/#guide-api)

## Language and live conversation

**Settings → Language** changes the interface between English and Russian. Built-in hints are available offline in ten languages.

For a live discussion, choose **Settings → Conversation → Google Gemini** or **OpenAI Realtime**. Save a key with realtime access in the matching provider tab. On the main screen select **Live WS conversation**. The provider receives microphone audio, screen images and control labels. Close private windows first. Say “Stop” to end the session.

## Files and audio

Enter a command and a full path to a local file in **Text command**, for example `/trim "D:\Audio\Interview.wav"`. WinDive detects long pauses and saves a separate result next to the original. Use `/transcribe` with GigaAM for Russian transcription.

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

### Offline dictation

In a normal text field say “Компьютер, включи диктовку”. Wait for confirmation and dictate. To return to commands say “Компьютер, режим команд”. In dictation, the single word “стоп” is text. To finish say “Компьютер, остановись”. Changing fields can pause input. Focus the new field and enable dictation again. Password input is blocked.

For dictation alone, select **Dictate text** and focus the field where your words should appear. After the GigaAM v4 download, dictation runs locally without an API key.

### Desktop Excel

Bring the correct workbook to the front and finish editing the current cell. Say “Компьютер, открой лист Сводка” using an existing sheet name. Say “Компьютер, выбери строку 11, столбец 5” for E11. Verify the selection before saying “Компьютер, введи число восемь”, then “Компьютер, подтверди ввод”. Single-cell addressing requires desktop Excel for Windows. Typing and saving affect the foreground window.

## Troubleshooting

Check Windows microphone permissions and the default input. In Remote Desktop, the microphone must be available inside the session. Another recorder can pause Live. Wait for the listening indicator before speaking again. Speech during a pause can be missed. If focus changed during an AI task, review completed actions before resuming. Network and model latency vary.

## Updates and rollback

WinDive checks stable GitHub releases in the background by default. After a successful check it waits six hours. After a network error it retries in 15 minutes. It verifies the signed manifest and SHA-256 before staging an update. Check manually in Settings. Right-click the update control for automatic update options.

Quit fully to apply an update in a writable portable folder. For Program Files choose **Update and restart** in the tray and approve the Windows prompt. One recognized `.previous` file is retained. Old signed packages are cleaned up and stale partial downloads are removed on a subsequent launch after 24 hours. To roll back, disable automatic updates, quit, back up the current EXE and rename the previous copy to `WinDive.exe`.

WinDive is an independent Windows project based on [Freefall](https://github.com/walidboulanouar/freefall). Upstream changes are reviewed separately. [MIT license](../../LICENSE) · [Component notices](../../docs/THIRD_PARTY.md) · [Security](../../.github/SECURITY.md)
