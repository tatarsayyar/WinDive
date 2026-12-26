//! Multi-key & per-(origin, key, model) quota pool for Google AI Studio (4+ accounts)
//! and OpenAI reserves. Raw keys are never logged or stored outside DPAPI profiles;
//! cooldown maps store only 64-bit FNV-1a key hashes.
use std::{
    collections::HashMap,
    sync::{LazyLock, Mutex},
    time::{Duration, Instant, SystemTime, UNIX_EPOCH},
};

const MINUTE_COOLDOWN: Duration = Duration::from_secs(65);
const KEY_DENIED_COOLDOWN: Duration = Duration::from_secs(5 * 60);

/// Split a DPAPI key string containing 1..N keys separated by commas, semicolons,
/// whitespace or newlines. Preserves order and deduplicates.
pub(crate) fn split_keys(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for part in raw.split(|c: char| matches!(c, ',' | ';' | '\r' | '\n' | '\t' | ' ')) {
        let k = part.trim();
        if !k.is_empty() && k.bytes().all(|b| b.is_ascii_graphic()) && !out.iter().any(|x| x == k) {
            out.push(k.to_owned());
        }
    }
    out
}

/// Canonical storage format for 1..N keys inside existing ASCII-graphic DPAPI slots.
#[cfg(test)]
pub(crate) fn join_keys(keys: &[String]) -> String {
    let mut unique = Vec::new();
    for raw in keys {
        for k in split_keys(raw) {
            if !unique.iter().any(|x| x == &k) {
                unique.push(k);
            }
        }
    }
    unique.join(",")
}

/// First valid key from a single- or multi-key slot.
pub(crate) fn primary_key(raw: &str) -> String {
    split_keys(raw).into_iter().next().unwrap_or_default()
}

/// Non-reversible 64-bit FNV-1a identifier for cooldown map indexing (never leaks secrets).
pub(crate) fn key_id(key: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for &b in key.as_bytes() {
        h ^= u64::from(b);
        h = h.wrapping_mul(0x0100_0000_01b3);
    }
    h
}

/// Seconds until the next 00:02 Pacific Time (Google AI Studio daily quota reset).
/// Uses UTC-8 (PST) as a conservative upper bound so cooldown never expires early.
pub(crate) fn seconds_until_pt_midnight(now_unix: u64) -> u64 {
    const DAY: u64 = 86_400;
    const PST_OFFSET: u64 = 8 * 3600;
    let pt_now = now_unix.saturating_sub(PST_OFFSET);
    let rem = DAY - (pt_now % DAY);
    (rem + 120).clamp(120, DAY + 120)
}

fn now_unix() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .unwrap_or_default()
        .as_secs()
}

#[derive(Clone, Hash, PartialEq, Eq)]
struct SlotKey {
    origin: String,
    key_hash: u64,
    model: String,
}

static COOLDOWNS: LazyLock<Mutex<HashMap<SlotKey, Instant>>> = LazyLock::new(Mutex::default);

pub(crate) fn is_quota_error(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    m.contains("429")
        || m.contains("resource_exhausted")
        || m.contains("exceeded your current quota")
        || m.contains("rate_limit")
        || m.contains("insufficient_quota")
}

pub(crate) fn is_daily_quota(msg: &str) -> bool {
    let m = msg.to_ascii_lowercase();
    m.contains("per day")
        || m.contains("daily")
        || m.contains("rpd")
        || m.contains("requestsperday")
        || m.contains("quota_zero")
        || m.contains("insufficient_quota")
}

pub(crate) fn available(origin: &str, key: &str, model: &str) -> bool {
    let kh = key_id(key);
    let now = Instant::now();
    let mut map = COOLDOWNS.lock().unwrap_or_else(|e| e.into_inner());
    map.retain(|_, until| *until > now);
    let key_wide = SlotKey { origin: origin.to_owned(), key_hash: kh, model: String::new() };
    if map.get(&key_wide).is_some_and(|u| *u > now) {
        return false;
    }
    let exact = SlotKey { origin: origin.to_owned(), key_hash: kh, model: model.to_owned() };
    !map.get(&exact).is_some_and(|u| *u > now)
}

pub(crate) fn record(origin: &str, key: &str, model: &str, error: Option<&str>) {
    let kh = key_id(key);
    let mut map = COOLDOWNS.lock().unwrap_or_else(|e| e.into_inner());
    let key_wide = SlotKey { origin: origin.to_owned(), key_hash: kh, model: String::new() };
    let exact = SlotKey { origin: origin.to_owned(), key_hash: kh, model: model.to_owned() };
    let Some(err) = error else {
        map.remove(&key_wide);
        map.remove(&exact);
        return;
    };
    let lower = err.to_ascii_lowercase();
    let now = Instant::now();
    if lower.contains("401") || lower.contains("403") || lower.contains("unauthenticated") || lower.contains("invalid_api_key") {
        map.insert(key_wide, now + KEY_DENIED_COOLDOWN);
    } else if is_quota_error(err) {
        let dur = if is_daily_quota(err) {
            Duration::from_secs(seconds_until_pt_midnight(now_unix()))
        } else {
            MINUTE_COOLDOWN
        };
        map.insert(exact, now + dur);
    }
}

#[test]
fn multi_key_pool_isolates_accounts_and_parses_delimiters() {
    let parsed = split_keys("AIza-one,\n AIza-two ; AIza-three AIza-two");
    assert_eq!(parsed, vec!["AIza-one", "AIza-two", "AIza-three"]);
    assert_eq!(join_keys(&parsed), "AIza-one,AIza-two,AIza-three");
    assert_eq!(primary_key("AIza-one,AIza-two"), "AIza-one");

    let origin = "https://pool-test.invalid";
    record(origin, "key-A", "gemini-4-live", Some("HTTP 429 RESOURCE_EXHAUSTED"));
    assert!(!available(origin, "key-A", "gemini-4-live"));
    // Account B and another model on Account A MUST remain available!
    assert!(available(origin, "key-B", "gemini-4-live"));
    assert!(available(origin, "key-A", "gemini-3.8-live"));
    // Auth failure on key-A blocks only key-A, never key-B.
    record(origin, "key-A", "gemini-3.8-live", Some("HTTP 403 forbidden"));
    assert!(!available(origin, "key-A", "gemini-3.8-live"));
    assert!(available(origin, "key-B", "gemini-3.8-live"));
    record(origin, "key-A", "gemini-4-live", None);
    assert!(available(origin, "key-A", "gemini-4-live"));
    let secs = seconds_until_pt_midnight(1_700_000_000);
    assert!((120..=86_520).contains(&secs));
}
