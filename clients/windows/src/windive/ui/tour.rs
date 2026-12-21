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
            bi("Three ways to start", "Три способа начать"),
            bi(
                "Choose Dictate text, Voice control, or Live conversation. The dictation shortcut starts or stops dictation.",
                "Выберите диктовку, управление голосом или живой разговор. Сочетание включает и останавливает диктовку.",
            ),
            bi(
                "This tour never uses your mic. Set up Live conversation in For pros.",
                "Урок не использует микрофон. Настройте живой разговор в разделе «Для профи».",
            ),
            "На первом экране три команды: диктовка, управление голосом и живой разговор. Выберите режим по задаче. Сочетание включает и останавливает диктовку.",
        ),
        1 => (
            bi("Voice control", "Управление голосом"),
            bi(
                "Choose Voice control. Wait for ready, say «Открой калькулятор», then try «Сверни окно».",
                "Нажмите «Управлять голосом». Дождитесь готовности, скажите «Открой калькулятор», затем попробуйте «Сверни окно».",
            ),
            bi(
                "Keep speaking in the same session. Say «Стоп управление» to finish.",
                "Продолжайте говорить в том же сеансе. Для завершения скажите «Стоп управление».",
            ),
            "Нажмите управление голосом. Дождитесь готовности и скажите открой калькулятор, затем сверни окно.",
        ),
        2 => (
            bi("Dictate text", "Диктовка"),
            bi(
                "Choose Dictate text, click in a text field, then speak after it is ready. Press the dictation shortcut again to finish.",
                "Нажмите «Диктовать текст», выберите поле и говорите после готовности. Для остановки нажмите сочетание ещё раз.",
            ),
            bi(
                "Russian dictation runs locally with GigaAM. If no field is focused, paste with Ctrl+V after stopping.",
                "Русская диктовка работает локально через GigaAM. Если поле не выбрано, после остановки вставьте текст через Ctrl+V.",
            ),
            "Нажмите диктовать текст, выберите поле и говорите после готовности. Сочетание клавиш или стоп диктовка завершает диктовку.",
        ),
        3 => (
            bi("AI and live conversation", "ИИ и живой разговор"),
            bi(
                "In For pros, configure AI for complex tasks or choose a Live conversation provider. Live sends microphone audio to that provider.",
                "В разделе «Для профи» настройте ИИ для сложных задач или выберите сервис для живого разговора. Ему передаётся звук микрофона.",
            ),
            bi(
                "Dictation and basic commands work locally. AI and Live are optional; screen and audio are sent only when their features are used.",
                "Диктовка и простые команды работают локально. ИИ и живой разговор необязательны; экран и звук передаются только при их использовании.",
            ),
            "ИИ настраивается в разделе для профи. Режим «живой разговор» передаёт звук микрофона сервису.",
        ),
        _ => (
            bi("Stop and return", "Как остановиться и вернуться"),
            bi(
                "Say «Стоп диктовка», «Стоп управление» or «Стоп живой» separately. The square finishes a session; × cancels it.",
                "Скажите отдельно «Стоп диктовка», «Стоп управление» или «Стоп живой». Квадрат завершает сеанс, крестик отменяет.",
            ),
            bi(
                "Open WinDive with Ctrl+Alt+W or its icon near the clock. If hidden, expand the arrow by the clock.",
                "Вернитесь в WinDive через Ctrl+Alt+W или значок рядом с часами. Если значка не видно, раскройте стрелку у часов.",
            ),
            "Скажите отдельно стоп диктовка, стоп управление или стоп живой. Квадрат завершает сеанс, крестик отменяет.",
        ),
    };
    Lesson {
        title,
        body,
        tip,
        narration,
    }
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
