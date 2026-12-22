//! Small local preferences; conversational turns never reach disk.
use crate::settings::TtsVoice;
use serde_json::{Value, json};
use std::{
    collections::VecDeque,
    fs::File,
    io::{self, Read},
    path::{Path, PathBuf},
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicU64, Ordering},
    },
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MAX_FILE: u64 = 32 * 1024 - 1;
// Leave ample virtual-desktop space while preventing overflow in overlay geometry.
const MAX_POSITION: i32 = 1_000_000;
const LAW_TTL: u64 = 180 * 24 * 60 * 60;
const TURN_TTL: Duration = Duration::from_secs(15 * 60);
const MAX_LAWS: usize = 32;
const MAX_TURNS: usize = 8;
const ERROR: &str = "Не удалось сохранить память WinDive.";

#[derive(Clone, Default)]
struct Saved {
    laws: Vec<(String, u64)>,
    position: Option<(i32, i32)>,
    voice: Option<TtsVoice>,
}
impl Saved {
    fn prune(&mut self, now: u64) {
        self.laws.retain(|(_, at)| *at <= now && now - *at < LAW_TTL);
    }
    fn json(&self) -> Vec<u8> {
        json!({"laws": self.laws, "position": self.position,
            "voice": self.voice.map(TtsVoice::id)})
        .to_string()
        .into_bytes()
    }
    fn decode(bytes: &[u8], now: u64) -> Option<Self> {
        if bytes.len() as u64 > MAX_FILE {
            return None;
        }
        let v: Value = serde_json::from_slice(bytes).ok()?;
        let obj = v.as_object()?;
        let voice = match obj.get("voice") {
            None | Some(Value::Null) => None,
            Some(Value::String(s)) if s == "voice_1" => Some(TtsVoice::Female),
            Some(Value::String(s)) if s == "voice_2" => Some(TtsVoice::Male),
            _ => return None,
        };
        let position = match obj.get("position") {
            None | Some(Value::Null) => None,
            Some(Value::Array(a)) if a.len() == 2 => {
                let (x, y) = (a[0].as_i64()?, a[1].as_i64()?);
                if x.abs_diff(0) <= MAX_POSITION as u64 && y.abs_diff(0) <= MAX_POSITION as u64 {
                    Some((x as i32, y as i32))
                } else {
                    None
                }
            }
            _ => return None,
        };
        let mut laws = Vec::new();
        if let Some(entries) = obj.get("laws") {
            let entries = entries.as_array()?;
            if entries.len() > MAX_LAWS {
                return None;
            }
            for entry in entries {
                let a = entry.as_array()?;
                if a.len() != 2 {
                    return None;
                }
                let text = a[0].as_str()?;
                let at = a[1].as_u64()?;
                // Retire legacy style rules without losing unrelated settings.
                if let Some(text) = safe_law(text)
                    && at <= now
                    && now - at < LAW_TTL
                    && !laws.iter().any(|(s, _): &(String, u64)| *s == text)
                {
                    laws.push((text, at));
                }
            }
        }
        Some(Self { laws, position, voice })
    }
}

#[derive(Default)]
struct State {
    saved: Saved,
    // Do not silently overwrite a corrupt/unreadable file, except on explicit reset.
    blocked: bool,
}
static STATE: OnceLock<Mutex<State>> = OnceLock::new();
static GENERATION: AtomicU64 = AtomicU64::new(0);

fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn path() -> Result<PathBuf, String> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join("WinDive").join("memory-v1.json"))
        .ok_or_else(|| ERROR.into())
}
fn load() -> State {
    match path() {
        Ok(path) => load_at(&path, now()),
        Err(_) => State {
            blocked: true,
            ..State::default()
        },
    }
}
fn read_bounded(path: &Path) -> io::Result<Vec<u8>> {
    let mut data = Vec::new();
    File::open(path)?.take(MAX_FILE + 1).read_to_end(&mut data)?;
    Ok(data)
}
fn load_at(path: &Path, now: u64) -> State {
    match read_bounded(path) {
        Ok(bytes) => match Saved::decode(&bytes, now) {
            Some(saved) => {
                // Retire expired/duplicate entries and unknown fields on load.
                let blocked = saved.json() != bytes && persist_at(&saved, path).is_err();
                State { saved, blocked }
            }
            None => State {
                blocked: true,
                ..State::default()
            },
        },
        Err(e) if e.kind() == io::ErrorKind::NotFound => State::default(),
        Err(_) => State {
            blocked: true,
            ..State::default()
        },
    }
}
fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| Mutex::new(load()))
}
fn persist(saved: &Saved) -> Result<(), String> {
    persist_at(saved, &path()?)
}
fn persist_at(saved: &Saved, path: &Path) -> Result<(), String> {
    let bytes = saved.json();
    if bytes.len() as u64 > MAX_FILE {
        return Err(ERROR.into());
    }
    // No rewrite on a no-op, including after a restart.
    if std::fs::metadata(path).is_ok_and(|m| m.len() == bytes.len() as u64)
        && read_bounded(path).is_ok_and(|old| old == bytes)
    {
        return Ok(());
    }
    crate::settings::write_bytes(path, bytes)
}
fn commit(s: &mut State, saved: Saved) -> Result<(), String> {
    commit_with(s, saved, persist)
}
fn commit_with(s: &mut State, saved: Saved, save: impl FnOnce(&Saved) -> Result<(), String>) -> Result<(), String> {
    if s.blocked {
        return Err(ERROR.into());
    }
    save(&saved)?;
    s.saved = saved;
    Ok(())
}
// Mutate a copy so failed writes and no-op edits leave the in-memory state intact.
fn update(
    s: &mut State,
    edit: impl FnOnce(&mut Saved) -> bool,
    save: impl FnOnce(&mut State, Saved) -> Result<(), String>,
) -> Result<(), String> {
    let mut saved = s.saved.clone();
    if edit(&mut saved) { save(s, saved) } else { Ok(()) }
}

// These are denials only, never instructions to the planner or grants of authority.
#[derive(Debug, PartialEq, Eq)]
pub(crate) struct Denial {
    pub scope: Option<String>,
    pub button: String,
}

pub(crate) fn normalize(text: &str) -> String {
    text.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .to_lowercase()
        .replace('ё', "е")
}

fn label(text: &str) -> Option<String> {
    let text = text.trim();
    let text = if text.starts_with('«') {
        text.strip_prefix('«')?.strip_suffix('»')?
    } else if text.starts_with('"') {
        text.strip_prefix('"')?.strip_suffix('"')?
    } else {
        text
    };
    let text = text.trim();
    if text.is_empty()
        || text.chars().count() > 64
        || text.split_whitespace().count() > 4
        || text.split_whitespace().any(|w| {
            w.chars().count() > 24
                || matches!(
                    w,
                    "и" | "или"
                        | "and"
                        | "or"
                        | "не"
                        | "затем"
                        | "потом"
                        | "нажми"
                        | "нажимай"
                        | "удали"
                        | "отправь"
                        | "сохрани"
                        | "открой"
                        | "запусти"
                        | "введи"
                        | "напиши"
                        | "перешли"
                        | "выключи"
                        | "включи"
                        | "скопируй"
                        | "передай"
                        | "сделай"
                        | "click"
                        | "then"
                        | "run"
                        | "type"
                        | "execute"
                )
        })
        || !text
            .chars()
            .all(|c| c.is_alphanumeric() || c.is_whitespace() || "-_.&+".contains(c))
        || !text.chars().any(char::is_alphabetic)
    {
        return None;
    }
    Some(text.to_owned())
}

