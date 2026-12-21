//! First-run walkthrough. Only the user's Next button advances the lesson.
//! Narration is local and uses fixed phrases, never window or profile text.
use super::*;
use windows::Win32::{
    Foundation::WAIT_TIMEOUT,
    Media::Speech::*,
    System::{
        Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        Threading::WaitForSingleObject,
    },
};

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
    static MUTED: Cell<bool> = const { Cell::new(false) };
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
        0 if crate::STORE => (
            bi("WinDive is installed", "WinDive уже установлен"),
            bi("Open WinDive from Start or click W near the clock.", "Откройте WinDive через «Пуск» или нажмите W у часов."),
            bi("Microsoft Store manages app updates.", "Приложение обновляется через Microsoft Store."),
            "Программа установлена. Откройте её через Пуск или нажмите на значок рядом с часами. Когда будете готовы, нажмите Далее.",
        ),
        0 if crate::install::machine_here() => (
            bi("WinDive is installed", "WinDive уже установлен"),
            bi(
                "The app is in Program Files. Open it from Start or click W near the clock.",
                "Программа в Program Files. Откройте её из меню «Пуск» или нажмите W рядом с часами.",
            ),
            bi(
                "If W is hidden, expand the arrow near the clock. Your settings and voice packs stay in your profile.",
                "Если W не видно, раскройте стрелку у часов. Настройки и модели речи хранятся в вашем профиле.",
            ),
            "Программа установлена. Откройте её через Пуск или нажмите на значок рядом с часами. Когда будете готовы, нажмите Далее.",
        ),
        0 => (
            bi("Install or try it first", "Установка или пробный запуск"),
            bi(
                "Choose Install in Program Files and confirm the Windows prompt. You can also continue without installing.",
                "В разделе «Установка и значок» нажмите «Установить в Program Files». Подтвердите запрос Windows или продолжите без установки.",
            ),
            bi(
                "After installation, use Start to open WinDive. You can reopen this tour at any time.",
                "После установки запустите WinDive через «Пуск». Урок можно открыть снова кнопкой «Как начать».",
            ),
            "В разделе Установка и значок выберите установку и подтвердите запрос системы. Можно продолжить и без установки. Нажмите Далее, когда будете готовы.",
        ),
        1 => (
            bi("Prepare your microphone", "Подготовьте микрофон"),
            if setup::speech_ready() {
                bi(
                    "Speech recognition is ready. Use Settings → Sound and shortcuts to choose your microphone.",
                    "Распознавание речи подключено. Чтобы выбрать микрофон, откройте «Настройки» → «Звук и клавиши».",
                )
            } else {
                bi(
                    "Download GigaAM under Speech recognition, or select an existing folder on the setup page. Wait for the download to finish.",
                    "Скачайте GigaAM в строке «Распознавание речи» или выберите готовую папку в разделе установки. Дождитесь окончания загрузки.",
                )
            },
            bi(
                "GigaAM handles Russian offline. GigaEdge is optional and reads replies aloud.",
                "Для русской диктовки интернет и ключи не нужны. GigaEdge нужен только для голосовых ответов.",
            ),
            if setup::speech_ready() {
                "Распознавание готово. Выбрать микрофон можно в настройках, в разделе Звук и клавиши."
            } else {
                "Скачайте модель в строке Распознавание речи. Если модель уже есть, выберите её папку. Дождитесь окончания загрузки."
            },
        ),
        2 => (
            bi("Dictate a sentence", "Продиктуйте фразу"),
            match hotkey::shortcut() {
                Some("Ctrl+Win") => bi(
                    "Click in Notepad. Press and release Ctrl+Win. Wait for the listening indicator, say «Завтра встреча» and press Ctrl+Win again.",
                    "Поставьте курсор в Блокноте. Нажмите и отпустите Ctrl+Win. Дождитесь сигнала, скажите «Завтра встреча» и ещё раз нажмите Ctrl+Win.",
                ),
                Some(_) => bi(
                    "Click in Notepad. Press Ctrl+Alt+D, wait for the listening indicator and dictate in Russian. Press Ctrl+Alt+D again to finish.",
                    "В Блокноте нажмите Ctrl+Alt+D, дождитесь сигнала, скажите «Завтра встреча». Нажмите Ctrl+Alt+D ещё раз.",
                ),
                None => bi(
                    "Place the cursor in a text field. Choose Dictate text, wait for the indicator, speak in Russian and press the stop square.",
                    "Поставьте курсор в текстовое поле. Нажмите «Диктовать текст», дождитесь сигнала и скажите «Завтра встреча». Нажмите квадрат для остановки.",
                ),
            },
            bi(
                "No text field selected? After you stop, paste with Ctrl+V.",
                "Если курсора в поле не было, после остановки вставьте текст из буфера через Ctrl+V.",
            ),
            match hotkey::shortcut() {
                Some("Ctrl+Win") => {
                    "В Блокноте нажмите и отпустите контрол и вин. Дождитесь сигнала и продиктуйте фразу. Нажмите сочетание ещё раз. Без поля текст попадёт в буфер обмена."
                }
                Some(_) => {
                    "В Блокноте нажмите контрол, альт и ди. Дождитесь сигнала и продиктуйте фразу. Нажмите сочетание ещё раз для остановки."
                }
                None => {
                    "Нажмите Диктовать текст. Дождитесь сигнала и скажите Завтра встреча. Для остановки нажмите на квадрат."
                }
            },
        ),
        3 => (
            bi("Give a voice command", "Дайте голосовую команду"),
            bi(
                "Choose Voice control, wait for the listening indicator and say «Открой калькулятор». You can give another command in the same session.",
                "Нажмите «Управлять голосом». Дождитесь «Слушаю» и скажите «Открой калькулятор». Следующую команду можно дать в том же сеансе.",
            ),
            bi(
                "To redirect an ongoing task, say «Поправка, открой Блокнот».",
                "Чтобы сменить цель во время работы, скажите «Поправка, открой Блокнот».",
            ),
            "Нажмите Управлять голосом. Дождитесь готовности и скажите Открой калькулятор. Чтобы поменять задачу на лету, скажите Поправка, открой Блокнот.",
        ),
        _ => (
            bi("Stay in control", "Как остановить работу"),
            bi(
                "Say «Стоп» or click the square to end this session. The × in the bubble asks before quitting WinDive.",
                "Скажите «Стоп» или нажмите квадрат, чтобы завершить сеанс. Крестик в бабле предложит выйти из WinDive.",
            ),
            bi(
                "This tour never turns on the microphone. Choose Finish to try the steps yourself.",
                "Во время урока микрофон не включается. Нажмите «Готово», чтобы попробовать самостоятельно.",
            ),
            "Скажите Стоп или нажмите квадрат. Крестик предложит выйти из программы. Нажмите Готово, чтобы попробовать самостоятельно.",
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

fn system_voice(ru: bool, text: &str, stop: &AtomicBool) -> windows::core::Result<()> {
    // SAFETY: COM is local to this worker. SAPI owns its completion event.
    unsafe {
        let category: ISpObjectTokenCategory = CoCreateInstance(&SpObjectTokenCategory, None, CLSCTX_INPROC_SERVER)?;
        category.SetId(SPCAT_VOICES, false)?;
        let token = category
            .EnumTokens(if ru { w!("Language=419") } else { w!("Language=409") }, PCWSTR::null())?
            .Item(0)?;
        let voice: ISpVoice = CoCreateInstance(&SpVoice, None, CLSCTX_INPROC_SERVER)?;
        voice.SetVoice(&token)?;
        if !stop.load(Ordering::Acquire) {
            voice.Speak(
                PCWSTR(wide(text).as_ptr()),
                (SPF_ASYNC.0 | SPF_IS_NOT_XML.0) as u32,
                None,
            )?;
            let done = voice.SpeakCompleteEvent();
            while WaitForSingleObject(done, 30) == WAIT_TIMEOUT {
                if stop.load(Ordering::Acquire) {
                    voice.Speak(PCWSTR::null(), SPF_PURGEBEFORESPEAK.0 as u32, None)?;
                    break;
                }
            }
        }
    }
    Ok(())
}

fn narrate(hwnd: HWND, l: Lesson) {
    let stop = Arc::new(AtomicBool::new(false));
    AUDIO.set(Some(stop.clone()));
    let ru = i18n::ui() == Lang::Ru;
    let id = SERIAL.get();
    let owner = hwnd.0 as isize;
    let job = thread::Builder::new().name("WinDive tour".into()).spawn(move || {
        let Ok(_apt) = crate::Apartment::new() else {
            return unavailable(owner, id);
        };
        if ru
            && crate::giga::edge::present()
            && crate::feedback::prepare(&stop).is_ok()
            && crate::feedback::say_unless_canceled(l.narration, &stop).is_ok()
        {
            return;
        }
        if !stop.load(Ordering::Acquire) && system_voice(ru, if ru { l.narration } else { l.body }, &stop).is_err() {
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
        status(
            hwnd,
            bi(
                "Local voice unavailable. You can continue reading.",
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
            MUTED.set(false);
            0
        }
        BACK => i.saturating_sub(1),
        FORWARD if i + 1 < COUNT => i + 1,
        FORWARD | CLOSE => return close(hwnd),
        REPLAY => {
            MUTED.set(false);
            i
        }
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
            bi("Sound on", "Со звуком")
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
            "Take your time. Press Next when ready, Esc to close.",
            "Листайте в своём темпе. Esc закрывает урок.",
        ),
        false,
    );
    if !MUTED.get() && !cfg!(test) {
        narrate(hwnd, lesson(next));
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
