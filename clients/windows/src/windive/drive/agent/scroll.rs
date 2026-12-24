//! A bounded wheel gesture. A single observed viewport authorizes motion,
//! never a follow-up click. UIA reads come from the existing background watcher.
use super::*;
use crate::platform::win::monitor;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Gdi::*;
use windows::Win32::System::Threading::{CreateWaitableTimerExW, SetWaitableTimer,
    WaitForSingleObject, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS};

// Keep sub-tick waits local to this gesture. Changing the system timer
// resolution would affect other applications and the RDP session.
struct WheelTimer(Option<HANDLE>);
impl WheelTimer {
    fn new() -> Self {
        Self(unsafe { CreateWaitableTimerExW(None, windows::core::PCWSTR::null(),
            CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0) }.ok())
    }
    fn wait(&self, remaining: Duration) {
        let interval = remaining.min(Duration::from_millis(3));
        if let Some(timer) = self.0 {
            let relative = -(interval.as_nanos().div_ceil(100).max(1) as i64);
            if unsafe { SetWaitableTimer(timer, &relative, 0, None, None, false) }.is_ok()
                && unsafe { WaitForSingleObject(timer, 10) } == WAIT_OBJECT_0 {
                return;
            }
        }
        thread::sleep(interval);
    }
}
impl Drop for WheelTimer {
    fn drop(&mut self) {
        if let Some(timer) = self.0.take() {
            let _ = unsafe { CloseHandle(timer) };
        }
    }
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
        let period = Duration::from_millis(if smooth { 32 } else { 25 });
        let mut deadline = started;
        let mut edge = Boundary::default();
        let mut sent = 0;
        let _motion = monitor::watch_motion();
        let clock = WheelTimer::new();
        while sent < lines.unsigned_abs() {
            // Do not queue events in Windows. On takeover no wheel event is
            // outstanding. Poll the cheap physical latch, not UIA, in pauses.
            while let Some(remaining) = deadline.checked_duration_since(Instant::now()) {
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
                clock.wait(remaining);
            }
            if let Some(target) = until.as_ref() {
                if sent == 0 && visible(&ax.nodes, target, ax.bounds) {
                    break;
                }
                if sent % 3 == 0 {
                    let watcher=self.nav.observer();
                    let frame=watcher.cached().filter(|f|f.time>=started)
                        .or_else(||(sent%9==0).then(||watcher.read(85).ok()).flatten());
                    if frame.is_some_and(|f|f.window==guard.window && f.valid() && f.time>=started
                        && visible(&f.nodes,target,ax.bounds)) {break;}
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
            // Pay for validation and capture within the frame period.
            // A delayed frame is never followed by a burst.
            deadline = (deadline + period).max(Instant::now() + Duration::from_millis(24));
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
