# Third-party software in WinDive for Windows x64

WinDive adapts the Windows client, launcher, installer and Live runtime from
[Freefall](https://github.com/walidboulanouar/freefall). Copyright (c) 2026
Freefall contributors. Keep the [MIT license](../LICENSE) with the source and
the embedded notices in the portable executable. The MIT grant for Freefall
does not set the terms of every library shipped with it.

## WinDive speech components

The portable Rust executable includes the [GigaAM v4 streaming graph layout](../clients/windows/src/windive/giga/LAYOUT.md)
derived from [GigaAM](https://github.com/salute-developers/GigaAM) by Giga.
See the [GigaAM MIT license](../clients/windows/src/windive/giga/GigaAM-LICENSE).
WinDive downloads the checkpoint from Giga and the native CPU runtime from
[Microsoft's ONNX Runtime distribution on PyPI](https://pypi.org/project/onnxruntime/1.23.2/)
only when requested. The local speech folder retains the GigaAM license
and ONNX Runtime's LICENSE, ThirdPartyNotices.txt and Privacy.md.
When explicitly selected, the optional [Type](https://gigatype.app/) integration
reads a compatible GigaAM ASR graph and ONNX Runtime from an existing local
installation. The executable contains no Type model, vocabulary, runtime or
application files. Those components remain subject to their original terms.

The portable Windows app embeds the MIT license and [Rust component notices](../clients/windows/src/windive/notices.zip). Optional GigaEdge TTS has separate model notices, including Apache 2.0 terms for BERT. See the [speech pack inventory](../clients/windows/PORTABLE.ru.md).

[Historical MSI notices and inventories](https://github.com/tatarsayyar/WinDive/blob/v1.0.14/THIRD_PARTY.md) remain available alongside the source of those packages.
