//! In the shared microphone mode only a leading, separate wake name is addressed to us.

fn space(c: char) -> bool {
    c.is_whitespace() && !matches!(c, '\r' | '\n' | '\u{2028}' | '\u{2029}')
}

fn after_name(s: &str) -> Option<&str> {
    fn token(s: &str) -> (&str, &str) {
        let end = s
            .find(|c| space(c) || matches!(c, ',' | '-' | '–' | '—'))
            .unwrap_or(s.len());
        s.split_at(end)
    }
    let (first, tail) = token(s);
    match first.to_lowercase().as_str() {
        "виндайв" | "виндайф" | "виндав" | "windive" | "виндев" | "компьютер" | "computer" => {
            Some(tail)
        }
        "вин" if tail.starts_with(space) => {
            let (second, tail) = token(tail.trim_start_matches(space));
            matches!(second.to_lowercase().as_str(), "дайв" | "дайф").then_some(tail)
        }
        _ => None,
    }
}

/// Keep the command, including literal dictation and punctuation, intact for drive::spoken.
pub(super) fn addressed(raw: &str) -> Option<&str> {
    let tail = after_name(raw.trim_start_matches(space))?;
    let rest = tail.trim_start_matches(space);
    // A hyphen inside a compound word is not a vocative dash.
    if rest.starts_with('-') && rest.len() == tail.len() && !rest[1..].starts_with(space) {
        return None;
    }
    let command = rest
        .strip_prefix([',', '-', '–', '—'])
        .unwrap_or(rest)
        .trim_start_matches(space);
    (command.starts_with(char::is_alphabetic) && after_name(command).is_none()).then_some(command)
}

/// GigaAM can emit a separate sentence for the name before a short pause.
/// Remember only the fact of the address. Neither the spoken words nor the
/// next command can cross a change of foreground window, user input or lease.
#[derive(Clone, Copy)]
pub(super) struct Wake {
    end: std::time::Instant,
    focus: (isize, u64),
}
impl Wake {
    pub(super) fn new(end: std::time::Instant, focus: Focus) -> Self {
        Self { end, focus }
    }
    pub(super) fn expired(self, onset: std::time::Instant) -> bool {
        onset.saturating_duration_since(self.end) > std::time::Duration::from_millis(800)
    }
    pub(super) fn current(self, onset: Option<Focus>) -> bool {
        onset == Some(self.focus) && self.matches(focus())
    }
    fn matches(self, now: (isize, u64)) -> bool {
        valid_focus(self.focus, now)
    }
}
pub(super) type Focus = (isize, u64);

pub(super) fn valid_focus(original: Focus, current: Focus) -> bool {
    original.0 != 0 && original.1 != u64::MAX && original == current
}
pub(super) fn focus() -> Focus {
    // SAFETY: read a window identifier only, without sending anything to it.
    let hwnd = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() };
    (hwnd.0 as isize, freefall_windows::win::monitor::user_input_count())
}
pub(super) fn name_only(raw: &str) -> bool {
    let name = raw.trim().trim_end_matches(['.', '!', '?', ':', ',', '…']).trim_end();
    after_name(name) == Some("")
}

// Apply ASR punctuation cleanup only to a complete stop request. A dictated
// word, "сто", "стол", a web address or a substring must never match.
fn trim_marks(s: &str) -> &str {
    s.trim_matches(|c| {
        space(c)
            || matches!(
                c,
                '.' | ',' | '!' | '?' | '…' | ':' | ';' | '«' | '»' | '“' | '”' | '„' | '"' | '–' | '—'
            )
    })
}

pub(super) fn stop_word(raw: &str) -> bool {
    matches!(
        trim_marks(raw).to_lowercase().as_str(),
        "стоп"
            | "ступ"
            | "stop"
            | "остановись"
            | "останови лайв"
            | "остановить лайв"
            | "останови live"
            | "остановить live"
            | "стоп виндайв"
            | "стоп windive"
            | "стоп лайв"
            | "стоп live"
            | "стоп запись"
            | "стоп, стоп"
            | "стоп стоп"
    )
}

// Ambiguity permits a local second listen, never a command. A number with
// a dictation verb, a missing address, or trailing words must not match.
pub(super) fn needs_stop_check(raw: &str) -> bool {
    after_name(raw.trim_start_matches(space))
        .is_some_and(|s| matches!(trim_marks(s).to_lowercase().as_str(), "100" | "сто"))
}

pub(super) fn stop_request(raw: &str) -> bool {
    if let Some(cmd) = addressed(raw) {
        return stop_word(cmd);
    }
    // Opening quotes are not action verbs. Accept them only here so the
    // general command parser still rejects quoted dictation.
    if after_name(raw.trim_start_matches(space)).is_some_and(stop_word) {
        return true;
    }
    // A short pause can be transcribed as a sentence boundary in one pass.
    // Only an explicit name and an isolated stop may cross that punctuation.
    trim_marks(raw)
        .split_once(['.', ':', '!', '?', '…'])
        .is_some_and(|(name, rest)| name_only(name) && stop_word(rest))
}

/// Filter normal Type dictation before planning or changing the current task.
pub(super) fn command(raw: &str, parallel_type: bool) -> Option<String> {
    if !parallel_type {
        return Some(super::drive::spoken(raw));
    }
    if stop_request(raw) {
        return Some("стоп".into());
    }
    let mut task = super::drive::spoken(addressed(raw)?);
    if let Some(word) = task.strip_prefix("напечатай слово ")
        && let Some(bare) = word.strip_suffix('.')
        && !bare.is_empty()
        && bare.chars().all(char::is_alphabetic)
    {
        task.pop();
    }
    if stop_word(&task) {
        return Some("стоп".into());
    }
    Some(task)
}

