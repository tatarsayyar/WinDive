//! Guarded pointer actions and one lazy UI Automation observer per session.
use super::{
    feedback,
    scene::{Guard, Watcher},
};
use crate::platform::win::{ax::LiveControl as Node, input::WinInput};
use crate::platform::{backend::Input, lines::Button, plan::PlannedEvent as E};
use std::time::{Duration, Instant};
use windows::Win32::{Foundation::POINT, UI::WindowsAndMessaging::*};
const CHANGED: &str = "Окно или элемент изменились. Действие прервано.";
type R<T> = Result<T, String>;

#[derive(Default)]
pub struct Navigator {
    pub screen: super::panorama::Selection,
    watcher: Option<Watcher>,
    spoken: bool,
    last_edit: Option<bool>,
}

fn owns(g: &Guard, (x, y): (i32, i32)) -> bool {
    if !g.valid() || !g.view.is_some_and(|v| v.contains((x, y))) {
        return false;
    }
    let root = unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) };
    if root.0 as isize == g.window {
        return true;
    }
    // Same-process tooltips, popovers and dropdown menus (Chrome/Electron/CAD)
    // live in auxiliary top-level HWNDs owned by the active app's PID.
    let owner_pid = crate::platform::win::probe::owner_of(crate::platform::win::probe::hwnd(g.window)).0;
    owner_pid != 0 && crate::platform::win::probe::owner_of(root).0 == owner_pid
}
fn send(input: &mut WinInput, events: &[E]) -> R<()> {
    input.post(events)
}
pub(super) fn click(input: &mut WinInput, g: &Guard, p: (i32, i32)) -> R<()> {
    if !owns(g, p) {
        return Err(CHANGED.into());
    }
    let button = Button::Left;
    let posted = send(
        input,
        &[
            E::MouseMove {
                x: p.0 as f64,
                y: p.1 as f64,
            },
            E::MouseDown { button },
            E::MouseUp { button },
        ],
    );
    let release = input.release_all();
    posted?;
    release?;
    Ok(())
}
pub(super) fn drag(input: &mut WinInput, g: &Guard, observer: &Watcher, source: &Node, destination: &Node) -> R<()> {
    let (a, b) = (source.center(), destination.center());
    drag_points(input, g, a, b, |end| {
        observer.verify(if end { destination } else { source }, g)
    })
}
// Preserve one physical down/up pair for an entire pen gesture, including closed loops.
// Stop on foreground change, input takeover or loss of ownership anywhere along the curve.
pub(super) fn pencil(input: &mut WinInput, g: &Guard, points: &[(i32, i32)]) -> R<()> {
    if !(2..=1200).contains(&points.len()) || !points.iter().all(|&p| owns(g, p)) {
        return Err(CHANGED.into());
    }
    let button = Button::Left;
    let _precision = crate::platform::win::monitor::precision();
    let draw = (|| -> R<()> {
        for (i, &(x, y)) in points.iter().enumerate() {
            if !owns(g, (x, y)) {
                return Err(CHANGED.into());
            }
            input.pencil_move(x, y)?;
            if i == 0 {
                if !owns(g, (x, y)) {
                    return Err(CHANGED.into());
                }
                send(input, &[E::MouseDown { button }])?;
            }
            // Give Paint a rendering opportunity before lifting at the end of a curve.
            let delay = if i == 0 || i + 1 == points.len() { 12 } else { 5 };
            std::thread::sleep(Duration::from_millis(delay));
        }
        if !g.valid() {
            return Err(CHANGED.into());
        }
        send(input, &[E::MouseUp { button }])
    })();
    let release = input.release_all();
    draw?;
    release?;
    Ok(())
}

pub(super) fn drag_points(
    input: &mut WinInput,
    g: &Guard,
    a: (i32, i32),
    b: (i32, i32),
    verify: impl Fn(bool) -> R<()>,
) -> R<()> {
    verify(true)?;
    if a == b || !owns(g, a) || !owns(g, b) {
        return Err(CHANGED.into());
    }
    let button = Button::Left;
    let posted = (|| -> R<()> {
        send(
            input,
            &[E::MouseMove {
                x: a.0 as f64,
                y: a.1 as f64,
            }],
        )?;
        std::thread::sleep(Duration::from_millis(12));
        if !owns(g, a) {
            return Err(CHANGED.into());
        }
        verify(false)?;
        send(input, &[E::MouseDown { button }])?;
        let began = Instant::now();
        for i in 1..=12 {
            let due = began + Duration::from_millis(i as u64 * 12);
            if let Some(left) = due.checked_duration_since(Instant::now()) {
                std::thread::sleep(left);
            }
            if !g.valid() {
                return Err(CHANGED.into());
            }
            let x = (a.0 + (b.0 - a.0) * i / 12) as f64;
            let y = (a.1 + (b.1 - a.1) * i / 12) as f64;
            send(input, &[E::MouseMove { x, y }])?;
        }
        std::thread::sleep(Duration::from_millis(12));
        if !g.valid() {
            return Err(CHANGED.into());
        }
        verify(true)?;
        send(input, &[E::MouseUp { button }])
    })();
    let release = input.release_all();
    posted?;
    release?;
    Ok(())
}
impl Navigator {
    pub(crate) fn restore_speech(&mut self) -> bool {
        self.spoken = crate::settings::audio().spoken;
        self.spoken
    }
    pub fn start(&mut self) {
        self.watcher.get_or_insert_with(Watcher::new);
    }
    pub fn stop_watcher(&mut self) {
        self.watcher = None;
    }
    pub(super) fn observer(&mut self) -> &Watcher {
        self.watcher.get_or_insert_with(Watcher::new)
    }
    pub fn cancel(&mut self) {
        // Disconnect the UIA worker and its cached frame at the session boundary.
        self.watcher = None;
        self.last_edit = None;
        feedback::quiet();
    }
    pub fn remember_edit(&mut self, confirmed: bool) {
        self.last_edit = Some(confirmed);
    }
    pub fn respond(&self, message: &str) {
        if self.spoken {
            let _ = feedback::say(message);
        }
    }
}
