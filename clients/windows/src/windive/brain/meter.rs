//! Fixed-size process counters. No keys, destinations, prompts or image data.
use super::settings;
use serde_json::Value;
use std::sync::{
    Mutex,
    atomic::{AtomicBool, Ordering},
};
use std::time::{Duration, Instant};
#[derive(Default, Clone, Copy)]
struct Counts {
    sent: u64,
    responses: u64,
    input: u64,
    cached: u64,
    output: u64,
    reasoning: u64,
    unknown: u64,
    canceled: u64,
    losers: u64,
    latency: u64,
}
const N: usize = 11;
static COUNTS: Mutex<[Counts; N]> = Mutex::new(
    [Counts {
        sent: 0,
        responses: 0,
        input: 0,
        cached: 0,
        output: 0,
        reasoning: 0,
        unknown: 0,
        canceled: 0,
        losers: 0,
        latency: 0,
    }; N],
);
pub(super) fn lane(model: &str, decision: bool) -> usize {
    if decision {
        return 0;
    }
    if let Some(i) = settings::GO_MODELS.iter().position(|s| *s == model) {
        return i + 1;
    }
    match model {
        "gpt-6.1-terra" => 7,
        settings::DEFAULT_MODEL => 8,
        m if m.starts_with("gemini-") => 9,
        _ => 10,
    }
}
pub(super) fn lost(i: usize) {
    COUNTS.lock().unwrap_or_else(|e| e.into_inner())[i].losers += 1;
}
pub(super) fn delay(i: usize) -> Duration {
    let v = COUNTS.lock().unwrap_or_else(|e| e.into_inner())[i];
    let ms = if v.responses < 3 {
        5500
    } else {
        (v.latency * 3 / v.responses).clamp(3000, 8000)
    };
    Duration::from_millis(ms)
}
pub(super) struct Meter<'a> {
    index: usize,
    stop: &'a AtomicBool,
    start: Instant,
    recorded: bool,
}
fn usage(doc: &Value) -> [Option<u64>; 4] {
    let raw = doc
        .get("usage")
        .or_else(|| doc.get("usageMetadata"))
        .or_else(|| doc.get("usage_metadata"))
        .unwrap_or(&Value::Null);
    let read = |keys: &[&str]| keys.iter().find_map(|k| raw.pointer(k).and_then(Value::as_u64));
    [
        read(&[
            "/prompt_tokens",
            "/input_tokens",
            "/promptTokenCount",
            "/prompt_token_count",
            "/total_input_tokens",
            "/inputTokens",
        ]),
        read(&[
            "/prompt_tokens_details/cached_tokens",
            "/input_tokens_details/cached_tokens",
            "/cachedContentTokenCount",
            "/cached_content_token_count",
            "/total_cached_tokens",
            "/cached_tokens",
        ]),
        read(&[
            "/completion_tokens",
            "/output_tokens",
            "/candidatesTokenCount",
            "/candidates_token_count",
            "/total_output_tokens",
            "/outputTokens",
        ]),
        read(&[
            "/completion_tokens_details/reasoning_tokens",
            "/output_tokens_details/reasoning_tokens",
            "/thoughtsTokenCount",
            "/thoughts_token_count",
            "/total_thought_tokens",
            "/reasoning_tokens",
        ]),
    ]
}
#[test]
fn decision_usage_distinguishes_unreported_and_zero() {
    use serde_json::json;
    for doc in [
        json!({"usage":{"total_input_tokens":30,"total_cached_tokens":8}}),
        json!({"usage_metadata":{"prompt_token_count":30,"cached_content_token_count":8}}),
        json!({"usageMetadata":{"promptTokenCount":30,"cachedContentTokenCount":8}}),
    ] {
        assert_eq!(usage(&doc), [Some(30), Some(8), None, None]);
    }
    assert_eq!(usage(&json!({})), [None; 4]);
    assert_eq!(usage(&json!({"usage":{"prompt_tokens":0}}))[0], Some(0));
}
impl<'a> Meter<'a> {
    pub fn start(index: usize, stop: &'a AtomicBool) -> Self {
        COUNTS.lock().unwrap_or_else(|e| e.into_inner())[index].sent += 1;
        Self {
            index,
            stop,
            start: Instant::now(),
            recorded: false,
        }
    }
    pub fn record(&mut self, doc: &Value) {
        let [tokens, cached, output, reasoning] = usage(doc);
        let ms = self.start.elapsed().as_millis() as u64;
        if self.index == 0 && crate::lab::MEASURE.get().is_some() {
            let field = |n: Option<u64>| n.map_or_else(|| "unknown".to_owned(), |v| v.to_string());
            println!(
                "decision_ms={ms} input_tokens={} cached_tokens={} output_tokens={} reasoning_tokens={}",
                field(tokens),
                field(cached),
                field(output),
                field(reasoning)
            );
        }
        let mut stats = COUNTS.lock().unwrap_or_else(|e| e.into_inner());
        let v = &mut stats[self.index];
        v.responses += 1;
        v.latency += ms;
        if tokens.is_none() {
            v.unknown += 1;
        }
        v.input = v.input.saturating_add(tokens.unwrap_or(0));
        v.cached = v.cached.saturating_add(cached.unwrap_or(0));
        v.output = v.output.saturating_add(output.unwrap_or(0));
        v.reasoning = v.reasoning.saturating_add(reasoning.unwrap_or(0));
        self.recorded = true;
    }
}
impl Drop for Meter<'_> {
    fn drop(&mut self) {
        if !self.recorded && self.stop.load(Ordering::Acquire) {
            COUNTS.lock().unwrap_or_else(|e| e.into_inner())[self.index].canceled += 1;
        }
    }
}
pub(crate) fn report() {
    for (i, v) in COUNTS.lock().unwrap_or_else(|e| e.into_inner()).iter().enumerate() {
        if v.sent > 0 || v.losers > 0 {
            println!(
                "usage_slot={i} requests={} input_tokens={} cached_tokens={} output_tokens={} reasoning_tokens={} canceled={} losers={} missing_usage={} responses={} response_ms={} usage_absent={} no_response={}",
                v.sent,
                v.input,
                v.cached,
                v.output,
                v.reasoning,
                v.canceled,
                v.losers,
                v.unknown + v.sent - v.responses,
                v.responses,
                v.latency,
                v.unknown,
                v.sent - v.responses
            );
        }
    }
}
