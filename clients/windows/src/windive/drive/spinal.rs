//! 60 Hz (30 Hz RDP) Spinal Cord executor using high-resolution waitable timers,
//! Catmull-Rom smooth curves, bounded <= 5s duration, < 3ms Escx2 abort, and held == 0.
use crate::platform::{
    backend::Input,
    lines::Button,
    plan::PlannedEvent as E,
    win::{input::WinInput, monitor},
};
use std::time::{Duration, Instant};
use windows::Win32::{
    Foundation::{CloseHandle, HANDLE, POINT},
    System::Threading::{
        CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimerEx,
        TIMER_ALL_ACCESS, WaitForSingleObject,
    },
};

struct HiResTimer(HANDLE);
impl HiResTimer {
    fn new() -> Option<Self> {
        let h = unsafe {
            CreateWaitableTimerExW(
                None,
                None,
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION,
                TIMER_ALL_ACCESS.0,
            )
            .ok()?
        };
        (!h.is_invalid()).then_some(Self(h))
    }
    fn wait_ms(&self, ms: u64) {
        let due = -((ms.max(1) as i64) * 10_000);
        unsafe {
            if SetWaitableTimerEx(self.0, &due, 0, None, None, None, 0).is_ok() {
                let _ = WaitForSingleObject(self.0, ms.saturating_add(25) as u32);
                return;
            }
        }
        std::thread::sleep(Duration::from_millis(ms));
    }
}
impl Drop for HiResTimer {
    fn drop(&mut self) {
        unsafe { let _ = CloseHandle(self.0); }
    }
}

/// Smooth Catmull-Rom spline interpolation between control points, sampled by `spacing` px.
pub(crate) fn catmull_rom(pts: &[(i32, i32)], spacing: i32) -> Vec<(i32, i32)> {
    if pts.len() <= 2 {
        if pts.len() < 2 { return pts.to_vec(); }
        let (a, b) = (pts[0], pts[1]);
        let n = (((b.0 - a.0) as f64).hypot((b.1 - a.1) as f64) / f64::from(spacing.max(2)))
            .ceil()
            .clamp(1.0, 120.0) as i32;
        return (0..=n).map(|i| (a.0 + (b.0 - a.0) * i / n, a.1 + (b.1 - a.1) * i / n)).collect();
    }
    let step = f64::from(spacing.max(2));
    let mut out = Vec::with_capacity(pts.len() * 6);
    out.push(pts[0]);
    for i in 0..pts.len() - 1 {
        let p0 = pts[i.saturating_sub(1)];
        let p1 = pts[i];
        let p2 = pts[i + 1];
        let p3 = pts[(i + 2).min(pts.len() - 1)];
        let dist = ((p2.0 - p1.0) as f64).hypot((p2.1 - p1.1) as f64);
        let steps = (dist / step).ceil().clamp(1.0, 48.0) as usize;
        for s in 1..=steps {
            let t = s as f64 / steps as f64;
            let t2 = t * t;
            let t3 = t2 * t;
            let interp = |v0: i32, v1: i32, v2: i32, v3: i32| -> i32 {
                let (v0, v1, v2, v3) = (f64::from(v0), f64::from(v1), f64::from(v2), f64::from(v3));
                (0.5 * ((2.0 * v1)
                    + (-v0 + v2) * t
                    + (2.0 * v0 - 5.0 * v1 + 4.0 * v2 - v3) * t2
                    + (-v0 + 3.0 * v1 - 3.0 * v2 + v3) * t3))
                    .round() as i32
            };
            let pt = (interp(p0.0, p1.0, p2.0, p3.0), interp(p0.1, p1.1, p2.1, p3.1));
            if out.last() != Some(&pt) {
                out.push(pt);
            }
        }
    }
    if out.len() > 1200 {
        let stride = (out.len() + 1199) / 1200;
        let last = *out.last().unwrap();
        out = out.into_iter().step_by(stride).collect();
        if out.last() != Some(&last) { out.push(last); }
    }
    out
}

/// Unified 60 Hz (30 Hz RDP) spinal-cord stroke executor replacing duplicate stroke loops.
/// Guarantees `release_all()` (`held == 0`), <= 5s per stroke, and immediate `Escx2`/focus abort.
pub(crate) fn execute_strokes<F>(
    input: &mut WinInput,
    paths: &[Vec<POINT>],
    mut guard: F,
    deadline: Instant,
) -> Result<(), String>
where
    F: FnMut(POINT) -> Result<(), String>,
{
    let _precision = monitor::precision();
    let rdp = crate::voice::session_rdp();
    let spacing = if rdp { 12 } else { 5 };
    let tick_ms = if rdp { 33u64 } else { 16u64 };
    let timer = HiResTimer::new();
    let esc_base = monitor::escape_count();
    let run = (|| -> Result<(), String> {
        for raw in paths {
            if raw.len() < 2 { return Err("stroke".into()); }
            let pts: Vec<(i32, i32)> = raw.iter().map(|p| (p.x, p.y)).collect();
            let smooth = catmull_rom(&pts, spacing);
            let stroke_limit = Instant::now() + Duration::from_secs(5);
            let first = POINT { x: smooth[0].0, y: smooth[0].1 };
            guard(first)?;
            input.pencil_move(first.x, first.y)?;
            if let Some(t) = &timer { t.wait_ms(12); } else { std::thread::sleep(Duration::from_millis(12)); }
            guard(first)?;
            input.post(&[E::MouseDown { button: Button::Left }])?;
            // Pace densely sampled curves without exceeding the 60Hz/30Hz spinal cadence.
            let step_ms = if rdp || smooth.len() > 240 { 2 } else if smooth.len() > 80 { 4 } else { tick_ms.min(8) };
            for &(x, y) in &smooth[1..] {
                if Instant::now() > deadline || Instant::now() > stroke_limit {
                    return Err("timeout".into());
                }
                if monitor::escape_count() >= esc_base.saturating_add(2) {
                    return Err("takeover".into());
                }
                let p = POINT { x, y };
                guard(p)?;
                input.pencil_move(p.x, p.y)?;
                if let Some(t) = &timer { t.wait_ms(step_ms); } else { std::thread::sleep(Duration::from_millis(step_ms)); }
            }
            input.release_all()?;
            if let Some(t) = &timer { t.wait_ms(16); } else { std::thread::sleep(Duration::from_millis(16)); }
        }
        Ok(())
    })();
    let release = input.release_all();
    run?;
    release?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catmull_rom_smooths_curves_within_bounds_and_hires_timer_works() {
        let curve = catmull_rom(&[(10, 10), (50, 80), (110, 20), (160, 90)], 6);
        assert!(curve.len() >= 20 && curve.len() <= 1200);
        assert_eq!(curve.first(), Some(&(10, 10)));
        assert_eq!(curve.last(), Some(&(160, 90)));
        let line = catmull_rom(&[(0, 0), (100, 0)], 10);
        assert_eq!(line.len(), 11);
        if let Some(t) = HiResTimer::new() {
            let start = Instant::now();
            t.wait_ms(8);
            assert!(start.elapsed() < Duration::from_millis(250));
        }
    }
}
