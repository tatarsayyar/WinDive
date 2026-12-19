//! Two click-through layers. The capsule stays on the primary display;
//! only the target follows the foreground owner. Both require capture exclusion.
use crate::i18n::{self, Key, Lang};
use freefall_windows::win::{monitor::user_input_count, probe};
use std::{
    sync::{Mutex, mpsc},
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM},
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::*,
            Input::KeyboardAndMouse::{GetAsyncKeyState, GetLastInputInfo, LASTINPUTINFO, VK_ESCAPE},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

mod render;
use render::Surface;
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mark {
    Rect(BoxPx),
    Ring(i32, i32),
    Arrow(i32, i32),
}
impl Mark {
    fn origin(self) -> POINT {
        let (x, y) = match self {
            Self::Rect([l, t, r, b]) => ((l + r) / 2, (t + b) / 2),
            Self::Ring(x, y) | Self::Arrow(x, y) => (x, y),
        };
        POINT { x, y }
    }
}
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Idle,
    Listening,
    Thinking,
    Topic(Instant),
    Status,
    Done,
    Answer,
}
impl Kind {
    fn compact(self) -> bool {
        matches!(self, Self::Idle | Self::Listening | Self::Thinking)
    }
}
type BoxPx = [i32; 4];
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
enum Event {
    Show(Status),
    Clear,
}
static CHANNEL: Mutex<Option<mpsc::Sender<Event>>> = Mutex::new(None);
pub fn hide() {
    if let Ok(channel) = CHANNEL.try_lock()
        && let Some(tx) = channel.as_ref()
    {
        let _ = tx.send(Event::Clear);
    }
}
pub fn show(owner: isize, label: impl Into<String>, target: Option<Mark>) {
    let label = label.into();
    let kind = if target.is_some() {
        Kind::Status
    } else if label.is_empty() {
        Kind::Idle
    } else if label == i18n::hint(Key::Listening) {
        Kind::Listening
    } else if label == i18n::hint(Key::Analyzing) {
        Kind::Thinking
    } else {
        Kind::Status
    };
    post(owner, label, target, kind);
}
// The one-shot Drive input hook ends before the five-second answer does.
// Task categories only. Never echo prompts, identifiers or field contents.
pub fn topic(task:&str)->&'static str {
    let lower=task.to_lowercase();
    let has=|stems:&[&str]|stems.iter().any(|s|lower.contains(s));
    if has(&["профил","аккаунт","account","profile"]){ i18n::bi("Checking profile","Проверка профиля") }
    else if has(&["форм","заполн","введ","fill","form"]){ i18n::bi("Filling form","Работа с формой") }
    else if has(&["най","поиск","ищ","search","find"]){ i18n::bi("Finding on screen","Поиск на экране") }
    else if has(&["откр","окно","window","open"]){ i18n::bi("Window navigation","Навигация по окнам") }
    else { i18n::bi("Checking screen","Проверка экрана") }
}
pub fn analyzing(owner:isize, topic:&str, started:Instant){
    post(owner,topic.to_owned(),None,Kind::Topic(started));
}
fn last_input() -> Option<u32> {
    let mut info = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetLastInputInfo(&mut info).as_bool().then_some(info.dwTime) }
}
pub fn answer(owner: isize, text: &str, mark: Option<Mark>) {
    let label = text.split_whitespace().collect::<Vec<_>>().join(" ");
    post(owner, label.chars().take(320).collect(), mark, Kind::Answer);
}
pub fn finish(owner: isize, start: Instant) {
    post(
        owner,
        if i18n::hints() == Lang::Ru {
            format!("{:.1} с", start.elapsed().as_secs_f64()).replace('.', ",")
        } else {
            format!("{:.1} s", start.elapsed().as_secs_f64())
        },
        None,
        Kind::Done,
    );
}
fn post(owner: isize, label: String, target: Option<Mark>, kind: Kind) {
    if owner == 0 || owner != crate::scene::window() {
        return;
    }
    let status = Status {
        owner,
        physical: user_input_count(),
        input: (kind == Kind::Answer).then(last_input).flatten(),
        label,
        target,
        at: Instant::now(),
        kind,
        anchor: owner_rect(owner),
    };
    // Never wait for a graphics thread. Recreate it after a lost display
    // or a failed affinity check instead of caching a dead sender forever.
    let Ok(mut channel) = CHANNEL.try_lock() else { return };
    let mut event = Event::Show(status);
    if let Some(tx) = channel.as_ref() {
        match tx.send(event) {
            Ok(()) => return,
            Err(e) => event = e.0,
        }
    }
    let (tx, rx) = mpsc::channel();
    if thread::Builder::new()
        .name("WinDive overlay".into())
        .spawn(move || {
            if run(rx).is_none() {
                crate::diagnostic::record("overlay", "DISPLAY_UNAVAILABLE");
            }
        })
        .is_ok()
    {
        let _ = tx.send(event);
        *channel = Some(tx);
    } else {
        crate::diagnostic::record("overlay", "THREAD_START");
    }
}
pub fn point((x, y): (i32, i32)) -> Mark {
    Mark::Ring(x, y)
}
pub fn target(owner: isize, name: &str, bounds: BoxPx, focus: bool) {
    let verb = i18n::hint(if focus { Key::Focus } else { Key::Click });
    let name: String = name.chars().filter(|c| !c.is_control()).take(22).collect();
    let label = if name.is_empty() {
        format!("{verb}…")
    } else {
        format!("{verb} «{name}»…")
    };
    show(owner, label, Some(Mark::Rect(bounds)));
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
    unsafe {
        GetWindowRect(probe::hwnd(owner), &mut r).ok()?;
    }
    Some(r)
}
pub fn excluded(h: HWND) -> bool {
    let mut value = 0;
    unsafe { GetWindowDisplayAffinity(h, &mut value).is_ok() && value == WDA_EXCLUDEFROMCAPTURE.0 }
}
const FLAGS: WINDOW_EX_STYLE =
    WINDOW_EX_STYLE(WS_EX_LAYERED.0 | WS_EX_TRANSPARENT.0 | WS_EX_TOPMOST.0 | WS_EX_NOACTIVATE.0 | WS_EX_TOOLWINDOW.0);
