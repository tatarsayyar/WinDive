//! Per-planner profile. A blank auxiliary key can only inherit within the same HTTPS origin.
use super::*;
pub const WS: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
pub const REST: &str = "https://generativelanguage.googleapis.com";
pub const PRESETS: &[&str] = &[
    super::DEFAULT_MODEL,
    super::FAST_OPENAI[0],
    super::FAST_OPENAI[1],
    "gemini-3.5-flash-lite",
    "gemini-4-hydrogen",
    "gemini-helium",
    "gemini-3.8-flash",
    "openai/gpt-6.1-terra",
    "glm-5.3-flash-free",
];
#[derive(Clone, Default)]
pub struct Slot {
    pub protocol: String,
    pub url: String,
    pub key: String,
    pub model: String,
}
impl Slot {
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
        Self::load_at(&local()?, cfg)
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
                    model: DECISION.into(),
                },
                live: Slot {
                    protocol: "google-live".into(),
                    url: WS.into(),
                    key: String::new(),
                    model: "gemini-4-live".into(),
                },
                native: google && GOOGLE_MODELS.contains(&cfg.model.as_str()),
                level: if crate::brain::is_go(endpoint) {
                    go_effort(&cfg.model).unwrap_or("low")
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
