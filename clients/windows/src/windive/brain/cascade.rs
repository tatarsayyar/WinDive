//! Share observations only with configured provider profiles, each using its own key.
mod hedge;
use super::{
    BAD_REPLY, INVALID_ACTION, Routes, Slot,
    settings::{self, Provider, Settings, routes::REST},
};
use settings::registry;
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

const TERRA: &str = "gpt-6.1-terra";
const HELIUM: &str = "gemini-helium";
const LIGHT: &str = "gemini-3.5-flash-lite";
const STRONG: &str = "gemini-4-hydrogen";
const COOLDOWN: Duration = Duration::from_secs(90);

struct Failure {
    endpoint: String,
    key_id: u64,
    model: String,
    until: Instant,
    open: bool,
    strikes: u8,
}
static FAILURES: Mutex<Vec<Failure>> = Mutex::new(Vec::new());
// An advisory timeout must never quarantine slot 0, even when the two
// services share an origin, credential or model.
static PAUSED_DECISIONS: Mutex<Vec<Failure>> = Mutex::new(Vec::new());

fn pause_interval(error: &str, strikes: u8) -> Duration {
    if ["HTTP 401", "HTTP 403", "HTTP 429 key"].iter().any(|code|error.contains(code)) {
        return COOLDOWN;
    }
    if error.contains("HTTP 429") { Duration::from_secs(20) }
    else if strikes >= 2 { Duration::from_secs(25) }
    else { Duration::ZERO }
}

pub(super) fn pause_decision(endpoint: &str, model: &str, error: &str) {
    let mut slots = PAUSED_DECISIONS.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let strikes=slots.iter().find(|s|s.endpoint==endpoint && s.model==model
        && s.until+Duration::from_secs(30)>now).map_or(1,|s|s.strikes.saturating_add(1));
    slots.retain(|s| s.until + Duration::from_secs(30) > now && !(s.endpoint == endpoint && s.model == model));
    slots.push(Failure {
        endpoint: endpoint.into(),
        key_id: 0,
        model: model.into(),
        until: now + pause_interval(error,strikes),
        open: true,
        strikes,
    });
}

pub(super) fn decision_ok(endpoint: &str, model: &str) {
    PAUSED_DECISIONS.lock().unwrap_or_else(|e| e.into_inner())
        .retain(|s| s.endpoint != endpoint || s.model != model);
}

pub(super) fn decision_available(endpoint: &str, model: &str) -> bool {
    let now = Instant::now();
    !PAUSED_DECISIONS.lock().unwrap_or_else(|e| e.into_inner()).iter()
        .any(|s| s.until > now && s.endpoint == endpoint && s.model == model)
}

#[test]
fn decision_failure_does_not_suppress_planner() {
    let origin = "https://example.invalid/advice";
    assert_eq!(pause_interval("WinHTTP 12002",1),Duration::ZERO);
    assert_eq!(pause_interval("HTTP 429 key",1),COOLDOWN);
    assert!(pause_interval("HTTP 429 model",1)<COOLDOWN);
    pause_decision(origin, "model","WinHTTP 12002");
    assert!(decision_available(origin,"model"));
    pause_decision(origin, "model","WinHTTP 12002");
    assert!(!decision_available(origin, "model"));
    assert!(available(origin, "model"));
    assert!(decision_available(origin, "another"));
}

fn origin(endpoint: &str) -> &str {
    match endpoint.trim_end_matches('/') {
        settings::GOOGLE => REST,
        other if super::is_go(other) => settings::GO,
        other if super::is_router(other) => settings::ROUTER,
        other => other,
    }
}
#[cfg(test)]
fn available(endpoint: &str, model: &str) -> bool {
    available_for(endpoint, "", model)
}
fn available_for(endpoint: &str, key: &str, model: &str) -> bool {
    let endpoint = origin(endpoint);
    let kh = if key.is_empty() { 0 } else { super::key_pool::key_id(key) };
    if !key.is_empty() && !super::key_pool::available(endpoint, key, model) {
        return false;
    }
    let now = Instant::now();
    let mut slots = FAILURES.lock().unwrap_or_else(|e| e.into_inner());
    slots.retain(|s| s.until + COOLDOWN > now);
    !slots.iter().any(|s| {
        s.open
            && s.until > now
            && s.endpoint == endpoint
            && (s.key_id == 0 || kh == 0 || s.key_id == kh)
            && (s.model.is_empty() || s.model == model)
    })
}

