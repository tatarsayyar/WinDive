**English**　/　[Русский](docs/README.ru.md)　·　[WinDive website](https://windive.sayyar.space/en/)　·　[User guide](clients/windows/PORTABLE.en.md)　·　[Release notes](https://github.com/tatarsayyar/WinDive/releases/latest)

[![WinDive 2.0 for Windows — control desktop apps by voice](docs/github/en-banner.png)](https://windive.sayyar.space/en/)

<a href="https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive.exe"><img src="docs/github/en-download.png" width="277" alt="Download WinDive.exe for Windows x64"></a> <a href="https://windive.sayyar.space/en/#guide"><img src="docs/github/en-guide.png" width="209" alt="How WinDive works — interactive tutorial"></a>

# WinDive — voice control and offline dictation for Windows

Turn Excel data into a chart and put the total on a PowerPoint slide. Ask a follow-up about an open Chrome or Edge tab. Dictate a draft without leaving your email app.

**[Download WinDive.exe](https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive.exe)** · Windows x64 · Free · [Interactive walkthrough](https://windive.sayyar.space/en/#guide)

**На русском** · [Скачать WinDive.exe](https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive.exe) · [Как установить и что нажимать](https://windive.sayyar.space/ru/#guide) · [Инструкция](docs/README.ru.md)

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

<details>
<summary>View the home, setup and settings screens</summary>

<p>
<img alt="Home" width="31%" src="docs/walkthrough/en-home.png">
<img alt="Setup" width="31%" src="docs/walkthrough/en-setup.png">
<img alt="Settings" width="31%" src="docs/walkthrough/en-settings.png">
</p>

![Hints in ten languages](docs/languages.png)

</details>

## Under the hood

WinDive is written in Rust. Windows UI Automation locates controls, while public pages open in a separate Chrome or Edge profile. ONNX Runtime runs local speech models. To remove long pauses in a recording, use the `/trim` text command followed by a file path.

Cloud tasks can send your request, a screenshot and control labels to the selected provider. Live conversation also shares microphone audio. Close private windows before starting.

Select **Check for updates**. For an installed copy, choose **Update and restart** from the tray. WinDive checks the manifest signature and SHA-256. The EXE has no Windows Authenticode signature.

[Guide](clients/windows/PORTABLE.en.md) · [History](docs/HISTORY.md) · [Source](clients/windows/src/windive/) · [Security](.github/SECURITY.md) · [MIT](LICENSE) · [Notices](docs/THIRD_PARTY.md)

WinDive builds on [Freefall](https://github.com/walidboulanouar/freefall).
