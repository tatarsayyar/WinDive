[English](README.md) · [Русский](docs/README.ru.md)　/　[sayyar.](https://sayyar.space/)

[![WinDive — Voice control for Windows](docs/en/share.png)](https://windive.sayyar.space/en/)

# WinDive · Voice control for Windows

Use voice or text to move between windows, find information in a browser and dictate in Russian offline with TinyASR.

**[Download WinDive 7.0.0 (`WinDive.exe`, 7.4 MB)](https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive.exe)**　·　[ZIP](https://github.com/tatarsayyar/WinDive/releases/latest)　·　[Interactive guide](https://windive.sayyar.space/en/#guide)

Windows x64 · [SHA-256](https://github.com/tatarsayyar/WinDive/releases/latest/download/SHA256SUMS.txt) · [Update signatures](docs/SIGNING.md) · [Privacy](docs/PRIVACY.md)

## Start here

1. Open WinDive.exe. Choose Open without installing to try it. Install in Program Files adds the app to this PC and needs Windows approval.
2. Enter “Открой браузер” (open the browser) in the command field and click Run. This local command works without a microphone or an API key.
3. For offline Russian, enable TinyASR under Settings → Sound and shortcuts. Allow the initial 34.4 MiB download. For online speech, choose Google and save your own key.

## Choose a task

| Task | Steps |
| --- | --- |
| [Dictate into a draft](https://windive.sayyar.space/en/#guide-dictate) | Place the cursor in a draft. Press **Ctrl + Win**, choose dictation if prompted, speak, then press the shortcut again. Without an editable field, paste with **Ctrl + V**. |
| [Control the active window](https://windive.sayyar.space/en/#guide-voice) | Choose Voice control. Try “Компьютер, покажи номера” to see numbered targets. For tasks across windows, connect a vision model. Press Esc twice to stop. |
| [Ask for a visual hint](https://windive.sayyar.space/en/#guide-talk) | Enter “Show me where to filter this table” and choose Show without clicking. Check the highlighted control before acting. |
| [Hear a reply](https://windive.sayyar.space/en/#guide-replies) | Save your Google key and choose a voice. Use the preview to check your speakers. Turn off quiet mode to hear replies. Speech synthesis sends text to Google. |
| [Check your microphone](https://windive.sayyar.space/en/#guide-sound) | Open Sound and shortcuts. Choose your microphone and dictation shortcut. If there is no input, check microphone permissions for desktop apps in Windows. |

## Connect AI

An API key lets WinDive call a service on your account. Create one in the provider console. Check its billing and data policy first.

[Google](https://aistudio.google.com/apikey) · [OpenAI](https://platform.openai.com/api-keys) · [OpenCode Go](https://opencode.ai/console) · [RouterAI](https://routerai.ru/settings/keys)

Select the provider, keep its default API address and paste the key in API key. Click Save. Keys are protected separately under your Windows profile. Choose a model that accepts images for screen tasks. Click Test model, enable AI and save. Close private windows before using online assistance.

[See the key field](https://windive.sayyar.space/en/#guide-key) · [Live conversation](https://windive.sayyar.space/en/#guide-live)

## Inside WinDive

<a href="https://windive.sayyar.space/en/#guide-text"><img src="docs/screens/en-home.png" width="32%" alt="Home"></a>
<a href="https://windive.sayyar.space/en/#guide-install"><img src="docs/screens/en-setup.png" width="32%" alt="Setup"></a>
<a href="https://windive.sayyar.space/en/#guide-key"><img src="docs/screens/en-settings.png" width="32%" alt="Settings"></a>

Use Esc twice to stop a task. Closing the window can leave WinDive in the tray. Use Ctrl + Q to quit.

Offline Russian dictation needs the TinyASR pack. Cloud speech, screen analysis and spoken replies may incur provider charges. Online tasks may send screen content to a configured fallback provider.

[Latest release](https://github.com/tatarsayyar/WinDive/releases/latest) · [Components](docs/THIRD_PARTY.md) · [Rust](clients/windows/src/windive/) · [MIT](LICENSE) · [@tatarsayyar](https://github.com/tatarsayyar)
