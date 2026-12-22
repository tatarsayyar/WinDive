//! Resolve signed capabilities only on allowlisted origins. Credentials stay local.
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
const REQUIRED: usize = 7;
const ROLES: [(&str, &str, &str); 18] = [
    ("planner.fast", GO, "chat"),
    ("planner.fast_fallback", ROUTER, "chat"),
    ("planner.escalate", GO, "chat"),
    ("planner.spatial", OPENAI, "responses"),
    ("decision.default", REST, "google-decisions"),
    ("live.google", REST, "google-live"),
    ("live.openai", OPENAI, "openai-realtime"),
    // Optional in v1 so older offline bundles remain valid.
    ("planner.google", REST, "google-native"),
    ("decision.fallback", REST, "google-decisions"),
    ("planner.escalate_alt", GO, "chat"),
    ("planner.standard", GO, "chat"),
    ("planner.luna", GO, "responses"),
    ("planner.ember", GO, "responses"),
    ("planner.helium", REST, "google-native"),
    ("planner.strong", REST, "google-native"),
    ("planner.google_alt", REST, "google-native"),
    ("live.google_fallback", REST, "google-live"),
    ("decision.router", ROUTER, "google-decisions-bearer"),
];
fn origin(endpoint: &str) -> &str {
    let url = endpoint.trim_end_matches('/');
    if crate::brain::is_go(url) { GO }
    else if url == super::GOOGLE { REST }
    else { url }
}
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
// Keep the signed envelope domain stable across payload versions. Every
// role is bound to a compiled origin; a chain can never redirect a key.
fn valid_policy(d: &Value) -> bool {
    let bound = |key:&str, lo,hi| d[key].as_u64().is_some_and(|v|(lo..=hi).contains(&v));
    let valid_chain = |kind: &str| d["chains"][kind].as_array().is_some_and(|chain| {
        !chain.is_empty() && chain.len()<=ROLES.len() && chain.iter().enumerate().all(|(i,k)| {
            !chain[..i].contains(k) && k.as_str().is_some_and(|role| {
                role.split_once('.').is_some_and(|(prefix,_)|prefix==kind) && d["roles"][role].is_object()
            })
        })
    });
    valid_adapters(d.get("realtime_adapters")) && valid_tts_adapters(d.get("tts_adapters"))
        && bound("hedge_ms",300,10000) && bound("timeout_ms",1500,60000) &&
        d["hedge_ms"].as_u64()<d["timeout_ms"].as_u64() && bound("artwork_timeout_ms",5000,90000)
        && valid_chain("planner") && valid_chain("live")
        && d["transcription"].as_str().is_some_and(|id| !id.is_empty() && id.len()<=96
            && id.bytes().all(|b|b.is_ascii_alphanumeric() || b"-_.".contains(&b)))
        && d["roles"].as_object().is_some_and(|r|r.iter().all(|(name,v)|{
            !name.starts_with("planner.") || (v["tool_calling"].is_boolean()
            && v["json_schema"].is_boolean()
            && v["max_output_tokens"].as_u64().is_some_and(|n|(256..=32768).contains(&n))
            && v["reasoning_efforts"].as_array().is_some_and(|m|m.contains(&v["effort"]) &&
                m.iter().all(|e|matches!(e.as_str(),Some("none"|"minimal"|"low")))))
        }))
}

