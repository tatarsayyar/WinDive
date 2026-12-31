//! Click-through target marks + floating Coral Orb session strip (all WDA_EXCLUDEFROMCAPTURE).
use crate::i18n::{self, Key};
use crate::platform::win::{monitor::user_input_count, probe};
use std::{
    sync::{Mutex, mpsc, atomic::Ordering},
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::{GetMonitorInfoW, MONITOR_DEFAULTTONEAREST, MONITORINFO, MonitorFromPoint},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::*,
            Input::KeyboardAndMouse::{GetAsyncKeyState, GetLastInputInfo, LASTINPUTINFO, VK_ESCAPE, VK_LBUTTON},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

mod render;
use render::{Surface, ribbon};

#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mark {
    Rect([i32; 4]),
    Ring(i32, i32),
    Arrow(i32, i32),
    Drag((i32, i32), (i32, i32)),
}
impl Mark {
    fn origin(self) -> POINT {
        let (x, y) = match self {
            Self::Rect([l, t, r, b]) => ((l + r) / 2, (t + b) / 2),
            Self::Ring(x, y) | Self::Arrow(x, y) | Self::Drag((x, y), _) => (x, y),
        };
        POINT { x, y }
    }
}

#[derive(Clone, Copy, PartialEq)]
enum Kind { Idle, Listening, Thinking, Status, Done, Answer }

pub(crate) fn answer_ms(label: &str) -> u64 { 5000 + 60 * label.chars().take(150).count() as u64 }
impl Kind {
    fn lifetime(self, label: &str) -> u128 {
        match self {
            Self::Listening => u128::MAX,
            Self::Thinking | Self::Idle => 30_000,
            Self::Done => 3300,
            Self::Status => 4500,
            Self::Answer => answer_ms(label).into(),
        }
    }
    fn compact(self) -> bool { matches!(self, Self::Idle | Self::Listening | Self::Thinking) }
}

struct Status {
    owner: isize,
    anchor: Option<RECT>,
    physical: u64,
    input: Option<u32>,
    label: String,
    target: Option<Mark>,
    at: Instant,
    kind: Kind,
}
enum Event { Show(Status), Clear }

static OVERLAY_TID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static CHANNEL: Mutex<Option<mpsc::Sender<Event>>> = Mutex::new(None);
pub(super) const END_SESSION: u32 = WM_APP + 54;
pub(super) const POWER: u32 = WM_APP + 55;
static CONTROL_STATE: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
static CONTROL_OWNER: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);
static MIC_PEAK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);

fn wake_overlay() {
    let tid = OVERLAY_TID.load(Ordering::Acquire);
    if tid != 0 { unsafe { let _ = PostThreadMessageW(tid, WM_APP + 1, WPARAM(0), LPARAM(0)); } }
}

pub fn hide() {
    if let Ok(ch) = CHANNEL.try_lock() && let Some(tx) = ch.as_ref() {
        let _ = tx.send(Event::Clear);
        wake_overlay();
    }
}

pub fn show(owner: isize, label: impl Into<String>, target: Option<Mark>) {
    let label = label.into();
    let target = target.and_then(|m| action_mark(m, crate::settings::quiet()));
    let kind = if target.is_some() { Kind::Status }
        else if label.is_empty() { Kind::Idle }
        else if label == i18n::hint(Key::Listening) { Kind::Listening }
        else if label == i18n::hint(Key::Analyzing) { Kind::Thinking }
        else { Kind::Status };
    post(owner, label, target, kind);
}

pub(crate) fn working(owner: isize, target: Option<Mark>) {
    let target = target.and_then(|m| action_mark(m, crate::settings::quiet()));
    post(owner, String::new(), target, Kind::Thinking);
}

