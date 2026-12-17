//! Test-only tool (not included in the MSI): real Live transport, fixture
//! image and fake input. Pipe a single window request, then close stdin to stop.
//! Optional WINDIVE_TEST_JPEG must point at a synthetic 1280x800 JPEG.
use freefall_client_core::{
    backend::{Capture, Frame},
    fakes,
    privacy::{CapturePlan, WindowInfo},
    protocol::DisplayInfo,
    runner::{self, RunHooks},
    safety::{UserEvent, UserEventKind},
};
use std::io::Read;
use std::sync::{
    Arc,
    atomic::{AtomicBool, Ordering},
};

struct TestScreen(std::path::PathBuf, fakes::FakeCapture);
impl Capture for TestScreen {
    fn displays(&self) -> Vec<DisplayInfo> {
        self.1.displays()
    }
    fn display_bounds(&self, id: u32) -> Option<[f64; 4]> {
        self.1.display_bounds(id)
    }
    fn windows(&self) -> Vec<WindowInfo> {
        vec![]
    }
    fn grab(&mut self, id: u32, plan: &CapturePlan) -> Result<Frame, String> {
        let mut frame = self.1.grab(id, plan)?;
        // A test controller can atomically replace the fixture after an input.
        frame.jpeg = std::fs::read(&self.0).map_err(|e| e.to_string())?;
        if !frame.jpeg.starts_with(&[0xff, 0xd8]) || frame.jpeg.len() > 4_194_304 {
            return Err("expected a fixture JPEG".into());
        }
        Ok(frame)
    }
}

fn probe() -> Result<(), String> {
    let mut request = String::new();
    std::io::stdin().read_line(&mut request).map_err(|e| e.to_string())?;
    let (args, proof) = runner::owned::parse(&request)?;
    let (mut backends, h) = fakes::backends(None);
    if let Some(path) = std::env::var_os("WINDIVE_TEST_JPEG") {
        backends.capture = Box::new(TestScreen(path.into(), fakes::FakeCapture::new()));
    }
    let finished = Arc::new(AtomicBool::new(false));
    let done = finished.clone();
    std::thread::spawn(move || {
        let _ = std::io::stdin().read(&mut [0_u8]);
        done.store(true, Ordering::Release);
    });
    let mut hooks = RunHooks::fake();
    hooks.user_events = Box::new(move || {
        if !finished.load(Ordering::Acquire) {
            return vec![];
        }
        [1.0, 1.01]
            .map(|t| UserEvent {
                t,
                tag: 0,
                kind: UserEventKind::KeyDown { escape: true },
            })
            .to_vec()
    });
    runner::run_session("freefall-windows/0.2", &args, backends, hooks, Some(proof), |s| {
        for (_, event) in h.posted.borrow_mut().drain(..) {
            println!("probe: {event:?}");
        }
        println!("{s}");
    })
}
fn main() {
    std::process::exit(runner::exit_code(probe()));
}
