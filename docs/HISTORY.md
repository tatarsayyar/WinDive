# WinDive · История выпусков / Release history

[Скачать актуальную версию / Download latest](https://github.com/tatarsayyar/WinDive/releases/latest) · [Русский](README.ru.md) · [English](../README.md)

Ссылка выше ведёт на стабильную сборку. Архив TinyASR доступен в выпуске 5.6.12. Все ранние экспериментальные версии удалены — точкой отсчёта служит **`WinDive 5.2.17`**. Даты указаны по UTC.

The link above points to the stable build. The TinyASR archive remains available in release 5.6.12. Earlier experimental versions have been retired — **`WinDive 5.2.17`** is the clean production baseline. Dates are UTC.

## 6.4.0 · 2026-12-31

- **Исправление реальных сбоев режима управления, гибридный отказ без 30-с зависаний и быстрый запуск сайтов (`26 713` строк `.rs`, `122` юнит-теста):**
  - **Исключён физический ввод слова `Enter` в адресную строку (`brain.rs`, `drive.rs`):** усилены `RULES`, `normalize_object` заменён на `expand_object()` + `split_trailing_enter()` + `looks_like_url()` (автоматически раскладывает `"Enter"` / `"{Enter}"` / `"\n"` / `"https://...Enter"` / `submit:true` в чистый `[type, press("enter")]`), добавлен мгновенный локальный путь `quick_open_url()` (`< 100 мс` через `ShellExecuteW` без печати в адресную строку).
  - **Гибридный кросс-провайдерный failover без тайм-аутов (`brain.rs`, `brain/google.rs`, `drive/agent.rs`, `settings/registry.rs`):** введён бюджет `HttpBudget::Planner` (`11 с` вместо `25 с` ожидания одной модели), чередующийся каскад `planner_candidates()` (основная модель → лучший сохранённый альтернативный провайдер `GO`/`Google` → резервная быстрая модель → остальные DPAPI-провайдеры с `key_pool` cooldown), чёткий скриншот планировщика `1280px`, ретрай временного тайм-аута (`stagnant < 2`), немедленный выход по `step["finish"] == true` и актуальные ID Live-моделей (`gemini-4-live`, `gemini-3.8-live`, `gpt-realtime`).
  - **Надёжная 1-я команда в режиме управления и точный фоновый UIA (`main.rs`, `drive/window.rs`, `platform/win/ax/live.rs`, `voice.rs`):** сброс устаревшего `origin` вместо тихого отбрасывания явных команд (`!literal`) после переключения режима или `Ctrl+Win`, устойчивый `leave_window()` после «Сверни все окна», глубокая фоновая прокрутка `SetScrollPercent` (`0% → 16–33%` в Explorer и Settings), усиленный возврат фокуса `restore_fg(45ms)` при асинхронных popup-диалогах (`bg_ax invoke`) и добор `last_partial` при EOF в `voice.rs`.

WinDive.exe SHA-256 `6EDDA746DBC4C5E3F85AB508D8DCC13784EE4A95DBD5F59CDCA583BBF6092339`

## 6.3.0 · 2026-12-31

- **Закрытие реальных слепых зон по результатам 3-персонной слепой приёмки (Ребёнок, Взрослый, Пожилой; `26 498` строк `.rs`, `0` предупреждений кода, `122` юнит-теста):**
  - **Изолированные многосессионные вкладки `windive_browser` + кириллические/query URL (`drive/cdp.rs`, `agent_bridge.rs`):** заменена общая глобальная вкладка на изолированные сессии `session` (до 4 параллельных `BrowserContext`, `op=close` закрывает только свою сессию); разрешены percent-encoded UTF-8, `?` и `#` при сохранении жёсткой HTTPS/public-host/password защиты; `BG_DOM_JS` переведён на многострочное чтение `main/article/#mw-content-text`, чтобы служебные ссылки навигации («Войти») не отфильтровывали текст статьи.
  - **Фоновый UIA без кражи фокуса и оконный `bg_ax scroll` (`platform/win/ax/live.rs`, `drive/bridge.rs`):** добавлены RAII `LockSetForegroundWindow(LSFW_LOCK)` + восстановление `AttachThreadInput` на случай активации классическими Win32-провайдерами; добавлена фоновая прокрутка контейнеров UWP/XAML (`FindAll(TreeScope_Subtree, IsScrollPatternAvailable)` без указания `name`/`id` и стабилизация `after_pct`); `bridge_steps` возвращает `results` и не выставляет ложный `interrupted=true` в режиме `background=true`.
  - **Явная озвучка `windive_speak` и честный `windive_hint` (`feedback.rs`, `overlay.rs`, `agent_bridge.rs`):** `say_explicit()` всегда выполняет явный запрос озвучки (`google_tts` с офлайн-откатом на Windows SAPI); `windive_hint` поддерживает явные десктопные метки (`Ring`/`Arrow`/`Drag`) и возвращает честные `shown` и `excluded_from_capture`.
  - **Чёткий `winocr.exe --daemon` и пакет `WinOCR-ru-daemon.zip` (`winocr/src/main.rs`, `ocr.rs`):** повышены `max_candidates` (`48 → 128`), `limit_side_len` (`1280 → 1600`), лимит строк (`40 → 80`) и опубликован модельный пакет `WinOCR-ru-daemon.zip` в релизе `v6.3.0` (пины `v5.6.12` и `v5.7.1` не тронуты).
  - **Голосовой зонд `--lab-voice-wav` (`livecheck.rs`, `runtime.rs`):** закрыта живая проверка многопаузной речи (2,0 с тишины) и быстрой разговорной речи в `desktop-lab`.

WinDive.exe SHA-256 `FD40043B2BD42FBE44631AB0E252216811D4401736ED07DE13B2925A863F2C34`

## 6.2.0 · 2026-12-31

- **Тонкое ядро (`Thin-Core Halving`, `47 956 → 26 508` строк `.rs`, `−44,7%`, `0` предупреждений):**
  - Удалены Tier 2 и легаси-ветки (`media/`, `excel/`, `lab/`, `ui/tour.rs`, `ui/coach.rs`, `ui/catalog.rs`, `ui/tips.rs`, `live_fast.rs`, `brain/stream.rs`, `brain/cascade/`, `overlay/showcase.rs`, `::choose`), оставлено единое чистое API / Google Live + MCP ядро (`WinDive.exe` уменьшен до `7,00 МиБ`).
- **Быстрое зрение, фоновый UIA и 60 Hz спинной мозг:**
  - **`winocr.exe --daemon` (`ocr.rs` + `winocr/src/main.rs`):** постоянный ONNX OCR-демон с 60-с idle TTL, Job-объектом (`0` сирот) и автоматическим откатом на `--bgra`; тёплый кадр **`34,18 мс`** (в 7× быстрее целевого порога `250 мс`).
  - **Фоновые нативные `UIA Patterns` (`bg_ax`, `platform/win/ax/live.rs` + `drive/bridge.rs`):** синхронное выполнение `invoke` / `toggle` / `select` / `expand` / `collapse` / `set_value` / `scroll` в фоновых окнах без перехвата системного фокуса (`focus_steals == 0`, fail-closed на паролях/read-only/offscreen).
  - **`SpinalTracker` + опциональный `PT_PEN` RAII `PenGuard` (`drive/spinal.rs`):** 0-токенный 60 Гц трекер (`color_centroid` + `16×16` SAD + `AlphaBeta`-предиктор скорости для `follow` / `intercept_click` / `track_key`, `<= 5 с`, `Esc × 2`, `held == 0`) и `CreateSyntheticPointerDevice(PT_PEN)` с безопасным откатом на `SendInput`.
- **1-RTT Gemini Live, 16-шаговый `Voice Undo` и потоковый TTS:**
  - Убран 2-RTT барьер `observe_ui → act` в `drive/agent/live.rs`; добавлен 16-фразный стек `Voice Undo` (`VecDeque`, подтверждён 2-шаговым живым откатом в `RICHEDIT50W`) и предзагрузка следующего предложения в потоковом TTS (`feedback.rs`).
  - Затянуты потолки [perf_baseline.json](../clients/windows/packaging/perf_baseline.json) (`max_rs_lines <= 27 000`, `idle_ws_mib <= 36.0`, `idle_priv_mib <= 6.5`, `ocr_warm_ms <= 250.0`), перегенерирована галерея (`gallery.ps1 -Check` PASS), пройдена независимая слепая 1-shot приёмка Codex Astra 6.3 (`PASS`, `retries: 0`).

WinDive.exe SHA-256 `F7D99F9D24255C7D2B5C4AE2D61FEB2AAE5CAD57F0404800B34C145E7B339424`

## 6.1.0 · 2026-12-31

- **Живая проводка `Voice 2.0` в трей и настройки:**
  - **Офлайн-демон `Always-On KWS` (`voice/kws.rs` + `ui.rs`):** подключён к простою трея через событийный shared-mode WASAPI (`Capture`), автоматически останавливается при старте голосового сеанса, перезапускается по завершении и чисто гасится при выходе (`<= 25 мс`, `0` сети и `0` спавнов `tinyasr.exe` в тишине); статус `kws` выведен в `windive_status`.
  - **Переключатели в меню «Звук и клавиши» (`ui/hotkey.rs`):** добавлены наглядные пункты для **Звуки-отклики (Earcons)**, **Озвучивать дельту экрана (`narrate_delta`)** и **Always-On прослушки кодового слова (офлайн, TinyASR)**.
- **Фоновый браузер, живой `Voice Undo` в `RICHEDIT50W` и сжатие ядра:**
  - **Полный фоновый цикл `windive_browser` (`drive/cdp.rs`):** добавлен `op="scroll"` (`mouseWheel` в фоне с `0` краж фокуса ОС) и единый контракт `background=true` на всех операциях (`nav`/`read`/`scroll`/`act`/`tab`/`close`).
  - **Живая проверка `Voice Undo` (`VK_BACK`) в отдельном PID `RICHEDIT50W` (`livecheck/richedit.rs`):** подтверждено точное стирание последней продиктованной фразы без потери предыдущего текста и с `held == 0`.
  - **Perf Ratchet и сжатие:** удалён устаревший монолитный `--live-check` из `livecheck.rs` (`−212` строк), затянуты потолки [perf_baseline.json](../clients/windows/packaging/perf_baseline.json) (`idle_ws_mib <= 38.0`, `idle_priv_mib <= 7.0`, `mcp_status_ms <= 10.0`, `max_rs_lines <= 47954`).

WinDive.exe SHA-256 `4053E87E78482A9F2909377118995287AFBB307CD8254D7135AC0E84241DBF86`

## 6.0.0 · 2026-12-31

- **Речь 2.0 и надёжность диктовки (СИ-1 + СИ-2):**
  - **Чистый старт и конец каждой фразы:** исправлена потеря коротких однословных фраз на `EOF` (`TinyASR` 400 мс тишины на дочитку буфера), не-отравляющий дренаж после обрыва Google Live (`draining`), защита от дублей на `ё/е`/падежных ревизиях (`Prefix::advance`/`covered`/`fuzzy_tail`) и удержание `hold=2` от утечки субслов.
  - **Контекстный словарь (`voice/vocab.rs`):** активный заголовок/процесс окна + пользовательские термины через MCP (`vocab`) подмешиваются в Google Live `customVocabulary`, `windive_status` и `windive_inbox` с фильтрацией секретов.
  - **Голосовой `Undo`, 4 настраиваемых кодовых слова, Earcons и opt-in Always-On KWS (`voice/kws.rs`):** `control_word`/`pause_word`/`agent_word`/`undo_word`, откат последней фразы через `VK_BACK` (без `Ctrl+Z`), чистые Rust-earcons и `narrate_delta` в `feedback.rs`, опциональный сверхлёгкий `Always-On` KWS с `0` сетевыми запросами и `0` запусками `tinyasr.exe` в тишине.
- **Зрение 2.0 и фоновая работа ОС (СИ-2 + СИ-3):**
  - **UI Fusion Graph (`fusion.rs`), Foveated 2× Zoom и `diff_rect + ocr_delta`:** слияние UIA + OCR по `IoU >= 0,45` в единые цели `#1..#60`, поддержка `target="#N"` и `diff=true` в `windive_act` с 2× апскейлом мелких кропов (`< 180×120`) в `ocr::scan_crop`, масштабирование на `downscale_ref` вместо nearest-neighbor.
  - **Фоновый управляемый Chromium (`windive_browser`) и фоновый WGC `CreateForWindow` (`windive_see(hwnd=...)`):** навигация, чтение `@b1..@b60` и действия в фоновой вкладке с `0` краж фокуса ОС; захват фоновых окон через `IGraphicsCaptureItemInterop::CreateForWindow` с честными флагами `{can_bg_capture, can_bg_act, needs_foreground}`.
  - **OS-Native безопасный `windive_fs` и активная процедурная память `SurrealKV pitfall`:** чтение файлов до `4 KiB` без оболочки с жёсткой блокировкой `.env`/`.dpapi`/UNC/reparse/секретов; автоматическая запись `fail → recover` (`kind="pitfall"`) и подсказки первого хода без нарушения неизменного системного префикса.
  - **60 Hz / 30 Hz RDP Spinal Cord (`drive/spinal.rs`):** единый исполнитель плавных кривых `Catmull-Rom` на `CreateWaitableTimerExW(HIGH_RESOLUTION)` с буфером задержанных RDP-эхо в `monitor.rs`, защитой `<= 5 с`, `Esc × 2` и гарантией `held == 0`.
- **Самодиагностика, живой `RichEdit`-зонд и сжатие ядра (`−2 125` строк `.rs` vs `5.8.1`):**
  - **Нелинейный регистратор аномалий (`diagnostic.rs`)** + независимый `RICHEDIT50W`-тест (`livecheck/richedit.rs`) + мгновенное завершение MCP на `EOF`.
  - **Удаление легаси и Perf Ratchet (`perf_baseline.json`):** вырезаны `Decision 2`, мёртвый код GigaAM/`models.json`, v1 Excel/форм-парсер и старые `lab/{full,soak,interrupt}.rs` при сохранении Ed25519-подписи и совместимости с `TinyASR` (`v5.6.12`) и `WinOCR` (`v5.7.1`).

WinDive.exe SHA-256 `A0CA5DBE6263FBADE3B324F8ADBC99D8C690D15A8A2B72AC78738E2E08A311D8`

## 5.8.1 · 2026-12-30

- **Стабильность старта/выхода, ноль фантомной печати на `Ctrl+Win`, быстрый `WinOCR`, параллельный MCP и полная ротация ключей Google:**
  - **Чистый старт и выход:** добавлен флаг `SHUTTING_DOWN` в `voice/tiny.rs` и повторный `tiny::shutdown()` после остановки `JOB` в `WM_DESTROY` (ноль сирот `tinyasr.exe`); `tray::invalidate()` перед `sync()` в `WM_TIMER(RETRY)` и `TaskbarCreated` восстанавливает пропавшую иконку трея; повторный `Ctrl+Win` принудительно сбрасывает зависший `Mode::Stopping` (> 3 с).
  - **Ноль самопроизвольной печати на `Ctrl+Win`:** синхронизация модификаторов `Chord::sync_mods(live_ctrl_win())` + сброс застрявших битов `others` после RDP/UAC; подавление 100 мс клика клавиш на старте живого микрофона; запрет 8× усиления тишины до начала речи; жёсткий VAD-гейт `gate.voiced >= 2 && gate.onset.is_some()` на `final`; возвращён в прод фильтр `rnnt_noise_hallucination()`.
  - **Безопасный `RichEdit`:** микропакеты откалиброваны на `2` Unicode-скаляра / `4 мс` (`platform/win/input.rs`).
  - **Быстрое зрение, параллельный MCP и разделённый UIA:** даунскейл BGRA до `1280px` перед передачей в `winocr.exe` pipe с обратным пересчётом экранных `rect`; параллельные read-only вызовы MCP внутри одного stdio-клиента (`serve()`) и отправка в `CAMERA` вне mutex; разделение фонового UIA `Watcher` и выделенного потока `WinDive-UIA-Act`; кэш `IUIAutomationCacheRequest` на потоке в `duplex.rs`.
  - **Ротация всех ключей Google и гигиена:** `Cascade::decision()`, `stream::classify()`, `google_file()` и `google_tts()` подключены к `key_pool` с разделением сбоев ключа (`429/401/403`) и модели (`5xx/timeout`); пересоздание D3D11 `readback` при смене разрешения в `capture.rs`; проверка `ws.can_write()/can_read()` в CDP `session_browser.rs`; дедупликация рёбер `HashSet` в `memory.rs`.

WinDive.exe SHA-256 `903B4629D2CBEB30B42E6E1CDDB60B04C0DD9948B5B613A27A5DFDAF3D68DF73`

## 5.8.0 · 2026-12-29

- **Мгновенная и непрерывная диктовка без потери и дублей слов:**
  - **Микропакеты RichEdit (`4` символа / `2 мс`):** `platform/win/input.rs` и `duplex/witness.rs` заменили посимвольный набор `15 мс/символ` в `RichEdit` на микропакеты по 4 Unicode-символа с кэшированием режима ввода в `Recipient` и без повторных `OpenProcess` на каждый пакет (сохранены `EM_GETPASSWORDCHAR`, парность событий и `Esc × 2`).
  - **Устойчивое восстановление микрофона (RDP / Bluetooth / офлайн):** устранён конфликт смены `epoch` между `voice/capture.rs` и `voice/transcribe.rs`, убран дублирующий серийный COM pre-check `voice::check_input()`.
  - **Целостность фраз и сокета:** `WinHttpWebSocketShutdown` вместо гонки `Receive`/`Close` в `brain/socket.rs`; защита от дубля при ревизии окончания уже набранного слова (`Prefix::advance`) и от потери последнего слова на шумном микрофоне (`150 RMS`, сброс `await_final` на живых интеримах Google + `FINAL_WAIT_STREAMING=2000 мс` + `fuzzy_tail()`); починен показ предупреждения о расхождении (`live_mic`).
  - **Чистый фон и быстрый старт:** фоновый UIA `Watcher` отключается при голосовом переходе `Управление → Диктовка`; дедупликация `Shell_NotifyIconW` в трее; одноразовый прогретый `TinyASR` (`Standby` с TTL `60 с` и `shutdown()` на выходе, сохраняющий чистый EOF-контракт).

WinDive.exe SHA-256 `0B9B91D779C08B37F5D095F0583AA980022918458FC1AC7CBDD7F3B9BB4B92DC`

## 5.7.3 · 2026-12-29

- **Ускорение всех 4 основных блоков по результатам глубокого аудита (голос, зрение/OCR, мозг/Live/агент, память/мост):**
  - **Голос и диктовка:** Google Hybrid VAD переведён на `AdaptiveVad` (`quiet >= 11`, `220 мс`) вместо жёсткого `55 RMS` (−0,6…1,2 с на конце каждой фразы на реальных ноутбучных/RDP-микрофонах); `possibly_code` больше не замораживает 1–2-буквенные русские слова (`«я»`, `«в»`, `«на»`, `«не»`); отключён фоновый UIA-краулер в чистой диктовке; `PostMessageW` будит UI за `< 1 мс`; мгновенный стоп при тишине/старте и асинхронный drop сокета; кэш DPAPI-профилей и `ui_route` по `(len, mtime)` (−12–16 вызовов `lsass.exe` на команду); COM-инициализация `microphones()` и бесшовный `WaitForSingleObject` в WASAPI.
  - **Мозг, каскад, Live, агент и `SurrealKV`:** исправлен пропуск первого резерва в `Reserve::next`; в Live включён failure-scope split на `5xx`/таймаут (без `4 × 12 с` перебора ключей) и сохранён ключ для `sessionResumption` на `GoAway`; Google Free больше не отравляет `FAILURES` в `stream::respond`; снят жёсткий потолок WinHTTP `12,5 с` для `Standard` и добавлен маркер `daily` при 429; убраны двойной JPEG-кодек, лишние `wait(140)`/`260 мс` и пустой `fsync` при открытии `SurrealKV`.
  - **Зрение, OCR, захват и MCP-мост:** кэш SHA-256 для `40 МБ` `WinOCR` по `(len, mtime)`, исключён повторный Windows OCR на пустом холсте, `CAMERA` держит D3D11/WGC тёплым 60 с без утечки второго потока, многопоточный именованный канал (`nMaxInstances=8`) не блокируется на 60-секундном `windive_wait_change`, `capture.rs` сократил ожидание статичного кадра `18 → 4 мс`, `probe.rs` отсеивает скрытые окна до DWM и использует стек `[u16; 512]`.

WinDive.exe SHA-256 `453490B0606D7B51C97AA450837DD2C62FD0BA2297A2991528F46339E38BED68`

## 5.7.2 · 2026-12-29

- **Быстрый гибрид диктовки без тормозов (−0,5…1,4 с на фразе + −150…400 мс на каждом слове):**
  - Исправлен стартовый баг `Link::reconnect`: фоновое подключение Google WS больше не сбрасывается в 15-секундный бан, если вы начали говорить сразу после `Ctrl + Win`, а чисто подхватывается между фразами через `ready_cloud` (дедлайн `4,5 с`).
  - Убрано преждевременное закрытие Google WS при локальном срабатывании `TinyASR` (`ws.poll()`), удержан 1-словный буфер стриминга вместо 2-словного (`Prefix::advance`), ускорен коммит пауз (`220 мс`) и `FINAL_WAIT` (`850 мс`).
  - Вырезан шторм UIA + `250 мс` spin-wait + `45 мс` sleep на каждом слове потоковой диктовки в Electron/Chrome/Telegram/Word (сохранена 1 проверка пароля/фокуса перед вводом и `fast_valid()` между пакетами `SendInput`).
  - Исправлен сбой `FAILED` при обычной остановке диктовки (`Ctrl + Win`) на фоновом шуме + кэширование SHA-256 проверки `TinyASR` по `(len, mtime)`.

WinDive.exe SHA-256 `98E3403CC53D3D5BE9D0CF380A4F79F0EF64AB391A0EF204322358644BD6640A`

## 5.7.1 · 2026-12-29

- **WinOCR (кириллический OCR в 1 клик):** добавлен опциональный локальный пакет `WinOCR-ru.zip` (20,2 МиБ, `oar-ocr` + `ONNX Runtime` AVX2 + `PaddleOCR v5 Cyrillic`) с жёсткой проверкой SHA-256 и переключателем в меню «Звук и клавиши». На слепых окнах (`UIA ≤ 4`) распознаёт кириллицу и латиницу за ~1,7 с при 0 МиБ фоновой RAM, с автоматическим откатом на `Windows.Media.Ocr`.
- **Однодыхательная активация команд:** исправлена ранняя отсечка частичного кодового слова («Ракомакафо, открой браузер…») в параллельном арбитре Google WS + TinyASR — теперь фраза-команда на одном дыхании передаётся целиком, при сохранении мгновенной остановки по «стоп».
- **Параллельный гибрид ASR проверен вживую:** подтверждена работа `Google Transcribe Live 1` + горячий `TinyASR` с бесшовным перехватом при обрыве Google посреди фразы (`0` дублей).
- **Память `SurrealKV 1.4.0` (`windive_memory` MCP)** и облегчённый живой профиль (**37,0 МиБ** WS / **6,0 МиБ** Priv в простое).

WinDive.exe SHA-256 `DE4FADF98957C2B098ACEBC1852EAE4D07F07495634BCD62E24D6EED1DF64E7F`

## 5.7.0 · 2026-12-29

- В окнах с четырьмя или менее элементами UI Automation WinDive локально читает надписи с кадра. `windive_see` получает текст и границы строк, агент — центры надписей. Используется Windows.Media.Ocr, предусмотрено подключение отдельного `winocr.exe`.
- При включённом TinyASR локальное распознавание работает параллельно с Google. После временного сбоя WinDive может вернуться к Google между фразами. Режим «Только офлайн» работает локально.
- Инструмент MCP `windive_memory` сохраняет факты, предпочтения, навыки и связи в SurrealKV. Идентификаторы сессий записываются транзакционно. Исходный `agent-session.json` сохраняется для отката.
- Исправлено ожидание `ERROR_PIPE_BUSY` при быстрых последовательных вызовах MCP. Удалены неиспользуемые модули GigaAM, GigaEdge и старых подсказок.

WinDive.exe SHA-256 `4BDE477EA92BC83149335A608361545B660441651298236381092A3A7E16996A`

## 5.6.12 · 2026-12-29

[49d2823](https://github.com/tatarsayyar/WinDive/commit/49d2823502401169052d959ebddc84296a117263)

- Пока Google распознаёт речь, локальная модель не загружается. Если соединение не установлено за 1,8 секунды, оборвалось или в начале новой фразы повторяется предыдущая, WinDive может переключиться на TinyASR до конца сеанса.
- Для перехода хранится до 16 секунд текущей незаконченной фразы в памяти. При конфликте с уже набранным текстом WinDive просит проверить фрагмент. Диктовка не перепечатывается вслепую.
- Голосовые команды обрабатываются по окончательной фразе. Исправлена озвучка служебной инструкции. Синтез речи Google требует сети и доступной квоты.

WinDive.exe SHA-256 `E1006C7E525BDDE37E1E1421888A8E961439C73CA0B7BDE6F2B0C4395BB1B52B`

## 5.6.11 · 2026-12-28

[2940edd](https://github.com/tatarsayyar/WinDive/commit/2940edd996c7837876038f349ddd512fb54878cf)

- **Ctrl + Win.** В режиме диктовки законченные слова, совпавшие в последовательных ответах Google, передаются в активное поле ещё до конца фразы. Оставшиеся слова добавляются при окончательном распознавании. Последние слова могут появиться с задержкой. Уже набранный текст WinDive не стирает при смене гипотезы.
- **Диктовка ↔ Управление.** Произнесите «Ракомакафо» отдельной фразой, дождитесь смены режима и дайте команду. Для возврата в диктовку произнесите кодовое слово снова. Голосовые команды обрабатываются после окончательного распознавания.
- Распознавание Google требует ключа, подключения к интернету и разрешения передачи аудио. В бесплатном тарифе данные могут использоваться для улучшения сервисов Google. Избегайте конфиденциальных данных.

WinDive.exe SHA-256 `521E507D56ADC962636E925FEDC816860EC5EA158F474AC0EA0B4F686BCF54A2`

## 5.6.10 · 2026-12-28

[0cfc33e](https://github.com/tatarsayyar/WinDive/commit/0cfc33e1240092217546b52a6e7fbf7a76ee0c93)

- Ctrl + Win и голосовые команды используют Gemini Transcribe Live. Диктовка объединяет части фразы до паузы. Соединение обновляется в тишине.
- Озвучка через Gemini TTS с голосами Kore и Puck. Расшифровка файлов через Gemini Transcribe.
- Для речи больше не нужны локальные пакеты и загрузка модели в память. Старая установка может сохранить файлы предыдущей версии. Базовые текстовые команды остаются доступными без интернета.

WinDive.exe SHA-256 `1CBDB548C0AE524E4775446CBA477B455770BB07C6C048286ABC82C77ED0E001`

## 5.6.9 · 2026-12-28

[1007742](https://github.com/tatarsayyar/WinDive/commit/10077422ae35135111a20490baf0f49c7238c8fe)

- Signed stable release WinDive 5.6.9 (`WinDive.exe`, 7.7 MB).

WinDive.exe SHA-256 `7CB66916968A59C89FDEE0CC44D8781601E9CB98431BD4F663E50BE6DED748F0`

## 5.6.8 · 2026-12-28

[f514d95](https://github.com/tatarsayyar/WinDive/commit/f514d9553fbdc1ecff450c6e3c4c91870f94bb16)

- Signed stable release WinDive 5.6.8 (`WinDive.exe`, 7.5 MB).

WinDive.exe SHA-256 `78684AF0D5474117DCD295CA5A4F0D28809D57D9BCFB87B163F48FB758D3BD3B`

## 5.6.7 · 2026-12-28

[cc6fd4f](https://github.com/tatarsayyar/WinDive/commit/cc6fd4fa633c95050d31c13f73dd7bc13cf348be)

- При старте диктовки WinDive запоминает поле ввода. При краткой потере фокуса он ждёт его восстановления в исходном окне до 950 мс. Если отправка уже началась, программа не вводит фразу повторно.
- Когда поле недоступно, WinDive предупреждает о резервном копировании при обычной остановке. Защищённые поля и отмена исключены.
- У GigaAM v4 RNN-T остались те же веса FP32. На 16 записях Google FLEURS все расшифровки совпали с 5.6.6. В фоновом тесте на MOEX-WIN медиана частной памяти снизилась с 1005 до 978 МиБ, число потоков с 9 до 7, время CPU со 111,6 до 94,2 с. Медианная задержка после речи составила 654,5 мс против 652,5 мс. Результаты относятся к отдельному процессу проверки речи.

WinDive.exe SHA-256 `927DB0BEC87F0A347D76DFD2ED38C9277EF1297F76D36A34070C08C922CEB0C9`

## 5.6.6 · 2026-12-28

[734401d](https://github.com/tatarsayyar/WinDive/commit/734401db53104ee41b8f5c734ca0b4712fb812cf)

- Dictation now checks a replacement at the actual selection instead of subsequently requiring an append. The same input is never retried. Focus, password and stop guards are unchanged.
- GigaAM keeps the full-precision streaming encoder. Only this graph uses a parallel pool. Frontend, decoder and joint run on their caller thread.
- Adaptive input gain for quiet speech, a noise-dependent onset floor and shared 16 kHz frames. A positive end-of-utterance signal can now finish dictation after 540 ms of quiet. Uncertain pauses retain the longer window.

WinDive.exe SHA-256 `061F5A2C4DD628198782AE44942783FDC207FF46EFB6B37A415C43D8D6247FF7`

## 5.6.5 · 2026-12-28

[77fdedf](https://github.com/tatarsayyar/WinDive/commit/77fdedfeb023a0ab3bd278341913ff65911a4d68)

- Signed stable release WinDive 5.6.5 (`WinDive.exe`, 7.5 MB).

WinDive.exe SHA-256 `F4A5F3F563749A716957C57E1D894CF0548B88B3DD636F650BAF66C5C7AD8B57`

## 5.6.4 · 2026-12-27

- **OpenCode App + CLI без подписки (`$0,00`) с динамическим выбором лучших бесплатных моделей:** автоматическое обнаружение `opencode-cli.exe` внутри OpenCode Desktop App и глобального npm CLI (`@opencode/cli`), глобальная регистрация MCP (`windive --mcp`), динамический выбор лучших бесплатных `opencode/*-free` моделей из `opencode models` без хардкода — по умолчанию последний бесплатный **DeepSeek** (`opencode/deepseek-v4.1-flash-free`), по запросу `muse` / `мьюз` — последний бесплатный **Muse** (`opencode/muse-ember-1.1-free`), никогда платный `opencode-go/*`.
- **Постоянная память чата OpenCode (`ses_...`):** добавлена поддержка `sessionID` и символа `_` в `valid_id()`, закрытие `stdin` (`Stdio::null()`), парсинг `type="text"` → `part.text` и передача `--session ses_...` (общая память между WinDive, OpenCode CLI и OpenCode Desktop App).
- **100% бесплатный контур (`0 ₽`, без карты):** в режиме Google Авто (`agent_mode=0`) сложные многошаговые задачи (веб-вкладки, игры, рисование) автоматически уходят сначала в бесплатный **OpenCode Free** → **Antigravity Free** (`$0,00` подтверждено вживую: 2/2 статьи на Space.com, Muse MCP `8,1 с`, память `ses_...`, `0` вызовов `opencode-go/*` и OpenAI).

WinDive.exe SHA-256 `8EAEE8FF4723ECE5A03D9CCD01D993F1598B3BA153511B865954CDF4E4FA2984`

## 5.6.3 · 2026-12-27

- **Чистый режим «Google Авто · Бесплатно» (0 ₽, без OpenCode Go и без OpenAI):** при выборе Google AI Studio работают только 4 быстрые бесплатные модели × до 4 ключей = 16 бесплатных слотов (`gemini-3.5-flash-lite → gemini-flash-lite-latest → gemini-3.1-flash-lite → gemini-3-flash-preview`, `level="none"`), полностью убраны утечки в OpenAI/RouterAI как из vision-каскада, так и из `google-live` (подтверждено вживую в смешанном профиле: `0` вызовов OpenAI и OpenCode Go).
- **Авто-маршрутизация по типу запроса + постоянные чаты `Antigravity` и `Codex`:** простые команды и вопросы экрана идут на быстрый бесплатный Google (`1,1–1,4 с`/ход, нормализация `answer.text → value` в `contract.rs`), а сложные многошаговые задачи (много вкладок/статей, игры на победу, рисование) автоматически передаются в постоянный чат `Codex` / `Antigravity` через MCP (добавлены `--mode auto --dangerously-skip-permissions` для `agy.exe`; подтверждено вживую: память постоянного чата Antigravity + авто-передача веба `2/2` статей на Smithsonian Magazine без префикса).
- **Выносливость `Gemini 4 Live` на 10–20 минут:** разделены счётчики `GoAway` (до 24 бесшовных переподключений по `sessionResumption` + 4 ключам) и ошибок; подтверждён непрерывный **10-минутный** живой прогон `600,0 с` (`HTTP 101` за `660 мс`, RAM ровно `76,5–78,1 МиБ`, `0` ложных пауз микрофона, `Esc × 2 → exit=0`).

WinDive.exe SHA-256 `8BBFE343EFA2208A1D7D0964B3637BD8A171201AC5D3EE6CA03D1BA4A381CD28`

## 5.6.2 · 2026-12-27

- **Бесплатный режим без банковской карты (`Google Gemini · Бесплатно (AI Studio)`):** убран `HTTP 400` (`responseJsonSchema` overflow) в `brain/google.rs` (**26/26 `HTTP 200`** вживую), собрана проверенная бесплатная цепочка `gemini-3.5-flash-lite` (`1,29 с`/ход, Блокнот `51/51` за `9,1 с`) → `gemini-3-flash-preview` (`2,59 с`/ход, Блокнот `57/57`) → `gemini-3.1-flash-lite` с ротацией 1–4 бесплатных ключей через запятую + бесплатный голосовой `gemini-4-live` (`606 мс`, `exit=0` по `Esc × 2`).
- **OpenCode Go (`$10/мес`) с `deepseek-v4.1-flash` + `kimi-k3.2-flash`:** добавлена мультимодальная `kimi-k3.2-flash` в `GO_MODELS` и чистый Go-каскад без автоматического слива в платный OpenAI (по живому A/B: `deepseek-v4.1-flash` медиана `1,90 с` и `0` отклонённых планов; `kimi-k3.2-flash` `2,96 с`, обе `HTTP 200`).
- **Долгосрочные «мозги» по префиксу (`агент, ...` / `кодекс, ...` / `антигравити, ...`):** прямой запуск встроенного `agent_bridge` (MCP `windive_see` / `windive_act` / `windive_wait_change`) даже при `agent_mode=0`, с `--trust` и `--approve-for-me` для `codex exec` (подтверждено вживую `PASS`, `exit=0`).
- **Микрофон RDP без ложных пауз:** удалён 800-мс триггер `interrupted_pcm` в `voice/capture.rs` — **0** ложных «Пауза. Жду восстановления микрофона.» при паузах речи на RDP.
- **Саморасширяющееся интерактивное окно ответа:** убраны 7-строчный потолок и надпись «Полный ответ в WinDive», ширина расширяется до `720px`, высота до `72%` экрана с авто-переворотом вверх при нехватке места снизу, быстрый ревил `90 мс` без 70% паузы.

WinDive.exe SHA-256 `85E69285158199DDCC24894272FC3C67496CC3FD7FA832EE5B6C7A5B035E26B3`

## 5.6.1 · 2026-12-27

- **Честная многоходовка без раннего `FALSE_DONE`:** в резервном каскаде (`brain/cascade.rs`) пространственные планировщики (`gpt-6.1-terra`, `gemini-4-helium`, `gemini-3.7-flash`) подняты выше быстрого zero-reasoning `gpt-6-luna`; при проверке завершения (`done_verified`) на многошаговых задачах включается авто-эскалация и контроль реально выполненных действий (Блокнот `48/48`, MIT News `2/2` вкладки, MS Paint 4 элемента zero-shot подтверждены вживую на видимом столе `Default`).
- **Стабильный `Gemini 4 Live` на RDP и живой голосовой ответ:** таймаут тишины RDP поднят с `6 с` до `45 с` (`0` ложных пауз микрофона за `23,5 с` тишины), в `--task "::live ..."` включён реальный голосовой вывод через WASAPI (`peak 0.6004`, `observe_ui` + `act` `33/33`), а отмена по `Esc × 2` фиксируется чисто как `canceled` (`held=0`).
- **Локальный быстрый запуск без ИИ:** `quick_open_app` очищает вежливые вставки и запятые («Запусти, пожалуйста, Блокнот», «Открой для меня браузер») — запуск приложений за `263–876 мс` без облака.

WinDive.exe SHA-256 `A2F17427E6ACD4DA232721D7595E5CF91D84A635759E0A2A088497A9F1B0B4D3`

## 5.6.0 · 2026-12-26

- **Стабильность без зависаний и спама (`-130` нетто-строк):** убран блокирующий сетевой вызов STT из горячего аудио-потока `Gate::feed()` (мгновенный офлайн GigaAM v4 без фризов микрофона), полностью вырезаны навязчивые длинные баннеры «скажите Ракомакафо» и 9,5-секундные повторы уведомлений, добавлено чистое закрытие старой копии WinDive при обновлении/запуске нового бинарника.
- **Мгновенный локальный запуск приложений и браузеров:** естественные русские формулировки («Открой мне браузер», «Открой пожалуйста калькулятор / яндекс / хром / телегу») запускаются за `< 450 мс` без ИИ и без облака.
- **Диктовка и быстрые команды:** автоматический пробел при дописывании в непустое поле (`duplex.rs`), стабилизация локальных хоткеев (`120 мс` после `Alt+Tab`/`Ctrl+W`, `30 мс` после `Ctrl+A`/`Ctrl+C`).
- **`Gemini 4 Live` и многоходовка:** исправлен парсер `live_plan()` (принимает `"memo"` рядом со `"steps"` — физическое действие `observe_ui` → `act` проходит с 1-го раза без `plan_retry`), добавлена авто-эскалация при пустом `error` на любом шаге.

WinDive.exe SHA-256 `D809E3ABA04563D5E540F2E899018EF795DE6445F7EC0ED78176DC2DCB6A4B67`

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