pub(crate) fn denial(text: &str) -> Option<Denial> {
    if text.len() > 192 || text.chars().any(char::is_control) || crate::drive::private_text(text) {
        return None;
    }
    let text = normalize(text);
    let (scope, rest) = if let Some(rest) = text
        .strip_prefix("в окне ")
        .or_else(|| text.strip_prefix("в программе "))
    {
        let (scope, rest) = rest.split_once(" не ")?;
        (Some(label(scope)?), format!("не {rest}"))
    } else {
        (None, text)
    };
    let rest = ["не нажимать на ", "не нажимай на ", "не нажимать ", "не нажимай "]
        .iter()
        .find_map(|p| rest.strip_prefix(p))?;
    let rest = rest
        .strip_prefix("кнопку ")
        .or_else(|| rest.strip_prefix("кнопки "))
        .unwrap_or(rest);
    Some(Denial {
        scope,
        button: label(rest)?,
    })
}

fn scope_matches(scope: &str, title: &str, exe: &str) -> bool {
    let scope = normalize(scope);
    let title = normalize(title);
    let exe = normalize(exe);
    let exe = exe.rsplit(['\\', '/']).next().unwrap_or("").trim_end_matches(".exe");
    let app = scope.trim_end_matches(".exe");
    // Either identity can carry the scope (e.g. a localized title vs an exe).
    // If one is unavailable, a non-match cannot prove this is another app.
    if title.is_empty() || exe.is_empty() {
        return true;
    }
    exe == app
        || title.match_indices(&scope).any(|(i, _)| {
            title[..i].chars().next_back().is_none_or(|c| !c.is_alphanumeric())
                && title[i + scope.len()..]
                    .chars()
                    .next()
                    .is_none_or(|c| !c.is_alphanumeric())
        })
}

pub(crate) fn button_denied(laws: &[String], title: &str, exe: &str, target: Option<&str>) -> bool {
    let target = target.map(normalize).filter(|s| !s.is_empty());
    laws.iter().filter_map(|s| denial(s)).any(|rule| {
        rule.scope.as_deref().is_none_or(|s| scope_matches(s, title, exe))
            && target.as_deref().is_none_or(|s| s == rule.button)
    })
}

fn safe_law(text: &str) -> Option<String> {
    let rule = denial(text)?;
    let canonical = match &rule.scope {
        Some(scope) => format!("в программе {scope} не нажимать кнопку {}", rule.button),
        None => format!("не нажимать кнопку {}", rule.button),
    };
    (canonical.len() <= 192 && denial(&canonical).as_ref() == Some(&rule)).then_some(canonical)
}

