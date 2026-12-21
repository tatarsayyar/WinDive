//! Explicit composition is a one-shot local operation. No Enter, clipboard or planner.
use super::*;
use crate::i18n::bi;
use crate::platform::win::monitor;

#[derive(Debug, PartialEq)]
pub(super) struct Request<'a> {
    app: Option<&'static str>,
    body: Option<&'a str>,
    rejected: bool,
}

fn target(s: &str) -> Option<Option<&'static str>> {
    Some(match s.trim() {
        "текущее окно"
        | "текущем окне"
        | "активное окно"
        | "активном окне"
        | "это окно"
        | "этом окне"
        | "нём"
        | "нем"
        | "this window"
        | "the current window" => None,
        "кодексе" | "кодекс" | "код экс" | "codex" | "codex desktop" => Some("Codex.exe"),
        "chatgpt" | "чат гпт" | "чат джипити" => Some("ChatGPT.exe"),
        "блокнот" | "блокноте" | "notepad" => Some("Notepad.exe"),
        "chrome" | "хром" | "хроме" => Some("chrome.exe"),
        "word" | "ворд" | "ворде" => Some("WINWORD.EXE"),
        _ => return None,
    })
}

fn strip<'a>(s: &'a str, options: &[&str]) -> Option<&'a str> {
    options.iter().find_map(|p| {
        let a = s.get(..p.len())?;
        if a.to_lowercase() != *p {
            return None;
        }
        let tail = &s[p.len()..];
        (tail.is_empty() || tail.starts_with([' ', ':', ',', '.'])).then(|| tail.trim_start_matches([' ', ':', ',']))
    })
}

pub(super) fn parse(task: &str) -> Option<Request<'_>> {
    let task = task.trim();
    // A clause naming the active app must bind to that app, not to an
    // unrelated foreground window if focus changed during recognition.
    if let Some(rest) = strip(
        task,
        &["сейчас вот открыт экран", "сейчас открыт экран", "сейчас открыт"],
    ) {
        let (name, rest) = rest.split_once(['.', ','])?;
        let app = target(&name.trim().to_lowercase())?;
        let mut request = parse_direct(rest.trim())?;
        if request.app.is_none() {
            request.app = app;
        }
        return Some(request);
    }
    parse_direct(task)
}

fn parse_direct(task: &str) -> Option<Request<'_>> {
    let contextual = strip(
        task,
        &[
            "я хочу в нём",
            "я хочу в нем",
            "в текущем окне",
            "в этом окне",
            "in this window",
        ],
    );
    let s = contextual
        .or_else(|| strip(task, &["я хочу", "пожалуйста"]))
        .unwrap_or(task);
    let verbs = &[
        "напечатай",
        "напечатать",
        "впечатай",
        "впечатать",
        "ввести",
        "введи",
        "напиши",
        "написать",
        "набери",
        "впиши",
        "вставь",
        "печатай",
        "type",
        "write",
        "insert",
    ];
    let (app, body) = if let Some(name) = strip(
        s,
        &[
            "переключись в",
            "переключись на",
            "активируй",
            "выбери",
            "switch to",
            "activate",
        ],
    ) {
        let (app, verb) = name
            .split_once(" и ")
            .or_else(|| name.split_once(" and "))
            .or_else(|| name.split_once(", "))?;
        let app = strip(app, &["окно", "приложение"]).unwrap_or(app);
        (target(&app.to_lowercase())?, strip(verb, verbs)?)
    } else {
        let rest = strip(s, verbs)?;
        let directed = strip(rest, &["текст", "задачу"]).unwrap_or(rest);
        if let Some(t) = strip(directed, &["в", "во", "into", "in"]) {
            let (app, tail) = t
                .char_indices()
                .chain(std::iter::once((t.len(), ' ')))
                .take_while(|(i, _)| *i <= 64)
                .filter(|(_, c)| matches!(c, ' ' | ':' | ',' | '.'))
                .find_map(|(i, _)| {
                    target(&t[..i].to_lowercase()).map(|app| (app, t[i..].trim_start_matches([' ', ','])))
                })?;
            (app, tail)
        } else if contextual.is_some() {
            (None, rest)
        } else {
            return None;
        }
    };
    let body = strip(body, &["задачу для решения", "задачу", "текст", "слово", "the text"]).unwrap_or(body);
    let clean = body.trim().trim_start_matches(':').trim_start();
    let quoted = [('«', '»'), ('"', '"'), ('“', '”')].into_iter().find_map(|(a, b)| {
        let q = clean.trim_end_matches('.').strip_prefix(a)?.strip_suffix(b)?;
        (!q.contains(b)).then_some(q)
    });
    let literal = quoted.unwrap_or(clean);
    let lower = format!(" {} ", literal.to_lowercase());
    let ambiguous = quoted.is_none()
        && ([
            " и нажми",
            " и отправ",
            " и сохрани",
            " затем ",
            " потом ",
            " and press",
            " and send",
            " then ",
        ]
        .iter()
        .any(|part| lower.contains(part))
            || clean.starts_with(['«', '"', '“']));
    let valid = !ambiguous
        && !literal.trim_matches([' ', '.', '!', '?']).is_empty()
        && !literal.chars().any(char::is_control)
        && literal.chars().count() <= 4096;
    Some(Request {
        app,
        body: valid.then_some(literal),
        rejected: !valid && !clean.trim_matches([' ', '.', '!', '?']).is_empty(),
    })
}