pub fn answer(owner: isize, text: &str, mark: Option<Mark>) -> bool {
    let label = if crate::drive::private_display(text) {
        i18n::bi("Private answer hidden", "Личный ответ скрыт").to_owned()
    } else {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    post(owner, label, mark, Kind::Answer)
}

pub fn finish(owner: isize, _start: Instant) {
    let _ = post(owner, i18n::hint(Key::Done).to_owned(), None, Kind::Done);
}

fn last_input() -> Option<u32> {
    let mut info = LASTINPUTINFO { cbSize: size_of::<LASTINPUTINFO>() as u32, ..Default::default() };
    unsafe { GetLastInputInfo(&mut info).as_bool().then_some(info.dwTime) }
}

fn post(owner: isize, label: String, target: Option<Mark>, kind: Kind) -> bool {
    let desktop_mark = kind == Kind::Answer && matches!(target, Some(Mark::Ring(..) | Mark::Arrow(..) | Mark::Drag(..)));
    if !desktop_mark && (owner == 0 || owner != crate::scene::window()) { return false; }
    let anchor = if owner != 0 { owner_rect(owner) } else { None };
    let status = Status {
        owner, anchor, physical: user_input_count(),
        input: (kind == Kind::Answer).then(last_input).flatten(),
        label, target: target.and_then(|m| bounded_mark(m, anchor)), at: Instant::now(), kind,
    };
    let Ok(mut ch) = CHANNEL.try_lock() else { return false };
    let mut event = Event::Show(status);
    if let Some(tx) = ch.as_ref() {
        match tx.send(event) {
            Ok(()) => { wake_overlay(); return true; }
            Err(e) => event = e.0,
        }
    }
    let (tx, rx) = mpsc::channel();
    if thread::Builder::new().name("WinDive overlay".into()).spawn(move || { let _ = run(rx); }).is_ok() {
        let _ = tx.send(event);
        *ch = Some(tx);
        return true;
    }
    false
}

fn action_mark(mark: Mark, quiet: bool) -> Option<Mark> {
    if quiet { return None; }
    let p = mark.origin();
    Some(Mark::Ring(p.x, p.y))
}

fn bounded_mark(mark: Mark, owner: Option<RECT>) -> Option<Mark> {
    let Mark::Rect([l, t, r, b]) = mark else { return Some(mark) };
    let outer = owner?;
    if r <= l || b <= t || outer.right <= outer.left || outer.bottom <= outer.top { return None; }
    let (w, h) = (l.abs_diff(r), t.abs_diff(b));
    let area = u64::from(outer.right.abs_diff(outer.left)) * u64::from(outer.bottom.abs_diff(outer.top));
    Some(if w > 320 || h > 120 || u64::from(w * h) * 100 > area.saturating_mul(12) {
        Mark::Ring(l.midpoint(r), t.midpoint(b))
    } else { mark })
}

pub(super) fn microphone(samples: &[i16]) {
    if matches!(CONTROL_STATE.load(Ordering::Relaxed), 2 | 3 | 7 | 8) {
        let power = samples.iter().map(|&s| f32::from(s).powi(2)).sum::<f32>();
        let rms = (power / samples.len().max(1) as f32).sqrt();
        let lvl = if rms < 85. { 0 } else { (1. + (rms / 85.).log2() * 1.5).min(10.) as u8 };
        MIC_PEAK.fetch_max(lvl, Ordering::Relaxed);
    }
}

pub(super) fn controls(hwnd: HWND, state: u32) {
    CONTROL_OWNER.store(hwnd.0 as isize, Ordering::Release);
    CONTROL_STATE.store(state, Ordering::Release);
    if state == 0 {
        crate::platform::win::monitor::clear_dictation_panel();
        crate::platform::win::monitor::clear_dictation_grip();
    }
    wake_overlay();
}

fn control_action(x: i32, width: i32) -> u32 {
    if !(0..width).contains(&x) { return 0; }
    let x = x * ribbon::WIDTH / width.max(1);
    if x < ribbon::STOP - 21 || x >= ribbon::CLOSE + 16 { crate::ui::RESTORE_MAIN }
    else if x < (ribbon::STOP + ribbon::CLOSE) / 2 { END_SESSION } else { POWER }
}

#[derive(Clone, Copy)]
struct Press { cursor: POINT, anchor: POINT, dpi: f32, action: u32, dragged: bool, last: Option<POINT> }
impl Press {
    fn released(self, action: u32) -> bool { !self.dragged && action != 0 && action == self.action }
    fn drag(mut self, cursor: POINT) -> Self {
        let (dx, dy) = (cursor.x - self.cursor.x, cursor.y - self.cursor.y);
        self.dragged |= (self.action == 0 || self.action == crate::ui::RESTORE_MAIN) && dx.abs().max(dy.abs()) >= (4. * self.dpi).ceil() as i32;
        if self.dragged { self.last = Some(POINT { x: self.anchor.x + dx, y: self.anchor.y + dy }); }
        self
    }
}

thread_local! {
    static PRESS: std::cell::Cell<Option<Press>> = const { std::cell::Cell::new(None) };
    static VISIBLE_ANCHOR: std::cell::Cell<POINT> = const { std::cell::Cell::new(POINT { x: 0, y: 0 }) };
    static DROPPED: std::cell::Cell<Option<POINT>> = const { std::cell::Cell::new(None) };
    static HOVER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

fn cursor() -> Option<POINT> {
    let mut pt = POINT::default();
    unsafe { GetCursorPos(&mut pt).ok()?; }
    Some(pt)
}

unsafe extern "system" fn action_proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(HTCLIENT as isize),
        WM_MOUSEMOVE => {
            use windows::Win32::UI::Input::KeyboardAndMouse::*;
            if !HOVER.get() {
                let mut w = TRACKMOUSEEVENT { cbSize: size_of::<TRACKMOUSEEVENT>() as u32, dwFlags: TME_LEAVE, hwndTrack: h, dwHoverTime: 0 };
                HOVER.set(unsafe { TrackMouseEvent(&mut w) }.is_ok());
            }
            LRESULT(0)
        }
        windows::Win32::UI::Controls::WM_MOUSELEAVE => { HOVER.set(false); LRESULT(0) }
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        WM_CANCELMODE | WM_CAPTURECHANGED => { PRESS.set(None); LRESULT(0) }
        WM_LBUTTONDOWN | WM_LBUTTONUP => unsafe {
            let prev = PRESS.take();
            let mut rect = RECT::default();
            let owner = HWND(CONTROL_OWNER.load(Ordering::Acquire) as *mut _);
            if GetClientRect(h, &mut rect).is_ok() {
                let (x, y) = (lp.0 as i16 as i32, (lp.0 >> 16) as i16 as i32);
                let action = control_action(x, rect.right);
                let dpi = GetDpiForWindow(h).max(96) as f32 / 96.;
                if msg == WM_LBUTTONDOWN && CONTROL_STATE.load(Ordering::Acquire) != 0 && let Some(c) = cursor() {
                    let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetCapture(h);
                    PRESS.set(Some(Press { cursor: c, anchor: VISIBLE_ANCHOR.get(), dpi, action, dragged: false, last: None }));
                } else if msg == WM_LBUTTONUP && let Some(p) = prev {
                    let p = cursor().map_or(p, |pt| p.drag(pt));
                    if let Some(pos) = p.last { DROPPED.set(Some(pos)); }
                    else if !owner.is_invalid() && (0..rect.bottom).contains(&y) && p.released(action) {
                        let _ = PostMessageW(Some(owner), action, WPARAM(0), LPARAM(0));
                    }
                }
            }
            if msg == WM_LBUTTONUP { let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture(); }
            LRESULT(0)
        },
        _ => unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    match msg {
        WM_NCHITTEST => LRESULT(-1),
        WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
        _ => unsafe { DefWindowProcW(h, msg, wp, lp) },
    }
}

fn owner_rect(owner: isize) -> Option<RECT> {
    let mut r = RECT::default();
    unsafe { GetWindowRect(probe::hwnd(owner), &mut r).ok()?; }
    Some(r)
}

pub fn excluded(h: HWND) -> bool {
    let mut v = 0;
    unsafe { GetWindowDisplayAffinity(h, &mut v).is_ok() && v == WDA_EXCLUDEFROMCAPTURE.0 }
}

const FLAGS: WINDOW_EX_STYLE = WINDOW_EX_STYLE(WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0 | WS_EX_TOPMOST.0 | WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0);

struct Popup { h: HWND, frame: Option<(POINT, Surface)>, last: Option<(POINT, u8)> }
impl Drop for Popup { fn drop(&mut self) { unsafe { let _ = DestroyWindow(self.h); } } }
impl Popup {
    fn create(class: windows::core::PCWSTR, interactive: bool) -> Option<Self> {
        unsafe {
            let instance = GetModuleHandleW(None).ok()?;
            let wc = WNDCLASSW { lpfnWndProc: Some(if interactive { action_proc } else { proc }), hInstance: instance.into(), lpszClassName: class, ..Default::default() };
            if RegisterClassW(&wc) == 0 && windows::Win32::Foundation::GetLastError() != windows::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS { return None; }
            let ex = if interactive { WINDOW_EX_STYLE(FLAGS.0 & !WS_EX_TRANSPARENT.0) } else { FLAGS };
            let h = CreateWindowExW(ex, class, w!("WinDive"), WS_POPUP, 0, 0, 1, 1, None, None, Some(instance.into()), None).ok()?;
            SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE).ok()?;
            excluded(h).then_some(Self { h, frame: None, last: None })
        }
    }
    fn clear(&mut self) {
        if self.frame.take().is_some() { unsafe { let _ = ShowWindow(self.h, SW_HIDE); } }
        self.last = None;
    }
    fn replace(&mut self, frame: Option<(POINT, Surface)>) {
        if frame.is_none() { self.clear(); }
        self.frame = frame;
        self.last = None;
    }
    fn present(&mut self, alpha: u8) -> Option<()> {
        let Some((pos, image)) = &self.frame else { return Some(()) };
        if !excluded(self.h) { self.clear(); return None; }
        if self.last == Some((*pos, alpha)) { return Some(()); }
        image.upload(self.h, *pos, alpha)?;
        if self.last.is_none() && !unsafe { IsWindowVisible(self.h).as_bool() } {
            unsafe { let _ = ShowWindow(self.h, SW_SHOWNOACTIVATE); }
        }
        self.last = Some((*pos, alpha));
        Some(())
    }
}

