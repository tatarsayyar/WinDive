//! A bounded wheel gesture. A single observed viewport authorizes motion,
//! never a follow-up click. UIA reads come from the existing background watcher.
use super::*;
use crate::platform::win::monitor;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::{
    CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimer,
    TIMER_ALL_ACCESS, WaitForSingleObject,
};

const MIN_GAP: Duration = Duration::from_millis(25);
const SMOOTH_PERIOD: Duration = Duration::from_millis(30);
const TAKEOVER_POLL: Duration = Duration::from_millis(3);

// Keep sub-tick waits local to this gesture. Changing the system timer
// resolution would affect other applications and the RDP session.
pub(in crate::drive) struct WheelTimer {
    handle: Option<HANDLE>,
    period: Duration,
    deadline: Instant,
}
impl WheelTimer {
    pub(in crate::drive) fn new(smooth: bool) -> Self {
        let handle = unsafe {
            CreateWaitableTimerExW(
                None,
                windows::core::PCWSTR::null(),
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
        }
        .ok();
        Self {
            handle,
            period: if smooth { SMOOTH_PERIOD } else { MIN_GAP },
            deadline: Instant::now(),
        }
    }

    pub(in crate::drive) fn wait_next(&self, mut check: impl FnMut() -> ResultOf<()>) -> ResultOf<()> {
        loop {
            check()?;
            let left = self.deadline.saturating_duration_since(Instant::now());
            if left.is_zero() {
                return Ok(());
            }
            self.wait_slice(left);
        }
    }

    pub(in crate::drive) fn dispatched(&mut self, at: Instant) {
        let next = self.deadline + self.period;
        // Absorb small wake-up delays, but discard the old phase if it would
        // require a burst. Anchor the floor to the completed send, not its start.
        self.deadline = if next >= at + MIN_GAP { next } else { at + self.period };
    }

    #[cfg(all(test, feature = "desktop-lab"))]
    pub(in crate::drive) fn period(&self) -> Duration {
        self.period
    }

    #[cfg(all(test, feature = "desktop-lab"))]
    pub(in crate::drive) fn high_res(&self) -> bool {
        self.handle.is_some()
    }

    pub(in crate::drive) fn wait_slice(&self, interval: Duration) {
        let interval = interval.min(TAKEOVER_POLL);
        if let Some(timer) = self.handle {
            let relative = -(interval.as_nanos().div_ceil(100) as i64);
            if unsafe { SetWaitableTimer(timer, &relative, 0, None, None, false) }.is_ok()
                && unsafe { WaitForSingleObject(timer, 10) } == WAIT_OBJECT_0
            {
                return;
            }
        }
        thread::sleep(interval);
    }
}
impl Drop for WheelTimer {
    fn drop(&mut self) {
        if let Some(timer) = self.handle.take() {
            let _ = unsafe { CloseHandle(timer) };
        }
    }
}

#[test]
fn wheel_cadence_keeps_phase_without_catching_up_after_a_stall() {
    let mut clock = WheelTimer::new(true);
    let start = clock.deadline;
    clock.dispatched(start + Duration::from_millis(5));
    assert_eq!(clock.deadline, start + Duration::from_millis(30));
    let late = start + Duration::from_millis(100);
    clock.dispatched(late);
    assert_eq!(clock.deadline, late + Duration::from_millis(30));

    let mut clock = WheelTimer::new(false);
    let at = clock.deadline + Duration::from_millis(5);
    clock.dispatched(at);
    assert_eq!(clock.deadline, at + Duration::from_millis(25));
    assert_eq!(clock.wait_next(|| Err("cancelled".into())), Err("cancelled".into()));
}

fn visible(nodes: &[LiveControl], needle: &str, [x, y, w, h]: [f64; 4]) -> bool {
    nodes.iter().any(|node| {
        let [l, t, r, b] = node.rect;
        // Exclude the omnibox/tab strip and page-sized document root.
        r > l
            && b > t
            && (b.abs_diff(t) as f64) < h * 0.8
            && f64::from(l) < x + w
            && f64::from(r) > x
            && f64::from(t) >= y + h * 0.1
            && f64::from(t) < y + h * 0.97
            && node.name.to_lowercase().contains(needle)
    })
}

// Sample a tiny monochrome-like fingerprint of the scrolling area. Missing
// pixels never count as evidence of a boundary. Nothing is logged or retained.
fn viewport([x, y, w, h]: [f64; 4]) -> Option<u64> {
    const N: i32 = 24;
    // SAFETY: both GDI objects are local. Restore the prior selection before
    // deletion, including when capture fails. No screen-sized allocation.
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return None;
        }
        let dc = CreateCompatibleDC(Some(screen));
        let bmp = CreateCompatibleBitmap(screen, N, N);
        let mut result = None;
        if !dc.is_invalid() && !bmp.is_invalid() {
            SetStretchBltMode(dc, COLORONCOLOR);
            let old = SelectObject(dc, bmp.into());
            if !old.is_invalid()
                && StretchBlt(
                    dc,
                    0,
                    0,
                    N,
                    N,
                    Some(screen),
                    (x + w * 0.1) as i32,
                    (y + h * 0.23) as i32,
                    (w * 0.8) as i32,
                    (h * 0.67) as i32,
                    SRCCOPY,
                )
                .as_bool()
            {
                let mut signature = 0u64;
                let mut contrast = false;
                let first = GetPixel(dc, 0, 0).0;
                for i in 0..N * N {
                    let color = GetPixel(dc, i % N, i / N).0;
                    contrast |= color != first;
                    signature = signature.wrapping_mul(16777619) ^ u64::from(color);
                }
                result = contrast.then_some(signature);
            }
            if !old.is_invalid() {
                SelectObject(dc, old);
            }
        }
        if !bmp.is_invalid() {
            let _ = DeleteObject(bmp.into());
        }
        if !dc.is_invalid() {
            let _ = DeleteDC(dc);
        }
        ReleaseDC(None, screen);
        result
    }
}

