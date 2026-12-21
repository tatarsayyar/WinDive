//! First-run walkthrough. Only the user's Next button advances the lesson.
//! Narration is local and uses fixed phrases, never window or profile text.
use super::*;

pub(super) const START: i32 = 166;
pub(super) const BACK: i32 = 167;
pub(super) const FORWARD: i32 = 168;
pub(super) const REPLAY: i32 = 169;
pub(super) const MUTE: i32 = 170;
pub(super) const CLOSE: i32 = 171;
pub(super) const UNAVAILABLE: u32 = WM_APP + 63;
const COUNT: usize = 5;

thread_local! {
    static STEP: Cell<Option<usize>> = const { Cell::new(None) };
    static MUTED: Cell<bool> = const { Cell::new(true) };
    static AUDIO: Cell<Option<Arc<AtomicBool>>> = const { Cell::new(None) };
    static SERIAL: Cell<usize> = const { Cell::new(0) };
}

pub(super) fn active() -> bool {
    STEP.get().is_some()
}

struct Lesson {
    title: &'static str,
    body: &'static str,
    tip: &'static str,
    narration: &'static str,
}
fn lesson(index: usize) -> Lesson {
    let (title, body, tip, narration) = match index {
        0 => (
            bi("Choose a mode", "Как выбрать режим"),
            match hotkey::shortcut() {
                Some("Ctrl+Win") => bi(
                    "Press and release Ctrl+Win. Say «Управление», «Диктовка» or «Живой разговор» in Russian. Pause until the mode appears at the top.",
                    "Нажмите и отпустите Ctrl+Win. Скажите «Управление», «Диктовка» или «Живой разговор». Сделайте паузу, пока название не появится вверху.",
                ),
                Some(_) => bi(
                    "Press Ctrl+Alt+D. Say «Управление», «Диктовка» or «Живой разговор» in Russian. Wait for the mode to appear at the top.",
                    "Нажмите Ctrl+Alt+D. Скажите «Управление», «Диктовка» или «Живой разговор». Дождитесь названия режима вверху.",
                ),
                None => bi(
                    "Choose Voice control, Dictate text or Live conversation on the main screen. To enable Ctrl+Win, go to Settings → Sound and shortcuts.",
                    "На главном экране выберите управление, диктовку или живой разговор. Включить Ctrl+Win можно в «Настройки» → «Звук и клавиши».",
                ),
            },
            if setup::speech_ready() {
                bi(
                    "The tour does not use your mic. Press Next for examples. A shortcut ends the tour and starts listening.",
                    "В уроке микрофон выключен. Нажмите «Далее» для примеров. Сочетание клавиш завершит урок и включит микрофон.",
                )
            } else {
                bi(
                    "To choose a mode by voice, first download GigaAM under Speech recognition. The tour does not use your mic.",
                    "Для голосового выбора скачайте GigaAM в разделе «Распознавание речи». В уроке микрофон выключен.",
                )
            },
            match hotkey::shortcut() {
                Some("Ctrl+Win") => "Нажмите и отпустите контрол и вин. Скажите управление, диктовка или живой разговор. Дождитесь названия режима вверху.",
                Some(_) => "Нажмите контрол, альт и ди. Скажите управление, диктовка или живой разговор. Дождитесь названия режима вверху.",
                None => "Выберите на главном экране управление, диктовку или живой разговор. Включить сочетание клавиш можно в настройках.",
            },
        ),
        1 => (
            bi("Voice control", "Управление"),
            bi(
                "Say «Управление» when asked for a mode. Pause, then say «Открой калькулятор». When it opens, try «Сверни окно».",
                "При выборе режима скажите «Управление». Дождитесь готовности и скажите «Открой калькулятор». Когда он откроется, скажите «Сверни окно».",
            ),
            bi(
                "To skip mode selection, choose Voice control on the main screen. Keep speaking in the same session.",
                "Кнопка «Управлять голосом» сразу включает этот режим. Можно давать несколько команд подряд.",
            ),
            "Скажите управление. Дождитесь готовности и скажите открой калькулятор. Когда он откроется, скажите сверни окно. Можно давать несколько команд подряд.",
        ),
        2 => (
            bi("Dictation", "Диктовка"),
            bi(
                "Place your cursor in Notepad. When asked for a mode, say «Диктовка». Wait for confirmation, then say «Завтра встреча». Press the shortcut again to finish.",
                "Поставьте курсор в Блокнот. При выборе режима скажите «Диктовка». После подтверждения скажите «Завтра встреча». Повторите сочетание клавиш для остановки.",
            ),
            bi(
                "The Dictate text button skips mode selection. If no field is focused, use Ctrl+V after stopping.",
                "Кнопка «Диктовать текст» сразу включает диктовку. Если поле не выбрано, после остановки вставьте текст через Ctrl+V.",
            ),
            "Поставьте курсор в Блокнот. Скажите диктовка. После подтверждения скажите завтра встреча. Для остановки нажмите квадрат вверху.",
        ),
        3 => (
            bi("Live conversation", "Живой разговор"),
            bi(
                "Say «Живой разговор». Wait for the connection, then ask «Какая программа открыта?» You can interrupt and ask a follow-up question.",
                "Скажите «Живой разговор». Дождитесь подключения и спросите «Какая программа открыта?». Ответ можно прервать и задать уточняющий вопрос.",
            ),
            bi(
                "Set up a live connection in Settings first. Your AI provider receives microphone audio and screen images.",
                "Сначала подключите разговор в настройках. Провайдер ИИ получает звук микрофона и изображение экрана.",
            ),
            "Скажите живой разговор. Дождитесь подключения и спросите, какая программа открыта. Для ответа сервис получает звук и изображение экрана.",
        ),
        _ => (
            bi("Stop and return", "Как остановиться и вернуться"),
            bi(
                "Press the square to finish. In voice control or live conversation, you can also say «Стоп». The × on the bubble cancels the session.",
                "Нажмите квадрат, чтобы завершить сеанс. В управлении и живом разговоре можно сказать «Стоп». Крестик вверху отменяет сеанс.",
            ),
            bi(
                "Open WinDive with Ctrl+Alt+W or its icon near the clock. If hidden, expand the arrow near the clock.",
                "Вернитесь в WinDive через Ctrl+Alt+W или значок рядом с часами. Если значка не видно, раскройте стрелку у часов.",
            ),
            "Квадрат завершает сеанс. В управлении и живом разговоре можно сказать стоп. Чтобы вернуться в программу, нажмите на значок у часов.",
        ),
    };
    Lesson { title, body, tip, narration }
}

