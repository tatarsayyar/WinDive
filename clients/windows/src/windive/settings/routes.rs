//! Per-planner profile. A blank auxiliary key can only inherit within the same HTTPS origin.
use super::*;
pub const WS: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
pub const REST: &str = "https://generativelanguage.googleapis.com";
#[derive(Clone, Default)]
pub struct Slot {
    pub protocol: String,
    pub url: String,
    pub key: String,
    pub model: String,
}
pub(crate) const REALTIME: &str = "wss://api.openai.com/v1/realtime";

pub(super) fn router_decision_model(model: &str) -> &str {
    // Migrate only the old built-in ID. Explicit custom overrides stay literal.
    if model == DECISION {
        "google/gemini-decision-2"
    } else {
        model
    }
}

pub(crate) fn set_live_provider(google:bool)->Result<(),String>{
    write_bytes(&local()?.join(r"WinDive\live-provider"), if google {b"google".to_vec()} else {b"openai".to_vec()})
}
impl Slot {
    pub(crate) fn is_router_decision(&self) -> bool {
        self.protocol == "google-decisions-bearer" && self.url == ROUTER
    }

    pub(crate) fn decision_model(&self) -> &str {
        if self.is_router_decision() {
            router_decision_model(&self.model)
        } else {
            &self.model
        }
    }

    fn use_saved_key(&mut self, root:&Path, cfg:&Settings) {
        if !self.key.is_empty() { return; }
        // Only the exact, built-in websocket may borrow its own provider key.
        let endpoint=match (self.protocol.as_str(),self.url.as_str()) {
            ("google-live",WS)=>GOOGLE,
            ("openai-realtime",REALTIME)=>OPENAI,
            _=>return,
        };
        if cfg.endpoint!=endpoint {
            self.key=read_api(root,endpoint).key;
        }
    }
    #[cfg(feature = "desktop-lab")]
    fn json(&self) -> Value {
        json!({"protocol":self.protocol,"base_url":self.url,"api_key":self.key,"model_id":self.model})
    }
    fn parse(x: &Value) -> Result<Self, String> {
        let read = |k: &str| x[k].as_str().map(str::to_owned).ok_or("Неверный профиль".to_owned());
        Ok(Self {
            protocol: read("protocol")?,
            url: read("base_url")?,
            key: read("api_key")?,
            model: read("model_id")?,
        })
    }
    pub fn resolved(&self, main: &Settings) -> Result<Self, String> {
        let mut s = self.clone();
        // Retain legacy profiles on disk, but never send a fake Decision request.
        if s.protocol == "openai-router-fallback" { return Err("Устаревший маршрут Decision отключён.".into()); }
        let owner = match (s.protocol.as_str(), s.url.as_str()) {
            ("google-decisions", REST) | ("google-live", WS) => Some(GOOGLE),
            ("google-decisions-bearer", ROUTER) => Some(ROUTER),
            ("openai-realtime", REALTIME) => Some(OPENAI),
            _ => None,
        };
        if s.key.is_empty() && main.provider == Provider::Api
            && owner.is_some_and(|o| main.endpoint == o || o == GOOGLE && main.endpoint == REST) {
            s.key = main.key.clone();
        }
        if s.key.is_empty() {
            return Err("Для другого адреса укажите отдельный ключ.".into());
        }
        if s.model != s.decision_model() {
            s.model = s.decision_model().to_owned();
        }
        Ok(s)
    }
}
fn automatic_decision(root: &Path, cfg: &Settings) -> Slot {
    let slot = |endpoint: &str, key: String| {
        if endpoint == ROUTER {
            Slot {
                protocol: "google-decisions-bearer".into(),
                url: ROUTER.into(),
                key,
                model: registry::router_decision_id(DECISION),
            }
        } else {
            Slot {
                protocol: "google-decisions".into(),
                url: REST.into(),
                key,
                model: registry::id("decision.default", DECISION),
            }
        }
    };
    if !cfg.key.is_empty() && matches!(cfg.endpoint.as_str(), ROUTER | GOOGLE | REST) {
        return slot(&cfg.endpoint, cfg.key.clone());
    }
    for endpoint in [ROUTER, GOOGLE] {
        if cfg.endpoint == endpoint {
            continue;
        }
        let saved = read_api(root, endpoint);
        if saved.provider == Provider::Api && saved.endpoint == endpoint && !saved.key.is_empty() {
            return slot(endpoint, saved.key);
        }
    }
    Slot {
        protocol: "off".into(),
        ..Slot::default()
    }
}

