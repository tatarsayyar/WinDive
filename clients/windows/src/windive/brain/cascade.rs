//! Share observations only with configured provider profiles, each using its own key.
#[cfg(test)]
mod adversarial;
mod hedge;
use super::{
    BAD_REPLY, INVALID_ACTION, Routes, Slot,
    settings::{self, Provider, Settings, routes::REST},
};
use settings::registry;
use std::{
    collections::{BTreeMap, BTreeSet},
    sync::Mutex,
    time::{Duration, Instant},
};

const TERRA: &str = "gpt-6.1-terra";
const HELIUM: &str = "gemini-helium";
const LIGHT: &str = "gemini-3.5-flash-lite";
const STRONG: &str = "gemini-4-hydrogen";
const ROUTER_HELIUM: &str = "google/gemini-helium";
const ROUTER_STRONG: &str = "google/gemini-4-hydrogen";
const COOLDOWN: Duration = Duration::from_secs(90);

struct Failure {
    endpoint: String,
    model: String,
    until: Instant,
    open: bool,
    strikes: u8,
}
static FAILURES: Mutex<Vec<Failure>> = Mutex::new(Vec::new());
// An advisory timeout must never quarantine slot 0, even when the two
// services share an origin, credential or model.
static PAUSED_DECISIONS: Mutex<Vec<Failure>> = Mutex::new(Vec::new());

fn key_denied(error: &str) -> bool {
    ["HTTP 401", "HTTP 403", "HTTP 429 key"].iter().any(|code| error.contains(code))
}

fn pause_interval(error: &str, strikes: u8) -> Duration {
    if key_denied(error) {
        COOLDOWN
    } else if error.contains("HTTP 429") {
        Duration::from_secs(20)
    } else if strikes >= 2 {
        Duration::from_secs(25)
    } else {
        Duration::ZERO
    }
}

