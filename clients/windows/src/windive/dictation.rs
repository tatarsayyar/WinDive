//! Insertion lease for dictation. Bind words to the same uninterrupted
//! stretch of microphone ownership as the original edit field.
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

const FRESH: Duration = Duration::from_millis(1500);

#[derive(Default)]
struct Inventory {
    sampled: Option<Instant>,
    idle: Option<Instant>,
}

impl Inventory {
    fn fresh(&self, now: Instant) -> bool {
        self.sampled.is_some_and(|at| now.saturating_duration_since(at) < FRESH)
    }

    fn observe(&mut self, idle: bool, now: Instant) {
        if !idle {
            self.idle = None;
        } else if self.idle.is_none() || !self.fresh(now) {
            self.idle = Some(now);
        }
        self.sampled = Some(now);
    }

    fn lease(&self, now: Instant) -> Result<Option<Instant>, ()> {
        // Text-only commands do not start an audio monitor. A currently
        // monitored input must be known idle before inserting anything.
        if !self.fresh(now) {
            return Ok(None);
        }
        self.idle.map(Some).ok_or(())
    }
}

static INVENTORY: Mutex<Inventory> = Mutex::new(Inventory { sampled: None, idle: None });

pub(crate) fn reset() {
    if let Ok(mut state) = INVENTORY.lock() {
        *state = Inventory::default();
    }
}

pub(crate) fn observe(idle: bool) {
    if let Ok(mut state) = INVENTORY.lock() {
        state.observe(idle, Instant::now());
    }
}

pub(crate) fn idle_since() -> Option<Instant> {
    insert_lease().ok().flatten()
}

pub(crate) fn insert_lease() -> Result<Option<Instant>, ()> {
    INVENTORY.lock().map_err(|_| ())?.lease(Instant::now())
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
