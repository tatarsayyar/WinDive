# WinDive · История выпусков / Release history

[Скачать актуальную версию / Download latest](https://github.com/tatarsayyar/WinDive/releases/latest) · [Русский](README.ru.md) · [English](../README.md)

На GitHub публикуется только актуальная стабильная сборка. Ранние экспериментальные версии удалены; актуальной точкой отсчёта служит серия **WinDive 5.2**. Даты указаны по UTC.

GitHub hosts the current stable build only. Earlier experimental milestones have been retired; **WinDive 5.2** is the clean production baseline. Dates are UTC.

## 5.2.17 · 2026-12-25

[fa87c50](https://github.com/tatarsayyar/WinDive/commit/fa87c50b22c504194dc1bbbe506708cc4550d549)

- **Мгновенный холодный старт (`194 мс`) и ноль фризов UI на запуске:** кэширование встроенного реестра моделей (`OnceLock` + проверка `(path, len, mtime)`) убрало 8–10× повторных криптопроверок RSA-2048/Ed25519; сканирование микрофонов WASAPI, поиск браузеров и прогрев режимов перенесены в фоновый поток вне UI.
- **Мгновенные переключения «Настройки ↔ Назад» (`30–35 мс`) и лёгкий вес (`5,8 МиБ` RAM):** пропуск неизменённых `SetWindowTextW`, кэш настроек без повторной расшифровки DPAPI, выделенный поток хука `Ctrl + Win`, double-buffering перерисовки и `BELOW_NORMAL` приоритет для локального ONNX.
- **Проверено по `nonlinear-ai-dev 9.4.0` Product Vitality Gate:** `260/260` Rust-тестов, `guard.py --frozen: status=ok`, подписанная лента автообновлений GitHub (`WinDive-Rust.json`, `models.json`, `models-routes.json`, `SHA256SUMS.txt`).

WinDive.exe SHA-256 `9BEBD3B600AB5D998324019314D57633D980DDB275A093580F30D38AD1474BCE`

## 5.2.15 · 2026-12-25

[d8737dc](https://github.com/tatarsayyar/WinDive/commit/d8737dcb5d85c3e2f6784cb04567ad18eaf31c9e)

- Универсальное ядро без прикладного хардкода: плавные кривые на любом холсте (`stroke`, `held=0`), односимвольные хоткеи при русской раскладке `РУС` без переключения языка, межоконный `focus_window`, многострочный ввод и скрытые `<textarea>` (Monaco, CodeMirror, Desmos, Mermaid).
- Аккуратное скрытие окна в системный трей по закрытию (`×`) и сворачиванию (`_`), подтверждённый локальный голосовой контур `GigaAM v4 + GigaEdge TTS` на ONNX и подписанная лента автообновлений GitHub (`WinDive-Rust.json`, `models.json`, `SHA256SUMS.txt`).
- Universal core with zero app hardcode: smooth freehand curves (`stroke`, `held=0`), single-letter hotkeys on non-English layouts without changing system language, cross-window `focus_window`, multiline and offscreen `<textarea>` input, clean tray hide on close/minimize, verified local `GigaAM v4 + GigaEdge TTS` ONNX voice loop, and signed GitHub auto-update feed.

WinDive.exe SHA-256 `5E558330B63D6B36347409DA68B2D055E9423DE5F2DD1402DEC885390502C3F3`