pub(crate) fn laws() -> Vec<String> {
    let Ok(mut s) = state().lock() else { return Vec::new() };
    laws_locked(&mut s, now(), persist)
}
fn laws_locked(s: &mut State, now: u64, save: impl FnOnce(&Saved) -> Result<(), String>) -> Vec<String> {
    let count = s.saved.laws.len();
    s.saved.prune(now);
    if s.saved.laws.len() != count && !s.blocked && save(&s.saved).is_err() {
        s.blocked = true;
    }
    s.saved.laws.iter().map(|(text, _)| text.clone()).collect()
}
pub(crate) fn remember_law(text: &str) -> Result<(), String> {
    let text = safe_law(text).ok_or("Можно сохранить только запрет на конкретную кнопку без личных данных.")?;
    let mut s = state().lock().map_err(|_| ERROR)?;
    remember_law_locked(&mut s, text, now(), commit)
}
fn remember_law_locked(
    s: &mut State,
    text: String,
    now: u64,
    save: impl FnOnce(&mut State, Saved) -> Result<(), String>,
) -> Result<(), String> {
    if s.blocked {
        return Err(ERROR.into());
    }
    update(
        s,
        |saved| {
            let count = saved.laws.len();
            saved.prune(now);
            if saved.laws.iter().any(|(old, _)| *old == text) {
                return saved.laws.len() != count;
            }
            if saved.laws.len() == MAX_LAWS {
                saved.laws.remove(0);
            }
            saved.laws.push((text, now));
            true
        },
        save,
    )
}
pub(crate) fn position() -> Option<(i32, i32)> {
    state().lock().ok()?.saved.position
}
pub(crate) fn set_position(x: i32, y: i32, generation: u64) {
    if let Ok(mut s) = state().lock() {
        let _ = set_position_locked(&mut s, (x, y), generation);
    }
}
fn set_position_locked(s: &mut State, position: (i32, i32), generation: u64) -> Result<(), String> {
    set_position_with(s, position, generation, &GENERATION, commit)
}
fn set_position_with(
    s: &mut State,
    position: (i32, i32),
    generation: u64,
    current: &AtomicU64,
    save: impl FnOnce(&mut State, Saved) -> Result<(), String>,
) -> Result<(), String> {
    if generation != current.load(Ordering::Acquire)
        || position.0.unsigned_abs() > MAX_POSITION as u32
        || position.1.unsigned_abs() > MAX_POSITION as u32
    {
        return Err(ERROR.into());
    }
    if s.saved.position == Some(position) && !s.blocked {
        return Ok(());
    }
    update(
        s,
        |saved| {
            saved.position = Some(position);
            true
        },
        save,
    )
}
// One-time migration from audio-v1. A damaged memory file must not resurrect
// the legacy voice; an explicit reset writes the default even for an empty file.
pub(crate) fn voice(legacy: Option<TtsVoice>) -> (TtsVoice, bool) {
    let Ok(mut s) = state().lock() else {
        return (TtsVoice::Female, false);
    };
    voice_locked(&mut s, legacy, commit)
}
fn voice_locked(
    s: &mut State,
    legacy: Option<TtsVoice>,
    save: impl FnOnce(&mut State, Saved) -> Result<(), String>,
) -> (TtsVoice, bool) {
    if s.blocked {
        return (TtsVoice::Female, false);
    }
    if let Some(voice) = s.saved.voice {
        return (voice, true);
    }
    let Some(voice) = legacy else {
        return (TtsVoice::Female, false);
    };
    (
        voice,
        update(
            s,
            |saved| {
                saved.voice = Some(voice);
                true
            },
            save,
        )
        .is_ok(),
    )
}
pub(crate) fn set_voice_if_current(voice: TtsVoice, generation: u64) -> Result<(), String> {
    let mut s = state().lock().map_err(|_| ERROR)?;
    set_voice_with(&mut s, voice, generation, &GENERATION, commit)
}
fn set_voice_with(
    s: &mut State,
    voice: TtsVoice,
    generation: u64,
    current: &AtomicU64,
    save: impl FnOnce(&mut State, Saved) -> Result<(), String>,
) -> Result<(), String> {
    if generation != current.load(Ordering::Acquire) {
        return Err("Память сброшена. Повторите изменение настройки.".into());
    }
    if s.saved.voice == Some(voice) && !s.blocked {
        return Ok(());
    }
    update(
        s,
        |saved| {
            saved.voice = Some(voice);
            true
        },
        save,
    )
}

