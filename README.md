# WinDive · Voice control for Windows

**[Download WinDive.exe for Windows x64](https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive.exe)**  ·  [Release history](https://github.com/tatarsayyar/WinDive/releases)  ·  [Русское руководство](clients/windows/PORTABLE.ru.md)  ·  [Build from source](CONTRIBUTING.md)

[![Windows builds](https://github.com/tatarsayyar/WinDive/actions/workflows/portable.yml/badge.svg?branch=main)](https://github.com/tatarsayyar/WinDive/actions/workflows/portable.yml)

Switch apps, dictate into a text field or ask WinDive to point to a control without clicking it. The Windows app is a single Rust executable. Speech packs are optional.

**Управляйте Windows голосом или текстом.** Попробуйте команду «Открой Калькулятор». Чтобы найти кнопку на экране, скажите «Покажи номера», затем назовите её номер. [Скачать для Windows x64](https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive.exe).

## Start in a minute

1. Download **WinDive.exe** and run it from a writable folder. For a Start menu shortcut, choose **Setup and tray → Install in Program Files**. Windows asks for administrator approval.
2. Open **Settings → Language**. Pick English or Russian for the interface. Choose a separate language for tips and replies, or leave it on Auto.
3. Select a mode below. Press **Ctrl + Shift + Space** to stop a session. If that shortcut is busy, use the one shown in the window. **Ctrl + Q** quits WinDive.

| What you want to do | Where to start | What you need |
| --- | --- | --- |
| Run a basic local command | Text command → Run · try `Открой Калькулятор` | Just the EXE. Local commands are in Russian. |
| Control apps or dictate offline | Download GigaAM v4 → Voice control or Dictate text | Russian speech pack, microphone and about 2 GB of free space for setup |
| Ask about the screen | Settings → API key, Codex CLI or OpenCode | A compatible vision model and a configured provider |
| Talk in another language | Settings → API key → Connections → Live WS → Save, then Live WS conversation | A compatible realtime audio endpoint, model, account and microphone |

**Live WS** can send microphone audio, screenshots and interface labels to your provider. Availability, languages and cost depend on the service. Avoid private documents during setup. Local GigaAM recognition and optional GigaEdge spoken replies are Russian only.

## Languages

The interface follows Windows by default. Russian systems use Russian, other systems use English. Built-in tips and overlay messages work offline in **English · Русский · 简体中文 · हिन्दी · Español · Português · Français · Deutsch · 日本語 · 한국어**. Hovering never calls an AI service. In Auto, cloud replies follow your request language.

<details>
<summary>See the ten status capsules rendered by WinDive</summary>

![WinDive listening status in ten languages, with the stop shortcut](docs/languages.png)

</details>

## Updates and verification

WinDive checks for signed updates in the background. To check now, open **Settings → Check for updates**. Quit with **Ctrl + Q** to apply a portable update, or choose **Update and restart** in the tray for a machine installation. The updater keeps the newest recognized rollback image and clears obsolete downloads.

For the first download, compare the EXE with [SHA256SUMS.txt](https://github.com/tatarsayyar/WinDive/releases/latest/download/SHA256SUMS.txt). The signed update manifest is separate from Windows Authenticode. This release has no Authenticode signature.

[What's new](https://github.com/tatarsayyar/WinDive/releases/latest) · [Windows source](clients/windows/src/windive/) · [Privacy and security](SECURITY.md) · [Third-party notices](THIRD_PARTY.md)

WinDive is an independent Windows project based on [Freefall](https://github.com/walidboulanouar/freefall), under the [MIT license](LICENSE). Upstream changes are reviewed separately. The app installs only signed WinDive updates.
