//! The Google key never follows a custom endpoint or an HTTP redirect.
use super::{BAD_REPLY, Endpoint, HttpBudget};
use serde_json::{Value, json};
use std::sync::atomic::AtomicBool;

pub(super) fn fast(model: &str) -> bool {
    let name = model.strip_prefix("google/").unwrap_or(model);
    matches!(
        name,
        "gemini-helium" | "gemini-4-helium" | "gemini-3.5-flash-lite" | "gemini-3-flash-preview" | "gemini-3.8-flash" | "gemini-3.7-flash"
    ) || name.contains("flash-lite")
}

pub(super) fn beta(url: &str) -> String {
    let base = url.trim_end_matches('/').trim_end_matches("/v1beta/openai").trim_end_matches("/v1beta");
    format!("{base}/v1beta")
}

pub(super) fn generate(
    cfg: &crate::Settings,
    instruction: &str,
    prompt: &str,
    jpeg: Option<&[u8]>,
    stop: &AtomicBool,
) -> Result<String, String> {
    let model = cfg.model.as_str();
    if !model.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b)) {
        return Err("Проверьте имя модели Google".into());
    }
    let base_url = beta(&cfg.endpoint);
    let ep = Endpoint::parse(&base_url)?;
    if !ep.tls || cfg.key.is_empty() || !cfg.key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("Нужны HTTPS и ключ.".into());
    }
    let mut gen_cfg = json!({"maxOutputTokens": 2048});
    if fast(model) {
        gen_cfg["thinkingConfig"] = json!({"thinkingLevel": "minimal"});
    }
    if instruction.starts_with(super::RULES) {
        gen_cfg["responseMimeType"] = json!("application/json");
    }
    let parts = if let Some(raw) = jpeg {
        json!([{"text": prompt}, {"inlineData": {"mimeType": "image/jpeg", "data": data_encoding::BASE64.encode(raw)}}])
    } else {
        json!([{"text": prompt}])
    };
    let body = json!({
        "systemInstruction": {"parts": [{"text": instruction}]},
        "contents": [{"role": "user", "parts": parts}],
        "generationConfig": gen_cfg
    });
    let bytes = serde_json::to_vec(&body).map_err(|_| BAD_REPLY)?;
    let path = format!("/models/{model}:generateContent");
    let keys = super::key_pool::split_keys(&cfg.key);
    let mut last_err = BAD_REPLY.to_owned();
    let budget = if instruction.starts_with(super::RULES) { HttpBudget::Planner } else { HttpBudget::Standard };
    for key in keys {
        if !super::key_pool::available(&cfg.endpoint, &key, model) { continue; }
        let res = super::request_inner(&ep, &path, &key, Some(&bytes), stop, true, budget, false);
        let key_fault = res.as_ref().err().is_some_and(|e|
            e.contains("401") || e.contains("403") || super::key_pool::is_quota_error(e));
        if res.is_ok() || key_fault {
            super::key_pool::record(&cfg.endpoint, &key, model, res.as_ref().err().map(String::as_str));
        }
        match res {
            Ok(raw) => {
                let result: Value = serde_json::from_slice(&raw).map_err(|_| BAD_REPLY)?;
                let first = &result["candidates"][0];
                if first["finishReason"] != "STOP" { return Err(BAD_REPLY.into()); }
                let answer = first["content"]["parts"].as_array().ok_or(BAD_REPLY)?.iter()
                    .filter(|p| p["thought"] != true)
                    .filter_map(|p| p["text"].as_str())
                    .collect::<String>();
                if answer.trim().is_empty() { return Err(BAD_REPLY.into()); }
                return Ok(answer.trim().into());
            }
            Err(e) if key_fault => last_err = e,
            Err(e) => return Err(e),
        }
    }
    Err(last_err)
}