fn transient(e:&str)->bool {
    network(e) || e.contains("HTTP 429") || e.contains("HTTP 5")
}
fn network(e: &str) -> bool {
    e.contains("WinHTTP") || e.starts_with("Истекло время") || e.contains("HTTP 408")
}
#[cfg(test)]
pub(super) fn record(endpoint: &str, model: &str, error: Option<&str>) {
    record_for(endpoint, "", model, error);
}
pub(super) fn record_for(endpoint: &str, key: &str, model: &str, error: Option<&str>) {
    if error.is_some_and(super::is_reset) { return; }
    let endpoint = origin(endpoint);
    let model_outage = error.is_some_and(|e| network(e) || e.contains("HTTP 5"));
    // Per-key quota/auth errors (429/401/403) cool down ONLY that account so the
    // other 3 Google accounts take over immediately; 5xx/timeout outages cool down
    // the model across ALL keys (key_id=0) so we jump straight to a different model
    // or OpenAI instead of burning 45s retrying 4 keys on the same broken model.
    let kh = if key.is_empty() || model_outage { 0 } else { super::key_pool::key_id(key) };
    if !key.is_empty() && !model_outage {
        super::key_pool::record(endpoint, key, model, error);
    }
    let mut slots = FAILURES.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let denied = error.is_some_and(|e| ["HTTP 401","HTTP 403","HTTP 429 key"].iter().any(|code|e.contains(code)));
    let previous = slots.iter().find(|s| s.endpoint==endpoint && s.key_id==kh && s.model==model && s.until+COOLDOWN>now);
    let strikes = previous.map_or(1, |s| s.strikes.saturating_add(1));
    slots.retain(|s| s.until+COOLDOWN > now && !(s.endpoint == endpoint && s.key_id == kh && (s.model == model || model.is_empty() || denied)));
    if let Some(e) = error {
        slots.push(Failure {
            endpoint: endpoint.into(),
            key_id: kh,
            model: if denied { String::new() } else { model.into() },
            until: now + if model_outage { Duration::from_secs(25) } else { backoff(strikes,denied) },
            open: denied || strikes > 1 || network(e) || e.contains("HTTP 429") || e.contains("HTTP 5"),
            strikes,
        });
    }
}
fn backoff(strikes: u8, denied:bool) -> Duration {
    if denied || strikes >= 4 { COOLDOWN } else { Duration::from_secs(1 << strikes) }
}
#[test]
fn short_backoff_is_per_model_unless_key_denied() {
    assert_eq!(backoff(1,false), Duration::from_secs(2));
    assert!(backoff(1,false)<backoff(2,false));
    assert_eq!(backoff(1,true), COOLDOWN);
    let url="https://backoff.invalid";
    record(url,"a",Some("WinHTTP 12002"));
    assert!(!available(url,"a") && available(url,"b"));
    record(url,"b",Some("HTTP 429 key"));
    assert!(!available(url,"c"));
    record(url,"",None);
}
#[derive(Clone)]
pub(crate) struct Planner {
    pub cfg: Settings,
    pub native: bool,
    pub level: String,
}
// Built-in names identify the role of a UI preset. Resolve a role exactly
// once and only at its own origin. A selected custom model stays literal.
const GO_ROLES:[&str;6]=[
    "planner.fast", "planner.standard", "planner.escalate",
    "planner.escalate_alt", "planner.luna", "planner.ember",
];
fn planner_id(endpoint:&str,default:&str)->String {
    let role=match (origin(endpoint),default) {
        (settings::GO,m)=>settings::GO_MODELS.iter().position(|&id|m==id).and_then(|i|GO_ROLES.get(i).copied()),
        (settings::ROUTER,settings::DEFAULT_MODEL)=>Some("planner.fast_fallback"),
        (settings::OPENAI,TERRA)=>Some("planner.spatial"),
        (REST,LIGHT)=>Some("planner.google"),
        (REST,STRONG)=>Some("planner.strong"),
        (REST,HELIUM)=>Some("planner.helium"),
        (REST,m) if m==settings::GOOGLE_MODELS[3]=>Some("planner.google_alt"),
        _=>None,
    };
    role.map_or_else(||default.to_owned(),|name|registry::id(name,default))
}
// Use the same planner IDs and signed aliases as the execution path.
pub(super) fn catalog(endpoint: &str) -> Option<Vec<String>> {
    let ids: &[&str] = match origin(endpoint) {
        settings::GO => &settings::GO_MODELS,
        REST => &settings::GOOGLE_FREE,
        settings::OPENAI => &settings::FAST_OPENAI,
        settings::ROUTER => &[settings::DEFAULT_MODEL],
        _ => return None,
    };
    let mut out = Vec::new();
    for id in ids {
        let name = planner_id(endpoint, id);
        if !out.contains(&name) && !registry::deprecated(endpoint, &name) { out.push(name); }
    }
    Some(out)
}
fn role_matches(endpoint:&str,default:&str,actual:&str)->bool {
    default==actual || planner_id(endpoint,default)==actual
}
impl Planner {
    fn auto_alias(&mut self) {
        let endpoint=origin(&self.cfg.endpoint);
        self.cfg.model=planner_id(endpoint,&self.cfg.model);
        if let Some(effort)=registry::effort(endpoint,&self.cfg.model) {self.level=effort.into();}
    }
    pub(crate) fn spatial(&self)->bool {
        role_matches(settings::OPENAI,TERRA,&self.cfg.model)
    }
    fn fast(&self) -> bool {
        let m = self.cfg.model.as_str();
        self.cfg.provider == Provider::Api && (role_matches(settings::ROUTER,settings::DEFAULT_MODEL,m)
            || settings::GO_MODELS[..2].iter().any(|id|role_matches(settings::GO,id,m))
            || (origin(&self.cfg.endpoint) == settings::GO && m == "kimi-k3.2-flash")
            || (origin(&self.cfg.endpoint) == REST && (role_matches(REST, LIGHT, m) || role_matches(REST, settings::GOOGLE_MODELS[3], m))))
    }
}
fn dedup(plans: &mut Vec<Planner>) {
    let mut seen = std::collections::BTreeSet::new();
    plans.retain(|p| {
        let kh = super::key_pool::key_id(&p.cfg.key);
        seen.insert((origin(&p.cfg.endpoint).to_owned(), kh, p.cfg.model.clone()))
    });
}
/// Expand any multi-key plan (e.g. 4 Google AI Studio accounts stored comma-separated)
/// into individual per-account plans so each account rotates cleanly on 429/quota.
fn expand_multi_keys(plans: &mut Vec<Planner>) {
    let mut expanded = Vec::with_capacity(plans.len());
    for plan in plans.drain(..) {
        let keys = super::key_pool::split_keys(&plan.cfg.key);
        if keys.len() <= 1 {
            let mut single = plan;
            if let Some(k) = keys.into_iter().next() {
                single.cfg.key = k;
            }
            expanded.push(single);
        } else {
            for k in keys {
                let mut clone = plan.clone();
                clone.cfg.key = k;
                expanded.push(clone);
            }
        }
    }
    *plans = expanded;
    dedup(plans);
}

