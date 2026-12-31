//! Clean Live WebSocket route resolver (Google Live default).
use super::{GOOGLE, Settings, for_endpoint};

pub const WS: &str = "wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent";
pub const REST: &str = "https://generativelanguage.googleapis.com";

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Slot {
    pub protocol: String,
    pub url: String,
    pub model: String,
    pub key: String,
}

impl Slot {
    pub fn resolved(&self, active: &Settings) -> Result<Slot, String> {
        let key = if active.endpoint.eq_ignore_ascii_case(GOOGLE) && !active.key.is_empty() {
            active.key.clone()
        } else {
            for_endpoint(GOOGLE).key
        };
        if key.is_empty() {
            return Err("Подключите ключ Google API в настройках.".into());
        }
        Ok(Slot { protocol: self.protocol.clone(), url: self.url.clone(), model: self.model.clone(), key })
    }
}

#[derive(Clone, Debug)]
pub struct Routes {
    pub live: Slot,
}

impl Routes {
    pub fn load(_active: &Settings) -> Result<Self, String> {
        Ok(Self {
            live: Slot {
                protocol: "google-live".into(),
                url: WS.into(),
                model: super::registry::id("live.google"),
                key: String::new(),
            },
        })
    }
}

pub(crate) fn set_live_provider(_google: bool) -> Result<(), String> { Ok(()) }
