**English**　/　[Русский](docs/README.ru.md)　·　[WinDive website](https://windive.sayyar.space/en/)　·　[Mirror](https://tatarsayyar.github.io/WinDive/en/)　·　[User guide](clients/windows/PORTABLE.en.md)

[![WinDive · Download voice control and dictation for Windows x64](docs/windive.png)](https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive.exe)

<p align="center">
  <strong><a href="https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive.exe">Download WinDive.exe</a></strong>
  &nbsp; · &nbsp; <a href="clients/windows/PORTABLE.ru.md">На русском</a>
  &nbsp; · &nbsp; <a href="https://github.com/tatarsayyar/WinDive/releases">Release notes</a>
  &nbsp; · &nbsp; <a href=".github/CONTRIBUTING.md">Build from source</a>
</p>

# Voice control for Windows

WinDive lets you open apps, switch windows, dictate text and point to on-screen controls by voice. The Windows x64 app runs from one portable Rust executable. Try a text command first, then add offline Russian speech or connect a multilingual voice model.

**Управление Windows голосом и диктовка на русском.** [Скачайте WinDive](https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive.exe), введите «Открой Калькулятор» и нажмите «Выполнить». Для первой команды микрофон и ключ API не нужны. [Подробное руководство →](clients/windows/PORTABLE.ru.md)

## From your first command to hands-free control

| I want to… | In WinDive | What it uses |
| --- | --- | --- |
| Open Calculator | Enter `Открой Калькулятор` under **Text command** and select **Run** | Local Russian commands |
| Click by number | Choose **Voice control**, say “Покажи номера”, then “Нажми номер пять” | GigaAM v4 on your PC |
| Dictate into an app | Choose **Dictate text**, click an input field and speak Russian | Offline speech recognition |
| Ask where to click | Connect a vision model, then ask “Show me the search box without clicking” | A screenshot and your configured AI provider |
| Speak another language | Set up **Settings → API key → Connections → Live WS**, save and start **Live WS conversation** | A compatible realtime voice service |

**Stop a session** with **Ctrl + Shift + Space** or the alternate shortcut shown in the window. Press **Ctrl + Q** to quit. Closing the window can leave WinDive running in the system tray.

## Offline speech and multilingual Live WS

Download GigaAM v4 inside the app for local Russian voice commands and dictation. Allow about 2 GB of free space for setup. GigaEdge spoken replies are optional. Both packs stay separate from the EXE.

Open **Settings → Language** to choose English or Russian for the interface. Pick a separate language for tips and replies. Built-in tips work offline and hovering makes no API calls.

<details>
<summary>See the status overlay in all 10 languages</summary>

English · Русский · 简体中文 · हिन्दी · Español · Português · Français · Deutsch · 日本語 · 한국어

![WinDive listening status and stop shortcut in ten languages](docs/languages.png)

</details>

In Auto, cloud replies follow the language of your request. Live WS can transmit microphone audio, screenshots and UI labels. Supported languages and fees depend on the provider. [Privacy and security](.github/SECURITY.md)

## Install and update

Run **WinDive.exe** from a writable folder or choose **Setup and tray → Install in Program Files** for a Start menu shortcut. Verify a manual download against [SHA256SUMS.txt](https://github.com/tatarsayyar/WinDive/releases/latest/download/SHA256SUMS.txt). The update manifest is signed separately. The EXE has no Windows Authenticode signature.

Automatic checks run in the background. To check now, open **Settings → Check for updates**. Quit the portable copy to apply the update, or choose **Update and restart** in the tray for a machine installation. WinDive keeps one recognized rollback copy.

---

[Windows source](clients/windows/src/windive/) · [Build checks](https://github.com/tatarsayyar/WinDive/actions/workflows/portable.yml) · [MIT license](LICENSE) · [Component notices](docs/THIRD_PARTY.md)

WinDive is an independent Windows project based on [Freefall](https://github.com/walidboulanouar/freefall). Upstream changes are reviewed separately. The app installs only signed WinDive updates.