impl Drive {
    pub(super) fn compose(
        &mut self,
        cfg: &Settings,
        task: &str,
        request: Request<'_>,
        emit: &mut impl FnMut(String),
    ) -> Result<(), String> {
        self.physical = monitor::user_input_count();
        self.sent_text = false;
        self.verified_note = false;
        self.remote = false;
        self.result = None;
        let invalid = bi(
            "Give only the draft, without extra commands.",
            "Продиктуйте только текст без дополнительных команд.",
        );
        let caret_error = bi(
            "Place the caret without selecting text. Nothing was replaced.",
            "Поставьте курсор без выделения. Текст не заменён.",
        );
        let result = (|| -> Result<&str, String> {
            if request.rejected {
                return Err(invalid.into());
            }
            self.check(false)?;
            if sensitive(task) || private_text(task) || (!cfg.key.is_empty() && task.contains(&cfg.key)) {
                return Err(bi("Protected content. No input.", "Защищённый текст. Ввода не было.").into());
            }
            self.check(true)?;
            self.leave_window()?;
            let owner = if let Some(exe) = request.app {
                let (handle, pid) = self.existing_window(exe, false)?;
                let owner = handle.0 as isize;
                if crate::scene::window() != owner || crate::platform::win::probe::pid_of(handle) != pid {
                    return Err("Окно изменилось до начала ввода.".into());
                }
                if let Some(origin) = self.origin.as_mut() {
                    origin.retarget(owner);
                }
                owner
            } else {
                crate::scene::window()
            };
            let active = || owner != 0 && owner == crate::scene::window();
            let field_error = bi(
                "Select the editor and repeat the command.",
                "Выберите поле ввода и повторите команду.",
            );
            let physical = self.physical;
            let valid = || {
                active()
                    && physical == monitor::user_input_count()
                    && physical != u64::MAX
                    && !self.stop.load(SeqCst)
                    && self.epoch == self.generation.load(SeqCst)
                    && self.origin.as_ref().is_none_or(|o| o.valid())
            };
            let field = crate::duplex::draft_field(owner, valid).ok_or(field_error)?;
            if !field(None) || !valid() {
                return Err(field_error.into());
            }
            let Some(body) = request.body else {
                return Ok(bi(
                    "Field ready. Say “Type in this window” followed by your text.",
                    "Поле готово. Скажите «Напечатай в этом окне» и сам текст.",
                ));
            };
            let witness = crate::duplex::TextWitness::begin(body, false)?;
            if !valid() || !field(None) || !witness.valid() {
                return Err(field_error.into());
            }
            // Some Chromium editors expose an empty range before the first
            // input, then replace its endpoints. Ask the same element for
            // exact equality, without fetching the contents of the editor.
            // The empty ProseMirror paragraph in Codex exposes one LF.
            // Do not trim arbitrary user whitespace or read the draft back.
            let blank = field(Some(""));
            let placeholder = !blank && field(Some("\n"));
            if !blank && !witness.draft_caret() {
                return Err(caret_error.into());
            }
            self.edit_risk = Some(owner);
            self.sent_text = true;
            let batch = witness.batch_draft();
            for chunk in chunks(body) {
                self.input.type_draft(chunk, batch, || {
                    valid() && field(None) && (witness.draft_caret() || (blank && witness.valid() && field(Some(""))))
                })?;
            }
            // After switching windows Electron may publish its updated tree
            // well after the normal per-keystroke deadline. Poll proof only.
            let exact = || (blank || placeholder) && field(Some(body));
            self.verified_note = confirm_draft(
                || valid() && witness.valid() && field(None),
                || exact() || witness.confirmed(body),
                std::time::Duration::from_millis(1600),
            );
            if !self.verified_note {
                return Err(bi(
                    "Check your draft. Input was not repeated.",
                    "Проверьте черновик. Ввод не повторялся.",
                )
                .into());
            }
            Ok(bi("Draft entered. Not sent.", "Текст введён без отправки."))
        })();
        let label = match &result {
            Ok(label) => *label,
            Err(e) if e == caret_error => caret_error,
            Err(_) if request.rejected => invalid,
            Err(_) if self.sent_text => bi(
                "Check the draft before continuing.",
                "Проверьте черновик перед продолжением.",
            ),
            Err(e) if e.starts_with("Выберите поле") || e.starts_with("Select the editor") => e,
            Err(_) => bi("Check the window and input field.", "Проверьте окно и поле ввода."),
        };
        if !self.stop.load(SeqCst) && self.physical == monitor::user_input_count() {
            crate::overlay::answer(crate::scene::window(), label, None);
        }
        result.map(|done| {
            self.result = Some(done.to_string());
            emit(done.to_string());
        })
    }
}