pub(super) fn paint(dc: HDC, p: Palette) {
    let i = STEP.get().unwrap_or_default();
    let l = lesson(i);
    for j in 0..COUNT {
        rounded(
            dc,
            rect([32 + j as i32 * 108, 93, 102, 4]),
            2,
            if j <= i { p.red } else { p.edge },
        );
    }
    let show = |area, txt: &str, font, fg| label(dc, rect(area), txt, font, fg, DT_WORDBREAK);
    show(
        [32, 118, 534, 24],
        &format!("{} {} / {COUNT}", bi("Step", "Шаг"), i + 1),
        0,
        p.muted,
    );
    show([32, 155, 534, 40], l.title, 2, p.ink);
    show([32, 206, 534, 100], l.body, 1, p.ink);
    rounded(dc, rect([32, 314, 534, 84]), 10, p.panel);
    show([48, 330, 502, 62], l.tip, 0, p.ink);
}

pub(super) fn stop_audio() {
    SERIAL.set(SERIAL.get().wrapping_add(1));
    if let Some(stop) = AUDIO.take() {
        stop.store(true, Ordering::Release);
        crate::feedback::quiet();
    }
}

fn narrate(hwnd: HWND, l: Lesson) {
    let stop = Arc::new(AtomicBool::new(false));
    AUDIO.set(Some(stop.clone()));
    let id = SERIAL.get();
    let owner = hwnd.0 as isize;
    let job = thread::Builder::new().name("WinDive tour".into()).spawn(move || {
        let Ok(_apt) = crate::Apartment::new() else {
            return unavailable(owner, id);
        };
        let spoken = crate::giga::edge::present()
            && crate::feedback::prepare(&stop).is_ok()
            && crate::feedback::narrate(l.narration, &stop).is_ok();
        if !spoken && !stop.load(Ordering::Acquire) {
            unavailable(owner, id)
        }
    });
    if job.is_err() {
        unavailable(owner, id)
    }
}
fn unavailable(owner: isize, id: usize) {
    // SAFETY: no borrowed pointers. The UI rejects obsolete lesson IDs.
    unsafe {
        let _ = PostMessageW(Some(HWND(owner as _)), UNAVAILABLE, WPARAM(id), LPARAM(0));
    }
}
pub(super) fn failed(hwnd: HWND, id: usize) {
    if active() && SERIAL.get() == id {
        MUTED.set(true);
        set(child(hwnd, MUTE), bi("Auto RU", "Автозвук"));
        status(
            hwnd,
            bi(
                "Russian narration unavailable. Install GigaEdge or continue reading.",
                "Озвучка недоступна. Можно продолжить по тексту или установить GigaEdge.",
            ),
            false,
        );
    }
}

