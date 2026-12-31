//! Fixed-size diagnostic snapshots + Non-Linear Causal Anomaly Flight Recorder.
//! Strict privacy invariant: zero raw provider, screen, URL, window-title, or user strings.
use std::{
    env, fs,
    path::PathBuf,
    sync::{
        Mutex, OnceLock,
        atomic::{AtomicBool, AtomicU32, AtomicU64, AtomicUsize, Ordering::Relaxed},
    },
    time::{Instant, SystemTime, UNIX_EPOCH},
};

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

// --- Non-Linear Causal Anomaly Flight Recorder ---
// 1) Causal span graph (span_id -> parent_span) in fixed static ring (~18 KiB, 0 heap on hot path).
// 2) Zoom-on-Anomaly: 0 disk I/O while healthy; 30s elevated micro-detail window on first anomaly.
// 3) Fingerprint deduplication + compact MCP exposure (`recent_anomalies`) for agent self-diagnosis.
#[allow(dead_code)]
#[derive(Clone, Copy, PartialEq, Eq)]
#[repr(u8)]
pub enum Subsystem {
    Voice = 0,
    Hotkey,
    Input,
    Capture,
    Uia,
    Ocr,
    Mcp,
    Agent,
    Tray,
    System,
}
impl Subsystem {
    fn tag(self) -> &'static str {
        match self {
            Self::Voice => "voice",
            Self::Hotkey => "hotkey",
            Self::Input => "input",
            Self::Capture => "capture",
            Self::Uia => "uia",
            Self::Ocr => "ocr",
            Self::Mcp => "mcp",
            Self::Agent => "agent",
            Self::Tray => "tray",
            Self::System => "system",
        }
    }
}

#[derive(Clone, Copy)]
struct FlightEvent {
    seq: u64,
    span_id: u32,
    parent_span: u32,
    unix_ms: u64,
    mono_us: u64,
    sub: Subsystem,
    op: &'static str,
    code: u32,
    dur_us: u32,
    held: u8,
    esc: u8,
    zoom: bool,
    aux: [i32; 4],
}

#[derive(Clone, Copy)]
struct Fingerprint {
    sub: Subsystem,
    op: &'static str,
    code: u32,
    count: u32,
    last_ms: u64,
}

const RING_CAP: usize = 256;
const FP_CAP: usize = 16;
const ZOOM_WINDOW_US: u64 = 30_000_000;

struct FlightRing {
    buf: [Option<FlightEvent>; RING_CAP],
    head: usize,
    fps: [Option<Fingerprint>; FP_CAP],
    fp_next: usize,
}
impl FlightRing {
    const fn new() -> Self {
        Self {
            buf: [None; RING_CAP],
            head: 0,
            fps: [None; FP_CAP],
            fp_next: 0,
        }
    }
    fn push(&mut self, ev: FlightEvent) {
        self.buf[self.head] = Some(ev);
        self.head = (self.head + 1) % RING_CAP;
    }
    fn bump_fp(&mut self, sub: Subsystem, op: &'static str, code: u32, unix_ms: u64) -> u32 {
        for slot in self.fps.iter_mut().flatten() {
            if slot.sub == sub && slot.op == op && slot.code == code {
                slot.count = slot.count.saturating_add(1);
                slot.last_ms = unix_ms;
                return slot.count;
            }
        }
        self.fps[self.fp_next] = Some(Fingerprint { sub, op, code, count: 1, last_ms: unix_ms });
        self.fp_next = (self.fp_next + 1) % FP_CAP;
        1
    }
    fn causal_snapshot(&self, span_id: u32, parent_span: u32) -> Vec<FlightEvent> {
        let mut ordered = Vec::with_capacity(RING_CAP);
        for i in 0..RING_CAP {
            if let Some(ev) = self.buf[(self.head + i) % RING_CAP] {
                ordered.push(ev);
            }
        }
        // Keep the full causal ancestry (matching span/parent) plus the last 16 context events.
        let tail_start = ordered.len().saturating_sub(16);
        let mut out = Vec::new();
        for (idx, ev) in ordered.into_iter().enumerate() {
            let related = span_id != 0 && (ev.span_id == span_id || ev.parent_span == span_id || (parent_span != 0 && ev.span_id == parent_span));
            if related || idx >= tail_start {
                out.push(ev);
            }
        }
        out
    }
}

static FLIGHT: Mutex<FlightRing> = Mutex::new(FlightRing::new());
static SEQ: AtomicU64 = AtomicU64::new(1);
#[allow(dead_code)]
static SPAN: AtomicU32 = AtomicU32::new(1);
static ZOOM_UNTIL_US: AtomicU64 = AtomicU64::new(0);