fn confirm_draft(current: impl Fn() -> bool, proof: impl Fn() -> bool, limit: std::time::Duration) -> bool {
    let until = std::time::Instant::now() + limit;
    while current() {
        if proof() {
            return current();
        }
        if std::time::Instant::now() >= until {
            break;
        }
        std::thread::sleep(std::time::Duration::from_millis(25));
    }
    false
}

#[test]
fn electron_confirmation_can_lag_but_never_cross_focus() {
    use std::{cell::Cell, time::Duration};
    let n = Cell::new(0);
    assert!(confirm_draft(
        || true,
        || {
            n.set(n.get() + 1);
            n.get() == 2
        },
        Duration::from_secs(1)
    ));
    let focused = Cell::new(true);
    assert!(!confirm_draft(
        || focused.get(),
        || {
            focused.set(false);
            true
        },
        Duration::from_secs(1)
    ));
    assert!(!confirm_draft(|| true, || false, Duration::ZERO));
}

fn chunks(mut s: &str) -> impl Iterator<Item = &str> {
    std::iter::from_fn(move || {
        if s.is_empty() {
            return None;
        }
        let n = s.char_indices().nth(96).map_or(s.len(), |(i, _)| i);
        let (a, b) = s.split_at(n);
        s = b;
        Some(a)
    })
}

#[test]
fn explicit_local_drafts_only() {
    assert_eq!(
        parse("Переключись на Codex и напечатай «Проверь проект в Rust»"),
        Some(Request {
            app: Some("Codex.exe"),
            body: Some("Проверь проект в Rust"),
            rejected: false,
        })
    );
    assert_eq!(
        parse("Напиши в текущем окне задачу для решения: Подготовь план")
            .unwrap()
            .body,
        Some("Подготовь план")
    );
    assert_eq!(
        parse("Я хочу в нём впечатать в текущем окне задачу для решения.")
            .unwrap()
            .body,
        None
    );
    assert_eq!(
        parse("Сейчас вот открыт экран Кодекс. Я хочу в нём впечатать в текущем окне задачу для решения."),
        Some(Request {
            app: Some("Codex.exe"),
            body: None,
            rejected: false
        })
    );
    for t in [
        "Напиши в Кодексе: текст и нажми Enter",
        "Введи в кодекс: привет\nпока",
        "Напечатай в этом окне",
    ] {
        assert_eq!(parse(t).unwrap().body, None)
    }
    for t in [
        "Напиши стих про зиму",
        "Введи итог в Excel",
        "Открой блокнот и напечатай слово да",
        "Сохрани документ в Word",
    ] {
        assert!(parse(t).is_none())
    }
    assert_eq!(
        parse("Активируй окно Codex и напечатай: Черновик").unwrap().body,
        Some("Черновик")
    );
    assert_eq!(
        parse("В текущем окне напиши текст: Проверь отчёт").unwrap().body,
        Some("Проверь отчёт")
    );
    assert!(parse("Введи в этом окне: Тест и нажми Enter").unwrap().rejected);
    assert!(!parse("Введи в этом окне задачу.").unwrap().rejected);
    let input = "Пример🎨".repeat(56);
    assert_eq!(chunks(&input).collect::<String>(), input);
}