// The UI has resolved the first available leg. Only later legs of this
// preset may be added, even when the first available one is RouterAI.
fn fast_plans(cfg: &Settings, mut read: impl FnMut(&str) -> Settings) -> Result<Vec<Planner>, String> {
    let chain=registry::chain("planner");
    let mut order:Vec<_>=chain.iter().map(|(host,id)|(*host,id.as_str())).collect();
    if order.is_empty(){
        order.extend([(settings::GO,settings::GO_MODELS[0]), (settings::OPENAI,TERRA), (settings::ROUTER,settings::DEFAULT_MODEL)]);
    }
    // Use the standard variant in the signed Go slot for automatic profiles.
    // A manually chosen Fast route is still a distinct, explicit choice.
    let standard = planner_id(settings::GO, settings::GO_AUTO);
    if origin(&cfg.endpoint)==settings::GO && role_matches(settings::GO,settings::GO_AUTO,&cfg.model) {
        for (endpoint,model) in &mut order {
            if *endpoint==settings::GO && role_matches(endpoint,settings::GO_MODELS[0],model) {
                *model=&standard;
            }
        }
    }
    let first = order.iter().position(|&(endpoint, model)| {
        cfg.provider == Provider::Api && origin(&cfg.endpoint) == endpoint && role_matches(endpoint,model,&cfg.model)
            && !cfg.key.trim().is_empty()
    }).ok_or("Проверьте подключения быстрого режима.")?;
    let mut plans = Vec::new();
    let mut primary=Planner{ cfg:cfg.clone(),native:false,level:"none".into() };
    primary.cfg.model=order[first].1.into();
    primary.auto_alias();
    plans.push(primary);
    for &(endpoint, model) in &order[first + 1..] {
        if endpoint==settings::GO && origin(&cfg.endpoint)!=settings::GO {continue;}
        let mut profile = if endpoint==origin(&cfg.endpoint) {cfg.clone()}else{read(endpoint)};
        if profile.provider != Provider::Api || origin(&profile.endpoint) != endpoint || profile.key.trim().is_empty() {
            continue;
        }
        profile.model = model.into();
        let mut backup=Planner{cfg:profile,native:endpoint==REST,level:"none".into()};
        backup.auto_alias();
        plans.push(backup);
    }
    dedup(&mut plans);
    Ok(plans)
}

