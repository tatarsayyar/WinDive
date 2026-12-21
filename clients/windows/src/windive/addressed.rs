//! In dictation mode only a leading, separate wake name is addressed to us.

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
    (hwnd.0 as isize, crate::platform::win::monitor::user_input_count())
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

// Only complete, isolated mode controls are reserved. In dictation a bare
// "стоп" and instructions such as "напиши стоп диктовка" remain prose.
pub(crate) const MODE_STOPS: &[&str] = &[
    "стоп диктовка", "стоп диктовку", "стоп управление", "стоп живой",
    "стоп живой разговор", "стоп лайв", "стоп live",
    "stop dictation", "stop voice control", "stop live",
];

pub(crate) fn control_words(raw: &str) -> String {
    let text = trim_marks(raw);
    let body = addressed(text).unwrap_or(text);
    body.split(|c: char| space(c) || ",.!?:;…—–-".contains(c))
        .filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ").to_lowercase()
}

pub(crate) fn mode_stop(raw: &str) -> bool {
    raw.len() <= 128 && !raw.chars().any(char::is_control)
        && MODE_STOPS.contains(&control_words(raw).as_str())
}

pub(super) fn stop_word(raw: &str) -> bool {
    matches!(
        trim_marks(raw).to_lowercase().as_str(),
        "стоп"
            | "ступ"
            | "stop"
            | "остановись"
            | "остановить"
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

/// Filter ordinary dictation before planning or changing the current task.
pub(super) fn command(raw: &str, wake_required: bool) -> Option<String> {
    if !wake_required {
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
