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

pub(super) fn thinking<'a>(model: &str, level: &'a str) -> &'a str {
    if level == "minimal" && !fast(model) {
        "low"
    } else if level == "none" {
        if fast(model) { "minimal" } else { "low" }
    } else {
        level
    }
}

pub(super) fn post(
    base: &str,
    path: &str,
    key: &str,
    body: Value,
    stop: &AtomicBool,
    google: bool,
    budget: HttpBudget,
) -> Result<Value, String> {
    let ep = Endpoint::parse(base)?;
    if !ep.tls || key.is_empty() || !key.bytes().all(|b| b.is_ascii_graphic()) {
        return Err("Нужны HTTPS и ключ.".into());
    }
    let bytes = serde_json::to_vec(&body).map_err(|_| BAD_REPLY)?;
    let mut count=super::meter::Meter::start(super::meter::lane(base,body["model"].as_str().unwrap_or("")),stop);
    let reply = super::request_inner(&ep, path, key, Some(&bytes), stop, google, budget,false).inspect_err(|e|count.failed(e))?;
    let doc=serde_json::from_slice(&reply).map_err(|_| BAD_REPLY)?;
    count.record(&doc);
    Ok(doc)
}

pub(super) fn beta(url: &str) -> String {
    let base = url
        .trim_end_matches('/')
        .trim_end_matches("/v1beta/openai")
        .trim_end_matches("/v1beta");
    format!("{base}/v1beta")
}
pub(super) fn generate(
    cfg: &crate::Settings,
    level: &str,
    instruction: &str,
    prompt: &str,
    image: &super::Image<'_>,
    stop: &AtomicBool,
) -> Result<String, String> {
    let model = cfg.model.as_str();
    if !model.bytes().all(|b| b.is_ascii_alphanumeric() || b"-._".contains(&b)) {
        return Err("Проверьте имя модели Google".into());
    }
    let caps=crate::settings::registry::capabilities(&cfg.endpoint,model);
    let encoded=image.data();
    let mut gen_cfg = json!({"maxOutputTokens":image.tokens(caps.tokens,false)});
    if level != "none" {
        gen_cfg["thinkingConfig"] = json!({"thinkingLevel":thinking(model,level)});
    }
    let mut body = json!({
        "systemInstruction":{"parts":[{"text":instruction}]},
        "contents":[{"role":"user","parts":[{"text":prompt},{"inlineData":{"mimeType":"image/jpeg","data":encoded.strip_prefix("data:image/jpeg;base64,").unwrap_or_default()}}]}],
        "generationConfig":gen_cfg
    });
    if image.jpeg.is_none(){
        body["contents"][0]["parts"]=json!([{"text":prompt}]);
    }
    if image.auxiliary.is_some() || instruction.starts_with(super::RULES) && crate::settings::registry::json_mode(&cfg.endpoint, model)!=Some(false) {
        body["generationConfig"]["responseMimeType"] = json!("application/json");
    }
    let result = post(
        &beta(&cfg.endpoint),
        &format!("/models/{model}:generateContent"),
        &cfg.key,
        body,
        stop,
        true,
        image.budget(),
    )?;
    let first = &result["candidates"][0];
    if first["finishReason"] != "STOP" {
        return Err(BAD_REPLY.into());
    }
    let answer = first["content"]["parts"]
        .as_array()
        .ok_or(BAD_REPLY)?
        .iter()
        .filter(|part| part["thought"] != true)
        .filter_map(|part| part["text"].as_str())
        .collect::<String>();
    if answer.trim().is_empty() {
        return Err(BAD_REPLY.into());
    }
    Ok(answer.trim().into())
}