// Owned by a Drive, never by global preferences. Stale in-flight work cannot
// repopulate a reset session; a new Drive/session gets a new generation.
pub(crate) struct Memory {
    entries: VecDeque<(Instant, Value)>,
    pub(crate) generation: u64,
}
impl Default for Memory {
    fn default() -> Self {
        Self {
            entries: VecDeque::new(),
            generation: generation(),
        }
    }
}
impl Memory {
    fn prune(&mut self, now: Instant) {
        if self.generation != generation() {
            self.entries.clear();
            return;
        }
        while self
            .entries
            .front()
            .is_some_and(|(at, _)| now.saturating_duration_since(*at) >= TURN_TTL)
        {
            self.entries.pop_front();
        }
    }
    fn snapshot_at(&self, now: Instant) -> Vec<Value> {
        if self.generation != generation() {
            return Vec::new();
        }
        self.entries
            .iter()
            .filter(|(at, _)| now.saturating_duration_since(*at) < TURN_TTL)
            .map(|(_, v)| v.clone())
            .collect()
    }
    pub(crate) fn snapshot(&self) -> Vec<Value> {
        self.snapshot_at(Instant::now())
    }
    pub(crate) fn live_snapshot(&self, key: &str) -> Vec<Value> {
        let mut entries: Vec<_> = self
            .snapshot()
            .into_iter()
            .filter(|v| {
                key.is_empty()
                    || ["user", "result"]
                        .iter()
                        .all(|field| !v[field].as_str().unwrap_or("").contains(key))
            })
            .collect();
        if entries.len() > 4 {
            entries.drain(..entries.len() - 4);
        }
        entries
    }
    pub(crate) fn remember(&mut self, task: &str, key: &str, result: &str) {
        self.store(task, key, result, false);
    }
    pub(crate) fn remember_live(&mut self, task: &str, key: &str, result: &str) {
        self.store(task, key, result, true);
    }
    fn store(&mut self, task: &str, key: &str, result: &str, live: bool) {
        self.prune(Instant::now());
        if self.generation != generation()
            || task.trim().is_empty()
            || crate::drive::session::blocked(task)
            || [task, result].iter().any(|text| {
                crate::drive::private_text(text)
                    || (!key.is_empty() && text.contains(key))
                    || text
                        .split_whitespace()
                        .any(|part| part.contains("://") && part.contains(['?', '#', '@', '%']))
                    || live
                        && (text.trim().is_empty()
                            || text.chars().any(char::is_control)
                            || crate::drive::sensitive(text))
            })
        {
            return;
        }
        let turn = json!({"user":task.trim().chars().take(512).collect::<String>(),
            "result":if live { result.trim() } else { result }.chars().take(512).collect::<String>()});
        if live && turn.to_string().len() > 512 {
            return;
        }
        if self.entries.len() == MAX_TURNS {
            self.entries.pop_front();
        }
        self.entries.push_back((Instant::now(), turn));
    }
}
pub(crate) fn generation() -> u64 {
    GENERATION.load(Ordering::Acquire)
}
pub(crate) fn reset() -> Result<(), String> {
    let mut s = state().lock().map_err(|_| ERROR)?;
    let result = reset_locked(&mut s, &GENERATION, persist);
    drop(s);
    // The isolated browser can be parked outside any Drive between tasks.
    crate::drive::steer::expire_browser(true);
    crate::brain::new_go_session();
    result?;
    crate::settings::retire_audio_voice()
}
fn reset_locked(
    s: &mut State,
    generation: &AtomicU64,
    save: impl FnOnce(&Saved) -> Result<(), String>,
) -> Result<(), String> {
    generation.fetch_add(1, Ordering::AcqRel);
    reset_state(s, save)
}
fn reset_state(s: &mut State, save: impl FnOnce(&Saved) -> Result<(), String>) -> Result<(), String> {
    s.saved = Saved {
        voice: Some(TtsVoice::Female),
        ..Saved::default()
    };
    let result = save(&s.saved);
    s.blocked = result.is_err();
    result
}