#[cfg(test)]
mod tests {
    use super::{addressed, command};

    #[test]
    fn a_number_is_never_itself_a_stop_request() {
        for raw in ["Компьютер 100.", "Компьютер, сто!", "Виндайв, сто"] {
            assert!(super::needs_stop_check(raw));
            assert!(!super::stop_request(raw));
            assert_ne!(command(raw, true).as_deref(), Some("стоп"));
        }
        for raw in ["100", "сто", "Компьютер, напечатай сто", "Компьютер 100 рублей", "Компьютер, стол"] {
            assert!(!super::needs_stop_check(raw));
        }
    }

    #[test]
    fn addressed_stop_handles_split_sentences_and_quoted_words() {
        for s in [
            "Компьютер. Стоп.",
            "Компьютер «стоп»!",
            "Компьютер, «стоп»!",
            "Computer, stop!",
            "Вин дайв, остановись…",
            "компьютер, СТОП,",
            "Виндайв: стоп!",
            "Компьютер — останови Live",
            "Компьютер, стоп, стоп!",
        ] {
            assert!(super::stop_request(s), "{s}");
            assert_eq!(command(s, true).as_deref(), Some("стоп"), "{s}");
        }
        for s in [
            "стоп",
            "Компьютер, стол",
            "Компьютер, «напечатай стоп»",
            "Компьютер, сто",
            "Компьютер, топ",
            "Стоп. Компьютер.",
            "Компьютер, напечатай слово стоп.",
            "Компьютер, стоп-кран",
            "Напечатай Стоп",
            "Компьютер стоп завтра",
            "Компьютерная. Стоп",
            "Компьютер, не останавливайся",
            "Компьютер, напечатай текст Стоп!",
        ] {
            assert!(!super::stop_request(s), "{s}");
            assert_ne!(command(s, true).as_deref(), Some("стоп"), "{s}");
        }
    }

    #[test]
    fn dictation_is_not_a_command_even_if_it_looks_like_one() {
        assert_eq!(command("Напечатай слово маяк", true), None);
        assert_eq!(command("стоп", true), None);
        assert_eq!(
            command("Компьютер, напечатай слово маяк.", true).as_deref(),
            Some("напечатай слово маяк")
        );
        assert_eq!(
            command("Компьютер, напечатай текст Готово.", true).as_deref(),
            Some("напечатай текст Готово.")
        );
        assert_eq!(
            command("Напечатай слово маяк", false).as_deref(),
            Some("напечатай слово маяк")
        );
    }

    #[test]
    fn split_wake_has_a_short_lifetime_and_is_bound_to_the_original_input() {
        use std::time::{Duration, Instant};
        let end = Instant::now();
        let w = super::Wake { end, focus: (123, 11) };
        assert!(!w.expired(end + Duration::from_millis(450)));
        assert!(w.expired(end + Duration::from_millis(820)));
        assert!(!w.matches((1, 11)) && !w.matches((123, 12)) && w.matches((123, 11)));
        assert!(!super::Wake { end, focus: (0, 11) }.matches((0, 11)));
        for name in ["Компьютер.", "Computer!", "Вин дайв", "Виндев,"] {
            assert!(super::name_only(name));
        }
        for raw in ["Новый компьютер.", "Мой WinDive", "Компьютер работает.", "Компьютерный"]
        {
            assert!(!super::name_only(raw));
        }
        assert_eq!(command("Computer, выдели всё.", true).as_deref(), Some("выдели всё."));
        assert_eq!(command("Компьютер Ступ.", true).as_deref(), Some("стоп"));
        assert_eq!(
            command("Компьютер, напечатай слово ступ.", true).as_deref(),
            Some("напечатай слово ступ")
        );
    }

    #[test]
    fn shared_microphone_samples() {
        assert_eq!(addressed("Виндайв, напечатай слово маяк"), Some("напечатай слово маяк"));
        assert_eq!(
            addressed("Виндайв, напечатай слово ветер"),
            Some("напечатай слово ветер")
        );
        assert_eq!(addressed("Виндайв, стоп"), Some("стоп"));
    }

    #[test]
    fn matches_only_the_name_and_preserves_command_spelling() {
        for name in ["ВИНДАЙВ", "Вин   дайв", "WinDive", "вИнДаЙф", "Виндав", "вин ДАЙФ"]
        {
            for separator in [" ", ",", " , ", " — ", "–", "- ", " - "] {
                let raw = format!("  {name}{separator}Напечатай текст «Май,  Июнь!»");
                assert_eq!(addressed(&raw), Some("Напечатай текст «Май,  Июнь!»"), "{raw}");
            }
        }
    }

    #[test]
    fn ignores_ordinary_dictation_partial_names_and_repeated_addresses() {
        for raw in [
            "",
            "стоп",
            "остановись",
            "напечатай слово ветер",
            "Я сказал Виндайв, стоп",
            "Сначала текст. Виндайв, выдели всё",
            "Виндайв",
            "Вин Дайф,  ",
            "Виндайв, —",
            "Виндайвом напечатай слово",
            "вин дайвинг стоп",
            "WinDive2, стоп",
            "Виндайв-бот, стоп",
            "Вин-дайв, стоп",
            "Вин, дайв, стоп",
            "Виндайв. Стоп",
            "Виндайв\nстоп",
            "Виндайв, WinDive, стоп",
            "Вин дайв Вин дайф стоп",
        ] {
            assert_eq!(addressed(raw), None, "{raw}");
        }
    }
}
