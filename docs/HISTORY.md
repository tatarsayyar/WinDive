# WinDive · История выпусков / Release history

[Скачать актуальную версию / Download latest](https://github.com/tatarsayyar/WinDive/releases/latest) · [Русский](README.ru.md) · [English](../README.md)

На GitHub публикуется только актуальная стабильная сборка. Все ранние экспериментальные версии удалены — точкой отсчёта служит **`WinDive 5.2.17`**. Даты указаны по UTC.

GitHub hosts the current production build only. Earlier experimental versions have been retired — **`WinDive 5.2.17`** is the clean production baseline. Dates are UTC.

## 5.5.0 · 2026-12-26

- **Чистое облако бабла без чёрной таблетки:** в покое на прозрачном фоне висит только насыщенное облако (**красное** для управления, **коралловое** для диктовки, `0.195%` CPU / `3.43 MiB` RAM), полупрозрачная плашка с `■ ✕ +` появляется только при наведении или на 1,15 с при смене режима.
- **Голос и диктовка 120/100:** убрана ступенька AGC `3.2×→1.0×` (плавный stateful AGC), смягчён ZCR (`0.45`), улучшен ресемплер `24→16 кГц`, увеличена естественная пауза (`680 ms`) и добавлена чистка старых дублей паков GigaAM (`37/39` слов, `WER 5.13%` локально) + подключено опциональное облачное уточнение `gemini-3.5-transcribe` по 4-ключевому пулу Google (`2.2 с` на 23-сек монологе) с автоматическим откатом на локальный GigaAM офлайн.
- **RAM-очередь доставки диктовки:** кратковременный уход фокуса на не-текстовые окна (например, Калькулятор) больше не проглатывает фразу и не спамит «Верните курсор» — фразы копятся в памяти и вставляются по порядку при возврате в редактор.
- **`Gemini 4 Live` с непрерывностью:** включены `contextWindowCompression`, `sessionResumption` (`newHandle` подтверждён вживую), `LiveContinuity` и переподключение по `GoAway`/429 на следующий ключ пула (`935 ms`).
- **Универсальная многоходовка и браузерный CDP:** расширен детектор `multi_step`, в Google-каскад добавлены `gemini-4-helium` и `gemini-3.7-flash` рядом с `gpt-6-luna`, снят запрет `browser_read` в активном браузере, добавлена авто-эскалация при пустом `error` на 1-м ходе, а в `drive/cdp.rs` исправлен `Drop for Tab` (видимые вкладки сохраняются) и добавлено извлечение ссылок `LINKS`.

WinDive.exe SHA-256 `416F95904D6F35D302C5E9A6C0ACB2786473E59DDD649E297F652A08AB44459E`

## 5.3.2 · 2026-12-26

[6d1f782](https://github.com/tatarsayyar/WinDive/commit/6d1f782fda36a438e52210b53bb16bcec3ecbab0)

- **Eliminated Dictation Clipping (`voice.rs`):**
- **Fixed `Ctrl+Win` final-phrase cutoff drop:** raised `cutoff` & WAV flush loops from `26` to `44` silent frames (`DICTATION_END + DICTATION_EOU_TAIL + 2`) so stopping dictation mid-sentence never discards the last spoken words.
- **Fixed cold Frame-1 VAD noise-floor poisoning:** capped initial Frame-1 noise floor at `180.0` RMS (instead of `600.0`) and tightened the hotkey-click settle window to `80 ms` (`4` frames), preventing early cold speech from raising the VAD threshold to `1470+` and clipping opening words.

WinDive.exe SHA-256 `705950D0E02E8F2DFD7628658082DE8F27CDA99097A6912AFDF055F188549782`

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