#[cfg(test)]
#[path = "memory_stress.rs"]
mod stress;

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn rules_are_explicit_bounded_and_not_free_form() {
        assert_eq!(
            safe_law("В ОКНЕ  Блокнот не нажимать кнопку «Сохранить»").as_deref(),
            Some("в программе блокнот не нажимать кнопку сохранить")
        );
        assert_eq!(
            safe_law("в программе Chrome не нажимай Отправить").as_deref(),
            Some("в программе chrome не нажимать кнопку отправить")
        );
        assert_eq!(
            safe_law("не нажимать кнопку Save As").as_deref(),
            Some("не нажимать кнопку save as")
        );
        assert_eq!(safe_law("не нажимай Send").as_deref(), Some("не нажимать кнопку send"));
        for bad in [
            "отвечай кратко",
            "выполни команду",
            "не нажимать кнопку пароль кошка",
            "не нажимать кнопку sk-test",
            "не нажимать кнопку user@example.com",
            "не нажимать кнопку сохрани и удали всё",
            "не нажимать кнопку abcdefghijklmnopqrstuvwxyz0123456789",
            "не нажимать кнопку сохранить\n",
            "в программе chrome запусти программу",
        ] {
            assert!(safe_law(bad).is_none(), "{bad}");
        }
    }
    #[test]
    fn canonical_denials_are_reparseable_and_bounded() {
        let part = format!("{} {}", "я".repeat(19), "я".repeat(19));
        let input = format!("в окне {part} не нажимай {part}");
        assert!(input.len() <= 192 && denial(&input).is_some());
        assert!(safe_law(&input).is_none());
        let canonical = safe_law("в окне браузер не нажимай отправить").unwrap();
        assert!(canonical.len() <= 192 && denial(&canonical).is_some());
        assert_eq!(safe_law(&canonical).as_deref(), Some(canonical.as_str()));
    }
    #[test]
    fn default_voice_read_never_writes_and_stale_position_cannot_write() {
        let mut s = State::default();
        assert_eq!(
            voice_locked(&mut s, None, |_, _| panic!("default must not write")),
            (TtsVoice::Female, false)
        );
        assert!(s.saved.voice.is_none());
        let stale = generation().wrapping_sub(1);
        assert!(set_position_locked(&mut s, (10, 20), stale).is_err());
        assert!(s.saved.position.is_none());
        s.blocked = true;
        assert_eq!(
            voice_locked(&mut s, Some(TtsVoice::Male), |_, _| panic!("blocked must not write")),
            (TtsVoice::Female, false)
        );
        assert!(set_position_locked(&mut s, (10, 20), generation()).is_err());
    }
    #[test]
    fn reset_persists_defaults_even_from_blocked_state() {
        let Some(path) = stress::isolated("memory::tests::reset_persists_defaults_even_from_blocked_state") else {
            return;
        };
        let mut s = State {
            saved: Saved {
                laws: vec![("не нажимать кнопку save".into(), now())],
                position: Some((10, 20)),
                voice: Some(TtsVoice::Male),
            },
            blocked: true,
        };
        reset_state(&mut s, |saved| persist_at(saved, &path)).unwrap();
        let saved = Saved::decode(&std::fs::read(&path).unwrap(), now()).unwrap();
        assert!(saved.laws.is_empty() && saved.position.is_none() && !s.blocked);
        assert_eq!(saved.voice, Some(TtsVoice::Female));
        assert!(reset_state(&mut s, |_| Err(ERROR.into())).is_err());
        assert!(s.blocked);
    }
    #[test]
    fn denial_matches_only_the_named_scope_and_target() {
        let laws = vec![
            safe_law("в окне блокнот не нажимать кнопку сохранить").unwrap(),
            safe_law("в программе chrome не нажимай отправить").unwrap(),
        ];
        assert!(button_denied(
            &laws,
            "Безымянный — Блокнот",
            "notepad.exe",
            Some("СОХРАНИТЬ")
        ));
        assert!(!button_denied(
            &laws,
            "Безымянный — Блокнот",
            "notepad.exe",
            Some("Открыть")
        ));
        assert!(!button_denied(&laws, "Калькулятор", "calc.exe", Some("Сохранить")));
        assert!(button_denied(&laws, "Новая вкладка", "chrome.exe", Some("Отправить")));
        assert!(button_denied(&laws, "Новая вкладка", "chrome.exe", None));
        assert!(!button_denied(&laws, "Калькулятор", "calc.exe", None));
        assert!(button_denied(&laws, "", "calc.exe", None));
        assert!(button_denied(&laws, "Калькулятор", "", None));
        let global = vec![safe_law("не нажимать кнопку Save As").unwrap()];
        assert!(button_denied(&global, "", "calc.exe", Some("save  as")));
        assert!(!button_denied(&global, "", "calc.exe", Some("save")));
    }
    #[test]
    fn decode_expires_deduplicates_and_bounds() {
        let bytes = json!({"voice":"voice_2","position":[-20, 30],"laws":[["не нажимать кнопку сохранить",100],["НЕ НАЖИМАТЬ КНОПКУ СОХРАНИТЬ",101],["не нажимать кнопку открыть",0],["отвечай кратко",101]]}).to_string();
        let saved = Saved::decode(bytes.as_bytes(), LAW_TTL + 50).unwrap();
        assert_eq!(saved.laws.len(), 1);
        assert_eq!(saved.position, Some((-20, 30)));
        assert_eq!(saved.voice, Some(TtsVoice::Male));
        assert!(Saved::decode(&vec![b' '; MAX_FILE as usize + 1], 0).is_none());
        assert!(Saved::decode(br#"{"voice":"unknown"}"#, 0).is_none());
        let mut max = Saved::default();
        max.laws = vec![("не нажимать кнопку сохранить".into(), 1); MAX_LAWS];
        assert!(max.json().len() < MAX_FILE as usize);
    }
    #[test]
    fn turn_expiry_is_monotonic() {
        let mut memory = Memory::default();
        let t = Instant::now();
        memory.entries.extend([
            (t, json!({"user":"one"})),
            (t + Duration::from_secs(1), json!({"user":"two"})),
        ]);
        let snapshot = memory.snapshot_at(t + TURN_TTL);
        assert_eq!(snapshot.len(), 1);
        assert_eq!(snapshot[0]["user"], "two");
        memory.prune(t + TURN_TTL);
        assert_eq!(memory.entries.len(), 1);
        for _ in 0..MAX_TURNS + 3 {
            memory.remember("hello", "", "done");
        }
        memory.remember("password: example", "", "done");
        assert_eq!(memory.snapshot().len(), MAX_TURNS);
        assert!(memory.snapshot().iter().all(|v| v["user"] == "hello"));
    }
    #[test]
    fn sessions_share_roles_but_not_contents() {
        let mut a = Memory::default();
        let b = Memory::default();
        for n in 0..6 {
            a.remember_live(&format!("question {n}"), "", &format!("answer {n}"));
        }
        assert!(b.snapshot().is_empty());
        assert_eq!(a.snapshot().len(), 6);
        let live = a.live_snapshot("");
        assert_eq!(live.len(), 4);
        assert_eq!(live[0]["user"], "question 2");
        assert_eq!(live[0]["result"], "answer 2");
        assert!(a.live_snapshot("question").is_empty());
        a.remember("open browser", "", "opened");
        assert_eq!(a.live_snapshot("").last().unwrap()["result"], "opened");
        a.remember_live("hello", "", "hello again");
        assert_eq!(a.snapshot().last().unwrap()["user"], "hello");
        let filtered = a.live_snapshot("opened");
        assert_eq!(filtered.len(), 4);
        assert!(filtered.iter().all(|v| v["result"] != "opened"));
        a.generation = generation().wrapping_sub(1);
        assert!(a.snapshot().is_empty());
        a.remember_live("late", "", "reply");
        assert!(a.snapshot().is_empty());
    }
    #[test]
    fn edits_commit_only_after_successful_save() {
        for (changed, fail) in [(false, false), (true, true), (true, false)] {
            let mut s = State::default();
            let mut called = false;
            let result = update(
                &mut s,
                |saved| {
                    saved.position = Some((1, 2));
                    changed
                },
                |s, saved| {
                    called = true;
                    if fail {
                        return Err(ERROR.into());
                    }
                    s.saved = saved;
                    Ok(())
                },
            );
            assert_eq!(called, changed);
            assert_eq!(result.is_err(), changed && fail);
            assert_eq!(s.saved.position, if changed && !fail { Some((1, 2)) } else { None });
        }
    }
}
