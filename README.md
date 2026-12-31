**English**　/　[Русский](docs/README.ru.md)　·　[WinDive website](https://windive.sayyar.space/en/)　·　[User guide](clients/windows/PORTABLE.en.md)　·　[Release notes](https://github.com/tatarsayyar/WinDive/releases/latest)

[![WinDive 6.0 for Windows — control desktop apps by voice](docs/github/en-banner.png)](https://windive.sayyar.space/en/)

<a href="https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive.exe"><img src="docs/github/en-download.png" width="277" alt="Download WinDive.exe for Windows x64"></a> <a href="https://windive.sayyar.space/en/#guide"><img src="docs/github/en-guide.png" width="209" alt="How WinDive works — interactive tutorial"></a>

# WinDive — voice control and offline dictation for Windows

Dictate in Russian, control Windows apps and move data between windows by voice or text. Use Google and local TinyASR for recognition and Google for spoken replies.

**[Download the latest stable WinDive (`WinDive.exe`)](https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive.exe)** · [Direct mirror](https://windive.sayyar.space/downloads/WinDive.exe) · Windows x64 · Free · [Interactive walkthrough](https://windive.sayyar.space/en/#guide)

[SHA-256 (`WinDive.exe`)](https://github.com/tatarsayyar/WinDive/releases/latest/download/SHA256SUMS.txt) · [Code signing policy](docs/SIGNING.md) · [Privacy policy](docs/PRIVACY.md)

Latest release: [WinDive 6.0.0](docs/HISTORY.md).

**На русском** · [Скачать WinDive.exe](https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive.exe) · [Как установить и что нажимать](https://windive.sayyar.space/ru/#guide) · [Инструкция на русском](docs/README.ru.md)

## What is in WinDive 5.2

- **Universal control, zero hardcode:** works across unseen desktop apps, browser tabs, multiline/offscreen `<textarea>` editors (Monaco, CodeMirror, Desmos, Mermaid) and freehand canvases (`stroke` curves with guaranteed clean button release).
- **Cross-window workflows:** reliable window focus switching (`focus_window`) for multi-app tasks such as `Excel → PowerPoint` and `Chrome → Notepad`.
- **Non-English layout hotkeys:** single-letter tool hotkeys (`r`, `a`, `b`, `d`, `v`, etc.) deliver ASCII cleanly even when Windows is on Russian layout (`РУС`), without changing your taskbar language.
- **Clean system tray workflow:** closing (`×`) or minimizing (`_`) hides WinDive into the tray while keeping voice and hotkeys active; quit completely via the tray menu or `Ctrl + Q`.
- **Hybrid dictation.** Enable TinyASR for offline speech and automatic recovery if Google is unavailable.

## First launch

1. Open **WinDive.exe** from Downloads. It is the only file you need from the release. Skip the JSON files, checksums and source archives.
2. Choose **Setup and tray → Open without installing**. For a Start menu shortcut choose **Install in Program Files** and approve the Windows prompt.
3. Try the built-in Russian command **Открой браузер** (open the browser) under **Text command → Run**. No microphone or API key needed.

## Which button do I use?

| Goal | In WinDive | Requires |
| --- | --- | --- |
| [Dictate an email](https://windive.sayyar.space/en/#guide-dictate) | Focus a draft and press **Ctrl + Win** once. Speak Russian, then press again. With no field active, paste the result with **Ctrl + V**. | Google / TinyASR |
| [Use voice commands](https://windive.sayyar.space/en/#guide-voice) | **Voice control** → “Компьютер, покажи номера” (show numbers). Wait for the labels and choose a number. | Google / TinyASR |
| [Hear replies](https://windive.sayyar.space/en/#guide-replies) | **Settings → Sound and shortcuts → Spoken replies**. This menu also sets your microphone and dictation shortcut. | Google TTS |
| [Get a visual hint](https://windive.sayyar.space/en/#guide-key) | Under **Text command**, enter “Show me where to search without clicking” and click **Run**. | A vision model |
| [Discuss your screen](https://windive.sayyar.space/en/#guide-live) | Choose a service under **Settings → Conversation**. Return home and click **Live WS conversation**. | Google Gemini or OpenAI Realtime |

**To stop a task**, press **Esc** twice. Closing or minimizing hides WinDive to the system tray while keeping hotkeys active. Press **Ctrl + Q** inside WinDive or use the tray menu to quit.

## Hybrid dictation

In **Settings → Sound and shortcuts**, enable **TinyASR**. WinDive for Windows x64 downloads the Russian language pack (34.4 MiB) from GitHub and checks its SHA-256. Turn off Google speech for offline dictation. Enable Google speech with a saved API key for hybrid mode. Press **Ctrl + Win** in an editable field.

In 5.7.0, hybrid mode runs TinyASR alongside Google. If Google disconnects, TinyASR can finish the current phrase. WinDive can reconnect between phrases. Check the text if the recognizers disagree about an already typed prefix. The local process exits when the session ends.

[TinyASR](https://huggingface.co/TelegramMessenger/TinyASR) handles Russian speech recognition. Spoken replies require Google. Conversation and complex tasks require an AI provider. Package updates are pinned by signed WinDive releases. The archive includes the standalone recognizer's source and GPL license. Microsoft Store builds do not download external executables.

If Windows reports a missing VCRUNTIME140.dll or MSVCP140.dll, install [Visual C++ Redistributable x64](https://aka.ms/vc14/vc_redist.x64.exe) from [Microsoft](https://learn.microsoft.com/en-us/cpp/windows/latest-supported-vc-redist?view=msvc-170) and reopen WinDive.

## Connect an API key in 30 seconds

![Where to paste your API key in WinDive Settings](docs/github/en-api-guide.png)

Offline dictation with TinyASR works without a key. For AI desktop control across any window, pick one provider below — WinDive accepts all of them natively and stores every key locally encrypted via **Windows DPAPI** (isolated per provider, never logged).

| Provider | Built-in Models / Highlights | Notes & Keys |
| --- | --- | --- |
| **OpenCode Go** | `deepseek-v4.1-flash`, `kimi-k3.1-pro`, `glm-5.3-flash`, `gpt-6-luna` | [OpenCode Go Console ↗](https://opencode.ai/console) · Unified Go subscription |
| **RouterAI** | `deepseek/deepseek-v4.1-flash-1214` (default), Decision 2 | [RouterAI Keys ↗](https://routerai.ru/settings/keys) · Pay-as-you-go gateway |
| **DeepSeek** | Direct DeepSeek API (`api.deepseek.com/v1`) | [DeepSeek API Keys ↗](https://platform.deepseek.com/api_keys) |
| **OpenRouter** | Multi-model aggregator (`openrouter.ai/api/v1`) | [OpenRouter Keys ↗](https://openrouter.ai/keys) |
| **Google Gemini** | `gemini-3.5-flash-lite`, `gemini-3.8-flash`, `gemini-4-live` | [Google AI Studio ↗](https://aistudio.google.com/apikey) · Supports Live conversation |
| **OpenAI** | `gpt-6-luna`, `gpt-6.1-terra`, `gpt-realtime` | [OpenAI API Keys ↗](https://platform.openai.com/api-keys) · Supports Live conversation |
| **LM Studio** | Local OpenAI-compatible models (`127.0.0.1:1234/v1`) | 100% local, zero cloud traffic |

1. Open **Settings** in WinDive and select your provider tab at the top (or choose it from the preset dropdown below).
2. Keep the pre-filled **API address** and paste your code into **API key**.
3. Preset providers select a vision model automatically (or click **Browse models**). Click **Test model → Save** and make sure **AI enabled** is active. · [Interactive walkthrough ↗](https://windive.sayyar.space/en/#guide-api)

<details>
<summary>View the home, setup and settings screens</summary>

<p>
<img alt="Home" width="31%" src="docs/screens/en-home.png">
<img alt="Setup" width="31%" src="docs/screens/en-setup.png">
<img alt="Settings" width="31%" src="docs/screens/en-settings.png">
</p>

![Hints in ten languages](docs/languages.png)

</details>

## Under the hood

WinDive is written in Rust. Windows UI Automation and screen vision locate controls across any desktop window or canvas, while ONNX Runtime runs local speech models. To remove long pauses in a recording, use the `/trim` text command followed by a file path.

Cloud tasks can send your request, a screenshot and control labels to the selected provider. Live conversation also shares microphone audio. Close private windows before starting.

Select **Check for updates**. For an installed copy, choose **Update and restart** from the tray. WinDive checks the RSA-2048 manifest signature and SHA-256. The EXE has no Windows Authenticode signature.

---

Built with [Nonlinear AI Dev](https://github.com/tatarsayyar/nonlinear-ai-dev) · [sayyar.space](https://sayyar.space/)

[Guide](clients/windows/PORTABLE.en.md) · [History](docs/HISTORY.md) · [Source](clients/windows/src/windive/) · [Security](.github/SECURITY.md) · [MIT](LICENSE) · [Notices](docs/THIRD_PARTY.md)