#[derive(Clone)]
pub struct Routes {
    pub router: Slot,
    pub live: Slot,
    pub native: bool,
    pub level: String,
}
pub(super) fn path(root: &Path, endpoint: &str) -> Result<PathBuf, String> {
    Ok(root
        .join(r"WinDive\routes-v3")
        .join(format!("{}.dpapi", sha256(endpoint.as_bytes())?)))
}
impl Routes {
    pub fn load(cfg: &Settings) -> Result<Self, String> {
        let root = local()?;
        let (mut routes, explicit) = Self::load_file(&root, cfg)?;
        let path = root.join(r"WinDive\live-provider");
        let choice = match fs::read(path) {
            Ok(v) if v == b"openai" => Some(("openai-realtime", REALTIME)),
            Ok(v) if v == b"google" => Some(("google-live", WS)),
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>None,
            _=>return Err("Не удалось прочитать выбор сервиса разговора.".into()),
        };
        routes.resolve_auto(choice);
        // An explicit profile or provider choice wins over the signed live chain.
        if choice.is_none() && !explicit {
            for (host,model) in registry::chain("live"){
                let (protocol,url)=match host {
                    REST=>("google-live",WS),OPENAI=>("openai-realtime",REALTIME),_=>continue,
                };
                let mut slot=Slot{protocol:protocol.into(),url:url.into(),key:String::new(),model};
                slot.use_saved_key(&root,cfg);
                if slot.resolved(cfg).is_ok(){routes.live=slot;break;}
            }
        }
        routes.live.use_saved_key(&root,cfg);
        routes.resolve_decision(&root, cfg, explicit);
        Ok(routes)
    }
    fn resolve_decision(&mut self, root: &Path, cfg: &Settings, explicit: bool) {
        if !explicit && cfg.provider == Provider::Api
            && matches!(cfg.endpoint.as_str(), GO | OPENAI | ROUTER | GOOGLE | REST | OPENROUTER | DEEPSEEK)
        {
            self.router = automatic_decision(root, cfg);
        }
    }
    fn resolve_auto(&mut self, choice: Option<(&str, &str)>) {
        if let Some((protocol, url)) = choice
            && (self.live.protocol != protocol || self.live.url != url)
        {
            // An explicit provider switch must not carry over another provider's key.
            self.live = Slot {url:url.into(), protocol:protocol.into(), key:String::new(), model:"auto".into()};
        }
        if self.live.model.eq_ignore_ascii_case("auto") {
            self.live.model=match (self.live.protocol.as_str(),self.live.url.as_str()){
                ("google-live",WS)=>registry::id("live.google","gemini-4-live"),
                ("openai-realtime",REALTIME)=>registry::id("live.openai","gpt-realtime"),
                _=>"auto".into(),
            };
        }
        if self.router.model.eq_ignore_ascii_case("auto") {
            self.router.model = match (self.router.protocol.as_str(), self.router.url.as_str()) {
                ("google-decisions", REST) => registry::id("decision.default", DECISION),
                ("google-decisions-bearer", ROUTER) => registry::router_decision_id(DECISION),
                _ => self.router.model.clone(),
            };
        }
        if self.router.model != self.router.decision_model() {
            self.router.model = self.router.decision_model().to_owned();
        }
    }
    pub(super) fn load_at(root: &Path, cfg: &Settings) -> Result<Self, String> {
        Self::load_file(root, cfg).map(|(routes, _)| routes)
    }
    fn load_file(root: &Path, cfg: &Settings) -> Result<(Self, bool), String> {
        let endpoint = cfg.endpoint.trim_end_matches('/');
        let file = path(root, endpoint)?;
        let google = endpoint == GOOGLE || endpoint == REST;
        if !file.try_exists().map_err(|_| "Профиль маршрутов недоступен")? {
            return Ok((Self {
                router: Slot {
                    protocol: if google { "google-decisions" } else { "off" }.into(),
                    url: REST.into(),
                    key: String::new(),
                    model: registry::id("decision.default",DECISION),
                },
                live: Slot {
                    protocol: "google-live".into(),
                    url: WS.into(),
                    key: String::new(),
                    model: registry::id("live.google","gemini-4-live"),
                },
                native: google && (registry::protocol(endpoint, &cfg.model) == Some("google-native")
                    || GOOGLE_MODELS.contains(&cfg.model.as_str())),
                level: if crate::brain::is_go(endpoint) {
                    go_effort(&cfg.model).unwrap_or("low")
                } else if cfg.provider == Provider::Api && let Some(level) = registry::effort(endpoint, &cfg.model) {
                    level
                } else if endpoint == OPENAI && FAST_OPENAI.contains(&cfg.model.as_str()) {
                    "none"
                } else {
                    "low"
                }.into(),
            }, false));
        }
        let invalid = "Не удалось прочитать маршруты API.";
        let bytes = fs::read(file).map_err(|_| invalid)?;
        let j: Value = serde_json::from_slice(&dpapi(&bytes, false)?).map_err(|_| invalid)?;
        if j["endpoint"] != endpoint {
            return Err(invalid.into());
        }
        let r = Self {
            router: Slot::parse(&j["router"])?,
            live: Slot::parse(&j["live"])?,
            native: j["native"] == true,
            level: j["level"].as_str().ok_or(invalid)?.into(),
        };
        r.validate()?;
        Ok((r, true))
    }
    fn validate(&self) -> Result<(), String> {
        if !matches!(
            self.router.protocol.as_str(),
            "google-decisions" | "google-decisions-bearer" | "openai-router-fallback" | "off"
        ) || !matches!(self.live.protocol.as_str(), "google-live" | "openai-realtime")
            || !matches!(self.level.as_str(), "none" | "low" | "minimal" | "medium" | "high")
        {
            return Err("Выберите протокол и уровень рассуждения".into());
        }
        for s in [&self.router, &self.live] {
            if s.protocol == "off" {
                continue;
            }
            if s.key.len() > 8192
                || !s.key.bytes().all(|b| b.is_ascii_graphic())
                || s.model.is_empty()
                || s.model.len() > 128
                || !s
                    .model
                    .bytes()
                    .all(|c| c.is_ascii_alphanumeric() || b".-_/:".contains(&c))
                || s.model.contains("..")
            {
                return Err("Проверьте ключ и ID модели".into());
            }
            if s.protocol == self.live.protocol {
                let addr = s.url.strip_prefix("wss://").ok_or("Нужен защищённый адрес wss://")?;
                crate::brain::validate_endpoint(&format!("https://{}", addr.split('?').next().unwrap_or_default()))?;
                if !addr.bytes().all(|c| c.is_ascii_graphic() && !b"#\\\"".contains(&c)) {
                    return Err("Проверьте WSS адрес".into());
                }
            } else if s.url.starts_with("https://") {
                crate::brain::validate_endpoint(&s.url)?;
            } else {
                return Err("Нужен адрес HTTPS".into());
            }
        }
        Ok(())
    }
    #[cfg(feature = "desktop-lab")]
    pub fn save(&self, cfg: &Settings) -> Result<(), String> {
        self.validate()?;
        let root = local()?;
        check_cloud_key(&root, cfg, false)?;
        let endpoint = cfg.endpoint.trim_end_matches('/');
        let body = json!({"endpoint":endpoint,"router":self.router.json(),"live":self.live.json(),"native":self.native,"level":self.level});
        write_bytes(&path(&root, endpoint)?, dpapi(body.to_string().as_bytes(), true)?)
    }
}