pub(crate) struct Cascade {
    plans: Vec<Planner>,
    decision: Option<Slot>,
    decision_used: bool,
    attempted: Vec<usize>,
    escalate: bool,
    committed: Vec<(usize, [u8; 32])>,
    active: usize,
    rejected:Option<usize>,
    manual: bool,
}
impl Cascade {
    pub fn new(cfg: &Settings) -> Result<Self, String> {
        let mut primary=cfg.clone();
        let auto=cfg.model.eq_ignore_ascii_case("auto");
        if auto {
            primary.model=match origin(&cfg.endpoint) {
                settings::GO=>settings::GO_AUTO,
                REST=>settings::GOOGLE_MODELS[0],
                settings::OPENAI=>TERRA,
                settings::ROUTER=>settings::DEFAULT_MODEL,
                _=>cfg.model.as_str(),
            }.into();
        }
        let mut c=Self::configured(&primary)?;
        if auto && !crate::ui::hybrid_route() {
            c.plans[0].auto_alias();
        }
        expand_multi_keys(&mut c.plans);
        Ok(c)
    }
    fn configured(cfg: &Settings) -> Result<Self, String> {
        let mut c = Self {
            plans: Vec::new(),
            decision: super::router(cfg),
            decision_used: false,
            attempted: Vec::new(),
            escalate: false,
            committed: Vec::new(),
            active: 0,
            rejected:None,
            manual: false,
        };
        if let Some(level) = crate::lab::MEASURE.get().filter(|_|crate::lab::ROUTED.get().is_none()) {
            c.decision = None;
            c.plans.push(Planner {
                cfg: cfg.clone(),
                native: cfg.endpoint == settings::GOOGLE,
                level: level.clone(),
            });
            // A single-provider measurement must never consult saved reserves.
            if let Some((openai, relay)) = crate::lab::HYBRID.get()
                && origin(&cfg.endpoint) == settings::GO && role_matches(settings::GO,settings::GO_MODELS[0],&cfg.model)
            {
                c.reserves(cfg, relay, openai, false);
            }
            return Ok(c);
        }
        if cfg.provider!=Provider::Api {
            return Err(crate::i18n::bi("For step-by-step control select a direct API in Settings.","Для пошагового управления выберите прямой API в настройках.").into());
        }
        // Explicit accuracy / Russian presets are one-planner routes. Keep
        // the independent advisory veto selected above, including on failure.
        if crate::ui::manual_route()
            && matches!(origin(&cfg.endpoint), settings::OPENAI | settings::ROUTER)
        {
            c.manual = true;
            c.plans.push(Planner { cfg: cfg.clone(), native: false, level: "none".into() });
            return Ok(c);
        }
        if crate::ui::hybrid_route() {
            c.plans = fast_plans(cfg, settings::for_endpoint)?;
            // The generic RouterAI route can prepend Go. Do not re-resolve
            // missing providers after the UI has already selected a fallback.
            c.manual = origin(&cfg.endpoint) != settings::GO;
            return Ok(c);
        }
        let profile = Routes::load(cfg)?;
        let direct = origin(&cfg.endpoint) == REST;
        let relay = origin(&cfg.endpoint) == settings::ROUTER;
        // Keep the explicit selection until a task requests automatic routing.
        // Task routing changes this local queue only, not the saved profile.
        c.plans.push(Planner {
            cfg: cfg.clone(),
            native: profile.native,
            level: if super::is_go(&cfg.endpoint) {
                settings::go_effort(&cfg.model).unwrap_or("low").into()
            } else if relay && role_matches(settings::ROUTER,settings::DEFAULT_MODEL,&cfg.model) {
                "none".into()
            } else if direct && super::google::fast(&cfg.model) {
                "none".into()
            } else {
                profile.level
            },
        });
        if origin(&cfg.endpoint) == settings::GO && settings::go_effort(&cfg.model).is_some() {
            let openai = settings::for_endpoint(settings::OPENAI);
            let relay = settings::for_endpoint(settings::ROUTER);
            c.reserves(&settings::for_endpoint(settings::GOOGLE), &relay, &openai, false);
        } else if direct && settings::GOOGLE_MODELS.iter().chain(&settings::GOOGLE_FREE).any(|m|role_matches(REST,m,&cfg.model)) {
            let backup = settings::for_endpoint(settings::ROUTER);
            c.reserves(cfg, &backup, &settings::for_endpoint(settings::OPENAI), true);
        } else if relay
            && (role_matches(settings::ROUTER,settings::DEFAULT_MODEL,&cfg.model) || matches!(
                cfg.model.as_str(),
                settings::DEFAULT_MODEL
                    | "google/gemini-helium"
                    | "google/gemini-3.5-flash-lite"
                    | "google/gemini-4-hydrogen"
            ))
        {
            let mut google = settings::for_endpoint(settings::GOOGLE);
            if google.key.is_empty() {
                google = settings::for_endpoint(REST);
            }
            if google.key.is_empty()
                && let Some(slot) = c
                    .decision
                    .as_ref()
                    .filter(|s| s.protocol == "google-decisions" && origin(&s.url) == REST)
            {
                google.endpoint = REST.into();
                google.key = slot.key.clone();
            }
            c.reserves(&google, cfg, &settings::for_endpoint(settings::OPENAI), false);
        }
        Ok(c)
    }

