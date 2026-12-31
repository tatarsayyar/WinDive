//! 60 Hz (30 Hz RDP) Spinal Cord executor: high-resolution waitable timers, Catmull-Rom curves,
//! optional CreateSyntheticPointerDevice(PT_PEN) RAII PenGuard with SendInput fallback, and
//! 0-token 60 Hz SpinalTracker (color-centroid & 16x16 SAD + alpha-beta velocity predictor).
use crate::platform::{
    backend::Input,
    lines::Button,
    plan::PlannedEvent as E,
    win::{capture::WinCapture, input::WinInput, monitor, probe},
};
use std::{
    ffi::c_void,
    sync::atomic::{AtomicBool, Ordering::SeqCst},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{CloseHandle, HANDLE, POINT},
        System::{
            LibraryLoader::{GetModuleHandleW, GetProcAddress},
            Threading::{
                CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, CreateWaitableTimerExW, SetWaitableTimerEx,
                TIMER_ALL_ACCESS, WaitForSingleObject,
            },
        },
        UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, WindowFromPoint},
    },
    core::{s, w},
};

struct HiResTimer(HANDLE);
impl HiResTimer {
    fn new() -> Option<Self> {
        let h = unsafe { CreateWaitableTimerExW(None, None, CREATE_WAITABLE_TIMER_HIGH_RESOLUTION, TIMER_ALL_ACCESS.0).ok()? };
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
    fn drop(&mut self) { unsafe { let _ = CloseHandle(self.0); } }
}

// --- Optional CreateSyntheticPointerDevice(PT_PEN) RAII PenGuard ---
const PT_PEN: u32 = 3;
const POINTER_FEEDBACK_DEFAULT: u32 = 1;
const PEN_MASK_PRESSURE: u32 = 0x0000_0001;
const PF_INRANGE: u32 = 0x0000_0002;
const PF_INCONTACT: u32 = 0x0000_0004;
const PF_PRIMARY: u32 = 0x0000_2000;
const PF_DOWN: u32 = 0x0001_0000;
const PF_UPDATE: u32 = 0x0002_0000;
const PF_UP: u32 = 0x0004_0000;

#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PointerInfo {
    pointer_type: u32,
    pointer_id: u32,
    frame_id: u32,
    pointer_flags: u32,
    source_device: isize,
    hwnd_target: isize,
    pt_pixel: POINT,
    pt_himetric: POINT,
    pt_pixel_raw: POINT,
    pt_himetric_raw: POINT,
    dw_time: u32,
    history_count: u32,
    input_data: i32,
    dw_key_states: u32,
    performance_count: u64,
    button_change_type: i32,
}
#[repr(C)]
#[derive(Clone, Copy, Default)]
struct PointerPenInfo {
    info: PointerInfo,
    pen_flags: u32,
    pen_mask: u32,
    pressure: u32,
    rotation: u32,
    tilt_x: i32,
    tilt_y: i32,
}
#[repr(C)]
#[derive(Clone, Copy)]
struct PointerTypeInfo {
    kind: u32,
    pen: PointerPenInfo,
    _union_pad: [u8; 16],
}
const _: () = assert!(size_of::<PointerInfo>() == 96 && size_of::<PointerPenInfo>() == 120 && size_of::<PointerTypeInfo>() == 144);

type CreateFn = unsafe extern "system" fn(u32, u32, u32) -> *mut c_void;
type InjectFn = unsafe extern "system" fn(*mut c_void, *const PointerTypeInfo, u32) -> i32;
type DestroyFn = unsafe extern "system" fn(*mut c_void);

