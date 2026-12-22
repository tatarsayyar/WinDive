//! Small persistent preferences and laws; conversation turns never touch disk.
use crate::{R, root};
use serde_json::{Value as V, json};
use std::{
    collections::VecDeque,
    io,
    sync::{Mutex, OnceLock},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const LAW_TTL: u64 = 180 * 24 * 60 * 60;
const TURN_TTL: Duration = Duration::from_secs(15 * 60);
const FILE_LIMIT: usize = 32767;
const MAX_LAWS: usize = 32;
const MAX_TURNS: usize = 8;
fn error(s: &'static str) -> Box<dyn std::error::Error + Send + Sync> {
    io::Error::new(io::ErrorKind::InvalidData, s).into()
}
fn now() -> R<u64> {
    Ok(SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs())
}
#[derive(Clone, Default)]
struct Persistent {
    laws: Vec<(String, u64)>,
    position: Option<(i32, i32)>,
    voice: Option<i32>,
}
impl Persistent {
    fn parse(v: V, time: u64) -> R<Self> {
        let laws = v
            .get("laws")
            .and_then(V::as_array)
            .ok_or_else(|| error("invalid memory laws"))?;
        if laws.len() > MAX_LAWS {
            return Err(error("too many memory laws"));
        }
        let mut out = Self::default();
        for law in laws {
            let a = law
                .as_array()
                .filter(|a| a.len() == 2)
                .ok_or_else(|| error("invalid memory law"))?;
            let text = a[0]
                .as_str()
                .filter(|s| !s.trim().is_empty() && s.len() <= 4096)
                .ok_or_else(|| error("invalid memory law"))?;
            let t = a[1].as_u64().ok_or_else(|| error("invalid memory timestamp"))?;
            // Reject future timestamps from the visible set, rather than giving them an extended TTL.
            if t <= time && time - t < LAW_TTL {
                out.laws.push((text.to_owned(), t));
            }
        }
        out.position = match v.get("position") {
            None | Some(V::Null) => None,
            Some(V::Array(a)) if a.len() == 2 => {
                let x = i32::try_from(a[0].as_i64().ok_or_else(|| error("invalid position"))?)
                    .map_err(|_| error("invalid position"))?;
                let y = i32::try_from(a[1].as_i64().ok_or_else(|| error("invalid position"))?)
                    .map_err(|_| error("invalid position"))?;
                Some((x, y))
            }
            _ => return Err(error("invalid position")),
        };
        out.voice = match v.get("voice") {
            None | Some(V::Null) => None,
            Some(V::String(s)) if s == "voice_1" => Some(0),
            Some(V::String(s)) if s == "voice_2" => Some(1),
            _ => return Err(error("invalid voice")),
        };
        Ok(out)
    }
    fn prune(&mut self, time: u64) {
        self.laws.retain(|(_, t)| *t <= time && time - *t < LAW_TTL);
    }
    fn value(&self) -> V {
        json!({"laws":self.laws,"position":self.position.map(|(x,y)|[x,y]),"voice":self.voice.map(|v|if v==1 {"voice_2"} else {"voice_1"})})
    }
    fn save_at(&self, path: &std::path::Path) -> R {
        let bytes = serde_json::to_vec(&self.value())?;
        if bytes.len() > FILE_LIMIT {
            return Err(error("memory limit exceeded"));
        }
        crate::config::atomic(path, &bytes)
    }
    fn save(&self) -> R {
        self.save_at(&root().join("memory-v1.json"))
    }
}
struct Turn {
    user: String,
    answer: String,
    at: Instant,
}
#[derive(Default)]
struct State {
    disk: Persistent,
    turns: VecDeque<Turn>,
    failed: bool,
}
impl State {
    fn open() -> R<Self> {
        let path = root().join("memory-v1.json");
        let disk = match crate::config::read_limited(&path, FILE_LIMIT)? {
            Some(bytes) => Persistent::parse(
                serde_json::from_slice(&bytes).map_err(|_| error("invalid memory JSON"))?,
                now()?,
            )?,
            None => Persistent::default(),
        };
        Ok(Self {
            disk,
            turns: VecDeque::new(),
            failed: false,
        })
    }
    fn prune(&mut self) {
        if let Ok(t) = now() {
            self.disk.prune(t);
        } else {
            self.disk.laws.clear();
        }
        let instant = Instant::now();
        self.turns
            .retain(|t| instant.checked_duration_since(t.at).is_some_and(|age| age < TURN_TTL));
    }
    fn commit(&mut self, next: Persistent) -> R {
        if self.failed {
            return Err(error("memory unavailable"));
        }
        next.save()?;
        self.disk = next;
        Ok(())
    }
    fn update(&mut self, edit: impl FnOnce(&mut Persistent) -> R) -> R {
        self.prune();
        let mut next = self.disk.clone();
        edit(&mut next)?;
        self.commit(next)
    }
}
static STATE: OnceLock<Mutex<State>> = OnceLock::new();
fn state() -> &'static Mutex<State> {
    STATE.get_or_init(|| {
        Mutex::new(State::open().unwrap_or_else(|_| State {
            failed: true,
            ..State::default()
        }))
    })
}
fn lock() -> R<std::sync::MutexGuard<'static, State>> {
    state().lock().map_err(|_| error("memory lock poisoned"))
}
fn legacy_voice(v: &V) -> Option<i32> {
    match v {
        V::String(s) if s == "voice_1" || s == "0" => Some(0),
        V::String(s) if s == "voice_2" || s == "1" => Some(1),
        V::Number(n) if n.as_i64() == Some(0) => Some(0),
        V::Number(n) if n.as_i64() == Some(1) => Some(1),
        _ => None,
    }
}
/// Called on config load. Existing memory takes precedence; legacy audio is only removed after a successful write.
pub(crate) fn migrate_audio() -> R {
    let mut state = lock()?;
    migrate_at(
        &mut state,
        &root().join("audio-v1.json"),
        &root().join("memory-v1.json"),
    )
}
fn migrate_at(state: &mut State, path: &std::path::Path, memory: &std::path::Path) -> R {
    if state.failed {
        return Err(error("memory unavailable"));
    }
    let Some(bytes) = crate::config::read_limited(path, 65536)? else {
        return Ok(());
    };
    let mut audio: V = serde_json::from_slice(&bytes).map_err(|_| error("invalid audio JSON"))?;
    let Some(voice) = audio.get("tts_voice") else {
        return Ok(());
    };
    let legacy = legacy_voice(voice).ok_or_else(|| error("invalid legacy voice"))?;
    if state.disk.voice.is_none() {
        let mut next = state.disk.clone();
        next.voice = Some(legacy);
        next.save_at(memory)?;
        state.disk = next;
    }
    audio
        .as_object_mut()
        .ok_or_else(|| error("invalid audio config"))?
        .remove("tts_voice");
    crate::config::atomic(path, &serde_json::to_vec(&audio)?)
}
pub fn voice() -> i32 {
    lock().ok().and_then(|s| s.disk.voice).unwrap_or(0)
}
pub fn set_voice(v: i32) -> R {
    if !matches!(v, 0 | 1) {
        return Err(error("invalid voice"));
    }
    lock()?.update(|disk| {
        disk.voice = Some(v);
        Ok(())
    })
}
pub fn position() -> Option<(i32, i32)> {
    lock().ok().and_then(|s| s.disk.position)
}
pub fn set_position(x: i32, y: i32) -> R {
    lock()?.update(|disk| {
        disk.position = Some((x, y));
        Ok(())
    })
}
pub fn reset() -> R {
    let mut s = lock()?;
    let mut d = s.disk.clone();
    d.laws.clear();
    s.commit(d)?;
    s.turns.clear();
    Ok(())
}
pub fn remember(rule: &str) -> R {
    let rule = rule.trim();
    if rule.is_empty() || rule.len() > 4096 {
        return Err(error("invalid memory law"));
    }
    lock()?.update(|disk| {
        disk.laws.retain(|(text, _)| text != rule);
        if disk.laws.len() >= MAX_LAWS {
            return Err(error("too many memory laws"));
        }
        disk.laws.push((rule.to_owned(), now()?));
        Ok(())
    })
}
pub fn push(user: &str, answer: &str) {
    if let Ok(mut s) = lock() {
        s.prune();
        // Reject pathological turns rather than truncating UTF-8 or allowing unbounded process memory.
        if user.len() > 65536 || answer.len() > 65536 {
            return;
        }
        while s.turns.len() >= MAX_TURNS {
            s.turns.pop_front();
        }
        s.turns.push_back(Turn {
            user: user.to_owned(),
            answer: answer.to_owned(),
            at: Instant::now(),
        });
    }
}
pub fn context() -> V {
    let Ok(mut s) = lock() else {
        return json!({"laws":[],"turns":[]});
    };
    s.prune();
    json!({"laws":s.disk.laws.iter().map(|(text,_)|text).collect::<Vec<_>>(),"turns":s.turns.iter().map(|t|json!({"user":t.user,"answer":t.answer})).collect::<Vec<_>>()})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn laws_expire_and_future_is_not_accepted() {
        let time = LAW_TTL + 100;
        let v = json!({"laws":[["keep",time-1],["expired",time-LAW_TTL],["future",time+1]],"position":[-5,7],"voice":"voice_2"});
        let mut p = Persistent::parse(v, time).unwrap();
        assert_eq!(p.laws, vec![("keep".into(), time - 1)]);
        assert_eq!(p.position, Some((-5, 7)));
        assert_eq!(p.voice, Some(1));
        p.prune(time + LAW_TTL);
        assert!(p.laws.is_empty());
    }
    #[test]
    fn law_limits_and_legacy_voices() {
        let laws: Vec<_> = (0..33).map(|_| json!(["x", 1])).collect();
        assert!(Persistent::parse(json!({"laws":laws}), 1).is_err());
        assert_eq!(legacy_voice(&json!("voice_2")), Some(1));
        assert_eq!(legacy_voice(&json!(0)), Some(0));
        assert_eq!(legacy_voice(&json!("wrong")), None);
    }
    #[test]
    fn migration_uses_only_supplied_paths_and_is_transactional() {
        use std::{
            fs,
            sync::atomic::{AtomicU64, Ordering},
        };
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "windive-memory-test-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        fs::create_dir(&dir).unwrap();
        let audio = dir.join("audio.json");
        let memory = dir.join("memory.json");
        let mut state = State::default();
        let legacy = br#"{"tts_voice":"voice_2","fast_live":true,"mic":"test"}"#;
        fs::write(&audio, legacy).unwrap();
        // A failed memory write must not remove the legacy value or modify in-memory state.
        fs::create_dir(&memory).unwrap();
        assert!(migrate_at(&mut state, &audio, &memory).is_err());
        assert_eq!(fs::read(&audio).unwrap(), legacy);
        assert_eq!(state.disk.voice, None);
        fs::remove_dir(&memory).unwrap();
        migrate_at(&mut state, &audio, &memory).unwrap();
        assert_eq!(state.disk.voice, Some(1));
        let persisted: V = serde_json::from_slice(&fs::read(&memory).unwrap()).unwrap();
        assert_eq!(persisted["voice"], "voice_2");
        let cleaned: V = serde_json::from_slice(&fs::read(&audio).unwrap()).unwrap();
        assert_eq!(cleaned, json!({"fast_live":true,"mic":"test"}));
        let bytes = fs::read(&audio).unwrap();
        migrate_at(&mut state, &audio, &memory).unwrap();
        assert_eq!(fs::read(&audio).unwrap(), bytes);
        // Existing memory wins over a different legacy voice.
        fs::write(&audio, br#"{"tts_voice":0,"spoken":false}"#).unwrap();
        migrate_at(&mut state, &audio, &memory).unwrap();
        assert_eq!(state.disk.voice, Some(1));
        assert_eq!(fs::read(&memory).unwrap(), serde_json::to_vec(&persisted).unwrap());
        assert_eq!(
            serde_json::from_slice::<V>(&fs::read(&audio).unwrap()).unwrap(),
            json!({"spoken":false})
        );
        fs::write(&audio, br#"{"tts_voice":"invalid"}"#).unwrap();
        let before = fs::read(&audio).unwrap();
        assert!(migrate_at(&mut state, &audio, &memory).is_err());
        assert_eq!(fs::read(&audio).unwrap(), before);
        fs::write(&audio, vec![b' '; 65537]).unwrap();
        assert!(migrate_at(&mut state, &audio, &memory).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn ring_prunes_expired_turns() {
        let mut s = State::default();
        s.turns.push_back(Turn {
            user: "старое".into(),
            answer: "old".into(),
            at: Instant::now() - TURN_TTL,
        });
        s.turns.push_back(Turn {
            user: "новое".into(),
            answer: "new".into(),
            at: Instant::now(),
        });
        s.prune();
        assert_eq!(s.turns.len(), 1);
        assert_eq!(s.turns[0].answer, "new");
    }
}