fn valid(data: &Value, after: u64, time: u64) -> bool {
    (data["schema"] == "WinDive-Routes-v1" || (data["schema"] == "WinDive-Routes-v2" && valid_policy(data)))
        && data["revision"].as_u64().is_some_and(|r| r > after)
        && data["not_after"].as_u64().is_some_and(|expiry| time < expiry)
        && data["min_app_version"]
            .as_str()
            .and_then(version)
            .is_some_and(|v| Some(v) <= version(crate::VERSION))
        && data["roles"].as_object().is_some_and(|m| {
            m.keys().all(|role| ROLES.iter().any(|p| p.0 == role.as_str()))
        })
        && ROLES.iter().enumerate().all(|(i, &(role, endpoint, protocol))| {
            if i >= REQUIRED && data["roles"].get(role).is_none() {
                return true;
            }
            let a = &data["roles"][role];
            let compatible = a["protocol"] == protocol
                || (role.starts_with("planner.") && endpoint == GO
                    && matches!(a["protocol"].as_str(), Some("chat" | "responses")));
            a["endpoint"] == endpoint
                && compatible
                && a["vision"] == true
                && a["json_mode"].is_boolean()
                && (role.starts_with("planner.") || a["json_mode"] == false)
                && a.get("deprecated").is_none_or(Value::is_boolean)
                && matches!(a["effort"].as_str(), Some("none" | "minimal" | "low"))
                && a["model_id"].as_str().is_some_and(|m| {
                    !m.is_empty()
                        && !m.eq_ignore_ascii_case("auto")
                        && m.len() <= 128
                        && !m.contains("..")
                        && !m.split('/').any(|part| part.is_empty() || part == ".")
                        && !ROLES[..i].iter().any(|&(other, url, _)| {
                            endpoint == url && data["roles"][other]["model_id"] == m
                        })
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
    failures: [u8; ROLES.len()],
}
impl State {
    fn revision(&self) -> u64 {
        self.active["revision"].as_u64().unwrap_or(0)
    }
    fn current(&self, i: usize) -> &Value {
        let role = ROLES[i].0;
        let time = now();
        let live = |v: &Value| v["not_after"].as_u64().is_some_and(|t| time < t);
        if self.failures[i] < 2 && live(&self.active) && self.active["roles"][role].is_object() {
            return &self.active["roles"][role];
        }
        if live(&self.previous) && self.previous["roles"][role].is_object()
            && self.previous["roles"][role] != self.active["roles"][role]
        {
            return &self.previous["roles"][role];
        }
        if role == "decision.default" && live(&self.active) && self.active["roles"]["decision.fallback"].is_object() {
            return &self.active["roles"]["decision.fallback"];
        }
        // Neither a stale download nor its expired predecessor can suppress
        // the signed offline bundle. Keep its own expiry check.
        if live(bundled()) { &bundled()["roles"][role] } else { &Value::Null }
    }
    fn router_decision_id(&self, default: &str) -> String {
        let role = "decision.router";
        // A live revision that removes the optional role must not resurrect it.
        if self.active["not_after"].as_u64().is_none_or(|t| t <= now()) || self.active["roles"][role].is_object() {
            let i = ROLES.iter().position(|r| r.0 == role).expect("router role");
            let entry = self.current(i);
            if entry["deprecated"] != true
                && let Some(id) = entry["model_id"].as_str()
            {
                return super::routes::router_decision_model(id).to_owned();
            }
        }
        let i = ROLES
            .iter()
            .position(|r| r.0 == "decision.default")
            .expect("required role");
        let id = self.current(i)["model_id"].as_str().unwrap_or(default);
        if id.contains('/') {
            id.to_owned()
        } else {
            format!("google/{id}")
        }
    }
    fn update(&mut self, doc: Value) {
        self.previous = std::mem::replace(&mut self.active, doc);
        self.failures = [0; ROLES.len()];
    }
    fn model_matches(role: &str, entry: &Value, model: &str) -> bool {
        entry["model_id"].as_str().is_some_and(|id| {
            let id = if role == "decision.router" {
                super::routes::router_decision_model(id)
            } else {
                id
            };
            id == model
        })
    }
    fn route(&self, endpoint: &str, model: &str) -> Option<&Value> {
        let url = origin(endpoint);
        ROLES
            .iter()
            .enumerate()
            .filter(|(_, p)| p.1 == url)
            .find_map(|(i, (role, _, _))| {
                let entry = self.current(i);
                Self::model_matches(role, entry, model).then_some(entry)
            })
            .or_else(|| {
                // Existing manually selected IDs retain signed capabilities.
                let base = bundled();
                if base["not_after"].as_u64()? <= now() {
                    return None;
                }
                base["roles"]
                    .as_object()?
                    .iter()
                    .find_map(|(role, a)| (a["endpoint"] == url && Self::model_matches(role, a, model)).then_some(a))
            })
    }
    fn observe(&mut self, endpoint: &str, model: &str, outcome: Outcome) {
        for (i, &(role, url, _)) in ROLES.iter().enumerate() {
            let active = &self.active["roles"][role];
            let prior = &self.previous["roles"][role];
            let fallback = role == "decision.default" && self.active["roles"]["decision.fallback"].is_object();
            if endpoint == url
                && Self::model_matches(role, active, model)
                && self.failures[i] < 2
                && ((prior.is_object() && active != prior) || fallback || (i >= REQUIRED && !prior.is_object()))
            {
                self.failures[i] = match outcome {
                    Outcome::Success => 0,
                    Outcome::NotFound => 2,
                    Outcome::Malformed => self.failures[i] + 1,
                };
            }
        }
    }
}
fn bundled() -> &'static Value {
    static BUNDLE: OnceLock<Value> = OnceLock::new();
    BUNDLE.get_or_init(|| parse(BASE).unwrap_or_default())
}
fn state() -> std::sync::MutexGuard<'static, State> {
    static CACHE: OnceLock<Mutex<State>> = OnceLock::new();
    CACHE
        .get_or_init(|| {
            let mut s = State {
                active: bundled().clone(),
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
pub(crate) fn router_decision_id(default: &str) -> String {
    state().router_decision_id(default)
}
fn policy(s:&State)->&Value {
    if s.active["schema"]=="WinDive-Routes-v2" && s.active["not_after"].as_u64().unwrap_or(0)>now() {
        &s.active
    } else if bundled()["not_after"].as_u64().unwrap_or(0)>now() {
        bundled()
    } else { &Value::Null }
}
pub(crate) fn chain(kind:&str)->Vec<(&'static str,String)> {
    let s=state();
    policy(&s)["chains"][kind].as_array().into_iter().flatten().filter_map(|k|{
        let i=ROLES.iter().position(|r|k==r.0)?;
        let v=s.current(i);
        if v["deprecated"]==true {return None;}
        Some((ROLES[i].1, v["model_id"].as_str()?.to_owned()))
    }).collect()
}
pub(crate) fn timeout(artwork:bool)->Duration {
    let key=if artwork {"artwork_timeout_ms"}else{"timeout_ms"};
    Duration::from_millis(policy(&state())[key].as_u64().unwrap_or(if artwork{32000}else{15000}))
}
pub(crate) fn hedge(default:Duration)->Duration {
    policy(&state())["hedge_ms"].as_u64().map_or(default,Duration::from_millis)
}
pub(crate) fn live_fallback(current:&str)->Option<String> {
    let chain=chain("live");
    let pos=chain.iter().position(|(endpoint,id)|*endpoint==REST && id==current)?;
    chain.into_iter().skip(pos+1).find(|(endpoint,_)|*endpoint==REST).map(|(_,id)|id)
}
pub(crate) fn transcription()->String {
    policy(&state())["transcription"].as_str().unwrap_or("gpt-4o-mini-transcribe").to_owned()
}
#[derive(Default)]
pub(crate) struct Capabilities {
    pub tools:bool,
    pub schema:bool,
    pub tokens:Option<u64>,
    pub efforts:Vec<String>,
}
pub(crate) fn capabilities(endpoint:&str,model:&str)->Capabilities {
    let s=state();
    let Some(r)=s.route(endpoint,model) else{return Capabilities::default()};
    Capabilities{
        tools:r["tool_calling"]==true, schema:r["json_schema"]==true,
        tokens:r["max_output_tokens"].as_u64(),
        efforts:r["reasoning_efforts"].as_array().into_iter().flatten().filter_map(|v|v.as_str().map(str::to_owned)).collect()
    }
}

pub(crate) fn effort(endpoint: &str, model: &str) -> Option<&'static str> {
    let s = state();
    match s.route(endpoint, model)?["effort"].as_str()? {
        "none" => Some("none"),
        "minimal" => Some("minimal"),
        "low" => Some("low"),
        _ => None,
    }
}
pub(crate) fn protocol(endpoint: &str, model: &str) -> Option<&'static str> {
    let s = state();
    let proto = s.route(endpoint, model)?["protocol"].as_str()?;
    ["chat","responses","google-native","google-decisions","google-live","openai-realtime"]
        .into_iter().find(|name| *name == proto)
}
pub(crate) fn json_mode(endpoint: &str, model: &str) -> Option<bool> {
    state().route(endpoint, model)?["json_mode"].as_bool()
}
pub(crate) fn models(endpoint: &str, known: &[&str]) -> Vec<String> {
    let url = origin(endpoint);
    let s = state();
    let mut ids = Vec::new();
    for (i, &(role, host, _)) in ROLES.iter().enumerate() {
        let a = s.current(i);
        if host == url && role.starts_with("planner.") && a["deprecated"] != true
            && let Some(name) = a["model_id"].as_str()
        {
            ids.push(name.to_owned());
        }
    }
    // Built-in model IDs still work for explicitly selected legacy profiles.
    for &id in known {
        if !ids.iter().any(|s| s == id) && s.route(endpoint, id).is_none_or(|a| a["deprecated"] != true) {
            ids.push(id.to_owned());
        }
    }
    ids
}
#[derive(Clone, Copy)]
enum Outcome { Success, NotFound, Malformed }
pub(crate) fn observe<T>(endpoint: &str, model: &str, result: &Result<T, String>) {
    let outcome = match result {
        Ok(_) => Outcome::Success,
        Err(e) if e.contains("HTTP 404") => Outcome::NotFound,
        Err(e) if matches!(e.as_str(), crate::brain::BAD_REPLY | crate::brain::INVALID_ACTION) => Outcome::Malformed,
        _ => return,
    };
    state().observe(origin(endpoint), model, outcome);
}
pub(super) fn deprecated(endpoint: &str, model: &str) -> bool {
    let s = state();
    s.route(endpoint, model).is_some_and(|a| a["deprecated"] == true)
        || s.active["deprecated"].as_array()
            .is_some_and(|a| a.iter().any(|v| v.as_str().is_some_and(|id| id.eq_ignore_ascii_case(model))))
}
#[test]
fn signed_router_decision_role_is_origin_and_protocol_bound() {
    let mut d = parse(BASE).unwrap();
    let mut role = d["roles"]["decision.default"].clone();
    role["endpoint"] = Value::from(ROUTER);
    role["protocol"] = Value::from("google-decisions-bearer");
    role["model_id"] = Value::from("google/gemini-decision-2-new");
    d["roles"]["decision.router"] = role;
    assert!(valid(&d, 0, now()));
    let mut s = State::default();
    s.update(d.clone());
    assert_eq!(s.router_decision_id(super::DECISION), "google/gemini-decision-2-new");
    let mut newer = d.clone();
    newer["roles"].as_object_mut().unwrap().remove("decision.router");
    newer["roles"]["decision.default"]["model_id"] = Value::from("new-default");
    assert!(valid(&newer, 0, now()));
    s.update(newer);
    assert_eq!(s.current(4)["model_id"], "new-default");
    assert_eq!(s.router_decision_id(super::DECISION), "google/new-default");
    for (saved, expected) in [
        (super::DECISION, "google/gemini-decision-2"),
        ("other/custom", "other/custom"),
        ("explicit-bare", "explicit-bare"),
    ] {
        let mut doc = d.clone();
        doc["roles"]["decision.router"]["model_id"] = Value::from(saved);
        assert!(valid(&doc, 0, now()));
        let mut state = State::default();
        state.update(doc);
        assert_eq!(state.router_decision_id(super::DECISION), expected);
        assert!(state.route(ROUTER, expected).is_some());
        assert!(state.route(REST, expected).is_none());
        state.observe(REST, expected, Outcome::NotFound);
        assert_eq!(state.router_decision_id(super::DECISION), expected);
        state.observe(ROUTER, expected, Outcome::Malformed);
        state.observe(ROUTER, expected, Outcome::Malformed);
        assert_eq!(state.failures[ROLES.len() - 1], 2);
        assert_eq!(state.router_decision_id(super::DECISION), "google/gemini-decision-2");
    }
    for (key, value) in [
        ("endpoint", "https://example.invalid"),
        ("protocol", "google-decisions"),
    ] {
        let mut invalid = d.clone();
        invalid["roles"]["decision.router"][key] = Value::from(value);
        assert!(!valid(&invalid, 0, now()));
    }
}

#[test]
fn signed_aliases_reject_tampering_downgrade_and_cross_origin() {
    assert!(parse(include_bytes!("../giga/models.json")).is_none());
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
fn decision_fallback_and_expired_cache_stay_on_signed_ids() {
    let mut s = State::default();
    let mut d = parse(BASE).unwrap();
    let mut fallback = d["roles"]["decision.default"].clone();
    fallback["model_id"] = Value::from("decision-alt");
    d["roles"]["decision.fallback"] = fallback;
    assert!(valid(&d, 0, now()));
    s.update(d);
    s.observe(REST, super::DECISION, Outcome::NotFound);
    assert_eq!(s.current(4)["model_id"], "decision-alt");
    s.active["not_after"] = Value::from(1);
    assert_eq!(s.current(4)["model_id"], super::DECISION);
}
#[test]
fn rollback_is_limited_to_failed_alias() {
    let mut s = State::default();
    let mut doc = parse(BASE).unwrap();
    s.update(doc.clone());
    doc["roles"]["planner.fast"]["model_id"] = Value::from("new");
    doc["roles"]["planner.fast"]["protocol"] = Value::from("responses");
    doc["roles"]["planner.fast"]["effort"] = Value::from("minimal");
    doc["roles"]["planner.fast"]["reasoning_efforts"]=serde_json::json!(["minimal"]);
    doc["roles"]["planner.fast"]["json_mode"] = Value::from(false);
    assert!(valid(&doc, 0, now()));
    s.update(doc);
    assert_eq!(s.current(0)["model_id"], "new");
    assert!(s.route(GO,"new").is_some_and(|a| a["protocol"]=="responses" && a["effort"]=="minimal" && a["json_mode"]==false));
    assert!(s.route(ROUTER,"new").is_none());
    s.observe(GO, "new", Outcome::Malformed);
    s.observe(GO, "new", Outcome::Success);
    s.observe(GO, "new", Outcome::Malformed);
    assert_eq!(s.current(0)["model_id"], "new");
    s.observe(GO, "new", Outcome::Malformed);
    assert_eq!(s.current(0)["model_id"], super::GO_MODELS[0]);
    assert_eq!(s.failures[2], 0);
}
#[test]
fn immediate_404_rollback_and_closed_metadata() {
    let mut s = State::default();
    let mut doc = parse(BASE).unwrap();
    s.update(doc.clone());
    doc["roles"]["planner.spatial"]["model_id"] = Value::from("updated");
    s.update(doc.clone());
    s.observe(OPENAI, "updated", Outcome::NotFound);
    assert_eq!(s.current(3)["model_id"], super::FAST_OPENAI[1]);
    for (key, bad) in [
        ("protocol", Value::from("google-decisions")),
        ("vision", Value::from(false)),
        ("deprecated", Value::from("false")),
        ("effort", Value::from("huge")),
        ("model_id", Value::from("auto")),
    ] {
        let mut invalid = doc.clone();
        invalid["roles"]["planner.fast"][key] = bad;
        assert!(!valid(&invalid, 0, now()));
    }
    doc["roles"]["planner.google"] = serde_json::json!({
        "endpoint": REST, "model_id":"gemini-new", "protocol":"google-native",
        "effort":"low", "vision":true, "json_mode":true, "deprecated":false,
        "tool_calling":false,"json_schema":true,"reasoning_efforts":["low"],"max_output_tokens":4096
    });
    assert!(valid(&doc, 0, now()));
    doc["roles"]["untrusted"] = Value::Null;
    assert!(!valid(&doc, 0, now()));
}

#[test]
fn v2_policy_rejects_confused_roles_and_unbounded_limits() {
    let d:Value=serde_json::from_slice(include_bytes!("models-routes.payload.json")).unwrap();
    assert!(valid(&d,0,now()));
    for (path,bad) in [
        ("/hedge_ms",Value::from(0)),("/chains/planner/0",Value::from("live.google")),
        ("/chains/live/1",Value::from("live.google")),("/transcription",Value::from("a/b")),
        ("/roles/planner.fast/max_output_tokens",Value::from(0)),
        ("/roles/planner.fast/reasoning_efforts",serde_json::json!(["minimal"])),
    ]{
        let mut x=d.clone();
        *x.pointer_mut(path).unwrap()=bad;
        assert!(!valid(&x,0,now()));
    }
}

// This capability manifest cannot set a credential destination. Only compiled
// transports can be enabled. Reserved codecs have neither a URL nor a key.
#[derive(Debug,Clone,Copy,PartialEq,Eq)]
pub(crate) enum VoiceAdapter { Cascade, YandexRealtime, GigaChatVoice }
impl VoiceAdapter {
    fn name(self)->&'static str {
        match self { Self::Cascade=>"local", Self::YandexRealtime=>"yandex",Self::GigaChatVoice=>"sber" }
    }
    fn contract(self)->Value{
        match self {
            Self::Cascade=>serde_json::json!({"transport":"cascade","recognizer":"gigaam-v4","speaker":"gigaedge","enabled":true}),
            Self::YandexRealtime=>serde_json::json!({"transport":"speech-realtime","enabled":false}),
            Self::GigaChatVoice=>serde_json::json!({"transport":"gigachat-voice","enabled":false}),
        }
    }
    pub(crate) fn enabled(self)->bool{
        let s=state();
        let row=&policy(&s)["realtime_adapters"][self.name()];
        if row.is_null(){self==Self::Cascade}else{row==&self.contract() && row["enabled"]==true}
    }
}
fn valid_adapters(adapters:Option<&Value>)->bool{
    let Some(doc)=adapters else{return true};
    doc.as_object().is_some_and(|m|m.len()==3) &&
    [VoiceAdapter::Cascade,VoiceAdapter::YandexRealtime,VoiceAdapter::GigaChatVoice]
        .iter().all(|a|doc[a.name()]==a.contract())
}
#[test]
fn reserved_transports_cannot_silently_become_key_destinations(){
    let mut d:Value=serde_json::from_slice(include_bytes!("models-routes.payload.json")).unwrap();
    let row=&mut d["realtime_adapters"];
    assert!(valid_adapters(Some(row)));
    row["sber"]["enabled"]=Value::Bool(true);
    assert!(!valid_adapters(Some(row)));
    row["sber"]["enabled"]=Value::Bool(false);
    row["yandex"]["url"]=Value::from("wss://invalid.invalid/");
    assert!(!valid_adapters(Some(row)));
}

// This is a published capability declaration. Until the compiled OAuth and
// synthesis transport is verified, even a valid signed manifest cannot enable it.
fn valid_tts_adapters(adapters: Option<&Value>) -> bool {
    adapters.is_none_or(|actual| *actual == serde_json::json!({
        "salutespeech": {
            "transport": "sber-oauth-rest",
            "enabled": false,
            "verification": "unverified",
            "voices": ["Nec_24000", "May_24000", "Ost_24000", "Bys_24000", "Tur_24000", "Pon_24000", "Kin_24000"],
        },
    }))
}

#[test]
fn unverified_salutespeech_cannot_be_enabled_or_redirected_by_the_registry() {
    let d: Value = serde_json::from_slice(include_bytes!("models-routes.payload.json")).unwrap();
    let mut adapters = d["tts_adapters"].clone();
    assert!(valid_tts_adapters(None));
    assert!(valid_tts_adapters(Some(&adapters)));
    adapters["salutespeech"]["enabled"] = Value::Bool(true);
    assert!(!valid_tts_adapters(Some(&adapters)));
    adapters["salutespeech"]["enabled"] = Value::Bool(false);
    adapters["salutespeech"]["endpoint"] = "https://example.invalid".into();
    assert!(!valid_tts_adapters(Some(&adapters)));
}
