//! Only complete mode requests and explicit wake names are addressed to us.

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

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(crate) enum Control { Stop, Dictate, Command, ToggleCommand, Live }

// Compare entire command words, never replace substrings in the transcript.
// A Russian decoder sometimes emits one English word inside a Russian phrase.
pub(crate) fn control_words(raw: &str) -> String {
    let text = trim_marks(raw);
    let body = addressed(text).unwrap_or(text);
    body.split(|c: char| space(c) || ",.!?:;…—–-".contains(c))
        .filter(|s| !s.is_empty()).collect::<Vec<_>>().join(" ").to_lowercase()
}

fn key(word:&str)->String {
    // In the stop prefix, Cyrillic р and с may be visual Latin p and c.
    let (first, rest)=word.split_once(' ').unwrap_or((word,""));
    let mixed=first.chars().any(|c|c.is_ascii_alphabetic());
    let normalized;
    let word=if mixed {
        normalized = format!("{} {}",first.replace('р',"p").replace('с',"s"),rest);
        normalized.trim_end()
    } else {word};
    word.replace('ю', "yu").replace('ч', "ch").replace('ж', "zh").chars().map(|c| match c {
        'а'=>'a','б'=>'b','в'=>'v','г'=>'g','д'=>'d','е'|'ё'=>'e',
        'з'=>'z','и'|'й'=>'i','к'=>'k','л'=>'l','м'=>'m','н'=>'n','о'=>'o',
        'п'=>'p','р'=>'r','с'=>'s','т'=>'t','у'=>'u','ф'=>'f',
        _=>c,
    }).collect()
}

pub(crate) fn bare_stop(s:&str)->bool {
    matches!(key(&control_words(s)).as_str(),"stop"|"ctop")
}

fn compact_word(s: &str) -> String {
    s.chars()
        .filter(|c| c.is_alphanumeric())
        .flat_map(char::to_lowercase)
        .map(|c| if c == 'ё' { 'е' } else { c })
        .collect()
}

#[test]
fn custom_word_spacing_and_accent() {
    assert_eq!(compact_word("Ёлка, лети!"),compact_word("елкалети"));
}
fn matches_control_word(raw_mode: &str) -> bool {
    let spoken = compact_word(raw_mode);
    if spoken.is_empty() {
        return false;
    }
    let configured = compact_word(crate::settings::audio().control_word_display());
    if !configured.is_empty() && spoken == configured {
        return true;
    }
    // Built-in phonetic tolerance for the default "Ракомакафо" easter egg.
    if configured == compact_word(crate::settings::DEFAULT_CONTROL_WORD) {
        let phonetic = key(&control_words(raw_mode)).replace(' ', "");
        return matches!(
            spoken.as_str(),
            "ракомакафо" | "ракамакафо" | "рокомакофо" | "рокамакафо" | "ракамакафа" | "ракомакафа"
                | "ракамакофо" | "рокомакафо" | "rakamakafo" | "rockamakafo" | "rakomakafo"
        ) || matches!(
            phonetic.as_str(),
            "rakomakafo" | "rakamakafo" | "rokomakofo" | "rokamakafo" | "rakamakafa" | "rakomakafa"
        );
    }
    false
}

pub(crate) fn control(raw:&str) -> Option<Control> {
    use Control::*;
    if raw.len()>128 || raw.chars().any(char::is_control) {return None;}
    let words = control_words(raw);
    let normalized=key(&words);
    let (stop,mode,raw_mode)=match normalized.split_once(' ') {
        Some(("stop"|"ctop",tail))=>(true,tail,words.split_once(' ').map_or("", |x| x.1)),
        Some(("vklyuchi"|"start"|"enable",tail))=>(false,tail,words.split_once(' ').map_or("", |x| x.1)),
        _=>(false,normalized.as_str(),words.as_str()),
    };
    if !stop && matches_control_word(raw_mode) {
        return Some(ToggleCommand);
    }
    // Normalize graphemes only after an explicit stop word. GigaAM can
    // produce English “ck” for /k/ and confuse unstressed Russian vowels.
    let folded;
    let mode = if stop {
        folded = mode.replace("ck","k").replace("ct","kt").replace("ei","oi");
        folded.as_str()
    } else {mode};
    let selected = match mode {
        "diktovka"|"diktovku"|"diktovat"|"diktui"|"dictovka"|"dictoka"|"diktoka"|"dictation"|"diktation"=>Dictate,
        "upravlenie"|"upravlyat"|"komandi"|"komandy"|"voice control"|"control"=>Command,
        "zhivoi"|"zhivoi razgovor"|"zhivoy"|"laiv"|"live"|"live conversation"=>Live,
        _=>return None,
    };
    Some(if stop {Stop} else {selected})
}

pub(crate) fn mode_stop(raw:&str)->bool {control(raw)==Some(Control::Stop)}

#[test]
fn control_requires_a_complete_utterance(){
    use Control::*;
    for s in ["Управление", "включи управление!", "Компьютер, включи управление", "Voice control"] {
        assert_eq!(control(s),Some(Command));
    }
    for s in ["стоп диктовка","stop dictoka","СТОП, live", "stор диктовка", "Стоп живей.", "Stop Dickтовка", "stop управление", "стоп живой разговор"] {
        assert_eq!(control(s),Some(Stop),"{s}");
    }
    for s in ["стоп","не надо управление","напиши стоп диктовка","управление проектом","напиши живой разговор"] {
        assert_eq!(control(s),None);
    }
    assert_eq!(control("живой разговор"),Some(Live));
    assert_eq!(control("включи живой разговор"),Some(Live));
    assert_eq!(control("включи диктовку"),Some(Dictate));
    for easter in ["Ракомакафо", "рака мака фо!", "Ракамакафо.", "Компьютер, ракомакафо", "Rakamakafo"] {
        assert_eq!(control(easter), Some(ToggleCommand), "{easter}");
    }
    assert_eq!(control("Напиши ракомакафо в чат"), None);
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