pub(crate) struct PenGuard {
    dev: *mut c_void,
    inject: InjectFn,
    destroy: DestroyFn,
    down: Option<POINT>,
}
impl PenGuard {
    pub(crate) fn new() -> Option<Self> {
        unsafe {
            let u32mod = GetModuleHandleW(w!("user32.dll")).ok()?;
            let create: CreateFn = std::mem::transmute(GetProcAddress(u32mod, s!("CreateSyntheticPointerDevice"))?);
            let inject: InjectFn = std::mem::transmute(GetProcAddress(u32mod, s!("InjectSyntheticPointerInput"))?);
            let destroy: DestroyFn = std::mem::transmute(GetProcAddress(u32mod, s!("DestroySyntheticPointerDevice"))?);
            let dev = create(PT_PEN, 1, POINTER_FEEDBACK_DEFAULT);
            (!dev.is_null()).then_some(Self { dev, inject, destroy, down: None })
        }
    }
    fn send(&mut self, pt: POINT, flags: u32, pressure: u32) -> bool {
        monitor::expect_pen(true);
        let mut pti = PointerTypeInfo {
            kind: PT_PEN,
            pen: PointerPenInfo {
                info: PointerInfo { pointer_type: PT_PEN, pointer_id: 1, pointer_flags: flags, pt_pixel: pt, pt_pixel_raw: pt, ..Default::default() },
                pen_mask: PEN_MASK_PRESSURE,
                pressure,
                ..Default::default()
            },
            _union_pad: [0; 16],
        };
        unsafe { (self.inject)(self.dev, &mut pti, 1) != 0 }
    }
    fn stroke_down(&mut self, pt: POINT) -> bool {
        let ok = self.send(pt, PF_INRANGE | PF_INCONTACT | PF_PRIMARY | PF_DOWN, 512);
        if ok { self.down = Some(pt); }
        ok
    }
    fn stroke_move(&mut self, pt: POINT) -> bool {
        let ok = self.send(pt, PF_INRANGE | PF_INCONTACT | PF_PRIMARY | PF_UPDATE, 512);
        if ok { self.down = Some(pt); }
        ok
    }
    fn stroke_up(&mut self) {
        if let Some(pt) = self.down.take() {
            let _ = self.send(pt, PF_PRIMARY | PF_UP, 0);
        }
    }
}
impl Drop for PenGuard {
    fn drop(&mut self) {
        self.stroke_up();
        std::thread::sleep(Duration::from_millis(12));
        monitor::expect_pen(false);
        unsafe { (self.destroy)(self.dev); }
    }
}

