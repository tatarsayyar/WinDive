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

pub(crate) fn set_live_provider(google:bool)->Result<(),String>{
    write_bytes(&local()?.join(r"WinDive\live-provider"), if google {b"google".to_vec()} else {b"openai".to_vec()})
}
impl Slot {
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
#[cfg(any(test,feature="desktop-lab"))]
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
        let host = |url: &str| {
            url.split_once("://")
                .and_then(|(_, a)| a.split('/').next())
                .unwrap_or("")
                .to_ascii_lowercase()
        };
        if s.key.is_empty()
            && main.provider == Provider::Api
            && main.endpoint.starts_with("https://")
            && host(&s.url) == host(&main.endpoint)
        {
            s.key = main.key.clone();
        }
        if s.key.is_empty() {
            return Err("Для другого адреса укажите отдельный ключ.".into());
        }
        Ok(s)
    }
}
#[derive(Clone)]
pub struct Routes {
    pub router: Slot,
    pub live: Slot,
    pub native: bool,
    pub level: String,
}
fn path(root: &Path, endpoint: &str) -> Result<PathBuf, String> {
    Ok(root
        .join(r"WinDive\routes-v3")
        .join(format!("{}.dpapi", sha256(endpoint.as_bytes())?)))
}
impl Routes {
    pub fn load(cfg: &Settings) -> Result<Self, String> {
        let root = local()?;
        let mut routes = Self::load_at(&root, cfg)?;
        let path = root.join(r"WinDive\live-provider");
        let choice = match fs::read(path) {
            Ok(v) if v == b"openai" => Some(("openai-realtime", REALTIME)),
            Ok(v) if v == b"google" => Some(("google-live", WS)),
            Err(e) if e.kind()==std::io::ErrorKind::NotFound=>None,
            _=>return Err("Не удалось прочитать выбор сервиса разговора.".into()),
        };
        routes.resolve_auto(choice);
        routes.live.use_saved_key(&root,cfg);
        // With no explicit provider pinned, resolve the first usable
        // signed live role. Never reuse the previous service's key.
        let automatic=choice.is_none() && !self::path(&root,cfg.endpoint.trim_end_matches('/'))?
            .try_exists().map_err(|_|"Профиль маршрутов недоступен")?;
        if automatic {
            for (host,model) in registry::chain("live"){
                let (protocol,url)=match host {
                    REST=>("google-live",WS),OPENAI=>("openai-realtime",REALTIME),_=>continue,
                };
                let mut slot=Slot{protocol:protocol.into(),url:url.into(),key:String::new(),model};
                slot.use_saved_key(&root,cfg);
                if slot.resolved(cfg).is_ok(){routes.live=slot;break;}
            }
        }
        // A hand-configured route (including explicit "off") always wins.
        // Only the built-in Google host may receive its own provider key.
        if cfg.provider==Provider::Api && !matches!(cfg.endpoint.as_str(),GOOGLE|REST)
            && !self::path(&root,cfg.endpoint.trim_end_matches('/'))?.try_exists().map_err(|_|"Профиль маршрутов недоступен")?
        {
            let profile=super::for_endpoint(GOOGLE);
            // Decision and planner always retain independently bound hosts.
            let router = if cfg.endpoint == ROUTER {cfg.clone()} else {super::for_endpoint(ROUTER)};
            if matches!(cfg.endpoint.as_str(),GO | ROUTER) && router.provider==Provider::Api
                && router.endpoint==ROUTER && !router.key.is_empty() {
                routes.router=Slot{protocol:"google-decisions-bearer".into(),url:ROUTER.into(),
                    key:router.key,model:format!("google/{}",registry::id("decision.default",DECISION))};
            } else if profile.provider==Provider::Api && profile.endpoint==GOOGLE && !profile.key.is_empty(){
                routes.router=Slot{protocol:"google-decisions".into(),url:REST.into(),key:profile.key,model:registry::id("decision.default",DECISION)};
            }
        }
        Ok(routes)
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
        if self.router.model.eq_ignore_ascii_case("auto") && self.router.url==REST && self.router.protocol=="google-decisions" {
            self.router.model=registry::id("decision.default",DECISION);
        }
    }
    pub(super) fn load_at(root: &Path, cfg: &Settings) -> Result<Self, String> {
        let endpoint = cfg.endpoint.trim_end_matches('/');
        let file = path(root, endpoint)?;
        let google = endpoint == GOOGLE || endpoint == REST;
        if !file.try_exists().map_err(|_| "Профиль маршрутов недоступен")? {
            return Ok(Self {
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
                    || GOOGLE_MODELS.contains(&cfg.model.as_str()) || GOOGLE_FREE.contains(&cfg.model.as_str())),
                level: if crate::brain::is_go(endpoint) {
                    go_effort(&cfg.model).unwrap_or("low")
                } else if cfg.provider == Provider::Api && let Some(level) = registry::effort(endpoint, &cfg.model) {
                    level
                } else if endpoint == OPENAI && FAST_OPENAI.contains(&cfg.model.as_str()) {
                    "none"
                } else {
                    "low"
                }.into(),
            });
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
        Ok(r)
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
#[cfg(any(test,feature="desktop-lab"))]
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
#[cfg(any(test,feature="desktop-lab"))]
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
    save_at(&local()?,&cfg)
}

#[test]
fn saved_ids_survive_auto_resolution_and_switching_provider_drops_credentials() {
    let mut r = Routes {
        router: Slot { protocol:"google-decisions".into(), url:REST.into(), model:"manual-decision".into(), ..Slot::default() },
        live: Slot { protocol:"google-live".into(), url:WS.into(), model:"manual-live".into(), key:"test-only".into() },
        native: false,
        level: "none".into(),
    };
    r.resolve_auto(Some(("google-live",WS)));
    assert_eq!(r.live.model, "manual-live");
    assert_eq!(r.router.model, "manual-decision");
    assert!(!r.live.key.is_empty());
    r.router.model="Auto".into();
    r.resolve_auto(Some(("openai-realtime",REALTIME)));
    assert!(r.live.key.is_empty());
    assert_eq!(r.live.model, registry::id("live.openai","gpt-realtime"));
    assert_eq!(r.router.model, registry::id("decision.default",DECISION));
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
