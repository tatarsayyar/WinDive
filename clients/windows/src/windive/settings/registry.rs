//! Only signed IDs change. Credentials, origins and transports stay local.
use super::{GO, OPENAI, ROUTER, routes::REST};
use serde_json::Value;
use std::{
    fs,
    sync::{Mutex, OnceLock},
    time::{Duration, SystemTime, UNIX_EPOCH},
};

const BASE: &[u8] = include_bytes!("models-routes.json");
const PATH: &str = "/tatarsayyar/WinDive/releases/latest/download/models-routes.json";
const CAP: usize = 65536;
const ROLES: [(&str, &str, &str); 7] = [
    ("planner.fast", GO, "chat"),
    ("planner.fast_fallback", ROUTER, "chat"),
    ("planner.escalate", GO, "chat"),
    ("planner.spatial", OPENAI, "responses"),
    ("decision.default", REST, "google-decisions"),
    ("live.google", REST, "google-live"),
    ("live.openai", OPENAI, "openai-realtime"),
];
fn version(v: &str) -> Option<[u64; 3]> {
    let mut parts = v.split('.');
    let mut out = [0; 3];
    for part in &mut out {
        *part = parts.next()?.parse().ok()?;
    }
    parts.next().is_none().then_some(out)
}
fn now() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}
fn valid(data: &Value, after: u64, time: u64) -> bool {
    data["schema"] == "WinDive-Routes-v1"
        && data["revision"].as_u64().is_some_and(|r| r > after)
        && data["not_after"].as_u64().is_some_and(|expiry| time < expiry)
        && data["min_app_version"]
            .as_str()
            .and_then(version)
            .is_some_and(|v| Some(v) <= version(crate::VERSION))
        && data["roles"].as_object().is_some_and(|m| m.len() == ROLES.len())
        && ROLES.iter().all(|&(role, endpoint, protocol)| {
            let a = &data["roles"][role];
            a["endpoint"] == endpoint
                && a["protocol"] == protocol
                && a["vision"] == true
                && a["json_mode"] == role.starts_with("planner.")
                && matches!(a["effort"].as_str(), Some("none" | "minimal" | "low"))
                && a["model_id"].as_str().is_some_and(|m| {
                    !m.is_empty()
                        && m.len() <= 128
                        && !m.contains("..")
                        && m.bytes().all(|b| {
                            b.is_ascii_alphanumeric() || b"-_.".contains(&b) || (b == b'/' && endpoint == ROUTER)
                        })
                })
        })
}
fn parse(bytes: &[u8]) -> Option<Value> {
    if bytes.len() > CAP {
        return None;
    }
    let env: Value = serde_json::from_slice(bytes).ok()?;
    let key = env["signer"].as_str()?;
    let body = env["payload"].as_str()?;
    crate::update::verify(
        format!("WinDive-Routes-v1~{key}~{body}").as_bytes(),
        env["authorization"].as_str()?,
    )
    .ok()?;
    let decode = |s: &str| data_encoding::BASE64.decode(s.as_bytes()).ok();
    let pk = ed25519_dalek::VerifyingKey::try_from(decode(key)?.as_slice()).ok()?;
    let sig = ed25519_dalek::Signature::from_slice(&decode(env["ed25519"].as_str()?)?).ok()?;
    let payload = decode(body)?;
    pk.verify_strict(&payload, &sig).ok()?;
    let doc: Value = serde_json::from_slice(&payload).ok()?;
    valid(&doc, 0, 0).then_some(doc)
}
#[derive(Default)]
struct State {
    active: Value,
    previous: Value,
    failures: [u8; 7],
}
impl State {
    fn revision(&self) -> u64 {
        self.active["revision"].as_u64().unwrap_or(0)
    }
    fn current(&self, i: usize) -> &Value {
        let live = |v: &Value| v["not_after"].as_u64().is_some_and(|t| now() < t);
        let doc = if self.failures[i] >= 2 || !live(&self.active) {
            &self.previous
        } else {
            &self.active
        };
        if !live(doc) {
            return &Value::Null;
        }
        &doc["roles"][ROLES[i].0]
    }
    fn update(&mut self, doc: Value) {
        self.previous = std::mem::replace(&mut self.active, doc);
        self.failures = [0; 7];
    }
}
fn state() -> std::sync::MutexGuard<'static, State> {
    static CACHE: OnceLock<Mutex<State>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let mut s = State {
                active: parse(BASE).unwrap_or_default(),
                ..State::default()
            };
            if !cfg!(test)
                && let Ok(dir) = super::local()
            {
                for name in [r"WinDive\models-routes.previous", r"WinDive\models-routes.json"] {
                    let file = dir.join(name);
                    if fs::metadata(&file).is_ok_and(|m| m.len() <= CAP as u64)
                        && let Ok(raw) = fs::read(file)
                        && let Some(doc) = parse(&raw)
                        && doc["revision"].as_u64().is_some_and(|r| r > s.revision())
                    {
                        s.update(doc);
                    }
                }
            }
            Mutex::new(s)
        })
        .lock()
        .unwrap_or_else(|e| e.into_inner())
}
pub(super) fn background() {
    static ONCE: std::sync::Once = std::sync::Once::new();
    ONCE.call_once(|| {
        let _ = std::thread::Builder::new().name("route-check".into()).spawn(|| {
            loop {
                refresh();
                std::thread::sleep(Duration::from_secs(21600));
            }
        });
    });
}
fn refresh() {
    if !crate::update::auto_enabled() {
        return;
    }
    let Ok(root) = super::local() else { return };
    let dir = root.join("WinDive");
    let stamp = dir.join("models-routes.checked");
    if fs::metadata(&stamp)
        .and_then(|m| m.modified())
        .is_ok_and(|m| m.elapsed().is_ok_and(|t| t < Duration::from_secs(21600)))
    {
        return;
    }
    let _ = super::write_bytes(&stamp, vec![]);
    let Ok(Some(bytes)) = crate::update::get(PATH, CAP, &false.into()) else {
        return;
    };
    let Some(doc) = parse(&bytes) else { return };
    let mut s = state();
    if !crate::update::auto_enabled() || !valid(&doc, s.revision(), now()) {
        return;
    }
    let file = dir.join("models-routes.json");
    if fs::metadata(&file).is_ok_and(|m| m.len() <= CAP as u64)
        && let Ok(raw) = fs::read(&file)
        && let Some(old) = parse(&raw)
    {
        if !valid(&doc, old["revision"].as_u64().unwrap_or(0), now()) {
            return;
        }
        if super::write_bytes(&dir.join("models-routes.previous"), raw).is_err() {
            return;
        }
    }
    if super::write_bytes(&file, bytes).is_ok() {
        s.update(doc);
    }
}
pub(crate) fn id(role: &str, default: &str) -> String {
    let Some(i) = ROLES.iter().position(|p| p.0 == role) else {
        return default.into();
    };
    state().current(i)["model_id"].as_str().unwrap_or(default).to_owned()
}
pub(crate) fn effort(endpoint: &str, model: &str) -> Option<&'static str> {
    let s = state();
    let i = ROLES
        .iter()
        .enumerate()
        .find(|(i, p)| p.1 == endpoint && s.current(*i)["model_id"] == model)?
        .0;
    match s.current(i)["effort"].as_str()? {
        "none" => Some("none"),
        "minimal" => Some("minimal"),
        _ => Some("low"),
    }
}
pub(crate) fn observe<T>(endpoint: &str, model: &str, result: &Result<T, String>) {
    if let Err(e) = result
        && !e.contains("HTTP 404")
        && !matches!(e.as_str(), crate::brain::BAD_REPLY | crate::brain::INVALID_ACTION)
    {
        return;
    }
    let success = result.is_ok();
    let mut s = state();
    for (i, &(role, url, _)) in ROLES.iter().enumerate() {
        if endpoint == url
            && s.active["roles"][role]["model_id"] == model
            && s.previous["roles"][role]["model_id"].is_string()
            && s.previous["roles"][role]["model_id"] != model
            && s.failures[i] < 2
        {
            s.failures[i] = if success { 0 } else { s.failures[i] + 1 };
        }
    }
}
pub(super) fn deprecated(model: &str) -> bool {
    state().active["deprecated"]
        .as_array()
        .is_some_and(|a| a.iter().any(|v| v == model))
}
#[test]
fn signed_aliases_reject_tampering_downgrade_and_cross_origin() {
    let mut d = parse(BASE).expect("signed bundled routes");
    assert!(valid(&d, 0, now()));
    assert!(!valid(&d, d["revision"].as_u64().unwrap(), now()));
    assert!(!valid(&d, 0, d["not_after"].as_u64().unwrap()));
    let mut e: Value = serde_json::from_slice(BASE).unwrap();
    e["ed25519"] = Value::Null;
    assert!(parse(&serde_json::to_vec(&e).unwrap()).is_none());
    d["roles"]["planner.fast"]["endpoint"] = Value::from(OPENAI);
    assert!(!valid(&d, 0, now()));
}
#[test]
fn rollback_is_limited_to_failed_alias() {
    let mut s = State::default();
    let mut doc = parse(BASE).unwrap();
    s.update(doc.clone());
    doc["roles"]["planner.fast"]["model_id"] = Value::from("new");
    s.update(doc);
    assert_eq!(s.current(0)["model_id"], "new");
    s.failures[0] = 2;
    assert_eq!(s.current(0)["model_id"], super::GO_MODELS[0]);
}