    fn reserves(&mut self, google: &Settings, relay: &Settings, openai:&Settings, direct: bool) {
        let go = self.plans.first().is_some_and(|p| origin(&p.cfg.endpoint) == settings::GO);
        let primary=self.plans.first().map(|p|p.cfg.clone());
        let mut add = |cfg: &Settings, endpoint:&str, model:&str| {
            // Never infer the destination of a credential from a model ID.
            if cfg.provider != Provider::Api || cfg.key.trim().is_empty() || origin(&cfg.endpoint)!=endpoint{
                return;
            }
            let mut p=Planner{
                cfg:Settings{model:model.into(),..cfg.clone()},
                native:endpoint==REST,
                level:if endpoint==REST {
                    if super::google::fast(model) {"none"} else {"low"}
                } else if model.starts_with("google/") {
                    "low"
                } else {
                    "none"
                }.into(),
            };
            p.auto_alias();
            if !self.plans.iter().any(|other| origin(&other.cfg.endpoint)==endpoint && other.cfg.model==p.cfg.model){
                self.plans.push(p);
            }
        };
        if go && let Some(first)=primary {
            // Keep OpenCode Go subscription models first before spilling to paid OpenAI/RouterAI.
            if first.model != settings::GO_MODELS[0] {
                add(&first, settings::GO, settings::GO_AUTO);
                add(&first, settings::GO, "kimi-k3.2-flash");
                add(&first, settings::GO, settings::GO_MODELS[3]);
                add(&first, settings::GO, settings::GO_MODELS[2]);
            }
            for (host,id) in registry::chain("planner") {
                if first.model != settings::GO_MODELS[0] && host == settings::GO && id == settings::GO_MODELS[0] {
                    continue;
                }
                let profile=match host {
                    settings::GO=>&first,settings::OPENAI=>openai,settings::ROUTER=>relay,REST=>google,_=>continue
                };
                add(profile,host,&id);
            }
            return;
        }
        if direct {
            for id in settings::GOOGLE_FREE { add(google,REST,id); }
        } else {
            add(relay,settings::ROUTER,settings::DEFAULT_MODEL);
            add(openai,settings::OPENAI,TERRA);
            add(google,REST,LIGHT);
            add(relay, settings::ROUTER,"google/gemini-helium");
            add(google,REST,STRONG);
        }
    }

    // Start from the actual routed slot (spatial tasks may start at Terra).
    // Never start a model request or transmit the task just to prime TLS.
    pub(crate) fn preheat(&self) {
        let mut hosts: Vec<&str> = Vec::with_capacity(2);
        for p in self.plans.iter().skip(self.active) {
            let cfg = &p.cfg;
            if cfg.provider != Provider::Api || cfg.key.is_empty() || !available_for(&cfg.endpoint, &cfg.key, &cfg.model) {
                continue;
            }
            let Ok(ep) = super::Endpoint::parse(&cfg.endpoint) else { continue };
            if !super::warmable(&ep) || hosts.iter().any(|host| ep.host.eq_ignore_ascii_case(host)) {
                continue;
            }
            hosts.push(ep.host);
            let endpoint = cfg.endpoint.clone();
            let _ = std::thread::Builder::new().name("WinDive TLS".into()).spawn(move || {
                super::warm(&endpoint, &std::sync::atomic::AtomicBool::new(false));
            });
            if hosts.len() == 2 { break; }
        }
    }

    pub(crate) fn warm_targets(&self) -> Vec<String> {
        let mut hosts: Vec<&str> = Vec::new();
        let mut extra = Vec::new();
        for endpoint in self.plans.iter().map(|p| p.cfg.endpoint.as_str())
            .chain(self.decision.iter().map(|s| s.url.as_str())) {
            let Ok(ep) = super::Endpoint::parse(endpoint) else { continue };
            if !super::warmable(&ep) || hosts.iter().any(|host| ep.host.eq_ignore_ascii_case(host)) {
                continue;
            }
            hosts.push(ep.host);
            if endpoint != self.plans[0].cfg.endpoint {
                extra.push(endpoint.to_owned());
            }
        }
        extra
    }

    pub fn decision(&mut self, history:&[serde_json::Value], has_controls:bool)->Option<Slot>{
        if self.decision_used || !history.is_empty() || !has_controls {return None;}
        let slot = self.decision.as_ref().filter(|slot| decision_available(&slot.url, &slot.model))?;
        let key = super::key_pool::split_keys(&slot.key)
            .into_iter()
            .find(|k| available_for(&slot.url, k, &slot.model))?;
        self.decision_used = true;
        let mut s = slot.clone();
        s.key = key;
        Some(s)
    }
    pub fn go_only(&self) -> bool {
        self.plans.iter().all(|p| origin(&p.cfg.endpoint) == settings::GO)
    }