/// Smooth Catmull-Rom spline interpolation between control points, sampled by `spacing` px.
pub(crate) fn catmull_rom(pts: &[(i32, i32)], spacing: i32) -> Vec<(i32, i32)> {
    if pts.len() <= 2 {
        if pts.len() < 2 { return pts.to_vec(); }
        let (a, b) = (pts[0], pts[1]);
        let n = (((b.0 - a.0) as f64).hypot((b.1 - a.1) as f64) / f64::from(spacing.max(2))).ceil().clamp(1.0, 120.0) as i32;
        return (0..=n).map(|i| (a.0 + (b.0 - a.0) * i / n, a.1 + (b.1 - a.1) * i / n)).collect();
    }
    let step = f64::from(spacing.max(2));
    let mut out = Vec::with_capacity(pts.len() * 6);
    out.push(pts[0]);
    for i in 0..pts.len() - 1 {
        let (p0, p1, p2, p3) = (pts[i.saturating_sub(1)], pts[i], pts[i + 1], pts[(i + 2).min(pts.len() - 1)]);
        let steps = (((p2.0 - p1.0) as f64).hypot((p2.1 - p1.1) as f64) / step).ceil().clamp(1.0, 48.0) as usize;
        for s in 1..=steps {
            let (t, t2, t3) = (s as f64 / steps as f64, (s as f64 / steps as f64).powi(2), (s as f64 / steps as f64).powi(3));
            let interp = |v0: i32, v1: i32, v2: i32, v3: i32| -> i32 {
                let (v0, v1, v2, v3) = (f64::from(v0), f64::from(v1), f64::from(v2), f64::from(v3));
                (0.5 * ((2.0 * v1) + (-v0 + v2) * t + (2.0 * v0 - 5.0 * v1 + 4.0 * v2 - v3) * t2 + (-v0 + 3.0 * v1 - 3.0 * v2 + v3) * t3)).round() as i32
            };
            let pt = (interp(p0.0, p1.0, p2.0, p3.0), interp(p0.1, p1.1, p2.1, p3.1));
            if out.last() != Some(&pt) { out.push(pt); }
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

pub(crate) fn execute_strokes<F>(input: &mut WinInput, paths: &[Vec<POINT>], guard: F, deadline: Instant) -> Result<(), String>
where
    F: FnMut(POINT) -> Result<(), String>,
{
    execute_strokes_opts(input, paths, guard, deadline, false)
}

/// Unified 60 Hz (30 Hz RDP) spinal-cord stroke executor with optional `PT_PEN` injection
/// and guaranteed `release_all()` (`held == 0`), <= 5s per stroke, and <3ms `Escx2` abort.
pub(crate) fn execute_strokes_opts<F>(
    input: &mut WinInput,
    paths: &[Vec<POINT>],
    mut guard: F,
    deadline: Instant,
    use_pen: bool,
) -> Result<(), String>
where
    F: FnMut(POINT) -> Result<(), String>,
{
    let _precision = monitor::precision();
    let rdp = crate::voice::session_rdp();
    let (spacing, tick_ms) = if rdp { (12, 33u64) } else { (5, 16u64) };
    let timer = HiResTimer::new();
    let esc_base = monitor::escape_count();
    let mut pen = if use_pen { PenGuard::new() } else { None };
    let sleep = |ms: u64| if let Some(t) = &timer { t.wait_ms(ms) } else { std::thread::sleep(Duration::from_millis(ms)) };
    let run = (|| -> Result<(), String> {
        for raw in paths {
            if raw.len() < 2 { return Err("stroke".into()); }
            let pts: Vec<(i32, i32)> = raw.iter().map(|p| (p.x, p.y)).collect();
            let smooth = catmull_rom(&pts, spacing);
            let stroke_limit = Instant::now() + Duration::from_secs(5);
            let first = POINT { x: smooth[0].0, y: smooth[0].1 };
            guard(first)?;
            let mut active_pen = pen.as_mut().is_some_and(|p| p.stroke_down(first));
            if !active_pen {
                pen = None;
                input.pencil_move(first.x, first.y)?;
                sleep(12);
                guard(first)?;
                input.post(&[E::MouseDown { button: Button::Left }])?;
            }
            let step_ms = if rdp || smooth.len() > 240 { 2 } else if smooth.len() > 80 { 4 } else { tick_ms.min(8) };
            for &(x, y) in &smooth[1..] {
                if Instant::now() > deadline || Instant::now() > stroke_limit { return Err("timeout".into()); }
                if monitor::escape_count() >= esc_base.saturating_add(2) { return Err("takeover".into()); }
                let p = POINT { x, y };
                guard(p)?;
                if active_pen {
                    if !pen.as_mut().is_some_and(|pg| pg.stroke_move(p)) { active_pen = false; }
                } else {
                    input.pencil_move(p.x, p.y)?;
                }
                sleep(step_ms);
            }
            if let Some(pg) = pen.as_mut() { pg.stroke_up(); }
            input.release_all()?;
            sleep(16);
        }
        Ok(())
    })();
    drop(pen);
    let release = input.release_all();
    run?;
    release
}

// --- 0-Token 60 Hz SpinalTracker (Color Centroid + 16x16 SAD + Alpha-Beta Predictor) ---
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum TrackMode { Follow, InterceptClick, TrackKey }

pub(crate) struct TrackSpec {
    pub region: [i32; 4], // [x, y, w, h] in desktop px
    pub mode: TrackMode,
    pub rgb: Option<[u8; 3]>,
    pub tolerance: u8,
    pub duration_ms: u64,
    pub lead_ms: f64,
    pub key_left: String,
    pub key_right: String,
}

#[derive(Default)]
pub(crate) struct AlphaBeta {
    pub x: f64,
    pub y: f64,
    pub vx: f64,
    pub vy: f64,
    init: bool,
}
impl AlphaBeta {
    pub(crate) fn update(&mut self, mx: f64, my: f64, dt_s: f64) {
        if !self.init || dt_s <= 1e-4 {
            self.x = mx; self.y = my; self.vx = 0.0; self.vy = 0.0; self.init = true;
            return;
        }
        let (px, py) = (self.x + self.vx * dt_s, self.y + self.vy * dt_s);
        let (rx, ry) = (mx - px, my - py);
        self.x = px + 0.65 * rx;
        self.y = py + 0.65 * ry;
        self.vx += 0.25 * rx / dt_s;
        self.vy += 0.25 * ry / dt_s;
    }
    pub(crate) fn predict(&self, lead_ms: f64) -> (f64, f64) {
        let dt = (lead_ms / 1000.0).clamp(0.0, 0.25);
        (self.x + self.vx * dt, self.y + self.vy * dt)
    }
}

pub(crate) fn find_color_centroid(bgra: &[u8], w: usize, h: usize, [tr, tg, tb]: [u8; 3], tol: u8) -> Option<(f64, f64)> {
    if bgra.len() < w * h * 4 || w == 0 || h == 0 { return None; }
    let (mut sx, mut sy, mut count) = (0u64, 0u64, 0u64);
    for y in 0..h {
        let row = &bgra[y * w * 4..(y + 1) * w * 4];
        for x in 0..w {
            let p = &row[x * 4..x * 4 + 4];
            if p[2].abs_diff(tr) <= tol && p[1].abs_diff(tg) <= tol && p[0].abs_diff(tb) <= tol {
                sx += x as u64; sy += y as u64; count += 1;
            }
        }
    }
    (count >= 4).then(|| (sx as f64 / count as f64, sy as f64 / count as f64))
}

pub(crate) fn find_sad_template(luma: &[u8], w: usize, h: usize, tpl: &[u8], tw: usize) -> Option<(f64, f64)> {
    if w < tw || h < tw || tpl.len() != tw * tw || tw == 0 { return None; }
    let sad_at = |ox: usize, oy: usize| -> u32 {
        let mut s = 0u32;
        for ty in 0..tw {
            let r = &luma[(oy + ty) * w + ox..];
            let tr = &tpl[ty * tw..];
            for tx in 0..tw { s += u32::from(r[tx].abs_diff(tr[tx])); }
        }
        s
    };
    let (mut best, mut bx, mut by) = (u32::MAX, 0usize, 0usize);
    for oy in (0..=h - tw).step_by(2) {
        for ox in (0..=w - tw).step_by(2) {
            let s = sad_at(ox, oy);
            if s < best { best = s; bx = ox; by = oy; }
        }
    }
    for oy in by.saturating_sub(1)..=(by + 1).min(h - tw) {
        for ox in bx.saturating_sub(1)..=(bx + 1).min(w - tw) {
            let s = sad_at(ox, oy);
            if s < best { best = s; bx = ox; by = oy; }
        }
    }
    (best / (tw * tw) as u32 <= 28).then(|| (bx as f64 + tw as f64 * 0.5, by as f64 + tw as f64 * 0.5))
}

/// 0-token 60 Hz visual tracking loop bounded <= 5s with Escx2 abort and held == 0.
pub(crate) fn run_tracker(
    input: &mut WinInput,
    owner: isize,
    spec: &TrackSpec,
    stop: &AtomicBool,
    before_input: u64,
) -> Result<serde_json::Value, String> {
    let _precision = monitor::precision();
    let mut cap = WinCapture::new()?;
    let h = probe::hwnd(owner);
    let [rx, ry, rw, rh] = spec.region;
    if rw < 16 || rh < 16 || rw > 3840 || rh > 2160 { return Err("region".into()); }
    let limit = Instant::now() + Duration::from_millis(spec.duration_ms.clamp(100, 5000));
    let timer = HiResTimer::new();
    let tick_ms = if crate::voice::session_rdp() { 33 } else { 16 };
    let esc_base = monitor::escape_count();
    let mut pred = AlphaBeta::default();
    let mut prev_at = Instant::now();
    let (mut frames, mut hits, mut clicked) = (0u32, 0u32, false);
    let mut template: Option<Vec<u8>> = None;
    let mut last_pt = (0i32, 0i32);
    let res = (|| -> Result<(), String> {
        while Instant::now() < limit {
            if stop.load(SeqCst) || before_input != monitor::user_input_count() || monitor::escape_count() >= esc_base.saturating_add(2) {
                return Err("takeover".into());
            }
            if crate::scene::window() != owner { return Err("focus".into()); }
            let snap = cap.window_snapshot(h)?;
            let mut wr = windows::Win32::Foundation::RECT::default();
            unsafe { let _ = windows::Win32::UI::WindowsAndMessaging::GetWindowRect(h, &mut wr); }
            let lx = (rx - wr.left).clamp(0, snap.width as i32 - 1) as usize;
            let ly = (ry - wr.top).clamp(0, snap.height as i32 - 1) as usize;
            let cw = (rw as usize).min(snap.width as usize - lx);
            let ch = (rh as usize).min(snap.height as usize - ly);
            if cw < 16 || ch < 16 { return Err("region".into()); }
            let Some(crop) = crate::panorama::crop_bgra(&snap, [lx, ly, cw, ch]) else { return Err("region".into()); };
            frames += 1;
            let found = if let Some(rgb) = spec.rgb {
                find_color_centroid(&crop.data, cw, ch, rgb, spec.tolerance)
            } else {
                let luma: Vec<u8> = crop.data.chunks_exact(4).map(|p| ((u16::from(p[2]) * 77 + u16::from(p[1]) * 150 + u16::from(p[0]) * 29) >> 8) as u8).collect();
                if template.is_none() {
                    let (cx, cy) = (cw / 2 - 8, ch / 2 - 8);
                    let mut tpl = Vec::with_capacity(256);
                    for y in cy..cy + 16 { tpl.extend_from_slice(&luma[y * cw + cx..y * cw + cx + 16]); }
                    template = Some(tpl);
                }
                find_sad_template(&luma, cw, ch, template.as_ref().unwrap(), 16)
            };
            if let Some((fx, fy)) = found {
                hits += 1;
                let now = Instant::now();
                pred.update(f64::from(wr.left + lx as i32) + fx, f64::from(wr.top + ly as i32) + fy, now.saturating_duration_since(prev_at).as_secs_f64());
                prev_at = now;
                let (tx, ty) = pred.predict(spec.lead_ms);
                let p = POINT { x: tx.round() as i32, y: ty.round() as i32 };
                last_pt = (p.x, p.y);
                let in_owner = unsafe { GetAncestor(WindowFromPoint(p), GA_ROOT) == h };
                if in_owner {
                    match spec.mode {
                        TrackMode::Follow => { input.pencil_move(p.x, p.y)?; }
                        TrackMode::InterceptClick if hits >= 2 => {
                            input.pencil_move(p.x, p.y)?;
                            input.post(&[E::MouseDown { button: Button::Left }, E::MouseUp { button: Button::Left }])?;
                            clicked = true;
                            break;
                        }
                        TrackMode::InterceptClick => {}
                        TrackMode::TrackKey => {
                            let mid = wr.left + lx as i32 + (cw as i32 / 2);
                            let key = if p.x < mid - 12 { &spec.key_left } else if p.x > mid + 12 { &spec.key_right } else { "" };
                            if !key.is_empty() {
                                input.post(&[E::KeyDown { key: key.into() }, E::KeyUp { key: key.into() }])?;
                            }
                        }
                    }
                }
            }
            if let Some(t) = &timer { t.wait_ms(tick_ms); } else { std::thread::sleep(Duration::from_millis(tick_ms)); }
        }
        Ok(())
    })();
    let _ = input.release_all();
    res?;
    Ok(serde_json::json!({"ok":true,"frames":frames,"hits":hits,"clicked":clicked,"last":[last_pt.0,last_pt.1],"held":input.held().len()}))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn catmull_rom_and_tracker_centroid_sad_and_predictor_work() {
        let curve = catmull_rom(&[(10, 10), (50, 80), (110, 20), (160, 90)], 6);
        assert!(curve.len() >= 20 && curve.len() <= 1200 && curve.first() == Some(&(10, 10)) && curve.last() == Some(&(160, 90)));
        // Synthetic 64x64 BGRA frame with a 6x6 red target at (40..46, 20..26).
        let mut bgra = vec![0u8; 64 * 64 * 4];
        for y in 20..26 {
            for x in 40..46 {
                let i = (y * 64 + x) * 4;
                bgra[i] = 10; bgra[i + 1] = 20; bgra[i + 2] = 240; bgra[i + 3] = 255;
            }
        }
        let (cx, cy) = find_color_centroid(&bgra, 64, 64, [240, 20, 10], 15).unwrap();
        assert!((cx - 42.5).abs() < 0.1 && (cy - 22.5).abs() < 0.1);
        // Synthetic 64x64 luma frame with a unique 16x16 high-contrast block at (28, 30).
        let mut luma = vec![20u8; 64 * 64];
        let mut tpl = vec![0u8; 16 * 16];
        for ty in 0..16 {
            for tx in 0..16 {
                let v = if (tx + ty) % 2 == 0 { 220 } else { 40 };
                tpl[ty * 16 + tx] = v;
                luma[(30 + ty) * 64 + (28 + tx)] = v;
            }
        }
        let (sx, sy) = find_sad_template(&luma, 64, 64, &tpl, 16).unwrap();
        assert!((sx - 36.0).abs() < 0.5 && (sy - 38.0).abs() < 0.5);
        // Alpha-beta velocity predictor projects forward along constant velocity.
        let mut ab = AlphaBeta::default();
        ab.update(100.0, 50.0, 0.0);
        ab.update(120.0, 50.0, 0.02);
        let (px, _) = ab.predict(50.0);
        assert!(px > 120.0);
        // RAII PenGuard creates & drops cleanly if supported on this OS, without panicking.
        drop(PenGuard::new());
    }
}
