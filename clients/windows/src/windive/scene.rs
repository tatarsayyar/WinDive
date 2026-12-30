//! A single UIA apartment per session. Keep only the most recent visible control tree.
//! Slow providers never block microphone capture or cause retries of an input action.
use crate::platform::win::{
    ax::{LiveAction, LiveControl, LiveTree},
    monitor::user_input_count,
    probe,
};
use std::{
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, AtomicU64, Ordering::SeqCst},
        mpsc::{self, RecvTimeoutError, SyncSender},
    },
    time::{Duration, Instant},
};
use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;

pub fn window() -> isize {
    unsafe { GetForegroundWindow().0 as isize }
}
#[derive(Clone)]
pub struct Frame {
    pub window: isize,
    pub pid: u32,
    pub born: u64,
    pub time: Instant,
    pub nodes: Vec<LiveControl>,
}
impl Frame {
    pub fn valid(&self) -> bool {
        window() == self.window
            && probe::pid_of(probe::hwnd(self.window)) == self.pid
            && probe::start_time(self.pid) == Some(self.born)
    }
    fn sample(tree: &mut LiveTree) -> Result<Self, String> {
        let w = window();
        let pid = probe::pid_of(probe::hwnd(w));
        if w == 0 || pid == std::process::id() {
            return Err("Выберите окно приложения".into());
        }
        let born = probe::start_time(pid).ok_or("Нет доступа к процессу")?;
        let time = Instant::now();
        let nodes = tree.snapshot(w)?;
        let f = Self {
            window: w,
            pid,
            born,
            time,
            nodes,
        };
        if !f.valid() {
            return Err("Окно сменилось".into());
        }
        Ok(f)
    }
}
#[derive(Clone)]
pub struct Guard {
    pub stop: Arc<AtomicBool>,
    pub generation: Arc<AtomicU64>,
    pub epoch: u64,
    pub physical: u64,
    pub view: Option<super::panorama::View>,
    pub window: isize,
}
impl Guard {
    pub fn valid(&self) -> bool {
        !self.stop.load(SeqCst)
            && self.generation.load(SeqCst) == self.epoch
            && self.physical != u64::MAX
            && self.physical == user_input_count()
            && self.window == window()
            && self.view.is_none_or(|v| v.valid())
    }
}
enum Request {
    Refresh(SyncSender<Result<Frame, String>>),
}
type ActRequest = (
    LiveControl,
    LiveAction,
    Guard,
    Instant,
    SyncSender<Result<bool, String>>,
);
pub struct Watcher {
    channel: SyncSender<Request>,
    action: SyncSender<ActRequest>,
    latest: Arc<Mutex<Option<Frame>>>,
}
pub(super) const BUSY: &str = "Элементы окна пока недоступны. Попробуйте команду «Покажи сетку».";
impl Watcher {
    pub fn new() -> Self {
        let (tx, rx) = mpsc::sync_channel(1);
        let (act_tx, act_rx) = mpsc::sync_channel::<ActRequest>(1);
        let latest = Arc::new(Mutex::new(None::<Frame>));
        let slot = latest.clone();
        // Separate background UIA crawler from interactive act/verify so a slow
        // TreeScope_Subtree scan never blocks or times out an immediate click/verify.
        let act_slot = latest.clone();
        let _ = std::thread::Builder::new().name("WinDive-UIA-Act".into()).spawn(move || {
            let Ok(_com) = super::Apartment::new() else { return };
            unsafe {
                let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            }
            let Ok(mut tree) = LiveTree::new() else { return };
            while let Ok((n, operation, guard, deadline, reply)) = act_rx.recv() {
                let valid = || Instant::now() < deadline && guard.valid();
                let answer = tree.perform(&n, operation, valid);
                if let Ok(mut slot) = act_slot.lock() {
                    *slot = None;
                }
                let _ = reply.send(answer);
            }
        });
        std::thread::spawn(move || {
            let Ok(_com) = super::Apartment::new() else { return };
            unsafe {
                let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
            }
            let Ok(mut tree) = LiveTree::new() else { return };
            let mut quiet = 0u32;
            loop {
                let wait = Duration::from_millis(if quiet < 6 { 180 } else { 650 });
                let req = match rx.recv_timeout(wait) {
                    Ok(Request::Refresh(reply)) => Some(reply),
                    Err(RecvTimeoutError::Timeout) => None,
                    Err(RecvTimeoutError::Disconnected) => return,
                };
                let read = Frame::sample(&mut tree);
                if let Ok(mut slot) = slot.lock() {
                    let stable = match (slot.as_ref(), read.as_ref()) {
                        (Some(a), Ok(b)) => a.window == b.window && a.nodes == b.nodes,
                        (None, Err(_)) => true,
                        _ => false,
                    };
                    quiet = if stable { quiet.saturating_add(1) } else { 0 };
                    *slot = read.as_ref().ok().cloned();
                }
                if let Some(tx) = req {
                    let _ = tx.send(read);
                }
            }
        });
        Self { channel: tx, action: act_tx, latest }
    }
    pub fn cached(&self) -> Option<Frame> {
        self.latest
            .lock()
            .ok()?
            .clone()
            .filter(|f| f.valid() && f.time.elapsed() < Duration::from_millis(220))
    }
    pub fn read(&self, timeout: u64) -> Result<Frame, String> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.channel.try_send(Request::Refresh(tx)).map_err(|_| BUSY)?;
        rx.recv_timeout(Duration::from_millis(timeout)).map_err(|_| BUSY)?
    }
    pub fn act(&self, n: LiveControl, focus: bool, g: Guard) -> Result<bool, String> {
        let action = if focus { LiveAction::Focus } else { LiveAction::Activate };
        self.request(n, action, g)
    }
    pub fn verify(&self, n: &LiveControl, g: &Guard) -> Result<(), String> {
        self.request(n.clone(), LiveAction::Verify, g.clone()).map(|_| ())
    }
    fn request(&self, n: LiveControl, operation: LiveAction, g: Guard) -> Result<bool, String> {
        let (tx, rx) = mpsc::sync_channel(1);
        self.action
            .try_send((
                n,
                operation,
                g,
                Instant::now() + Duration::from_millis(240),
                tx,
            ))
            .map_err(|_| BUSY)?;
        // A stalled Invoke can already have changed the target. Never replay it.
        // Allow the normal read-after-action pass to verify it even after timeout.
        match rx.recv_timeout(Duration::from_millis(310)) {
            Ok(answer) => answer,
            Err(RecvTimeoutError::Timeout) => Err("Проверьте состояние после задержки".into()),
            Err(RecvTimeoutError::Disconnected) => Err("Проверка недоступна".into()),
        }
    }
}