/// Import explicit credentials from a pipe. Never reuse a stored secret for an imported URL.
#[cfg(feature = "desktop-lab")]
pub fn import(profile: &Value) -> Result<(), String> {
    let planner = Slot::parse(&profile["planner"])?;
    if !planner.url.starts_with("https://") || !matches!(planner.protocol.as_str(), "google-rest" | "openai") {
        return Err("Неверный адрес или протокол планировщика".into());
    }
    let mut cfg = for_endpoint(&planner.url);
    cfg.key = planner.key;
    cfg.model = planner.model;
    validate(&cfg)?;
    let routes = Routes {
        router: Slot::parse(&profile["router"])?,
        live: Slot::parse(&profile["live"])?,
        native: planner.protocol == "google-rest",
        level: profile["level"].as_str().ok_or("Нужен уровень рассуждения")?.into(),
    };
    routes.save(&cfg)?;
    save(&cfg)
}

#[test]
fn automatic_decisions_use_only_the_own_provider_profile() {
    let dir=std::env::temp_dir().join(format!("WinDive-decision-route-{}",std::process::id()));
    let mut relay=empty(ROUTER); relay.key="relay-fixture".into();
    let mut google=empty(GOOGLE); google.key="google-fixture".into();
    let a=api_path(&dir,ROUTER).unwrap(); let b=api_path(&dir,GOOGLE).unwrap();
    write_profile(&a,&relay).unwrap(); write_profile(&b,&google).unwrap();
    for host in [GO, OPENROUTER, DEEPSEEK] {
        let mut planner=empty(host); planner.key="planner-fixture".into();
        let chosen=automatic_decision(&dir,&planner);
        assert_eq!(chosen.url,ROUTER); assert_eq!(chosen.key,relay.key);
        assert_ne!(chosen.key,planner.key);
        assert_eq!(chosen.model, "google/gemini-decision-2");
    }
    let chosen=automatic_decision(&dir,&google);
    assert_eq!(chosen.url,REST); assert_eq!(chosen.key,google.key);
    let cleared=automatic_decision(&dir,&empty(ROUTER));
    assert_eq!(cleared.url,REST); assert_eq!(cleared.key,google.key);
    fs::remove_file(&a).unwrap();
    let chosen_saved=automatic_decision(&dir,&empty(OPENROUTER));
    assert_eq!(chosen_saved.url,REST); assert_eq!(chosen_saved.key,google.key);
    write_profile(&a,&relay).unwrap();
    let mut custom=chosen.clone(); custom.url="https://other.invalid".into(); custom.key.clear();
    assert!(custom.resolved(&google).is_err());
    for host in [OPENROUTER, DEEPSEEK, "https://custom.invalid"] {
        let mut planner=empty(host); planner.key="planner-fixture".into();
        let (mut routes, explicit)=Routes::load_file(&dir,&planner).unwrap();
        routes.resolve_decision(&dir,&planner,explicit);
        if host=="https://custom.invalid" { assert_eq!(routes.router.protocol,"off"); }
        else { assert_eq!(routes.router.key,relay.key); }
        // The existence of any explicit profile, including off, blocks auto-selection.
        let file=path(&dir,host).unwrap();
        let data=json!({"endpoint":host,"router":{"protocol":"off","base_url":"","api_key":"","model_id":""},
            "live":{"protocol":"google-live","base_url":WS,"api_key":"","model_id":"test"},"native":false,"level":"low"});
        write_bytes(&file,dpapi(data.to_string().as_bytes(),true).unwrap()).unwrap();
        let (mut routes, explicit)=Routes::load_file(&dir,&planner).unwrap();
        routes.resolve_decision(&dir,&planner,explicit);
        assert_eq!(routes.router.protocol,"off");
    }
    let mut legacy=chosen; legacy.protocol="openai-router-fallback".into(); legacy.url=ROUTER.into();
    assert!(legacy.resolved(&relay).is_err());
    let r=Routes {router:legacy,live:Slot {protocol:"google-live".into(),url:WS.into(),model:"test".into(),..Slot::default()},native:false,level:"low".into()};
    assert!(r.validate().is_ok()); // Legacy remains readable; it cannot execute.
    fs::remove_dir_all(dir).unwrap();
}