struct Popup {
    h: HWND,
    frame: Option<(POINT, Surface)>,
    last: Option<(POINT, u8)>,
}
impl Drop for Popup {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.h);
        }
    }
}
impl Popup {
    fn new(class: windows::core::PCWSTR) -> Option<Self> {
        unsafe {
            let instance = GetModuleHandleW(None).ok()?;
            let wc = WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: instance.into(),
                lpszClassName: class,
                ..Default::default()
            };
            if RegisterClassW(&wc) == 0
                && windows::Win32::Foundation::GetLastError() != windows::Win32::Foundation::ERROR_CLASS_ALREADY_EXISTS
            {
                return None;
            }
            let h = CreateWindowExW(
                FLAGS,
                class,
                w!("WinDive"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .ok()?;
            let popup = Self {
                h,
                frame: None,
                last: None,
            };
            SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE).ok()?;
            excluded(h).then_some(popup)
        }
    }
    fn clear(&mut self) {
        if self.frame.take().is_some() {
            unsafe {
                let _ = ShowWindow(self.h, SW_HIDE);
            }
        }
        self.last = None;
    }
    fn replace(&mut self, frame: Option<(POINT, Surface)>) {
        if frame.is_none() {
            self.clear();
        }
        self.frame = frame;
        self.last = None;
    }
    fn present(&mut self, dx: i32, dy: i32, alpha: u8) -> Option<()> {
        let Some((origin, image)) = &self.frame else {
            return Some(());
        };
        let pos = POINT {
            x: origin.x + dx,
            y: origin.y + dy,
        };
        if !excluded(self.h) {
            self.clear();
            return None;
        }
        if self.last == Some((pos, alpha)) {
            return Some(());
        }
        image.upload(self.h, pos, alpha)?;
        if self.last.is_none() && !unsafe { IsWindowVisible(self.h).as_bool() } {
            if !excluded(self.h) {
                self.clear();
                return None;
            }
            unsafe {
                let _ = ShowWindow(self.h, SW_SHOWNOACTIVATE);
            }
        }
        self.last = Some((pos, alpha));
        Some(())
    }
}
fn monitor(pt: POINT) -> Option<(RECT, f32)> {
    unsafe {
        let m = MonitorFromPoint(pt, MONITOR_DEFAULTTONEAREST);
        let mut info = MONITORINFO {
            cbSize: size_of::<MONITORINFO>() as u32,
            ..Default::default()
        };
        if !GetMonitorInfoW(m, &mut info).as_bool() {
            return None;
        }
        let (mut x, mut y) = (96, 96);
        let _ = GetDpiForMonitor(m, MDT_EFFECTIVE_DPI, &mut x, &mut y);
        Some((info.rcWork, x.clamp(96, 384) as f32 / 96.))
    }
}
fn capsule(s: &Status, reveal: f32, pulse: f32) -> Option<(POINT, Surface)> {
    // Desktop (0,0) is always on the primary display, even with negative virtual coordinates.
    let (work, dpi) = monitor(POINT::default())?;
    let image = Surface::bubble(
        &s.label,
        s.kind,
        i18n::hints(),
        dpi,
        work.right - work.left,
        reveal,
        pulse,
    )?;
    let pos = POINT {
        x: work.left + (work.right - work.left - image.size.cx) / 2,
        y: work.top + (10. * dpi) as i32,
    };
    Some((pos, image))
}
fn run(rx: mpsc::Receiver<Event>) -> Option<()> {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let _runtime = render::Runtime::start()?;
    let mut highlight = Popup::new(w!("WinDive.TargetOverlay"))?;
    let mut bar = Popup::new(w!("WinDive.ActionOverlay"))?;
    let mut active: Option<Status> = None;
    let mut since = Instant::now();
    let mut listening = false;
    let mut last_frame = None;
    loop {
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    return None;
                }
                let _ = DispatchMessageW(&msg);
            }
        }
        match rx.recv_timeout(Duration::from_millis(if active.is_some() { 16 } else { 80 })) {
            Ok(Event::Clear) => {
                listening = false;
                bar.clear();
                highlight.clear();
                active = None;
            }
            Ok(Event::Show(mut s)) => {
                if s.kind == Kind::Done
                    && let Some(prev) = active
                        .as_ref()
                        .filter(|p| p.owner == s.owner && p.physical == s.physical)
                {
                    s.target = prev.target;
                    s.anchor = prev.anchor;
                }
                if active.is_none() {
                    since = Instant::now();
                }
                listening |= s.kind == Kind::Listening;
                last_frame = None;
                highlight.replace(s.target.and_then(|m| {
                    let (work,dpi)=monitor(m.origin())?;
                    if s.kind==Kind::Answer && !matches!(m,Mark::Ring(..)) && !crate::drive::private_text(&s.label){
                        let caption:String=s.label.split_whitespace().take(5).collect::<Vec<_>>().join(" ").chars().take(32).collect();
                        Surface::annotated(m,dpi,&caption,work)
                    }else{ Surface::mark(m,dpi) }
                }));
                active = Some(s);
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => return None,
            Err(_) => (),
        }
        let Some(s) = active.as_mut() else { continue };
        let age = s.at.elapsed().as_millis();
        let ttl = match s.kind {
            Kind::Listening => u128::MAX,
            Kind::Thinking | Kind::Topic(_) | Kind::Idle => 30000,
            Kind::Done => 1500,
            Kind::Status => 2200,
            Kind::Answer => 5000,
        };
        let interrupted = s.physical == u64::MAX
            || s.physical != user_input_count()
            || s.input.is_some_and(|stamp| Some(stamp) != last_input())
            || unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) } < 0;
        if interrupted || age >= ttl && !listening {
            bar.clear();
            highlight.clear();
            active = None;
            continue;
        }
        if age >= ttl {
            s.kind = Kind::Listening;
            s.label.clear();
            s.at = Instant::now();
            s.input = None;
            s.target = None;
            highlight.clear();
            last_frame = None;
        }
        let remaining = ttl.saturating_sub(age) as f32;
        let ease = |v: f32| {
            let p = v.clamp(0., 1.);
            p * p * (3. - 2. * p)
        };
        let reveal = if let Kind::Topic(start)=s.kind {
            ease(start.elapsed().as_millis().saturating_sub(1500) as f32 /165.)
        } else if s.kind.compact() {
            0.
        } else {
            ease((age as f32 / 165.).min(remaining / 175.))
        };
        // Only the tiny active indicator repaints at rest (8 fps). Static
        // labels reuse their original DIB throughout the hold interval.
        let tick = if matches!(s.kind, Kind::Listening | Kind::Thinking | Kind::Topic(_)) {
            (age / 125) % 12
        } else {
            0
        };
        let frame = ((reveal * 255.).round() as u8, tick);
        if last_frame != Some(frame) {
            let pulse = 0.5 - 0.5 * (tick as f32 * std::f32::consts::TAU / 12.).cos();
            bar.replace(capsule(s, reveal, pulse));
            last_frame = Some(frame);
        }
        let fade = if listening { 1. } else { remaining / 175. };
        let progress = (since.elapsed().as_millis() as f32 / 130.).min(fade);
        let alpha = (255. * ease(progress)) as u8;
        bar.present(0, 0, alpha)?;
        if s.target.is_some() {
            if s.owner == crate::scene::window()
                && let (Some(old), Some(r)) = (s.anchor, owner_rect(s.owner))
            {
                highlight.present(r.left - old.left, r.top - old.top, alpha)?;
            } else {
                highlight.clear();
                s.target = None;
            }
        }
    }
}

#[cfg(test)]
mod tests;
