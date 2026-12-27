//! The message and target are click-through. Only the session strip is interactive.
//! All three layers require capture exclusion.
use crate::i18n::{self, Key};
use crate::platform::win::{monitor::user_input_count, probe};
use std::{
    sync::{Mutex, mpsc, atomic::{AtomicU64, Ordering}},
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
            Input::KeyboardAndMouse::{GetAsyncKeyState, GetLastInputInfo, LASTINPUTINFO, VK_ESCAPE, VK_LBUTTON},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

mod render;
#[cfg(test)]
pub(crate) use render::showcase::ui_sheet;
use render::{Surface, ribbon};
#[derive(Clone, Copy, Debug, PartialEq)]
pub enum Mark {
    Rect(BoxPx),
    Ring(i32, i32),
    Arrow(i32, i32),
    Drag((i32,i32),(i32,i32)),
}
impl Mark {
    fn origin(self) -> POINT {
        let (x, y) = match self {
            Self::Rect([l, t, r, b]) => ((l + r) / 2, (t + b) / 2),
            Self::Ring(x, y) | Self::Arrow(x, y) | Self::Drag((x,y),_) => (x, y),
        };
        POINT { x, y }
    }
}
#[derive(Clone, Copy, PartialEq)]
enum Kind {
    Idle,
    Listening,
    Thinking,
    #[cfg(test)]
    Topic(Instant),
    Status,
    Done,
    Answer,
    Coach,
}
const DONE_MS:u64=3300;
const STATUS_MS:u64=4500;
pub(crate) fn answer_ms(label:&str)->u64 {
    5000 + 60 * label.chars().take(150).count() as u64
}
impl Kind {
    fn lifetime(self, label:&str)->u128 {
        match self {
            Self::Listening | Self::Coach => u128::MAX,
            Self::Thinking | Self::Idle => 30000,
            #[cfg(test)]
            Self::Topic(_) => 30000,
            Self::Done => DONE_MS.into(),
            Self::Status => STATUS_MS.into(),
            Self::Answer => answer_ms(label).into(),
        }
    }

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
static PRESENTED: AtomicU64 = AtomicU64::new(0);
static OVERLAY_TID: std::sync::atomic::AtomicU32 = std::sync::atomic::AtomicU32::new(0);
fn wake_overlay() {
    let tid = OVERLAY_TID.load(Ordering::Acquire);
    if tid != 0 {
        unsafe { let _ = PostThreadMessageW(tid, WM_APP + 1, WPARAM(0), LPARAM(0)); }
    }
}
pub(super) fn presented() -> u64 {
    PRESENTED.load(Ordering::Relaxed)
}
static CHANNEL: Mutex<Option<mpsc::Sender<Event>>> = Mutex::new(None);
pub fn hide() {
    if let Ok(channel) = CHANNEL.try_lock()
        && let Some(tx) = channel.as_ref()
    {
        let _ = tx.send(Event::Clear);
        wake_overlay();
    }
}
pub fn show(owner: isize, label: impl Into<String>, target: Option<Mark>) {
    let label = label.into();
    let target = target.and_then(|mark| action_mark(mark, crate::settings::quiet()));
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
pub(crate) fn working(owner: isize, target: Option<Mark>) {
    let target = target.and_then(|mark| action_mark(mark, crate::settings::quiet()));
    post(owner, String::new(), target, Kind::Thinking);
}
fn last_input() -> Option<u32> {
    let mut info = LASTINPUTINFO {
        cbSize: size_of::<LASTINPUTINFO>() as u32,
        ..Default::default()
    };
    unsafe { GetLastInputInfo(&mut info).as_bool().then_some(info.dwTime) }
}
pub fn answer(owner: isize, text: &str, mark: Option<Mark>) {
    let label = if crate::drive::private_display(text) {
        i18n::bi("Private answer hidden","Личный ответ скрыт").to_owned()
    } else {
        text.split_whitespace().collect::<Vec<_>>().join(" ")
    };
    post(owner, label, mark, Kind::Answer);
}
// Static, opt-in microphone instructions. Do not hide them on modifier
// release or pointer jitter. The coach cancels on loss of target focus.
pub(super) fn coach(owner: isize, text: &'static str) {
    post(owner, text.into(), None, Kind::Coach);
}
pub fn finish(owner: isize, _start: Instant) {
    post(owner, i18n::hint(Key::Done).to_owned(), None, Kind::Done);
}
fn post(owner: isize, label: String, target: Option<Mark>, kind: Kind) {
    if owner == 0 || owner != crate::scene::window() {
        return;
    }
    let anchor = owner_rect(owner);
    let target = target.and_then(|m| bounded_mark(m, anchor));
    let status = Status {
        owner,
        anchor,
        physical: user_input_count(),
        input: (kind == Kind::Answer).then(last_input).flatten(),
        label,
        target,
        at: Instant::now(),
        kind,
    };
    // Never wait for a graphics thread. Recreate it after a lost display
    // or a failed affinity check instead of caching a dead sender forever.
    let Ok(mut channel) = CHANNEL.try_lock() else { return };
    let mut event = Event::Show(status);
    if let Some(tx) = channel.as_ref() {
        match tx.send(event) {
            Ok(()) => {
                wake_overlay();
                return;
            }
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
// Actions never draw boxes or labels, even when the optional click cue is on.
// Only a requested guide goes through answer() with a full target.
fn action_mark(mark: Mark, quiet: bool) -> Option<Mark> {
    if quiet { return None; }
    let p = mark.origin();
    Some(Mark::Ring(p.x, p.y))
}
fn bounded_mark(mark: Mark, owner: Option<RECT>) -> Option<Mark> {
    let Mark::Rect([l,t,r,b]) = mark else { return Some(mark); };
    let outer = owner?;
    if r<=l || b<=t || outer.right<=outer.left || outer.bottom<=outer.top { return None; }
    let (w,h)=(l.abs_diff(r),t.abs_diff(b));
    let area=u64::from(outer.right.abs_diff(outer.left))*u64::from(outer.bottom.abs_diff(outer.top));
    Some(if w>320 || h>120 || u64::from(w*h)*100>area.saturating_mul(12) {
        Mark::Ring(l.midpoint(r), t.midpoint(b))
    } else {mark})
}
#[test]
fn action_mark_is_quiet_and_guides_have_area_limits() {
    let window = Some(RECT{left:-900,top:0,right:100,bottom:500});
    let rect=Mark::Rect([-890,10,0,450]);
    assert_eq!(action_mark(rect,true),None);
    assert_eq!(action_mark(rect,false),Some(Mark::Ring(-445,230)));
    assert_eq!(bounded_mark(rect, window),Some(Mark::Ring(-445,230)));
    let small=Mark::Rect([-200,90,-50,190]);
    assert_eq!(bounded_mark(small,window), Some(small));
    assert!(matches!(bounded_mark(small,Some(RECT{left:-250,top:0,right:0,bottom:250})),Some(Mark::Ring(..))));
}
struct Indicator {
    owner: isize,
    anchor: RECT,
    mark: Mark,
    label: String,
    at: Instant,
    last: Option<(i32,i32,u32)>,
    duration_ms: u128,
    flight: Option<POINT>,
}
impl Indicator {
    fn new(status: &Status) -> Option<Self> {
        let mark = status.target?;
        let answer = status.kind == Kind::Answer;
        let label = if answer {
            let here = i18n::bi("Here", "Здесь");
            let text = &status.label;
            // No identifiers, links, addresses or private values in a target caption.
            if !text.is_empty() && text != i18n::hint(Key::Here)
                && text.chars().all(|c| c.is_alphabetic() || " .,!?…«»–-".contains(c))
                && !crate::drive::private_text(text)
            {
                let short=text.split_whitespace().take(7).collect::<Vec<_>>().join(" ");
                short.chars().take(44).collect()
            } else {here.to_owned()}
        } else {String::new()};
        Some(Self {
            owner: status.owner, anchor: status.anchor?, mark, label, at:status.at, last:None,
            flight: None,
            duration_ms: if answer {answer_ms(&status.label).into()} else {360},
        })
    }

    fn pointer(&self) -> POINT {
        let p=match self.mark {Mark::Drag(_,(x,y))=>POINT{x,y}, _=>self.mark.origin()};
        match self.last {Some((dx,dy,_))=>POINT{x:p.x+dx,y:p.y+dy},None=>p}
    }
    fn update(&mut self, popup:&mut Popup) -> Option<()> {
        let age=self.at.elapsed().as_millis();
        if age>=self.duration_ms || self.owner!=crate::scene::window() {return None;}
        let r=owner_rect(self.owner)?;
        let dx=r.left-self.anchor.left;
        let dy=r.top-self.anchor.top;
        let travel=if self.flight.is_some(){render::FLIGHT_MS}else{0};
        let ms=age.min((render::REVEAL_MS+travel) as u128) as u32;
        if self.last!=Some((dx,dy,ms)) {
            let moved=match self.mark {
                Mark::Rect([l,t,r,b])=>Mark::Rect([l+dx,t+dy,r+dx,b+dy]),
                Mark::Ring(x,y)=>Mark::Ring(x+dx,y+dy),
                Mark::Arrow(x,y)=>Mark::Arrow(x+dx,y+dy),
                Mark::Drag((x,y),(u,v))=>Mark::Drag((x+dx,y+dy),(u+dx,v+dy)),
            };
            let (work,dpi)=monitor(moved.origin())?;
            let image=if let Some(from)=self.flight && ms<travel {
                Surface::flight(from,moved.origin(),dpi,ms)?
            } else {
                Surface::animated(moved,dpi,&self.label,work,ms-travel)?
            };
            popup.replace(Some(image));
            self.last=Some((dx,dy,ms));
        }
        let fade=((self.duration_ms-age) as f32 / 130.).min(1.);
        popup.present(0,0,(fade*255.) as u8)
    }
}

pub(super) const END_SESSION:u32=WM_APP+54;
pub(super) const POWER:u32=WM_APP+55;
static CONTROL_STATE:std::sync::atomic::AtomicU32=std::sync::atomic::AtomicU32::new(0);
// The capture thread reports one quantized peak, never samples or text.
static MIC_PEAK: std::sync::atomic::AtomicU8 = std::sync::atomic::AtomicU8::new(0);
fn mic_level(samples: &[i16]) -> u8 {
    let power = samples.iter().map(|&s| f32::from(s).powi(2)).sum::<f32>();
    let rms = (power / samples.len().max(1) as f32).sqrt();
    if rms < 85. { 0 } else { (1. + (rms / 85.).log2() * 1.5).min(10.) as u8 }
}
pub(super) fn microphone(samples: &[i16]) {
    if matches!(CONTROL_STATE.load(Ordering::Relaxed), 2 | 3 | 7 | 8) {
        MIC_PEAK.fetch_max(mic_level(samples), Ordering::Relaxed);
    }
}

#[test]
fn meter_follows_audio_and_rests_in_silence() {
    assert_eq!(mic_level(&[0; 480]), 0);
    assert_eq!(mic_level(&[30; 480]), 0);
    assert!(mic_level(&[200; 480]) > 0);
    assert!(mic_level(&[200; 480]) < mic_level(&[2000; 480]));
    assert_eq!(mic_level(&[i16::MIN; 480]), 10);
}

static CONTROL_OWNER:std::sync::atomic::AtomicIsize=std::sync::atomic::AtomicIsize::new(0);
pub(super) fn controls(hwnd:HWND,state:u32) {
    CONTROL_OWNER.store(hwnd.0 as isize,Ordering::Release);
    CONTROL_STATE.store(state,Ordering::Release);
    if state == 0 {
        crate::platform::win::monitor::clear_dictation_panel();
        crate::platform::win::monitor::clear_dictation_grip();
    }
    wake_overlay();
}
fn control_action(x:i32,width:i32)->u32 {
    if !(0..width).contains(&x) { return 0; }
    let x=x*ribbon::WIDTH/width.max(1);
    if x<ribbon::STOP-21 || x>=ribbon::CLOSE+16 {crate::ui::RESTORE_MAIN}
    else if x<(ribbon::STOP+ribbon::CLOSE)/2 {END_SESSION} else {POWER}
}
#[test]
fn controls_scale_without_overlapping() {
    for w in [254,318,381,508]{
        assert_eq!(control_action(w/3,w),crate::ui::RESTORE_MAIN);
        assert_eq!(control_action(w*ribbon::STOP/ribbon::WIDTH,w),END_SESSION);
        assert_eq!(control_action(w*ribbon::CLOSE/ribbon::WIDTH,w),POWER);
    }
}
#[derive(Clone,Copy)]
struct Press {
    cursor: POINT,
    anchor: POINT,
    dpi: f32,
    action: u32,
    dragged: bool,
    last: Option<POINT>,
}
thread_local! {
    static PRESS: std::cell::Cell<Option<Press>> = const { std::cell::Cell::new(None) };
    static VISIBLE_ANCHOR: std::cell::Cell<POINT> = const { std::cell::Cell::new(POINT{x:0,y:0}) };
    static DROPPED: std::cell::Cell<Option<POINT>> = const { std::cell::Cell::new(None) };
}
impl Press {
    fn released(self, action:u32)->bool {
        !self.dragged && action!=0 && action==self.action
    }
    fn drag(mut self, cursor:POINT)->Self {
        let (dx,dy)=(cursor.x-self.cursor.x,cursor.y-self.cursor.y);
        self.dragged |= (self.action==0 || self.action==crate::ui::RESTORE_MAIN)
            && dx.abs().max(dy.abs()) >= (4.*self.dpi).ceil() as i32;
        if self.dragged {
            self.last=Some(POINT{x:self.anchor.x+dx,y:self.anchor.y+dy});
        }
        self
    }
}

fn grip(width:i32,dpi:f32)->RECT {
    let px=|v:f32|(v*dpi).round() as i32;
    let cx=px(34.).min(width/2);
    RECT{left:cx-px(13.),top:px(17.),right:cx+px(13.),bottom:px(45.)}
}

fn place_grip(popup: &mut Popup, pos: POINT, width: i32, dpi: f32) {
    let r=grip(width,dpi);
    let p=POINT{x:pos.x+r.left,y:pos.y+r.top};
    let (w,h)=(r.right-r.left,r.bottom-r.top);
    if let Some((origin,image))=popup.frame.as_mut() && image.size.cx==w && image.size.cy==h {
        *origin=p;
    } else {
        popup.replace(Surface::grip(w,h).map(|image|(p,image)));
    }
}

fn cursor() -> Option<POINT> {
    let mut pt=POINT::default();
    unsafe {GetCursorPos(&mut pt).ok()?;}
    Some(pt)
}

unsafe extern "system" fn action_proc(h:HWND,msg:u32,wp:WPARAM,lp:LPARAM)->LRESULT {
    gesture_proc(h,msg,wp,lp,true)
}

unsafe extern "system" fn message_proc(h:HWND,msg:u32,wp:WPARAM,lp:LPARAM)->LRESULT {
    gesture_proc(h,msg,wp,lp,false)
}

thread_local! {
    static HOVER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}
fn gesture_proc(h:HWND,msg:u32,wp:WPARAM,lp:LPARAM,ribbon:bool)->LRESULT{
    match msg {
        WM_NCHITTEST=>LRESULT(HTCLIENT as isize),
        WM_MOUSEMOVE if ribbon => {
            use windows::Win32::UI::Input::KeyboardAndMouse::*;
            if !HOVER.get() {
                let mut watch=TRACKMOUSEEVENT{cbSize:size_of::<TRACKMOUSEEVENT>() as u32,dwFlags:TME_LEAVE,hwndTrack:h,dwHoverTime:0};
                HOVER.set(unsafe{TrackMouseEvent(&mut watch)}.is_ok());
            }
            LRESULT(0)
        }
        windows::Win32::UI::Controls::WM_MOUSELEAVE if ribbon => {HOVER.set(false); LRESULT(0)}
        WM_SETCURSOR if !ribbon => unsafe {
            if let Ok(icon)=LoadCursorW(None,IDC_SIZEALL) {
                SetCursor(Some(icon));
                LRESULT(1)
            } else { LRESULT(0) }
        },
        WM_MOUSEACTIVATE=>LRESULT(MA_NOACTIVATE as isize),
        WM_CANCELMODE | WM_CAPTURECHANGED=>{ PRESS.set(None); LRESULT(0) }
        WM_LBUTTONDOWN | WM_LBUTTONUP=>unsafe {
            let previous=PRESS.take();
            let mut rect=RECT::default();
            let owner=HWND(CONTROL_OWNER.load(Ordering::Acquire) as *mut _);
            if GetClientRect(h,&mut rect).is_ok(){
                let x=lp.0 as i16 as i32;
                let y=(lp.0>>16) as i16 as i32;
                let action=if ribbon {control_action(x,rect.right)} else {0};
                let dpi=GetDpiForWindow(h).max(96) as f32/96.;
                if msg==WM_LBUTTONDOWN
                    && (!ribbon || CONTROL_STATE.load(Ordering::Acquire)!=0)
                    && let Some(cursor)=cursor() {
                    let _ = windows::Win32::UI::Input::KeyboardAndMouse::SetCapture(h);
                    PRESS.set(Some(Press{cursor,anchor:VISIBLE_ANCHOR.get(),dpi,action,dragged:false,last:None}));
                } else if msg==WM_LBUTTONUP && let Some(press)=previous {
                    let press=cursor().map_or(press,|pt|press.drag(pt));
                    if let Some(pos)=press.last {
                        DROPPED.set(Some(pos));
                    } else if ribbon && !owner.is_invalid() && (0..rect.bottom).contains(&y) && press.released(action) {
                        let _=PostMessageW(Some(owner),action,WPARAM(0),LPARAM(0));
                    }
                }
            }
            if msg == WM_LBUTTONUP {
                let _ = windows::Win32::UI::Input::KeyboardAndMouse::ReleaseCapture();
            }
            LRESULT(0)
        },
        _=>unsafe{DefWindowProcW(h,msg,wp,lp)}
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
        crate::platform::win::monitor::clear_dictation_grip();
        unsafe {
            let _ = DestroyWindow(self.h);
        }
    }
}
impl Popup {
    fn new(class: windows::core::PCWSTR) -> Option<Self> { Self::create(class,false) }
    fn message(class: windows::core::PCWSTR) -> Option<Self> {
        Self::build(class,Some(message_proc))
    }
    fn create(class: windows::core::PCWSTR, interactive:bool) -> Option<Self> {
        Self::build(class,interactive.then_some(action_proc))
    }
    fn build(class: windows::core::PCWSTR, input: WNDPROC) -> Option<Self> {
        unsafe {
            let instance = GetModuleHandleW(None).ok()?;
            let wc = WNDCLASSW {
                lpfnWndProc: input.or(Some(proc)),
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
                if input.is_some() {WINDOW_EX_STYLE(FLAGS.0 & !WS_EX_TRANSPARENT.0)} else {FLAGS},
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
        crate::platform::win::monitor::clear_dictation_grip();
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
        PRESENTED.fetch_add(1, Ordering::Relaxed);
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
fn bounded(work:RECT,w:i32,h:i32,pos:POINT)->POINT {
    POINT{x:pos.x.clamp(work.left,(work.right-w).max(work.left)),
          y:pos.y.clamp(work.top,(work.bottom-h).max(work.top))}
}

// Reserve space for expanding text so the buttons don't move during a reply.
fn auto_position(work:RECT, owner:Option<RECT>, w:i32, h:i32, dpi:f32)->POINT {
    let gap=(12.*dpi) as i32;
    let home=bounded(work,w,h,POINT{x:(work.left+work.right-w)/2,y:work.top+gap});
    let Some(r)=owner else {return home};
    if r.bottom<=work.top || r.top>=home.y+(174.*dpi) as i32 {return home;}
    for width in [w.max(((render::MAX_MESSAGE_WIDTH+2.*render::BUBBLE_INSET)*dpi) as i32),w] {
        let mid=home.x+w/2;
        if mid+width/2+gap<=r.left || mid-width/2-gap>=r.right {return home;}
        let left=r.left-work.left;
        let right=work.right-r.right;
        if left.max(right)>=width+2*gap {
            let center=if left>right {work.left+left/2} else {work.right-right/2};
            return bounded(work,w,h,POINT{x:center-w/2,y:home.y});
        }
    }
    home
}

// Position by the visible outlines. The transparent margins belong to their shadows.
const RIBBON_GAP: f32 = 8.;
const PAIR_HEIGHT: f32 = 250.;
const RIBBON_INSET: f32 = 8.;

fn message_position(work: RECT, origin: POINT, strip_width: i32, width: i32, dpi: f32) -> POINT {
    POINT {
        x: (origin.x+(strip_width-width)/2).clamp(work.left,(work.right-width).max(work.left)),
        y: origin.y + (ribbon::BODY_BOTTOM*dpi).round() as i32
            + (RIBBON_GAP*dpi).round() as i32 - (render::BUBBLE_INSET*dpi).round() as i32,
    }
}

fn pair_position(work: RECT, pos: POINT, strip_width: i32, dpi: f32, caption: Option<RECT>) -> POINT {
    let height = (PAIR_HEIGHT*dpi).ceil() as i32;
    let pos = bounded(work,strip_width,height,pos);
    let Some(title) = caption else { return pos; };
    // Reserve the largest message from the start, so a growing answer cannot
    // move the buttons and a new foreground window cannot move them sideways.
    let widest = (((render::MAX_MESSAGE_WIDTH+2.*render::BUBBLE_INSET)*dpi).ceil() as i32)
        .min(work.right-work.left);
    let message = message_position(work,pos,strip_width,widest,dpi);
    if message.x >= title.right || message.x+widest <= title.left
        || pos.y >= title.bottom || pos.y+height <= title.top {
        return pos;
    }
    if title.bottom+height <= work.bottom {
        POINT {y:title.bottom,..pos}
    } else if title.top-height >= work.top {
        POINT {y:title.top-height,..pos}
    } else {
        pos
    }
}

fn anchor_path() -> Option<std::path::PathBuf> {
    let local=std::path::PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    local.is_absolute().then(||local.join(r"WinDive\overlay-position-v1.json"))
}

fn read_anchor() -> Option<POINT> {
    use std::io::Read;
    let path=anchor_path()?;
    let mut bytes=Vec::new();
    std::fs::File::open(path).ok()?.take(64).read_to_end(&mut bytes).ok()?;
    let (x,y)=serde_json::from_slice::<(i32,i32)>(&bytes).ok()?;
    ((-100_000..=100_000).contains(&x) && (-100_000..=100_000).contains(&y)).then_some(POINT{x,y})
}

fn save_anchor(anchor: POINT) {
    let Some(path)=anchor_path() else { return; };
    let Ok(run)=crate::runtime_tmp::Run::new() else { return; };
    let temporary=run.path().join("overlay-position-v1.json");
    if let Ok(bytes)=serde_json::to_vec(&(anchor.x,anchor.y))
        && std::fs::write(&temporary,bytes).is_ok() {
        let _=std::fs::rename(temporary,path);
    }
}

fn refresh_strip(state: u32, rendered: u32, pressed: bool) -> bool {
    state != rendered && (state == 0 || !pressed)
}

#[cfg(test)]
fn capsule(s:&Status,reveal:f32,pulse:f32)->Option<(POINT,Surface)>{
    with_progress(s,reveal,pulse,"",0.,monitor(POINT::default())?)
}
fn with_progress(s:&Status,reveal:f32,pulse:f32,line:&str,fade:f32,(work,dpi):(RECT,f32))->Option<(POINT,Surface)> {
    let image = Surface::progress_bubble(
        &s.label,
        s.kind,
        i18n::hints(),
        dpi,
        ((work.right - work.left) as f32 * 0.78).round() as i32,
        ((work.bottom - work.top) as f32 * 0.72).round() as i32,
        reveal,
        pulse,
        line, fade,
    )?;
    let pos = POINT {
        x: work.left + (work.right - work.left - image.size.cx) / 2,
        y: work.top + (10. * dpi) as i32,
    };
    Some((pos, image))
}
// Read Windows app theme from Registry instead of GetPixel(GetDC(None)).
// GetPixel on the desktop DC forces a synchronous DWM GPU->CPU stall every call.
fn apps_light_theme() -> bool {
    use windows::Win32::System::Registry::*;
    let mut value = 1u32;
    let mut size = 4u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Themes\Personalize"),
            w!("AppsUseLightTheme"),
            RRF_RT_REG_DWORD,
            None,
            Some((&raw mut value).cast()),
            Some(&mut size),
        )
        .is_ok()
            && value != 0
    }
}

fn run(rx: mpsc::Receiver<Event>) -> Option<()> {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        OVERLAY_TID.store(windows::Win32::System::Threading::GetCurrentThreadId(), Ordering::Release);
    }
    struct ClearTid;
    impl Drop for ClearTid {
        fn drop(&mut self) {
            OVERLAY_TID.store(0, Ordering::Release);
            crate::platform::win::monitor::clear_dictation_panel();
            crate::platform::win::monitor::clear_dictation_grip();
        }
    }
    let _tid_guard = ClearTid;
    let _runtime = render::Runtime::start()?;
    let mut highlight = Popup::new(w!("WinDive.TargetOverlay"))?;
    let mut bar = Popup::new(w!("WinDive.ActionOverlay"))?;
    // A separate tiny hit region keeps the entire message and every
    // target mark natively click-through across application threads.
    let mut grab = Popup::message(w!("WinDive.MessageGrip"))?;
    let mut controls=Popup::create(w!("WinDive.SessionActions"),true);
    let mut rendered=0;
    let mut changed=Instant::now();
    let mut wing=0f32;
    let mut hover=false;
    let mut meter = 0u8;
    let mut phase = 0f32;
    let mut light=false;
    let mut tone=None;
    let mut sampled = Instant::now();
    let mut pinned=read_anchor();
    let mut display=None;
    let mut released=false;
    let mut active: Option<Status> = None;
    let mut indicator: Option<Indicator> = None;
    let mut since = Instant::now();
    let mut listening = false;
    let mut last_frame = None;
    loop {
        let mut had_event = false;
        loop {
            match rx.try_recv() {
                Ok(Event::Clear) => {
                    had_event = true;
                    listening = false;
                    bar.clear();
                    grab.clear();
                    highlight.clear();
                    active = None;
                    indicator = None;
                }
                Ok(Event::Show(s)) => {
                    had_event = true;
                    // A listening heartbeat is not a new command. Let the message finish.
                    if s.kind==Kind::Listening && active.as_ref().is_some_and(|prev:&Status|
                        matches!(prev.kind,Kind::Answer|Kind::Coach|Kind::Done|Kind::Status)
                        && prev.at.elapsed().as_millis()<prev.kind.lifetime(&prev.label)) {
                        listening=true;
                        continue;
                    }
                    if active.is_none() {
                        since = Instant::now();
                    }
                    listening |= s.kind == Kind::Listening;
                    last_frame = None;
                    // A new planner status must not interrupt a stroke in progress.
                    if s.target.is_some() {
                        let from=indicator.as_ref().filter(|old|old.owner==s.owner && old.at.elapsed().as_millis()<old.duration_ms)
                            .map(Indicator::pointer);
                        indicator = Indicator::new(&s);
                        if let Some(next)=indicator.as_mut() {
                            let target=next.mark.origin();
                            next.flight=from.filter(|p|p.x.abs_diff(target.x).max(p.y.abs_diff(target.y))>18);
                        }
                    } else if matches!(s.kind,Kind::Listening|Kind::Idle|Kind::Status|Kind::Answer|Kind::Thinking) || active.as_ref().is_some_and(|prev|prev.physical!=s.physical) {
                        indicator=None;
                    }
                    if indicator.is_none() {highlight.clear();}
                    active = Some(s);
                }
                Err(mpsc::TryRecvError::Disconnected) => return None,
                Err(mpsc::TryRecvError::Empty) => break,
            }
        }
        unsafe {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    return None;
                }
                let _ = DispatchMessageW(&msg);
            }
        }
        let mut dropped=DROPPED.take();
        if let Some(press)=PRESS.take() {
            let held=unsafe {GetAsyncKeyState(VK_LBUTTON.0 as i32)<0};
            if held {
                let press=cursor().map_or(press,|pt|press.drag(pt));
                if let Some(pos)=press.last { pinned=Some(pos); }
                PRESS.set(Some(press));
            } else if !released {
                // Pump a pending button-up before treating an outside release
                // as the end of the gesture.
                PRESS.set(Some(press));
            } else if press.last.is_some() {
                dropped=press.last;
            }
            released=!held;
        } else {
            released=false;
        }
        if let Some(point)=dropped {
            let (work,_)=monitor(point)?;
            let point=bounded(work,1,1,point);
            pinned=Some(point);
            save_anchor(point);
        }
        let state=CONTROL_STATE.load(Ordering::Acquire);
        let placement=monitor(pinned.unwrap_or_default())?;
        let (work,dpi)=placement;
        let moved=display != Some(placement);
        if moved {
            display=Some(placement);
            last_frame=None;
        }
        let pressed=PRESS.get().is_some();
        if (refresh_strip(state,rendered,pressed) || moved && state!=0)
            && let Some(panel)=controls.as_mut() {
            if state!=rendered {
                changed=Instant::now();
                if state==0 { HOVER.set(false); }
                wing=0.;
                hover=false;
            }
            rendered=state;
            meter=0;
            tone=None;
            MIC_PEAK.store(0, Ordering::Relaxed);
            if state==0 {
                panel.clear();
                crate::platform::win::monitor::clear_dictation_panel();
            } else if let Some(image)=Surface::floating(state,i18n::ui(),dpi,0,phase,wing,hover,light) {
                let w=image.size.cx;
                let pos=if let Some(point)=pinned {
                    POINT{x:point.x-(40.*dpi).round() as i32,y:point.y-(RIBBON_INSET*dpi).round() as i32}
                } else {
                    panel.frame.as_ref().map(|(pos,_)|*pos).unwrap_or_else(||
                        auto_position(work,owner_rect(crate::scene::window()),(80.*dpi).round() as i32,image.size.cy,dpi))
                };
                panel.replace(Some((pair_position(work,pos,w,dpi,None),image)));
            }
            last_frame=None;
        }
        let over=state!=0 && (HOVER.get() || pressed);
        let show=state!=0 && (over || changed.elapsed()<Duration::from_millis(1150));
        let target=if show {1.} else {0.};
        let animate=wing!=target || hover!=over;
        let peek_level=MIC_PEAK.load(Ordering::Relaxed);
        let interval=if animate {
            Duration::from_millis(33)
        } else if peek_level>0 || meter>0 {
            Duration::from_millis(90)
        } else {
            Duration::from_millis(200)
        };
        if rendered==state && state!=0 && (animate || sampled.elapsed()>=interval) {
            let dt=sampled.elapsed().as_secs_f32();
            sampled=Instant::now();
            let next=(wing+(target-wing).clamp(-dt*7.,dt*7.)).clamp(0.,1.);
            let raw=MIC_PEAK.swap(0,Ordering::Relaxed);
            let level=(raw/2).max(meter.saturating_sub(1));
            phase=(phase+dt.min(0.25)*(1.15+level as f32*0.28))%std::f32::consts::TAU;
            if let Some(panel)=controls.as_mut()
                && let Some((_,image))=panel.frame.as_mut() {
                if tone.is_none_or(|t:Instant| t.elapsed()>=Duration::from_secs(5)) {
                    light=apps_light_theme();
                    tone=Some(Instant::now());
                }
                let frame=Surface::floating(state,i18n::ui(),dpi,level*2,phase,next*next*(3.-2.*next),over,light)?;
                *image=frame;
                panel.last=None;
                meter=level;
                wing=next;
                hover=over;
            }
        }
        let mut strip=None;
        if let Some(panel)=controls.as_mut() && let Some((origin,image))=panel.frame.as_mut() {
            let (w, h) = (image.size.cx, image.size.cy);
            if let Some(point)=pinned {
                *origin=POINT{x:point.x-(40.*dpi).round() as i32,y:point.y-(RIBBON_INSET*dpi).round() as i32};
            }
            *origin=pair_position(work,*origin,w,dpi,None);
            let origin=*origin;
            if panel.present(0,0,255).is_some() {
                let hit_w = if over { w } else if wing > 0. { (262.*dpi) as i32 } else { (76.*dpi) as i32 };
                crate::platform::win::monitor::dictation_panel_rect(origin.x, origin.y, origin.x + hit_w, origin.y + h);
                VISIBLE_ANCHOR.set(POINT{x:origin.x+(40.*dpi).round() as i32,y:origin.y+(RIBBON_INSET*dpi).round() as i32});
                strip=Some((work,dpi,origin,w));
            }
        }
        if let Some(s) = active.as_mut() {
            if pressed || dropped.is_some() {
                // Leave the informational bubble under the current drag. The
                // input hook still stops real desktop actions on physical motion.
                s.physical=user_input_count();
                s.input=s.input.and_then(|_|last_input());
            }
            let age = s.at.elapsed().as_millis();
            let ttl = s.kind.lifetime(&s.label);
            let interrupted = (s.kind != Kind::Coach && (// Standalone MCP hints outlive the previous action monitor.
                // LastInputInfo still cancels on actual input while the hook is detached.
                (s.physical == u64::MAX && s.input.is_none())
                || s.physical != user_input_count()
                || s.input.is_some_and(|stamp| Some(stamp) != last_input())))
                || unsafe { GetAsyncKeyState(VK_ESCAPE.0 as i32) } < 0;
            if interrupted || age >= ttl && !listening && !pressed {
                bar.clear();
                grab.clear();
                highlight.clear();
                active = None;
                indicator = None;
            } else {
                if age >= ttl && !pressed {
                    s.kind = Kind::Listening;
                    s.label.clear();
                    s.at = Instant::now();
                    s.input = None;
                    s.target = None;
                    indicator = None;
                    highlight.clear();
                    last_frame = None;
                }
                let remaining = if pressed { ttl } else { ttl.saturating_sub(age) } as f32;
                let ease = |v: f32| {
                    let p = v.clamp(0., 1.);
                    p * p * (3. - 2. * p)
                };
                let reveal = if s.kind.compact() { 0. }
                    else { ease((age as f32 / 90.).min(remaining / 130.)) };
                // Static while idle. Only active planning animates the dots.
                let tick = if s.kind == Kind::Thinking && age < 1500 { (age / 125) % 12 } else { 0 };
                let frame = ((reveal * 255.).round() as u8, tick);
                if last_frame != Some(frame) {
                    let pulse = 0.5 - 0.5 * (tick as f32 * std::f32::consts::TAU / 12.).cos();
                    if strip.is_none() || !s.kind.compact() {
                        bar.replace(with_progress(s,reveal,pulse,"",0.,placement));
                    }
                    last_frame = Some(frame);
                }
                let fade = if listening { 1. } else { remaining / 130. };
                let progress = (since.elapsed().as_millis() as f32 / 80.).min(fade);
                let alpha = (255. * ease(progress)) as u8;
                if strip.is_some() && s.kind.compact() {
                    bar.clear();
                    grab.clear();
                } else {
                    if let Some((pos,image))=bar.frame.as_mut() {
                        let (w,h)=(image.size.cx,image.size.cy);
                        if let Some((work,dpi,origin,strip_width))=strip {
                            let mut p=message_position(work,origin,strip_width,w,dpi);
                            if p.y + h > work.bottom {
                                let above = origin.y + (RIBBON_INSET*dpi).round() as i32
                                    - (RIBBON_GAP*dpi).round() as i32 - h + (render::BUBBLE_INSET*dpi).round() as i32;
                                p.y = if above >= work.top { above } else { (work.bottom - h).max(work.top) };
                            }
                            *pos=p;
                        } else {
                            let inset=(render::BUBBLE_INSET*dpi).round() as i32;
                            let point=pinned.unwrap_or(POINT{x:(work.left+work.right)/2,y:work.top+(10.*dpi) as i32+inset});
                            *pos=bounded(work,w,h,POINT{x:point.x-w/2,y:point.y-inset});
                            VISIBLE_ANCHOR.set(POINT{x:pos.x+w/2,y:pos.y+inset});
                        }
                    }
                    if bar.present(0,0,alpha).is_none() {
                        bar.clear();
                        grab.clear();
                    } else if alpha>=64 && let Some((pos,image))=bar.frame.as_ref() {
                        place_grip(&mut grab,*pos,image.size.cx,dpi);
                        if grab.present(0,0,255).is_some() {
                            if let Some((gp, gimg)) = grab.frame.as_ref() {
                                crate::platform::win::monitor::dictation_grip_rect(gp.x, gp.y, gp.x + gimg.size.cx, gp.y + gimg.size.cy);
                            }
                        } else {
                            grab.clear();
                        }
                    } else {
                        grab.clear();
                    }
                }
                if indicator.as_mut().is_some_and(|mark| mark.update(&mut highlight).is_none()) {
                    highlight.clear();
                    indicator = None;
                }
            }
        }
        // Wake IMMEDIATELY on any Win32 click/drag/thread message (0ms lag!),
        // and sleep cleanly at adaptive pace (<=1% CPU active, 0% idle).
        if !had_event {
            let wait_ms = if animate || active.as_ref().is_some_and(|s| !s.kind.compact() && s.at.elapsed().as_millis() < 120) {
                16
            } else if PRESS.get().is_some() {
                16
            } else if active.is_some() || indicator.is_some() {
                45
            } else if state != 0 {
                if meter > 0 { 90 } else { 200 }
            } else {
                500
            };
            unsafe {
                let _ = MsgWaitForMultipleObjectsEx(None, wait_ms, QS_ALLINPUT, MWMO_INPUTAVAILABLE);
            }
        }
    }
}

#[cfg(test)]
mod tests;

#[test]
fn adaptive_message_time_is_bounded(){
    assert_eq!(answer_ms("ёж"),5120);
    assert_eq!(answer_ms(&"я".repeat(500)),14000);
    assert!(Kind::Coach.lifetime("")>90_000);
    assert!(DONE_MS>=3000 && STATUS_MS>=4000);
}