pub(super) fn pause_decision(endpoint: &str, model: &str, error: &str) {
    let mut slots = PAUSED_DECISIONS.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let previous = slots.iter().find(|s| s.endpoint == endpoint && s.model == model
        && s.until + Duration::from_secs(30) > now);
    let strikes = previous.map_or(1, |s| s.strikes.saturating_add(1));
    slots.retain(|s| s.until + Duration::from_secs(30) > now && !(s.endpoint == endpoint && s.model == model));
    slots.push(Failure {
        endpoint: endpoint.into(),
        model: model.into(),
        until: now + pause_interval(error, strikes),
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
fn available(endpoint: &str, model: &str) -> bool {
    let endpoint = origin(endpoint);
    let now = Instant::now();
    let mut slots = FAILURES.lock().unwrap_or_else(|e| e.into_inner());
    slots.retain(|s| s.until + COOLDOWN > now);
    !slots
        .iter()
        .any(|s| s.open && s.until > now && s.endpoint == endpoint && (s.model.is_empty() || s.model == model))
}

fn transient(e:&str)->bool {
    network(e) || e.contains("HTTP 429") || e.contains("HTTP 5")
}
fn network(e: &str) -> bool {
    e.contains("WinHTTP") || e.starts_with("Истекло время") || e.contains("HTTP 408")
}
pub(super) fn record(endpoint: &str, model: &str, error: Option<&str>) {
    if error.is_some_and(super::is_reset) { return; }
    let endpoint = origin(endpoint);
    let mut slots = FAILURES.lock().unwrap_or_else(|e| e.into_inner());
    let now = Instant::now();
    let denied = error.is_some_and(key_denied);
    let previous = slots.iter().find(|s| s.endpoint == endpoint && s.model == model && s.until + COOLDOWN > now);
    let strikes = previous.map_or(1, |s| s.strikes.saturating_add(1));
    slots.retain(|s| s.until + COOLDOWN > now && !(s.endpoint == endpoint && (s.model == model || model.is_empty() || denied)));
    if let Some(e) = error {
        slots.push(Failure {
            endpoint: endpoint.into(),
            model: if denied { String::new() } else { model.into() },
            until: now + backoff(strikes,denied),
            open: denied || strikes > 1 || transient(e),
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
        (settings::GO,m)=>settings::GO_MODELS.iter().position(|&id|m==id).map(|i|GO_ROLES[i]),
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
fn role_matches(endpoint:&str,default:&str,actual:&str)->bool {
    default==actual || planner_id(endpoint,default)==actual
}
fn profile_at(cfg: &Settings, endpoint: &str) -> bool {
    // Never infer the destination of a credential from a model ID.
    cfg.provider == Provider::Api && origin(&cfg.endpoint) == endpoint && !cfg.key.trim().is_empty()
}

impl Planner {
    fn selected(cfg: &Settings, native: bool, level: impl Into<String>) -> Self {
        Self { cfg: cfg.clone(), native, level: level.into() }
    }

    fn automatic(cfg: &Settings, endpoint: &str, model: &str, native: bool, level: &str) -> Option<Self> {
        profile_at(cfg, endpoint).then(|| {
            let mut plan = Self::selected(cfg, native, level);
            plan.cfg.model = model.into();
            plan.auto_alias();
            plan
        })
    }

    fn origin(&self) -> &str {
        origin(&self.cfg.endpoint)
    }

    fn ready(&self) -> bool {
        available(&self.cfg.endpoint, &self.cfg.model)
    }

    fn auto_alias(&mut self) {
        let endpoint=origin(&self.cfg.endpoint);
        self.cfg.model=planner_id(endpoint,&self.cfg.model);
        if let Some(effort)=registry::effort(endpoint,&self.cfg.model) {self.level=effort.into();}
    }
    pub(crate) fn spatial(&self) -> bool {
        match self.origin() {
            settings::OPENAI => role_matches(settings::OPENAI, TERRA, &self.cfg.model),
            settings::ROUTER => self.cfg.model == ROUTER_STRONG,
            _ => false,
        }
    }

    fn fast(&self) -> bool {
        let model = &self.cfg.model;
        self.cfg.provider == Provider::Api && match self.origin() {
            settings::ROUTER => role_matches(settings::ROUTER, settings::DEFAULT_MODEL, model),
            settings::GO => settings::GO_MODELS[..2].iter().any(|id| role_matches(settings::GO, id, model)),
            _ => false,
        }
    }
}

fn dedup(plans: &mut Vec<Planner>) {
    let mut seen = BTreeSet::new();
    plans.retain(|p| seen.insert((p.origin().to_owned(), p.cfg.model.clone())));
}

// The UI has resolved the first available leg. Do not reintroduce earlier
// providers; RouterAI may add its own strong model on the same origin.
fn fast_plans(cfg: &Settings, mut read: impl FnMut(&str) -> Settings) -> Result<Vec<Planner>, String> {
    let chain = registry::chain("planner");
    let mut order: Vec<_> = chain.iter().map(|(endpoint, model)| (*endpoint, model.as_str())).collect();
    if order.is_empty() {
        order.extend([(settings::GO, settings::GO_MODELS[0]), (settings::OPENAI, TERRA), (settings::ROUTER, settings::DEFAULT_MODEL)]);
    }
    let selected = origin(&cfg.endpoint);
    let first = order.iter().position(|&(endpoint, model)| {
        profile_at(cfg, endpoint) && role_matches(endpoint, model, &cfg.model)
    }).ok_or("Проверьте подключения быстрого режима.")?;
    let mut plans = Vec::new();
    let mut profiles = BTreeMap::new();
    for (index, &(endpoint, model)) in order.iter().enumerate().skip(first) {
        let profile = if endpoint == selected {
            cfg
        } else if endpoint == settings::GO {
            continue;
        } else {
            profiles.entry(endpoint).or_insert_with(|| read(endpoint))
        };
        plans.extend(Planner::automatic(profile, endpoint, model, index != first && endpoint == REST, "none"));
    }
    // Router-only fast mode still needs a same-origin strong planner for
    // complex observations. Never borrow or move its credential.
    if selected == settings::ROUTER && role_matches(settings::ROUTER, settings::DEFAULT_MODEL, &cfg.model) {
        let mut strong = Planner::selected(cfg, false, "low");
        strong.cfg.model = ROUTER_STRONG.into();
        plans.push(strong);
    }
    dedup(&mut plans);
    Ok(plans)
}

fn google_planner_credential(google: &mut Settings, decision: Option<&Slot>) {
    // This is only a Google planner fallback, not Decision authentication.
    if google.key.is_empty()
        && let Some(slot) = decision.filter(|s| s.protocol == "google-decisions" && s.url == REST)
    {
        google.endpoint = REST.into();
        google.key = slot.key.clone();
    }
}

fn warm_endpoints<'a>(endpoints: impl Iterator<Item = &'a str>) -> impl Iterator<Item = &'a str> {
    let mut hosts: Vec<&str> = Vec::new();
    endpoints.filter(move |endpoint| {
        let Ok(ep) = super::Endpoint::parse(endpoint) else { return false };
        if !super::warmable(&ep) || hosts.iter().any(|host| ep.host.eq_ignore_ascii_case(host)) {
            return false;
        }
        hosts.push(ep.host);
        true
    })
}

pub(crate) struct Cascade {
    plans: Vec<Planner>,
    decision: Option<Slot>,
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
                settings::GO=>settings::GO_MODELS[0],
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
        dedup(&mut c.plans);
        Ok(c)
    }
    fn configured(cfg: &Settings) -> Result<Self, String> {
        let mut c = Self {
            plans: Vec::new(),
            decision: None,
            attempted: Vec::new(),
            escalate: false,
            committed: Vec::new(),
            active: 0,
            rejected:None,
            manual: false,
        };
        if let Some(level) = crate::lab::MEASURE.get().filter(|_|crate::lab::ROUTED.get().is_none()) {
            c.plans.push(Planner::selected(cfg, cfg.endpoint == settings::GOOGLE, level.clone()));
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
        // Load once: manual and hybrid routes tolerate an unreadable advisory profile,
        // while the ordinary planner also needs its native/effort settings.
        let endpoint = origin(&cfg.endpoint);
        let profile = Routes::load(cfg);
        c.decision = profile.as_ref().ok().and_then(|r| super::native_router(r.router.clone(), cfg));
        // Explicit accuracy / Russian presets are one-planner routes. Keep
        // the independent advisory veto selected above, including on failure.
        if crate::ui::manual_route()
            && matches!(endpoint, settings::OPENAI | settings::ROUTER)
        {
            c.manual = true;
            c.plans.push(Planner::selected(cfg, false, "none"));
            return Ok(c);
        }
        if crate::ui::hybrid_route() {
            c.plans = fast_plans(cfg, settings::for_endpoint)?;
            // The generic RouterAI route can prepend Go. Do not re-resolve
            // missing providers after the UI has already selected a fallback.
            c.manual = endpoint != settings::GO;
            return Ok(c);
        }
        let profile = profile?;
        let router_fast = endpoint == settings::ROUTER
            && role_matches(settings::ROUTER, settings::DEFAULT_MODEL, &cfg.model);
        // Keep the explicit selection until a task requests automatic routing.
        // Task routing changes this local queue only, not the saved profile.
        let go_effort = (endpoint == settings::GO).then(|| settings::go_effort(&cfg.model)).flatten();
        let level = if super::is_go(&cfg.endpoint) {
            go_effort.unwrap_or("low").into()
        } else if router_fast {
            "none".into()
        } else {
            profile.level
        };
        c.plans.push(Planner::selected(cfg, profile.native, level));
        let google = match endpoint {
            settings::GO if go_effort.is_some() => settings::for_endpoint(settings::GOOGLE),
            REST if settings::GOOGLE_MODELS.iter().any(|m| role_matches(REST, m, &cfg.model)) => cfg.clone(),
            settings::ROUTER if router_fast || matches!(cfg.model.as_str(),
                ROUTER_HELIUM | "google/gemini-3.5-flash-lite" | ROUTER_STRONG) => {
                let mut google = settings::for_endpoint(settings::GOOGLE);
                if google.key.is_empty() {
                    google = settings::for_endpoint(REST);
                }
                google_planner_credential(&mut google, c.decision.as_ref());
                google
            }
            _ => return Ok(c),
        };
        let relay = if endpoint == settings::ROUTER { cfg.clone() } else { settings::for_endpoint(settings::ROUTER) };
        c.reserves(&google, &relay, &settings::for_endpoint(settings::OPENAI), endpoint == REST);
        Ok(c)
    }

    fn reserves(&mut self, google: &Settings, relay: &Settings, openai: &Settings, direct: bool) {
        let go = self.plans.first().filter(|p| p.origin() == settings::GO);
        let signed = go.map_or_else(Vec::new, |_| registry::chain("planner"));
        let head = [(settings::ROUTER, settings::DEFAULT_MODEL), (settings::OPENAI, TERRA), (REST, LIGHT)];
        let tail: &[_] = if direct {
            &[(REST, STRONG), (REST, HELIUM)]
        } else {
            &[(settings::ROUTER, ROUTER_HELIUM), (REST, STRONG), (settings::ROUTER, ROUTER_STRONG)]
        };
        let defaults = head.into_iter().chain(tail.iter().copied()).filter(|_| go.is_none());
        let order = signed.iter().map(|(endpoint, model)| (*endpoint, model.as_str())).chain(defaults);
        let reserves: Vec<_> = order.filter_map(|(endpoint, model)| {
            let profile = match endpoint {
                settings::GO => &go?.cfg,
                settings::OPENAI => openai,
                settings::ROUTER => relay,
                REST => google,
                _ => return None,
            };
            let level = if endpoint == REST || model.starts_with("google/") { "low" } else { "none" };
            Planner::automatic(profile, endpoint, model, endpoint == REST, level)
        }).collect();
        self.plans.extend(reserves);
        dedup(&mut self.plans);
    }

    // Start from the actual routed slot (spatial tasks may start at Terra).
    // Never start a model request or transmit the task just to prime TLS.
    pub(crate) fn preheat(&self) {
        let endpoints = self.plans.iter().skip(self.active)
            .filter(|p| p.cfg.provider == Provider::Api && !p.cfg.key.is_empty() && p.ready())
            .map(|p| p.cfg.endpoint.as_str());
        for endpoint in warm_endpoints(endpoints).take(2) {
            let endpoint = endpoint.to_owned();
            let _ = std::thread::Builder::new().name("WinDive TLS".into()).spawn(move || {
                super::warm(&endpoint, &std::sync::atomic::AtomicBool::new(false));
            });
        }
    }

    pub(crate) fn warm_targets(&self) -> Vec<String> {
        let endpoints = self.plans.iter().map(|p| p.cfg.endpoint.as_str())
            .chain(self.decision.iter().map(|s| s.url.as_str()));
        warm_endpoints(endpoints).filter(|&endpoint| endpoint != self.plans[0].cfg.endpoint)
            .map(str::to_owned).collect()
    }

    pub fn decision(&self)->Option<Slot>{
        self.decision.as_ref().filter(|slot| decision_available(&slot.url,&slot.model)).cloned()
    }
    pub fn detailed(&self) -> bool {
        self.escalate
    }

    pub fn route(&mut self, artwork: bool) {
        let first = &self.plans[0];
        if self.manual || !first.fast() {
            return;
        }
        if artwork {
            let Some(index) = self.plans.iter().position(|p| p.spatial() && p.ready()) else { return };
            // Keep the original as a last resort if no other slot remains.
            if index + 1 == self.plans.len() {
                self.plans.push(first.clone());
            }
            self.active = index;
        } else if crate::lab::MEASURE.get().is_none() && first.origin() == settings::ROUTER
            && first.cfg.model == planner_id(settings::ROUTER, settings::DEFAULT_MODEL)
        {
            let mut go = settings::for_endpoint(settings::GO);
            if super::is_go(&go.endpoint) && profile_at(&go, settings::GO) {
                // The signed chain chooses reserves without moving a provider's key.
                go.model = planner_id(settings::GO, settings::GO_MODELS[0]);
                let Ok(mut chain) = fast_plans(&go, settings::for_endpoint) else { return };
                chain.append(&mut self.plans);
                dedup(&mut chain);
                self.plans = chain;
            }
        }
    }
    pub fn go_only(&self) -> bool {
        self.plans.iter().all(|p| p.origin() == settings::GO)
    }

    fn candidates(&self, start: usize, eligible: impl Fn(usize, &Planner) -> bool) -> impl Iterator<Item = (usize, Planner)> {
        self.plans.iter().enumerate().skip(start)
            .filter(move |(i, p)| !self.attempted.contains(i) && eligible(*i, p) && p.ready())
            .map(|(i, p)| (i, p.clone()))
    }

    pub fn hedge(&self, slot: usize) -> Option<hedge::Reserve> {
        let next: Vec<_> = self.candidates(slot + 1, |_, _| true).collect();
        (!next.is_empty()).then_some(hedge::Reserve(next))
    }
    pub fn unchanged(&mut self) {
        if let Some(&(i,_)) = self.committed.last()
            && i == self.active && self.plans[i].fast() {
            self.rejected(i);
        }
    }
    pub fn pick(&self) -> Option<(usize, Planner)> {
        self.candidates(self.active, |i, p| {
            i == self.active || self.escalate || p.origin() != REST || !role_matches(REST, STRONG, &p.cfg.model)
        }).next()
    }
    pub fn failed(&mut self, i: usize, e: &str) -> bool {
        let p = &self.plans[i].cfg;
        if p.provider != Provider::Api
            || !(network(e) || e.contains("HTTP ") || matches!(e, BAD_REPLY | INVALID_ACTION))
        {
            return false;
        }
        record(&p.endpoint, &p.model, Some(e));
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
    pub fn already_executed(&self,key:[u8;32])->bool {
        self.committed.iter().any(|(_,step)|*step==key)
    }
    pub fn replay(&self, i: usize, key: [u8; 32]) -> bool {
        self.committed.iter().any(|(slot, step)| *slot != i && *step == key)
    }
    // A contour, its details and its visual check share one perspective. Do
    // not hand a partially executed gesture list to the text/navigation lane.
    pub fn commit_layer(&mut self, i: usize, key: [u8; 32]) {
        self.commit_at(i, key, i);
    }
    pub fn commit(&mut self, i: usize, key: [u8; 32]) {
        let release = i > 0 && self.plans[i].spatial() && self.plans[0].fast() && self.plans[0].ready();
        self.commit_at(i, key, if release { 0 } else { i });
    }
    fn commit_at(&mut self, i: usize, key: [u8; 32], active: usize) {
        self.committed.push((i, key));
        self.active = active;
        self.accepted(i);
    }
    pub fn accepted(&mut self, i: usize) {
        let p = &self.plans[i].cfg;
        record(&p.endpoint, &p.model, None);
        self.rejected=None;
        self.attempted.clear();
        self.escalate = false;
    }
}

#[test]
fn planner_borrowing_is_google_only() {
    let mut google=settings::for_endpoint("https://example.invalid");
    google.key.clear();
    let mut slot=Slot {protocol:"google-decisions-bearer".into(),url:settings::ROUTER.into(),key:"relay-fixture".into(),model:"test".into()};
    google_planner_credential(&mut google,Some(&slot));
    assert!(google.key.is_empty());
    slot.protocol="google-decisions".into(); slot.url=REST.into(); slot.key="google-fixture".into();
    google_planner_credential(&mut google,Some(&slot));
    assert_eq!(google.endpoint,REST); assert_eq!(google.key,"google-fixture");
    slot.key="other-fixture".into();
    google_planner_credential(&mut google,Some(&slot));
    assert_eq!(google.key,"google-fixture");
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
    assert_eq!(c.plans[0].cfg.model,settings::GO_MODELS[0]);
    assert_eq!(c.plans[0].cfg.endpoint,settings::GO);
    assert_eq!(cfg.model,"Auto");
}

#[test]
fn hybrid_routes_spatial_work_but_not_navigation_and_escalates_on_no_change() {
    let plan = |endpoint, model| adversarial::planner(endpoint, model, "fixture");
    let mut c = Cascade {
        plans: vec![
            plan(settings::GO, settings::GO_MODELS[0]),
            plan(settings::OPENAI, TERRA),
            plan(settings::ROUTER, settings::DEFAULT_MODEL),
        ],
        decision: None,
        attempted: vec![],
        escalate: false,
        committed: vec![],
        active: 0,
        rejected: None,
        manual: false,
    };
    c.route(false);
    assert_eq!(c.pick().unwrap().0, 0);
    c.route(true);
    assert_eq!(c.pick().unwrap().0, 1);
    assert!(!c.plans[1].fast()); // sequential failover, no speculative request
    c.active = 0;
    assert_eq!(c.hedge(0).unwrap().0[0].0, 1);
    c.commit(0, [1; 32]);
    c.unchanged();
    assert_eq!(c.pick().unwrap().0, 1);
    c.commit_layer(1, [9; 32]);
    assert_eq!(c.pick().unwrap().0, 1);
    assert!(c.replay(0, [9; 32]));
    c.commit(1, [2; 32]);
    assert_eq!(c.pick().unwrap().0, 0);
    c.plans.remove(1);
    c.active = 0;
    assert_eq!(c.hedge(0).unwrap().0[0].1.cfg.model, settings::DEFAULT_MODEL);
}

#[test]
fn terra_rescues_rejected_step_then_releases_to_fast_route() {
    let mut relay = settings::for_endpoint("https://example.invalid");
    relay.endpoint = settings::ROUTER.into();
    relay.key = "local".into();
    relay.model = settings::DEFAULT_MODEL.into();
    let mut c = Cascade::new(&relay).unwrap();
    c.plans.truncate(1);
    let mut openai = relay.clone();
    openai.endpoint = settings::OPENAI.into();
    c.reserves(&relay, &relay, &openai, false);
    assert_eq!(c.plans[1].cfg.model, TERRA);
    assert_eq!(c.plans[1].level, "none");
    assert_eq!(c.plans[2].cfg.model, "google/gemini-helium");
    assert_eq!(c.pick().unwrap().0, 0);
    c.commit(0, [1; 32]);
    assert!(c.rejected(0));
    assert_eq!(c.pick().unwrap().0, 1);
    c.commit(1, [2; 32]);
    assert_eq!(c.pick().unwrap().0, 0);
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
    assert_eq!(models(fast_plans(&go, all).unwrap()),
        [settings::GO_MODELS[0], TERRA, settings::DEFAULT_MODEL, settings::GO_MODELS[2]]);
    assert_eq!(models(fast_plans(&terra, all).unwrap()), [TERRA, settings::DEFAULT_MODEL]);
    let router_only=fast_plans(&relay, |_| panic!("no further profiles")).unwrap();
    assert!(router_only[1].spatial());
    assert_eq!(router_only[1].cfg.endpoint,settings::ROUTER);
    assert_eq!(router_only[1].cfg.key,relay.key);
    assert_eq!(models(router_only), [settings::DEFAULT_MODEL, ROUTER_STRONG]);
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
        [settings::DEFAULT_MODEL, LIGHT, "google/gemini-helium", STRONG, ROUTER_STRONG]
    );
    let (first, second) = crate::drive::agent::edit_keys();
    // Keep production-origin breakers untouched by the injected timeout.
    for (i, p) in trial.plans.iter_mut().enumerate() {
        p.cfg.endpoint = format!("https://trial-{i}.invalid");
    }
    assert_eq!(trial.pick().unwrap().0, 0);
    trial.commit(0, first);
    assert!(trial.failed(0, "WinHTTP 12002"));
    let (backup, model) = trial.pick().unwrap();
    assert_eq!(model.cfg.model, LIGHT);
    assert!(trial.replay(backup, first) && !trial.replay(backup, second));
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
                            ) => {}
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
        assert!(c.replay(i, first) && !c.replay(i, second));
        assert!(c.already_executed(first) && !c.already_executed(second));
        assert_eq!(call().unwrap(), b"ok");
        c.commit(i, second);
        assert!(c.replay(i, first) && c.replay(0, second));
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
