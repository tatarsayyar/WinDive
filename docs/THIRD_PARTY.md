# Third-party software in WinDive for Windows x64

WinDive adapts the Windows client, launcher, installer and Live runtime from
[Freefall](https://github.com/walidboulanouar/freefall). Copyright (c) 2026
Freefall contributors. Keep the [MIT license](../LICENSE) with the source and
the embedded notices in the portable executable. The MIT grant for Freefall
does not set the terms of every library shipped with it.

## Components and optional downloads

The Windows application embeds [Rust dependency notices](../clients/windows/src/windive/notices.zip). The [MIT license](../LICENSE) applies to WinDive. Optional downloads have their own terms.

- [TinyASR](https://huggingface.co/TelegramMessenger/TinyASR) handles local Russian speech. The [recognizer package](https://github.com/tatarsayyar/WinDive/releases/download/v5.6.12/TinyASR-ru.zip) includes its own source and license. [Download and integrity check](../clients/windows/src/windive/voice/tiny.rs).
- [WinOCR](https://github.com/tatarsayyar/WinDive/releases/download/v6.3.0/WinOCR-ru-daemon.zip) supplies optional screen text recognition. [Package verification and Windows fallback](../clients/windows/src/windive/ocr.rs).
- Google speech recognition and speech synthesis are network services. Review [privacy and provider policies](PRIVACY.md) before enabling them.

The component URLs are pinned by the Windows client. For the application itself, use the [current stable download](https://github.com/tatarsayyar/WinDive/releases/latest/download/WinDive.exe).
