//! Static compile-time model route defaults (replaces 516L dynamic HTTP/Ed25519 registry).
//! Note: `models-routes.json` remains in the repo as a release asset for `release.yml`.

pub(crate) fn id(role: &str) -> String {
    match role {
        "live.google" => "gemini-4-live",
        "live.fallback" => "gemini-3.8-live",
        "live.openai" => "gpt-realtime",
        "transcription.google" => "gemini-transcribe-live-1",
        _ => "gemini-3.5-flash-lite",
    }
    .to_owned()
}

pub(crate) fn live_fallback() -> Vec<String> {
    vec![id("live.fallback")]
}