fn monitor(pt: POINT) -> Option<(RECT, f32)> {
    unsafe {
        let m = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO { cbSize: size_of::<MONITORINFO>() as u32, ..Default::default() };
        if !GetMonitorInfoW(m, &mut info).as_bool() { return None; }
        let (mut x, mut y) = (96, 96);
        let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y);
        Some((info.rcWork, x.clamp(96, 384) as f32 / 96.))
    }
}

fn bounded(work: RECT, w: i32, h: i32, pos: POINT) -> POINT {
    POINT { x: pos.x.clamp(work.left, (work.right - w).max(work.left)), y: pos.y.clamp(work.top, (work.bottom - h).max(work.top)) }
}

fn anchor_path() -> Option<std::path::PathBuf> {
    let local = std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    local.is_absolute().then(|| local.join(r"WinDive\overlay-position-v1.json"))
}
fn read_anchor() -> Option<POINT> {
    let bytes = std::fs::read(anchor_path()?).ok()?;
    let (x, y) = serde_json::from_slice::<(i32, i32)>(&bytes).ok()?;
    ((-100_000..=100_000).contains(&x) && (-100_000..=100_000).contains(&y)).then_some(POINT { x, y })
}
fn save_anchor(anchor: POINT) {
    if let Some(path) = anchor_path() && let Ok(bytes) = serde_json::to_vec(&(anchor.x, anchor.y)) {
        let _ = std::fs::write(path, bytes);
    }
}

