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
    missing: [u64; 6],
    latency: u64,
    recent_ms: [u32; 12],
}
// These are accounting lanes, NOT the task-dependent planner slot order.
// Only literal, public identifiers can leave this module. An arbitrary custom
// endpoint/model may contain user information and is never interpolated.
const LABELS: [(&str,&str); 17] = [
    ("google", settings::DECISION),
    ("opencode_go", settings::GO_MODELS[0]), ("opencode_go", settings::GO_MODELS[1]),
    ("opencode_go", settings::GO_MODELS[2]), ("opencode_go", settings::GO_MODELS[3]),
    ("opencode_go", settings::GO_MODELS[4]), ("opencode_go", settings::GO_MODELS[5]),
    ("openai", "gpt-6.1-terra"), ("routerai", settings::DEFAULT_MODEL),
    ("google","other"), ("custom","other"), ("openai","gpt-6-luna"),
    ("custom","decision"), ("google","other_decision"),
    ("opencode_go","researcher"),("opencode_go","media"),
    ("opencode_go", settings::GO_MODELS[6]),
];
pub(super) fn label(i:usize)->&'static str { LABELS[i].1 }
static COUNTS: Mutex<[Counts; LABELS.len()]> = Mutex::new([Counts {
    sent:0, responses:0, input:0, cached:0, output:0, reasoning:0,
    unknown:0, canceled:0, losers:0, latency:0, recent_ms:[0;12], missing:[0;6]
}; LABELS.len()]);
pub(super) fn lane(endpoint:&str, model: &str, decision: bool) -> usize {
    let Ok(ep)=super::Endpoint::parse(endpoint) else {return 10};
    let google=ep.tls && ep.port==443 && ep.host.eq_ignore_ascii_case("generativelanguage.googleapis.com");
    if decision {
        return if !google {12} else if model==settings::DECISION {0} else {13};
    }
    if google {return 9;}
    if ep.go() {
        return settings::GO_MODELS.iter().position(|m|*m==model).map_or(10,|i| if i < 6 { i+1 } else { 16 });
    }
    if super::is_router(endpoint) && model==settings::DEFAULT_MODEL {return 8;}
    if ep.responses(model) {
        match model {"gpt-6.1-terra"=>7, "gpt-6-luna"=>11, _=>10}
    } else {10}
}

#[test]
fn usage_lanes_distinguish_hosts_even_with_identical_names() {
    assert_eq!(lane(settings::GOOGLE, settings::DECISION, true),0);
    assert_eq!(lane(settings::GO, settings::GO_MODELS[2],false),3);
    assert_eq!(lane(settings::GO,"gpt-6-luna",false),5);
    assert_eq!(lane(settings::OPENAI,"gpt-6-luna",false),11);
    assert_eq!(lane("https://example.invalid","gpt-6-luna",false),10);
    assert_eq!(lane(settings::ROUTER,settings::DEFAULT_MODEL,false),8);
    assert_eq!(lane(settings::ROUTER,settings::DEFAULT_MODEL,true),12);
}

#[derive(Clone,Copy,Debug,PartialEq)]
enum Loss { Hedge, Canceled, Timeout, Transport, Http, Malformed }

impl Counts {
    fn pending(&self) -> u64 { self.sent - self.responses - self.missing.iter().sum::<u64>() }
}

// Each planning worker has exactly one race. Its private flag is only
// published on a valid winner, never for an external stop or two failed plans.
thread_local! {
    static RACE: std::cell::OnceCell<std::sync::Arc<AtomicBool>> = const { std::cell::OnceCell::new() };
}
pub(super) fn register_race(won:std::sync::Arc<AtomicBool>) {
    RACE.with(|c| { let _=c.set(won); });
}