pub(super) fn close(hwnd: HWND) {
    if STEP.take().is_some() {
        stop_audio();
        render_page(hwnd, PREFS.get());
        status(
            hwnd,
            bi(
                "Tour closed. Press F1 for the online guide.",
                "Урок закрыт. Полная инструкция доступна по F1.",
            ),
            false,
        );
    }
}
pub(super) fn action(hwnd: HWND, id: i32) {
    let i = STEP.get().unwrap_or(0);
    let next = match id {
        START => {
            MUTED.set(true);
            0
        }
        BACK => i.saturating_sub(1),
        FORWARD if i + 1 < COUNT => i + 1,
        FORWARD | CLOSE => return close(hwnd),
        REPLAY => i,
        MUTE => {
            MUTED.set(!MUTED.get());
            i
        }
        GUIDE_BTN => {
            stop_audio();
            return setup::guide(hwnd);
        }
        _ => return,
    };
    stop_audio();
    STEP.set(Some(next));
    set(child(hwnd, REPLAY), bi("Listen in RU", "Озвучить"));
    set(
        child(hwnd, FORWARD),
        if next + 1 == COUNT {
            bi("Finish", "Готово")
        } else {
            bi("Next", "Далее")
        },
    );
    set(
        child(hwnd, MUTE),
        if MUTED.get() {
            bi("Auto RU", "Автозвук")
        } else {
            bi("Mute", "Без звука")
        },
    );
    render_page(hwnd, PREFS.get());
    unsafe {
        let _ = EnableWindow(child(hwnd, BACK), next != 0);
    }
    status(
        hwnd,
        bi(
            "Listen in RU reads this step aloud. Esc closes the tour.",
            "«Озвучить» читает шаг вслух. Esc закрывает урок.",
        ),
        false,
    );
    if (id == REPLAY || !MUTED.get()) && !cfg!(test) {
        narrate(hwnd, lesson(next));
    }
}

#[test]
fn tour_teaches_all_three_modes_before_the_examples() {
    for name in ["управление", "диктовк", "живой разговор"] {
        assert!(lesson(0).narration.contains(name));
        assert!((1..4).any(|i| lesson(i).narration.contains(name)));
    }
}

#[test]
fn every_russian_lesson_is_speakable_offline() {
    for i in 0..COUNT {
        let phrase = lesson(i).narration;
        assert!(!phrase.is_empty() && phrase.chars().count() <= 180);
        assert!(
            phrase
                .chars()
                .filter(|c| c.is_alphabetic())
                .all(|c| matches!(c, 'А'..='я' | 'ё' | 'Ё'))
        );
    }
}

#[test]
#[ignore = "requires an installed GigaEdge pack, no playback"]
fn synthesize_tour_locally() {
    let _apt = crate::Apartment::new().unwrap();
    let voice = crate::giga::edge::Edge::new().unwrap();
    for i in 0..COUNT {
        let pcm = voice.render(lesson(i).narration).unwrap();
        assert!(pcm.iter().any(|s| s.unsigned_abs() > 128));
        let ms = pcm.len() * 1000 / crate::giga::edge::RATE as usize;
        println!("lesson={} synthesized_ms={}", i + 1, ms);
        assert!((400..13500).contains(&ms));
    }
}
