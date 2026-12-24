//! Fixed-size diagnostic snapshots. No raw provider, screen or user strings.
use std::{
    env, fs,
    path::PathBuf,
    time::{SystemTime, UNIX_EPOCH},
};

use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering::Relaxed};

static STEER: AtomicBool = AtomicBool::new(false);
static HELD: AtomicUsize = AtomicUsize::new(usize::MAX);

// The last witnessed effect survives a later planner failure. Fixed tags only.
static EFFECT: AtomicUsize = AtomicUsize::new(0);
#[repr(usize)]
pub enum Effect { WindowPending = 1, WindowVerified, TextSent, TextVerified, TextMismatch, TextUnknown, SelectionVerified }
pub fn effect(value: Effect) { EFFECT.store(value as usize, Relaxed); }
// One bounded counter snapshot. No screen data or model-provided strings.
static PROGRESS: AtomicUsize = AtomicUsize::new(0);
const CAUSES: &[&str] = &["none", "no_delta", "invalid_plan", "duplicate_blocked", "click_no_effect",
    "pending_focus", "navigation_required", "page_focus", "unavailable", "missing_edit"];
pub fn progress(turn: usize, inputs: usize, cause: Option<&str>) {
    let index = CAUSES.iter().position(|s| Some(*s) == cause).unwrap_or(0);
    PROGRESS.store(turn.min(255) << 16 | inputs.min(255) << 8 | index, Relaxed);
}
pub fn reset() { crate::platform::win::monitor::reset_escape_count(); PROGRESS.store(0, Relaxed); STEER.store(false, Relaxed); HELD.store(usize::MAX, Relaxed); EFFECT.store(0, Relaxed); }
pub fn accepted() { STEER.store(true, Relaxed); }
pub fn released(count: usize) { HELD.store(count, Relaxed); }

fn line(stage: &'static str, code: &str) -> Option<String> {
    let safe =
        |s: &str| !s.is_empty() && s.len() <= 48 && s.bytes().all(|c| c.is_ascii_alphanumeric() || b"_-".contains(&c));
    if !safe(stage) || !safe(code) {
        return None;
    }
    let ms = SystemTime::now().duration_since(UNIX_EPOCH).ok()?.as_millis();
    let held = match HELD.load(Relaxed) {
        usize::MAX => "unknown".to_string(),
        n => n.to_string(),
    };
    let effect = ["none","window_pending","window_verified","text_sent","text_verified","text_mismatch","text_unknown","selection_verified"]
        [EFFECT.load(Relaxed)];
    let progress = PROGRESS.load(Relaxed);
    Some(format!(
        "unix_ms={ms} build={} stage={stage} code={code} steer_accepted={} held={held} effect={effect} turn={} history={} hint={} esc={}\n",
        crate::VERSION, STEER.load(Relaxed), progress >> 16, progress >> 8 & 255, CAUSES[progress & 255],
        crate::platform::win::monitor::escape_count()
    ))
}
fn write(file: &str, stage: &'static str, code: &str) {
    let Some(text) = line(stage, code) else { return };
    let Some(local) = env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
    else {
        return;
    };
    let dir = local.join("WinDive");
    if fs::create_dir_all(&dir).is_ok() {
        let _ = fs::write(dir.join(file), text);
    }
}
pub fn record(stage: &'static str, code: &'static str) {
    write("last-error.txt", stage, code)
}
pub fn step(stage: &'static str, code: &'static str) {
    write("last-step.txt", stage, code)
}
// Store only the normalized terminal tag. GUI transitions overwrite last-step.
pub fn live(stage: &'static str, tag: &str) {
    write("last-live.txt", stage, tag)
}
#[test]
fn metadata_only() {
    assert!(line("task", "HTTP_429").unwrap().contains("stage=task code=HTTP_429"));
    for invalid in ["https://host/?q=42", "two words", "a\nb", "текст"] {
        assert!(line("task", invalid).is_none());
    }
}