#[test]
fn saved_ids_survive_auto_resolution_and_switching_provider_drops_credentials() {
    let mut r = Routes {
        router: Slot {
            protocol: "google-decisions".into(),
            url: REST.into(),
            model: "manual-decision".into(),
            ..Slot::default()
        },
        live: Slot {
            protocol: "google-live".into(),
            url: WS.into(),
            model: "manual-live".into(),
            key: "test-only".into(),
        },
        native: false,
        level: "none".into(),
    };
    r.resolve_auto(Some(("google-live", WS)));
    assert_eq!(r.live.model, "manual-live");
    assert_eq!(r.router.model, "manual-decision");
    assert!(!r.live.key.is_empty());
    r.router.model = "Auto".into();
    r.resolve_auto(Some(("openai-realtime", REALTIME)));
    assert!(r.live.key.is_empty());
    assert_eq!(r.live.model, registry::id("live.openai", "gpt-realtime"));
    assert_eq!(r.router.model, registry::id("decision.default", DECISION));

    let cfg = Settings {
        key: "inherited-fixture".into(),
        ..empty(ROUTER)
    };
    for (stored, expected) in [
        ("Auto", "google/gemini-decision-2"),
        (DECISION, "google/gemini-decision-2"),
        ("google/gemini-decision-2", "google/gemini-decision-2"),
        ("explicit-bare", "explicit-bare"),
        ("custom/decision", "custom/decision"),
    ] {
        let saved = json!({"protocol":"google-decisions-bearer","base_url":ROUTER,
            "model_id":stored,"api_key":""});
        r.router = Slot::parse(&saved).unwrap();
        r.resolve_auto(None);
        assert_eq!(r.router.model, expected);
        let resolved = r.router.resolved(&cfg).unwrap();
        assert_eq!(resolved.model, expected);
        assert_eq!(resolved.key, cfg.key);
        assert!(r.router.resolved(&empty(GOOGLE)).is_err());
    }
}

#[test]
fn saved_conversation_key_is_bound_to_the_official_socket() {
    let dir=std::env::temp_dir().join(format!("WinDive-live-route-{}",std::process::id()));
    let cfg=empty(GO);
    let mut google=empty(GOOGLE);
    google.key="test-only".into();
    let path=api_path(&dir,GOOGLE).unwrap();
    write_profile(&path,&google).unwrap();
    let mut slot=Routes::load_at(&dir,&cfg).unwrap().live;
    slot.url.push_str("/other");
    slot.use_saved_key(&dir,&cfg);
    assert!(slot.key.is_empty());
    slot.url=WS.into();
    slot.use_saved_key(&dir,&cfg);
    assert!(slot.key==google.key);
    fs::remove_file(path).unwrap();
    for p in [dir.join(r"WinDive\providers-v2"),dir.join("WinDive"),dir] {let _=fs::remove_dir(p);}
}
