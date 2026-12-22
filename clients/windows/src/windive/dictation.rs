//! A dictation recipient survives only uninterrupted idle microphone samples.
use std::{sync::Mutex, time::{Duration, Instant}};

const FRESH: Duration = Duration::from_millis(350);
static INPUT: Mutex<Inventory> = Mutex::new(Inventory(None));

// No sample = unmonitored. A fresh sample with no start time = busy.
#[derive(Default)]
struct Inventory(Option<(Instant, Option<Instant>)>);

impl Inventory {
    fn lease(&self, now: Instant) -> Result<Option<Instant>, ()> {
        match self.0 {
            Some((at, start)) if now.saturating_duration_since(at) < FRESH => start.map(Some).ok_or(()),
            _ => Ok(None),
        }
    }

    fn observe(&mut self, idle: bool, now: Instant) {
        let start = idle.then(|| self.lease(now).ok().flatten().unwrap_or(now));
        self.0 = Some((now, start));
    }
}

pub(crate) fn reset() {
    if let Ok(mut input) = INPUT.lock() { input.0 = None; }
}

pub(crate) fn observe(idle: bool) {
    if let Ok(mut input) = INPUT.lock() { input.observe(idle, Instant::now()); }
}

pub(crate) fn idle_since() -> Option<Instant> {
    INPUT.lock().ok()?.lease(Instant::now()).ok().flatten()
}

#[test]
fn recording_and_stale_inventory_invalidate_the_field() {
    let mut state = Inventory::default();
    let now = Instant::now();
    let after = now + Duration::from_millis(100);
    assert_eq!(state.lease(now), Ok(None));
    state.observe(true, now);
    state.observe(true, after);
    assert_eq!(state.lease(after), Ok(Some(now)));
    state.observe(false, after);
    assert!(state.lease(after).is_err());
    state.observe(true, after);
    assert_eq!(state.lease(after), Ok(Some(after)));
    let stale = after + FRESH;
    assert_eq!(state.lease(stale), Ok(None));
    state.observe(true, stale);
    assert_eq!(state.lease(stale), Ok(Some(stale)));
}

#[test]
fn busy_and_idle_samples_have_the_same_expiry_boundary() {
    let at = Instant::now();
    for idle in [false, true] {
        let mut input = Inventory::default();
        input.observe(idle, at);
        assert_eq!(input.lease(at + FRESH - Duration::from_nanos(1)),
            if idle { Ok(Some(at)) } else { Err(()) });
        assert_eq!(input.lease(at + FRESH), Ok(None));
        input.observe(true, at + FRESH);
        assert_eq!(input.lease(at + FRESH), Ok(Some(at + FRESH)));
    }
}
