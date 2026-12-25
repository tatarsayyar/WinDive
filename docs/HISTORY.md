# WinDive · История выпусков / Release history

[Скачать актуальную версию / Download latest](https://github.com/tatarsayyar/WinDive/releases/latest) · [Русский](README.ru.md) · [English](../README.md)

На GitHub публикуется только актуальная стабильная сборка. Ранние экспериментальные версии удалены; актуальной точкой отсчёта служит серия **WinDive 5.2**. Даты указаны по UTC.

GitHub hosts the current stable build only. Earlier experimental milestones have been retired; **WinDive 5.2** is the clean production baseline. Dates are UTC.

## 5.2.15 · 2026-12-25

[d8737dc](https://github.com/tatarsayyar/WinDive/commit/d8737dcb5d85c3e2f6784cb04567ad18eaf31c9e)

- Универсальное ядро без прикладного хардкода: плавные кривые на любом холсте (`stroke`, `held=0`), односимвольные хоткеи при русской раскладке `РУС` без переключения языка, межоконный `focus_window`, многострочный ввод и скрытые `<textarea>` (Monaco, CodeMirror, Desmos, Mermaid).
- Аккуратное скрытие окна в системный трей по закрытию (`×`) и сворачиванию (`_`), подтверждённый локальный голосовой контур `GigaAM v4 + GigaEdge TTS` на ONNX и подписанная лента автообновлений GitHub (`WinDive-Rust.json`, `models.json`, `SHA256SUMS.txt`).
- Universal core with zero app hardcode: smooth freehand curves (`stroke`, `held=0`), single-letter hotkeys on non-English layouts without changing system language, cross-window `focus_window`, multiline and offscreen `<textarea>` input, clean tray hide on close/minimize, verified local `GigaAM v4 + GigaEdge TTS` ONNX voice loop, and signed GitHub auto-update feed.

WinDive.exe SHA-256 `5E558330B63D6B36347409DA68B2D055E9423DE5F2DD1402DEC885390502C3F3`