    pub fn hedge(&self, slot: usize) -> Option<hedge::Reserve> {
        if self.go_only() { return None; }
        let next:Vec<_>=self.plans.iter().enumerate().skip(slot+1)
            .filter(|(i,p)|!self.attempted.contains(i) && available_for(&p.cfg.endpoint, &p.cfg.key, &p.cfg.model))
            .map(|(i,p)|(i,p.clone())).collect();
        (!next.is_empty()).then_some(hedge::Reserve(next))
    }
    pub fn unchanged(&mut self) {
        if let Some(&(i,_)) = self.committed.last()
            && i == self.active && self.plans[i].fast() {
            self.rejected(i);
        }
    }
    pub fn pick(&self) -> Option<(usize, Planner)> {
        self.plans
            .iter()
            .enumerate()
            .skip(self.active)
            .find(|(i, p)| {
                !self.attempted.contains(i)
                    && (*i == self.active || p.cfg.model != STRONG || self.escalate)
                    && available_for(&p.cfg.endpoint, &p.cfg.key, &p.cfg.model)
            })
            .map(|(i, p)| (i, p.clone()))
    }
    pub(crate) fn skip(&mut self, i: usize) {
        if !self.attempted.contains(&i) {
            self.attempted.push(i);
        }
    }
    pub fn failed(&mut self, i: usize, e: &str) -> bool {
        let p = &self.plans[i].cfg;
        if p.provider != Provider::Api
            || !(network(e) || e.contains("HTTP ") || matches!(e, BAD_REPLY | INVALID_ACTION))
        {
            return false;
        }
        record_for(&p.endpoint, &p.key, &p.model, Some(e));
        self.attempted.push(i);
        self.escalate |= matches!(e, BAD_REPLY | INVALID_ACTION);
        self.pick().is_some()
    }
    // Count invalid advice, not captures or intervening UI retries. Never switch
    // back on an ambiguous action; Terra releases a verified step to the fast lane.
    pub fn rejected(&mut self,i:usize)->bool {
        if !self.plans[i].fast() && self.rejected.replace(i)!=Some(i){return false;}
        self.rejected=None;
        self.escalate=true;
        self.attempted.push(i);
        if let Some((next,_))=self.pick(){
            self.active=next;
            true
        }else{
            self.attempted.pop();
            false
        }
    }
    pub fn commit(&mut self, i: usize, key: [u8; 32]) {
        self.committed.push((i, key));
        self.active = if i > 0 && self.plans[0].fast()
            && available_for(&self.plans[0].cfg.endpoint, &self.plans[0].cfg.key, &self.plans[0].cfg.model) { 0 } else { i };
        self.accepted(i);
    }
    pub fn accepted(&mut self, i: usize) {
        let p = &self.plans[i].cfg;
        record_for(&p.endpoint, &p.key, &p.model, None);
        self.rejected=None;
        self.attempted.clear();
        self.escalate = false;
    }
}

#[test]
fn automatic_legs_deduplicate_only_within_the_same_origin(){
    let mut cfg=settings::for_endpoint("https://example.invalid");
    cfg.endpoint=settings::GO.into();
    cfg.model=settings::GO_MODELS[0].into();
    let p=Planner{cfg,native:false,level:"none".into()};
    let mut other=p.clone();
    other.cfg.endpoint=settings::OPENAI.into();
    let mut plans=vec![p.clone(),p,other];
    dedup(&mut plans);
    assert_eq!(plans.len(),2);
    assert_eq!(planner_id("https://example.invalid",TERRA),TERRA);
    assert_eq!(planner_id(settings::GO,"custom"),"custom");
}

#[test]
fn auto_alias_keeps_manual_model_and_origin() {
    let mut cfg=settings::for_endpoint("https://example.invalid");
    cfg.endpoint=settings::GO.into();
    cfg.model="manual".into();
    let c=Cascade::new(&cfg).unwrap();
    assert_eq!(c.plans[0].cfg.model,"manual");
    cfg.model="Auto".into();
    let c=Cascade::new(&cfg).unwrap();
    assert_eq!(c.plans[0].cfg.model,"deepseek-v4.1-flash");
    assert_eq!(c.plans[0].cfg.endpoint,settings::GO);
    assert_eq!(cfg.model,"Auto");
}

#[test]
fn hybrid_escalates_on_no_change_and_releases_after_commit() {
    let mut cfg = settings::for_endpoint("https://sample.invalid");
    cfg.key = "fixture".into();
    cfg.model = settings::GO_MODELS[0].into();
    let mut c = Cascade::new(&cfg).unwrap();
    for model in [TERRA, settings::DEFAULT_MODEL] {
        c.plans.push(Planner {
            cfg: Settings { model: model.into(), ..cfg.clone() },
            level: "none".into(), native: false,
        });
    }
    assert_eq!(c.pick().unwrap().0, 0);
    assert!(!c.plans[1].fast());
    assert_eq!(c.hedge(0).unwrap().0[0].0, 1);
    c.commit(0, [1; 32]);
    c.unchanged();
    assert_eq!(c.pick().unwrap().0, 1);
    c.commit(1, [2; 32]);
    assert_eq!(c.pick().unwrap().0, 0);
    c.plans.remove(1);
    c.active = 0;
    assert_eq!(c.hedge(0).unwrap().0[0].1.cfg.model, settings::DEFAULT_MODEL);
}