fn loss(error:&str, hedge:bool) -> Loss {
    if error == "Запрос отменён." {
        return if hedge {Loss::Hedge} else {Loss::Canceled};
    }
    if error.starts_with("Истекло время") || error.contains("12002") || error.contains("HTTP 408") {
        Loss::Timeout
    } else if error.contains("HTTP ") && !error.contains("WinHTTP") {
        Loss::Http
    } else {Loss::Transport}
}
#[test]
fn loss_is_not_inferred_from_the_final_loser_count() {
    assert_eq!(loss("Запрос отменён.",true),Loss::Hedge);
    assert_eq!(loss("Запрос отменён.",false),Loss::Canceled);
    assert_eq!(loss("WinHTTP 12002",true),Loss::Timeout);
    assert_eq!(loss("WinHTTP 12030",true),Loss::Transport);
    assert_eq!(loss("HTTP 429 key",false),Loss::Http);
    let c=Counts {sent:7,responses:4,missing:[1,0,0,1,0,0],..Default::default()};
    assert_eq!(c.pending(),1);
}

pub(super) fn lost(i: usize) {
    COUNTS.lock().unwrap_or_else(|e| e.into_inner())[i].losers += 1;
}
fn hedge_ms(mut v: Counts) -> u64 {
    // Long tails and large artwork replies must not permanently shift the
    // threshold. Repeated paid races warrant a more conservative delay.
    if v.responses < 3 { return 5500; }
    let used=v.responses.min(v.recent_ms.len() as u64) as usize;
    v.recent_ms[..used].sort_unstable();
    let median=u64::from(v.recent_ms[used/2]);
    let wasted=(v.losers*1800/v.sent.max(1)).min(1200);
    (median*3+wasted).clamp(3000,8000)
}
pub(super) fn delay(i: usize) -> Duration {
    let v = COUNTS.lock().unwrap_or_else(|e| e.into_inner())[i];
    Duration::from_millis(hedge_ms(v))
}
#[test]
fn hedge_ignores_an_outlier_and_prices_lost_races() {
    let mut c=Counts::default();
    assert_eq!(hedge_ms(c),5500);
    c.sent=5;c.responses=5;
    c.recent_ms[..5].copy_from_slice(&[1300,1200,15000,1120,1110]);
    assert_eq!(hedge_ms(c),3600);
    c.losers=2;
    assert_eq!(hedge_ms(c),4320);
}
pub(super) struct Meter<'a> {
    index: usize,
    stop: &'a AtomicBool,
    start: Instant,
    recorded: bool,
    error: Option<Loss>,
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
            error: None,
        }
    }
    pub fn failed(&mut self, error:&str) {
        let hedged = self.stop.load(Ordering::Acquire)
            && RACE.with(|c| c.get().is_some_and(|won|won.load(Ordering::Acquire)));
        self.error=Some(loss(error,hedged));
    }
    pub fn record(&mut self, doc: &Value) {
        let [tokens, cached, output, reasoning] = usage(doc);
        let ms = self.start.elapsed().as_millis() as u64;
        if matches!(self.index,0|12|13) && crate::lab::MEASURE.get().is_some() {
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
        let pos=v.responses as usize%v.recent_ms.len();
        v.recent_ms[pos]=ms.min(u32::MAX as u64) as u32;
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
        if self.recorded {return;}
        let reason=self.error.unwrap_or(Loss::Malformed);
        let mut stats=COUNTS.lock().unwrap_or_else(|e| e.into_inner());
        let v=&mut stats[self.index];
        v.missing[reason as usize]+=1;
        if matches!(reason,Loss::Hedge|Loss::Canceled){v.canceled+=1;}
    }
}
pub(crate) fn report() {
    // CLI teardown only. A canceled worker checks its flag every 10 ms.
    let until=Instant::now()+Duration::from_millis(80);
    while Instant::now()<until && COUNTS.lock().unwrap_or_else(|e|e.into_inner()).iter().any(|v| v.pending()>0) {
        std::thread::sleep(Duration::from_millis(4));
    }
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
            let (provider,model)=LABELS[i];
            let [hedge_cancel,canceled_other,timeout,transport,http,malformed]=v.missing;
            println!("usage_loss slot={i} provider={provider} model={model} hedge_cancel={hedge_cancel} canceled_other={canceled_other} timeout={timeout} transport={transport} http={http} malformed={malformed} pending={} usage_available={} latency_ms={} losing_hedges={}",v.pending(),v.responses-v.unknown,v.latency,v.losers);
        }
    }
}