#[derive(Default)]
struct Boundary {
    last: Option<u64>,
    repeats: usize,
}
impl Boundary {
    fn stable(&mut self, fingerprint: Option<u64>) -> bool {
        self.repeats = if fingerprint.is_some() && fingerprint == self.last {
            self.repeats + 1
        } else {
            0
        };
        self.last = fingerprint;
        self.repeats >= 2
    }
}

pub(super) fn count(step: &Value) -> ResultOf<i64> {
    let smooth = step["smooth"] == true;
    step["value"]
            .as_str()
            .and_then(|v| v.parse::<i64>().ok())
            .filter(|v| v.unsigned_abs() <= (if smooth { 120 } else { 30 }) && *v != 0)
            .ok_or_else(|| brain::INVALID_ACTION.to_string())
}

#[test]
fn gestures_use_their_own_budget_not_the_one_shot_event_limit() {
    for n in [-120,-45,45,120] {
        let mut step=json!({"action":"scroll","value":n.to_string(),"smooth":true});
        assert_eq!(count(&step).unwrap(),n);
        step["smooth"]=json!(false);
        assert!(count(&step).is_err());
    }
}

impl Drive {
    pub(super) fn scroll_gesture(&mut self, step: &Value, ax: &Targets, guard: &scene::Guard) -> ResultOf<()> {
        let smooth = step["smooth"] == true;
        let lines = count(step)?;
        let until = step["until"].as_str().map(str::to_lowercase);
        let started = Instant::now();
        let mut edge = Boundary::default();
        let mut sent = 0;
        let _motion = monitor::watch_motion();
        let mut clock = WheelTimer::new(smooth);
        while sent < lines.unsigned_abs() {
            // Do not queue events in Windows. On takeover no wheel event is
            // outstanding. Poll the cheap physical latch, not UIA, in pauses.
            clock.wait_next(|| {
                if guard.physical != monitor::user_input_count()
                    || guard.stop.load(SeqCst)
                    || guard.generation.load(SeqCst) != guard.epoch
                    || guard.window != scene::window()
                {
                    if self.trace
                        && let Some(us) = monitor::takeover_delay_us()
                    {
                        println!("wheel_cancel_us={us} wheel_frames={sent}");
                    }
                    return Err("Прокрутка прервана".into());
                }
                Ok(())
            })?;
            if let Some(target) = until.as_ref() {
                if sent == 0 && visible(&ax.nodes, target, ax.bounds) {
                    break;
                }
                if sent % 3 == 0
                    && self
                        .nav
                        .observer()
                        .cached()
                        .is_some_and(|frame| frame.window == guard.window && visible(&frame.nodes, target, ax.bounds))
                {
                    break;
                }
            }
            if sent % 7 == 0 && lines.unsigned_abs() >= 15 && edge.stable(viewport(ax.bounds)) {
                break;
            }
            self.check(true)?;
            if !guard.valid() {
                return Err(STALE.into());
            }
            self.input.wheel_frame(guard.window, guard.physical, lines.signum())?;
            sent += 1;
            clock.dispatched(Instant::now());
        }
        if self.trace {
            println!(
                "wheel_frames={sent} wheel_ms={} conditional={}",
                started.elapsed().as_millis(),
                until.is_some()
            );
        }
        Ok(())
    }
}

#[test]
fn viewport_and_text_boundaries_require_evidence() {
    let mut boundary = Boundary::default();
    for sig in [None, None, None, Some(1), Some(1), Some(2), Some(2)] {
        assert!(!boundary.stable(sig));
    }
    assert!(boundary.stable(Some(2)));
    let mut node = LiveControl {
        name: "Details".into(),
        rect: [-500, 100, -460, 120],
        ..Default::default()
    };
    let viewport = [-640., 0., 640., 480.];
    assert!(visible(std::slice::from_ref(&node), "details", viewport));
    node.rect = [-500, 500, -460, 540];
    assert!(!visible(&[node], "details", viewport));
}
