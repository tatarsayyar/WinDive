# WinDive · История выпусков / Release history

[Скачать актуальную версию / Download latest](https://github.com/tatarsayyar/WinDive/releases/latest) · [Русский](README.ru.md) · [English](../README.md)

На GitHub публикуется только актуальная стабильная сборка. Все ранние экспериментальные версии удалены — точкой отсчёта служит **`WinDive 5.2.17`**. Даты указаны по UTC.

GitHub hosts the current production build only. Earlier experimental versions have been retired — **`WinDive 5.2.17`** is the clean production baseline. Dates are UTC.

## 5.2.19 · 2026-12-25

[00138a2](https://github.com/tatarsayyar/WinDive/commit/00138a2a2ae6ae3604f195fc6abc2552c9c870dc)

- **Выбор режима по `Ctrl + Win`:** выделенное состояние «Выбор режима» с подсказкой «Скажите «Управление» или «Диктовка»» — без случайного переключения в управление голосом.
- **Одна чистая полоса диктовки:** убрана дублирующая плашка при запуске диктовки, устранены повторные потоки оверлея при `Alt + Tab`, устаревшие оверлеи очищаются при смене режима.
- **Надёжное сохранение текста в буфер при диктовке:** переключение окон (`Alt + Tab`), клик мимо поля или закрытие всплывающего окна сохраняют все продиктованные фразы в буфере обмена для мгновенной вставки `Ctrl + V` (поля паролей по-прежнему строго заблокированы).

WinDive.exe SHA-256 `69803B2DDE4798E29068FA723CADE62F29A01685473D6BE0F59A2CF33361C672`

## 5.2.17 · 2026-12-25

[fa87c50](https://github.com/tatarsayyar/WinDive/commit/fa87c50b22c504194dc1bbbe506708cc4550d549)

- **Мгновенный холодный старт (`194 мс`), переключение экранов (`30–35 мс`) и лёгкий вес (`5,8 МиБ` RAM):** кэш реестра моделей (`OnceLock` + `(path, len, mtime)`), фоновый старт WASAPI/браузеров, выделенный поток хука `Ctrl + Win`, double-buffering и кэш DPAPI без повторной расшифровки.
- **Универсальное ядро без прикладного хардкода:** плавные кривые на любом холсте (`stroke`, `held=0`), односимвольные хоткеи при русской раскладке `РУС`, межоконные цепочки (`focus_window`), многострочный ввод и скрытые `<textarea>` (Monaco, CodeMirror, Desmos, Mermaid).
- **Аккуратный системный трей, локальная речь и безопасность:** скрытие в трей по `×` / `_`, локальные `GigaAM v4 + GigaEdge TTS` на ONNX, шифрование API-ключей через Windows DPAPI (RouterAI, OpenCode Go, DeepSeek, Kimi K3.1, OpenRouter, Google, OpenAI, LM Studio) и подписанная лента автообновлений GitHub (`260/260` Rust-тестов, `guard.py --frozen: status=ok`).

WinDive.exe SHA-256 `9BEBD3B600AB5D998324019314D57633D980DDB275A093580F30D38AD1474BCE`