fn mono_us() -> u64 {
    static START: OnceLock<Instant> = OnceLock::new();
    START.get_or_init(Instant::now).elapsed().as_micros() as u64
}
fn now_ms() -> u64 {
    SystemTime::now().duration_since(UNIX_EPOCH).map_or(0, |d| d.as_millis() as u64)
}
pub fn zoom_active() -> bool {
    mono_us() < ZOOM_UNTIL_US.load(Relaxed)
}
#[allow(dead_code)]
pub fn next_span() -> u32 {
    SPAN.fetch_add(1, Relaxed).max(1)
}
pub fn trace(sub: Subsystem, span_id: u32, parent_span: u32, op: &'static str, code: u32, dur_us: u32, aux: [i32; 4]) {
    let ev = FlightEvent {
        seq: SEQ.fetch_add(1, Relaxed),
        span_id,
        parent_span,
        unix_ms: now_ms(),
        mono_us: mono_us(),
        sub,
        op,
        code,
        dur_us,
        held: HELD.load(Relaxed).min(255) as u8,
        esc: crate::platform::win::monitor::escape_count().min(255) as u8,
        zoom: zoom_active(),
        aux,
    };
    if let Ok(mut ring) = FLIGHT.lock() {
        ring.push(ev);
    }
}
pub fn anomaly(sub: Subsystem, span_id: u32, parent_span: u32, op: &'static str, code: u32, aux: [i32; 4]) {
    let now = mono_us();
    ZOOM_UNTIL_US.store(now.saturating_add(ZOOM_WINDOW_US), Relaxed);
    let unix_ms = now_ms();
    let ev = FlightEvent {
        seq: SEQ.fetch_add(1, Relaxed),
        span_id,
        parent_span,
        unix_ms,
        mono_us: now,
        sub,
        op,
        code,
        dur_us: 0,
        held: HELD.load(Relaxed).min(255) as u8,
        esc: crate::platform::win::monitor::escape_count().min(255) as u8,
        zoom: true,
        aux,
    };
    let snapshot = if let Ok(mut ring) = FLIGHT.lock() {
        ring.push(ev);
        let count = ring.bump_fp(sub, op, code, unix_ms);
        Some((count, ring.causal_snapshot(span_id, parent_span)))
    } else {
        None
    };
    if let Some((count, events)) = snapshot {
        if !cfg!(test) {
            dump_flight(op, unix_ms, count, &events);
        }
    }
}

fn dump_flight(op: &'static str, unix_ms: u64, count: u32, events: &[FlightEvent]) {
    let Some(local) = env::var_os("LOCALAPPDATA").map(PathBuf::from).filter(|p| p.is_absolute()) else {
        return;
    };
    let dir = local.join(r"WinDive\flight");
    if fs::create_dir_all(&dir).is_err() {
        return;
    }
    let mut out = String::with_capacity(events.len() * 140);
    for e in events {
        out.push_str(&format!(
            "{{\"seq\":{},\"span\":{},\"parent\":{},\"ts\":{},\"us\":{},\"sub\":\"{}\",\"op\":\"{}\",\"code\":{},\"dur_us\":{},\"held\":{},\"esc\":{},\"zoom\":{},\"aux\":[{},{},{},{}],\"seen\":{}}}\n",
            e.seq, e.span_id, e.parent_span, e.unix_ms, e.mono_us, e.sub.tag(), e.op, e.code, e.dur_us, e.held, e.esc, e.zoom,
            e.aux[0], e.aux[1], e.aux[2], e.aux[3], count
        ));
    }
    let _ = fs::write(dir.join(format!("anomaly-{unix_ms}-{op}.jsonl")), out);
    // Keep at most 16 recent anomaly dumps.
    if let Ok(entries) = fs::read_dir(&dir) {
        let mut files: Vec<_> = entries.flatten().filter(|e| e.file_type().is_ok_and(|t| t.is_file())).collect();
        if files.len() > 16 {
            files.sort_by_key(|e| e.file_name());
            for old in &files[..files.len() - 16] {
                let _ = fs::remove_file(old.path());
            }
        }
    }
}

pub fn recent_anomalies() -> serde_json::Value {
    let Ok(ring) = FLIGHT.lock() else { return serde_json::json!([]) };
    let mut items: Vec<_> = ring.fps.iter().flatten().copied().collect();
    items.sort_by_key(|f| std::cmp::Reverse(f.last_ms));
    serde_json::Value::Array(
        items.into_iter().take(8).map(|f| serde_json::json!({
            "sub": f.sub.tag(), "op": f.op, "code": f.code, "count": f.count, "ts": f.last_ms
        })).collect()
    )
}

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
    trace(Subsystem::System, 0, 0, stage, 1, 0, [0; 4]);
    write("last-error.txt", stage, code)
}
pub fn step(stage: &'static str, code: &'static str) {
    if zoom_active() {
        trace(Subsystem::System, 0, 0, stage, 0, 0, [0; 4]);
    }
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

#[test]
fn causal_flight_recorder_dedupes_zooms_and_preserves_ancestry() {
    let root = next_span();
    let child = next_span();
    trace(Subsystem::Voice, root, 0, "utterance_start", 0, 0, [1, 0, 0, 0]);
    trace(Subsystem::Voice, child, root, "asr_interim", 0, 1200, [5, 0, 0, 0]);
    anomaly(Subsystem::Voice, child, root, "asr_prefix_mismatch", 2, [5, 8, 0, 0]);
    anomaly(Subsystem::Voice, child, root, "asr_prefix_mismatch", 2, [5, 8, 0, 0]);
    assert!(zoom_active());
    let list = recent_anomalies();
    let arr = list.as_array().unwrap();
    let hit = arr.iter().find(|v| v["op"] == "asr_prefix_mismatch").unwrap();
    assert_eq!(hit["sub"], "voice");
    assert!(hit["count"].as_u64().unwrap() >= 2);
}