fn apps_light_theme() -> bool {
    use windows::Win32::System::Registry::*;
    let (mut value, mut size) = (1u32, 4u32);
    unsafe { RegGetValueW(HKEY_CURRENT_USER, w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"), w!("AppsUseLightTheme"), RRF_RT_REG_DWORD, None, Some((&raw mut value).cast()), Some(&mut size)).is_ok() && value != 0 }
}

struct Indicator { owner: isize, anchor: Option<RECT>, mark: Mark, label: String, at: Instant, last: Option<(i32, i32, u32)>, duration_ms: u128 }
impl Indicator {
    fn new(status: &Status) -> Option<Self> {
        let mark = status.target?;
        let answer = status.kind == Kind::Answer;
        let desktop_mark = answer && matches!(mark, Mark::Ring(..) | Mark::Arrow(..) | Mark::Drag(..));
        if !desktop_mark && status.anchor.is_none() { return None; }
        let label = if answer {
            let text = &status.label;
            if !text.is_empty() && text != i18n::hint(Key::Here) && !crate::drive::private_text(text) {
                text.split_whitespace().take(7).collect::<Vec<_>>().join(" ").chars().take(44).collect()
            } else { i18n::bi("Here", "Здесь").to_owned() }
        } else { String::new() };
        Some(Self { owner: status.owner, anchor: status.anchor, mark, label, at: status.at, last: None, duration_ms: if answer { answer_ms(&status.label).into() } else { 360 } })
    }
    fn update(&mut self, popup: &mut Popup) -> Option<()> {
        let age = self.at.elapsed().as_millis();
        if age >= self.duration_ms { return None; }
        let desktop_mark = matches!(self.mark, Mark::Ring(..) | Mark::Arrow(..) | Mark::Drag(..)) && self.duration_ms >= 5000;
        let (dx, dy) = if let Some(anchor) = self.anchor {
            if !desktop_mark && self.owner != crate::scene::window() { return None; }
            if let Some(r) = owner_rect(self.owner) { (r.left - anchor.left, r.top - anchor.top) } else if desktop_mark { (0, 0) } else { return None }
        } else {
            (0, 0)
        };
        let ms = age.min(render::REVEAL_MS as u128) as u32;
        if self.last != Some((dx, dy, ms)) {
            let moved = match self.mark {
                Mark::Rect([l, t, r, b]) => Mark::Rect([l + dx, t + dy, r + dx, b + dy]),
                Mark::Ring(x, y) => Mark::Ring(x + dx, y + dy),
                Mark::Arrow(x, y) => Mark::Arrow(x + dx, y + dy),
                Mark::Drag((x, y), (u, v)) => Mark::Drag((x + dx, y + dy), (u + dx, v + dy)),
            };
            let (work, dpi) = monitor(moved.origin())?;
            popup.replace(Some(Surface::animated(moved, dpi, &self.label, work, ms)?));
            self.last = Some((dx, dy, ms));
        }
        popup.present((((self.duration_ms - age) as f32 / 130.).min(1.) * 255.) as u8)
    }
}

fn run(rx: mpsc::Receiver<Event>) -> Option<()> {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        OVERLAY_TID.store(windows::Win32::System::Threading::GetCurrentThreadId(), Ordering::Release);
    }
    let _runtime = render::Runtime::start()?;
    let mut highlight = Popup::create(w!("WinDive.TargetOverlay"), false)?;
    let mut bar = Popup::create(w!("WinDive.ActionOverlay"), false)?;
    let mut controls = Popup::create(w!("WinDive.SessionActions"), true);
    let (mut rendered, mut changed, mut wing, mut hover, mut meter, mut phase, mut light) = (0u32, Instant::now(), 0f32, false, 0u8, 0f32, false);
    let (mut tone, mut sampled, mut pinned, mut released) = (None::<Instant>, Instant::now(), read_anchor(), false);
    let (mut active, mut indicator, mut listening, mut last_frame) = (None::<Status>, None::<Indicator>, false, None::<u8>);

    loop {
        let mut had_event = false;
        loop {
            match rx.try_recv() {
                Ok(Event::Clear) => { had_event = true; listening = false; bar.clear(); highlight.clear(); active = None; indicator = None; }
                Ok(Event::Show(s)) => {
                    had_event = true;
                    if s.kind == Kind::Listening && active.as_ref().is_some_and(|p| matches!(p.kind, Kind::Answer|Kind::Done|Kind::Status) && p.at.elapsed().as_millis() < p.kind.lifetime(&p.label)) {
                        listening = true; continue;
                    }
                    listening |= s.kind == Kind::Listening;
                    last_frame = None;
                    if s.target.is_some() { indicator = Indicator::new(&s); }
                    else { indicator = None; highlight.clear(); }
                    active = Some(s);
                }
                Err(mpsc::TryRecvError::Disconnected) => return None,
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT { return None; }
                let _ = DispatchMessageW(&msg);
            }
        }
        let mut dropped = DROPPED.take();
        if let Some(press) = PRESS.take() {
            let held = unsafe { GetAsyncKeyState(VK_LBUTTON.0 as i32) < 0 };
            if held {
                let press = cursor().map_or(press, |pt| press.drag(pt));
                if let Some(pos) = press.last { pinned = Some(pos); }
                PRESS.set(Some(press));
            } else if !released { PRESS.set(Some(press)); }
            else if press.last.is_some() { dropped = press.last; }
            released = !held;
        } else { released = false; }
        if let Some(pt) = dropped {
            let (work, _) = monitor(pt)?;
            let pt = bounded(work, 1, 1, pt);
            pinned = Some(pt);
            save_anchor(pt);
        }
        let state = CONTROL_STATE.load(Ordering::Acquire);
        let (work, dpi) = monitor(pinned.unwrap_or_default())?;
        let pressed = PRESS.get().is_some();
        if state != rendered && (state == 0 || !pressed) && let Some(panel) = controls.as_mut() {
            changed = Instant::now();
            if state == 0 { HOVER.set(false); }
            wing = 0.; hover = false; rendered = state; meter = 0; tone = None; MIC_PEAK.store(0, Ordering::Relaxed);
            if state == 0 {
                panel.clear();
                crate::platform::win::monitor::clear_dictation_panel();
            } else if let Some(image) = Surface::floating(state, i18n::ui(), dpi, 0, phase, wing, hover, light) {
                let pos = pinned.map_or(POINT { x: (work.left + work.right - (80. * dpi) as i32) / 2, y: work.top + (12. * dpi) as i32 }, |p| POINT { x: p.x - (40. * dpi) as i32, y: p.y - (8. * dpi) as i32 });
                panel.replace(Some((bounded(work, image.size.cx, image.size.cy, pos), image)));
            }
            last_frame = None;
        }
        let over = state != 0 && (HOVER.get() || pressed);
        let target = if state != 0 && (over || changed.elapsed() < Duration::from_millis(1150)) { 1. } else { 0. };
        let animate = wing != target || hover != over;
        let interval = if animate { Duration::from_millis(33) } else if MIC_PEAK.load(Ordering::Relaxed) > 0 || meter > 0 { Duration::from_millis(90) } else { Duration::from_millis(200) };
        if rendered == state && state != 0 && (animate || sampled.elapsed() >= interval) {
            let dt = sampled.elapsed().as_secs_f32();
            sampled = Instant::now();
            let next = (wing + (target - wing).clamp(-dt * 7., dt * 7.)).clamp(0., 1.);
            let level = (MIC_PEAK.swap(0, Ordering::Relaxed) / 2).max(meter.saturating_sub(1));
            phase = (phase + dt.min(0.25) * (1.15 + level as f32 * 0.28)) % std::f32::consts::TAU;
            if let Some(panel) = controls.as_mut() && let Some((_, image)) = panel.frame.as_mut() {
                if tone.is_none_or(|t| t.elapsed() >= Duration::from_secs(5)) { light = apps_light_theme(); tone = Some(Instant::now()); }
                *image = Surface::floating(state, i18n::ui(), dpi, level * 2, phase, next * next * (3. - 2. * next), over, light)?;
                panel.last = None; meter = level; wing = next; hover = over;
            }
        }
        let mut strip = None;
        if let Some(panel) = controls.as_mut() && let Some((origin, image)) = panel.frame.as_mut() {
            let (w, h) = (image.size.cx, image.size.cy);
            if let Some(p) = pinned { *origin = POINT { x: p.x - (40. * dpi) as i32, y: p.y - (8. * dpi) as i32 }; }
            *origin = bounded(work, w, h, *origin);
            let o = *origin;
            if panel.present(255).is_some() {
                let hit_w = if over { w } else if wing > 0. { (262. * dpi) as i32 } else { (76. * dpi) as i32 };
                crate::platform::win::monitor::dictation_panel_rect(o.x, o.y, o.x + hit_w, o.y + h);
                VISIBLE_ANCHOR.set(POINT { x: o.x + (40. * dpi) as i32, y: o.y + (8. * dpi) as i32 });
                strip = Some((o, w));
            }
        }
        if let Some(s) = active.as_mut() {
            let age = s.at.elapsed().as_millis();
            let ttl = s.kind.lifetime(&s.label);
            let interrupted = (s.physical == u64::MAX && s.input.is_none()) || s.physical != user_input_count()
                || s.input.is_some_and(|st| Some(st) != last_input()) || unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) } < 0;
            if interrupted || (age >= ttl && !listening && !pressed) {
                bar.clear(); highlight.clear(); active = None; indicator = None;
            } else if strip.is_some() && s.kind.compact() {
                bar.clear();
            } else if !s.label.is_empty() {
                let alpha = ((((ttl.saturating_sub(age)) as f32 / 130.).min(1.)) * 255.) as u8;
                if last_frame != Some(1) {
                    if let Some(img) = Surface::bubble(&s.label, s.kind, i18n::hints(), dpi, ((work.right - work.left) as f32 * 0.72) as i32, ((work.bottom - work.top) as f32 * 0.68) as i32) {
                        let (w, h) = (img.size.cx, img.size.cy);
                        let p = match strip {
                            Some((o, sw)) => bounded(work, w, h, POINT { x: o.x + (sw - w) / 2, y: o.y + (ribbon::BODY_BOTTOM * dpi) as i32 }),
                            None => bounded(work, w, h, POINT { x: (work.left + work.right - w) / 2, y: work.top + (12. * dpi) as i32 }),
                        };
                        bar.replace(Some((p, img)));
                    }
                    last_frame = Some(1);
                }
                let _ = bar.present(alpha);
            }
            if indicator.as_mut().is_some_and(|m| m.update(&mut highlight).is_none()) { highlight.clear(); indicator = None; }
        }
        if !had_event {
            let wait_ms = if animate || pressed { 16 } else if active.is_some() || indicator.is_some() { 45 } else if state != 0 { if meter > 0 { 90 } else { 200 } } else { 500 };
            unsafe { let _ = MsgWaitForMultipleObjectsEx(None, wait_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE); }
        }
    }
}

#[cfg(test)]
mod tests;
