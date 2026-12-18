//! Coordination for the single live, wake-word-gated Type session.
//! Never inspect Type's transcript, clipboard, history or audio files.
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum Action {
    Direct,
    Preserve,
    Cancel(Instant),
}

#[derive(Default)]
struct Take {
    active: Option<bool>,
    checked: Option<Instant>,
    sampled: Option<Instant>,
    started: Option<Instant>,
    idle: Option<Instant>,
    spoken: bool,
}

impl Take {
    fn observe(&mut self, active: bool, reliable: bool, now: Instant) {
        self.sampled = Some(now);
        if !reliable || active {
            self.idle = None;
        } else if self.idle.is_none() || !self.fresh(now) {
            self.idle = Some(now);
        }
        if !reliable {
            self.checked = None;
            self.spoken = true;
            return;
        }
        if self.active != Some(active) {
            // A recording already underway when Live started may contain other dictation.
            self.spoken = self.active != Some(false) || self.checked.is_none();
            self.started = active.then_some(now);
            self.active = Some(active);
        }
        self.checked = Some(now);
    }

    fn fresh(&self, now: Instant) -> bool {
        self.checked
            .is_some_and(|at| now.saturating_duration_since(at) < Duration::from_millis(350))
    }

    fn insert_lease(&self, now: Instant) -> Result<Option<Instant>, ()> {
        // Ordinary text commands also run without a microphone watcher. A live
        // watcher must have a recent, complete, idle inventory to allow input.
        if !self
            .sampled
            .is_some_and(|at| now.saturating_duration_since(at) < Duration::from_millis(350))
        {
            return Ok(None);
        }
        self.idle.map(Some).ok_or(())
    }

    fn action(&mut self, end: Instant, now: Instant) -> Action {
        if !self.fresh(now) {
            return Action::Preserve;
        }
        if self.active == Some(false) {
            return Action::Direct;
        }
        let first = !std::mem::replace(&mut self.spoken, true);
        if first
            && let Some(start) = self.started
            && start < end
            && now.saturating_duration_since(start) < Duration::from_secs(12)
            && now.saturating_duration_since(end) < Duration::from_millis(950)
        {
            return Action::Cancel(start);
        }
        Action::Preserve
    }
}

// Only one microphone worker exists. Its watcher publishes metadata, never PCM.
static TAKE: Mutex<Take> = Mutex::new(Take {
    active: None,
    checked: None,
    sampled: None,
    started: None,
    idle: None,
    spoken: false,
});

pub(crate) fn reset() {
    if let Ok(mut take) = TAKE.lock() {
        *take = Take::default();
    }
}

pub(crate) fn observe(active: bool, reliable: bool) {
    if let Ok(mut take) = TAKE.lock() {
        take.observe(active, reliable, Instant::now());
    }
}

// A fresh observation alone does not prove that Type remained idle for the
// whole utterance. A recording or an inventory gap changes this token.
pub(crate) fn idle_since() -> Option<Instant> {
    TAKE.lock()
        .ok()
        .filter(|t| t.fresh(Instant::now()))
        .and_then(|t| t.idle)
}

pub(crate) fn insert_lease() -> Result<Option<Instant>, ()> {
    TAKE.lock().map_err(|_| ())?.insert_lease(Instant::now())
}

pub(crate) fn watching() -> bool {
    TAKE.lock().is_ok_and(|take| take.active == Some(true))
}

pub(crate) fn protect() {
    if let Ok(mut take) = TAKE.lock() {
        take.spoken = true;
    }
}

pub(crate) fn action(end: Instant) -> Action {
    TAKE.lock()
        .map_or(Action::Preserve, |mut t| t.action(end, Instant::now()))
}

pub(crate) fn same_recording(start: Instant) -> bool {
    TAKE.lock()
        .is_ok_and(|t| t.fresh(Instant::now()) && t.started == Some(start))
}

pub(crate) fn checked_after(start: Instant, request: Instant) -> bool {
    TAKE.lock()
        .is_ok_and(|t| t.started == Some(start) && t.checked.is_some_and(|at| at > request))
}

pub(crate) fn released(start: Instant) -> bool {
    TAKE.lock()
        .is_ok_and(|t| t.active == Some(false) && t.checked.is_some_and(|at| at > start))
}
