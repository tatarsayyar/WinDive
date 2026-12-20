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
        let value = |a: &str, b: &str, c: &str| {
            [a, b, c]
                .into_iter()
                .find_map(|p| doc.pointer(p).and_then(Value::as_u64))
        };
        let mut stats = COUNTS.lock().unwrap_or_else(|e| e.into_inner());
        let v = &mut stats[self.index];
        v.responses += 1;
        v.latency += self.start.elapsed().as_millis() as u64;
        let tokens = value(
            "/usage/prompt_tokens",
            "/usage/input_tokens",
            "/usageMetadata/promptTokenCount",
        );
        if tokens.is_none() {
            v.unknown += 1;
        }
        v.input = v.input.saturating_add(tokens.unwrap_or(0));
        v.cached = v.cached.saturating_add(
            value(
                "/usage/prompt_tokens_details/cached_tokens",
                "/usage/input_tokens_details/cached_tokens",
                "/usageMetadata/cachedContentTokenCount",
            )
            .unwrap_or(0),
        );
        v.output = v.output.saturating_add(
            value(
                "/usage/completion_tokens",
                "/usage/output_tokens",
                "/usageMetadata/candidatesTokenCount",
            )
            .unwrap_or(0),
        );
        v.reasoning = v.reasoning.saturating_add(
            value(
                "/usage/completion_tokens_details/reasoning_tokens",
                "/usage/output_tokens_details/reasoning_tokens",
                "/usageMetadata/thoughtsTokenCount",
            )
            .unwrap_or(0),
        );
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
                "usage_slot={i} requests={} input_tokens={} cached_tokens={} output_tokens={} reasoning_tokens={} canceled={} losers={} missing_usage={}",
                v.sent,
                v.input,
                v.cached,
                v.output,
                v.reasoning,
                v.canceled,
                v.losers,
                v.unknown + v.sent - v.responses
            );
        }
    }
}