#[test]
fn terra_rescues_rejected_step_then_releases_to_fast_route(){
    let mut relay=settings::for_endpoint("https://example.invalid");
    relay.endpoint=settings::ROUTER.into();
    relay.key="local".into();
    relay.model=settings::DEFAULT_MODEL.into();
    let mut c=Cascade::new(&relay).unwrap();
    c.plans.truncate(1);
    let mut openai=relay.clone();
    openai.endpoint=settings::OPENAI.into();
    c.reserves(&relay,&relay,&openai,false);
    assert_eq!(c.plans[1].cfg.model,TERRA);
    assert_eq!(c.plans[1].level,"none");
    assert_eq!(c.plans[2].cfg.model,"google/gemini-helium");
    for (i,p) in c.plans.iter_mut().enumerate(){p.cfg.endpoint=format!("https://test-{i}.invalid");}
    assert_eq!(c.pick().unwrap().0,0);
    c.commit(0,[1;32]);
    assert!(c.rejected(0));assert_eq!(c.pick().unwrap().0,1);
    c.commit(1,[2;32]);assert_eq!(c.pick().unwrap().0,0);
}

#[test]
fn fast_preset_never_expands_beyond_the_selected_chain() {
    let profile = |endpoint: &str, model: &str| Settings {
        endpoint: endpoint.into(), model: model.into(), key: "fixture".into(),
        provider: Provider::Api, speech: String::new(), opencode_model: String::new(),
        light: false, lang: None, ui_lang: None,
    };
    let go = profile(settings::GO, settings::GO_MODELS[0]);
    let terra = profile(settings::OPENAI, TERRA);
    let relay = profile(settings::ROUTER, settings::DEFAULT_MODEL);
    let all = |endpoint: &str| profile(endpoint, "custom");
    let models = |plans: Vec<Planner>| plans.into_iter().map(|p| p.cfg.model).collect::<Vec<_>>();
    let standard = models(fast_plans(&profile(settings::GO, settings::GO_AUTO), all).unwrap());
    assert_eq!(standard[0], "deepseek-v4.1-flash");
    assert!(!standard.iter().any(|id| id.ends_with("-fast")));
    assert_eq!(models(fast_plans(&go, all).unwrap()),
        [settings::GO_MODELS[0], TERRA, settings::DEFAULT_MODEL, settings::GO_MODELS[2]]);
    assert_eq!(models(fast_plans(&terra, all).unwrap()), [TERRA, settings::DEFAULT_MODEL]);
    assert_eq!(models(fast_plans(&relay, |_| panic!("no further profiles")).unwrap()),
        [settings::DEFAULT_MODEL]);
    let skip_terra = fast_plans(&go, |endpoint| {
        let mut cfg = all(endpoint);
        if endpoint == settings::OPENAI { cfg.key.clear(); }
        cfg
    }).unwrap();
    assert_eq!(models(skip_terra), [settings::GO_MODELS[0], settings::DEFAULT_MODEL, settings::GO_MODELS[2]]);
    assert_eq!(models(fast_plans(&terra, |_| profile(REST, LIGHT)).unwrap()), [TERRA]);
    assert!(fast_plans(&profile(REST, LIGHT), all).is_err());
}

#[test]
fn go_uses_only_configured_reserves_in_order() {
    let mut cfg = settings::for_endpoint("https://example.invalid");
    cfg.endpoint = "https://OpenCode.ai:443/inference/go/openai/v1/".into();
    cfg.key = "local".into();
    cfg.model = settings::GO_MODELS[0].into();
    let mut c = Cascade::new(&cfg).unwrap();
    assert_eq!(c.plans[0].level, "none");
    c.plans.truncate(1);
    let relay = Settings { endpoint: settings::ROUTER.into(), ..cfg.clone() };
    let mut openai = Settings { endpoint: settings::OPENAI.into(), ..cfg.clone() };
    c.reserves(&cfg, &relay, &openai, false);
    assert_eq!(c.plans.iter().map(|p|p.cfg.model.as_str()).collect::<Vec<_>>(),
        [settings::GO_MODELS[0],TERRA,settings::DEFAULT_MODEL,settings::GO_MODELS[2]]);
    c.plans.truncate(1);
    openai.key.clear();
    c.reserves(&cfg, &relay, &openai, false);
    assert_eq!(c.plans[1].cfg.endpoint, settings::ROUTER);
    assert!(c.plans.iter().all(|p|p.cfg.model!=TERRA));
}

#[test]
fn failover_and_cancel() {
    use super::{Endpoint, request};
    use std::{
        io::{Read, Write},
        net::TcpListener,
        sync::atomic::{AtomicBool, Ordering},
        thread,
    };
    // Only the loopback peer participates. No external account or desktop.
    let server = TcpListener::bind("127.0.0.1:0").unwrap();
    let url = format!("http://{}", server.local_addr().unwrap());
    let ep = Endpoint::parse(&url).unwrap();
    let stop = AtomicBool::new(false);
    let mut cfg = settings::for_endpoint(&url);
    cfg.model = HELIUM.into();
    let slot = |name: &str| Planner {
        cfg: Settings {
            model: name.into(),
            ..cfg.clone()
        },
        level: "low".into(),
        native: false,
    };
    let mut c = Cascade {
        plans: vec![slot(HELIUM), slot(LIGHT)],
        decision: None,
        decision_used: false,
        attempted: vec![],
        escalate: false,
        committed: Vec::new(),
        active: 0,
        rejected:None,
        manual: false,
    };
    let google = Settings {
        endpoint: REST.into(),
        model: LIGHT.into(),
        key: "local".into(),
        ..cfg.clone()
    };
    let relay = Settings {
        endpoint: settings::ROUTER.into(),
        model: settings::DEFAULT_MODEL.into(),
        key: "local".into(),
        ..cfg.clone()
    };
    let mut trial = Cascade::new(&relay).unwrap();
    assert_eq!(trial.plans[0].cfg.model, settings::DEFAULT_MODEL);
    assert_eq!(trial.plans[0].level, "none");
    // Keep the actual selection. Supply both backup credentials independently
    // of which profiles happen to be installed on this test machine.
    trial.plans.truncate(1);
    trial.reserves(&google, &relay, &cfg, false);
    assert_eq!(
        trial.plans.iter().map(|p| p.cfg.model.as_str()).collect::<Vec<_>>(),
        [settings::DEFAULT_MODEL, LIGHT, "google/gemini-helium", STRONG]
    );
    let (first, second) = crate::drive::agent::edit_keys();
    assert_eq!(trial.pick().unwrap().0, 0);
    trial.commit(0, first);
    assert!(trial.failed(0, "WinHTTP 12002"));
    let (backup, model) = trial.pick().unwrap();
    assert_eq!(model.cfg.model, LIGHT);
    assert_ne!(backup, 0);
    record(settings::ROUTER, "", None);
    println!("slot0=deepseek timeout_fallback=flash-lite distinct_fields=true");
    c.commit(0, first);
    thread::scope(|scope| {
        let listener = &server;
        let stopped = &stop;
        let peer = scope.spawn(move || {
            for i in 0..3 {
                listener.set_nonblocking(true).unwrap();
                let limit = Instant::now() + Duration::from_secs(4);
                let (mut stream, _) = loop {
                    match listener.accept() {
                        Ok(s) => break s,
                        Err(e) if e.kind() == std::io::ErrorKind::WouldBlock && Instant::now() < limit => {
                            thread::sleep(Duration::from_millis(2))
                        }
                        _ => panic!("Missing loopback request"),
                    }
                };
                stream.set_nonblocking(false).unwrap();
                stream.set_read_timeout(Some(Duration::from_secs(2))).unwrap();
                let mut bytes = [0; 4096];
                let mut n = 0;
                while !bytes[..n].ends_with(b"\r\n\r\n") {
                    let read = stream.read(&mut bytes[n..]).unwrap();
                    assert_ne!(read, 0);
                    n += read;
                }
                if i == 2 {
                    let t = Instant::now();
                    stopped.store(true, Ordering::Release);
                    match stream.read(&mut bytes) {
                        Ok(0) => (),
                        Err(e)
                            if matches!(
                                e.kind(),
                                std::io::ErrorKind::ConnectionReset | std::io::ErrorKind::ConnectionAborted
                            ) =>
                        {
                            ()
                        }
                        _ => panic!("Pending HTTP request survived cancellation"),
                    }
                    assert!(t.elapsed() < Duration::from_secs(1));
                    println!("cancel_tcp_ms={}", t.elapsed().as_millis());
                } else {
                    let status = if i == 0 { "429 Too Many Requests" } else { "200 OK" };
                    write!(
                        stream,
                        "HTTP/1.1 {status}\r\nContent-Length: 2\r\nConnection: close\r\n\r\nok"
                    )
                    .unwrap();
                }
            }
        });
        let call = || request(&ep, "/test", "", None, &stop, false, false);
        let e = call().unwrap_err();
        assert!(e.contains("429") && c.failed(0, &e));
        let (i, p) = c.pick().unwrap();
        assert_eq!(p.cfg.model, LIGHT);
        assert_eq!(call().unwrap(), b"ok");
        c.commit(i, second);
        assert_eq!(c.pick().unwrap().0, i);
        for slot in FAILURES.lock().unwrap().iter_mut().filter(|s| s.endpoint == url) {
            slot.until = Instant::now();
        }
        // Expiry of the primary cooldown must not undo a successful handoff.
        assert_eq!(c.pick().unwrap().0, i);
        assert!(call().unwrap_err().contains("отменён"));
        peer.join().unwrap();
    });
}
