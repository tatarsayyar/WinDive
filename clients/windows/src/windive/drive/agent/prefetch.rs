//! One expendable local observation. No pixels leave the process until a final
//! command passes the normal privacy, provider and foreground checks.
use super::*;
use freefall_client_core::backend::Frame;
use freefall_windows::win::monitor::user_input_count;
use std::sync::Mutex;

struct Job {
    guard: scene::Guard,
    screen: panorama::Selection,
    at: Instant,
}
pub(super) struct Prepared {
    pub scene: panorama::Scene,
    pub frame: Frame,
    pub view: panorama::View,
    pub targets: Targets,
    pub scaled: Vec<u8>,
    job: Job,
}
impl Job {
    fn fresh(&self) -> bool {
        self.at.elapsed() < Duration::from_millis(850) && self.guard.valid()
    }
    fn prepare(mut self, nav: &mut navigator::Navigator, cap: &mut WinCapture) -> Option<Prepared> {
        if !self.fresh() || probe::pid_of(probe::hwnd(self.guard.window)) == std::process::id() {
            return None;
        }
        let (scene, frame) =
            panorama::Scene::planner(cap, self.screen.number().ok()?).ok()?;
        #[cfg(test)]
        println!("capture_elapsed_ms={}", self.at.elapsed().as_millis());
        if self.guard.window != scene.window || !self.fresh() {
            return None;
        }
        let view = self.screen.bind(scene.window).ok()?;
        self.guard.view = Some(view);
        let scale = scene.start_scale(1024, false).ok()?;
        // A Chromium subtree request cannot be cancelled after a watcher
        // timeout. It can starve the address bar for the next several seconds.
        // A browser task will choose its observation scope once speech ends.
        let targets = if browser(scene.window) {
            Targets {window:scene.window,bounds:scene.image_bounds,nodes:Vec::new()}
        } else {
            Targets::read(nav, &scene, &view, &self.guard, false, "")
        };
        let (scaled, _) = scale.finish(|| self.fresh().then_some(()).ok_or_else(|| STALE.into())).ok()?;
        #[cfg(test)]
        println!("scaled_elapsed_ms={}", self.at.elapsed().as_millis());
        if !scene.current() || !self.fresh() {
            return None;
        }
        Some(Prepared {
            scene,
            frame,
            view,
            targets,
            scaled,
            job: self,
        })
    }
}
pub(crate) struct Cache {
    tx: mpsc::SyncSender<Job>,
    hosts: Arc<Mutex<Vec<WarmHost>>>,
    last: Arc<Mutex<Option<Prepared>>>,
}
struct WarmHost {
    endpoint: String,
    last: Arc<Mutex<Option<Instant>>>,
}
impl WarmHost {
    fn new(endpoint: String) -> Self {
        Self {endpoint, last: Arc::new(Mutex::new(None))}
    }
    fn pulse(&self, stop: &Arc<std::sync::atomic::AtomicBool>) {
        let Ok(mut last) = self.last.try_lock() else { return };
        if last.is_some_and(|t| t.elapsed() < Duration::from_secs(15)) { return; }
        let ep = self.endpoint.clone();
        let state = Arc::clone(&self.last);
        let stop = Arc::clone(stop);
        *last = Some(Instant::now());
        if thread::Builder::new().name("WinDive TLS".into()).spawn(move || {
            let success = brain::warm(&ep, &stop);
            if let Ok(mut timestamp) = state.lock() {
                *timestamp = success.then(Instant::now);
            }
        }).is_err() {
            *last = None;
        }
    }
}
impl Cache {
    pub(crate) fn for_settings(cfg: &crate::Settings) -> Option<Self> {
        let cache = Self::start(cfg.endpoint.clone())?;
        // Resolve saved routes off the speech thread. No keys in the preview cache.
        let hosts = cache.hosts.clone();
        let cfg = cfg.clone();
        let _ = thread::Builder::new().name("WinDive routes".into()).spawn(move || {
            if let Ok(plan) = brain::Cascade::new(&cfg) {
                let extra = plan.warm_targets();
                if let Ok(mut targets) = hosts.lock() {
                    targets.extend(extra.into_iter().map(WarmHost::new));
                }
            }
        });
        Some(cache)
    }
    pub(crate) fn start(endpoint: String) -> Option<Self> {
        let (tx, rx) = mpsc::sync_channel::<Job>(1);
        let last = Arc::new(Mutex::new(None::<Prepared>));
        let out = last.clone();
        thread::Builder::new()
            .name("WinDive preview".into())
            .spawn(move || {
                let Ok(_apt) = crate::Apartment::new() else { return };
                let mut nav = navigator::Navigator::default();
                // D3D and WIC initialization only. Capture starts on a speech pulse.
                let start = Instant::now();
                let mut device = WinCapture::new(None).ok();
                if std::env::var_os("WINDIVE_PROFILE").is_some() {
                    println!("device init_ms={} preview=true",start.elapsed().as_millis());
                }
                loop {
                    match rx.recv_timeout(Duration::from_millis(180)) {
                        Ok(job) if job.fresh() => {
                            if device.is_none() { device=WinCapture::new(None).ok(); }
                            let fresh = device.as_mut().and_then(|cap| {
                                let result=job.prepare(&mut nav,cap);
                                cap.end_preview();
                                result
                            });
                            if let Ok(mut dst) = out.lock() {
                                *dst = fresh;
                            }
                        }
                        Err(mpsc::RecvTimeoutError::Disconnected) => break,
                        _ => {
                            if let Ok(mut dst) = out.lock()
                                && dst.as_ref().is_some_and(|p| !p.job.fresh())
                            {
                                *dst = None
                            }
                        }
                    }
                }
            })
            .ok()?;
        Some(Self { tx, last, hosts: Arc::new(Mutex::new(vec![WarmHost::new(endpoint)])) })
    }
    pub(crate) fn request(&self, d: &Drive) {
        let guard = scene::Guard {
            window: scene::window(),
            view: None,
            physical: user_input_count(),
            stop: d.stop.clone(),
            generation: d.generation.clone(),
            epoch: d.generation.load(std::sync::atomic::Ordering::Acquire),
        };
        // Start the handshake on the speech pulse, even while D3D is starting.
        if guard.valid() && let Ok(hosts) = self.hosts.try_lock() {
            for host in hosts.iter() { host.pulse(&d.stop); }
        }
        let _ = self.tx.try_send(Job {
            guard,
            screen: d.nav.screen,
            at: Instant::now(),
        });
    }
    pub(super) fn take(&self, d: &Drive) -> Option<Prepared> {
        let p = self.last.try_lock().ok()?.take()?;
        (d.physical == p.job.guard.physical
            && d.epoch == p.job.guard.epoch
            && p.job.screen == d.nav.screen
            && p.job.fresh()
            && p.scene.current())
        .then_some(p)
    }
}

#[test]
#[ignore = "requires attended synthetic foreground fixture"]
fn prepared_window() {
    let _apt = crate::Apartment::new().unwrap();
    let mut d = Drive::new(Default::default()).unwrap();
    let front = unsafe { GetForegroundWindow() };
    assert!(title_matches(front, "WinDiveLab18-note"));
    d.physical = user_input_count();
    // Empty endpoint deliberately makes the test offline.
    let cache = Cache::start(String::new()).unwrap();
    let start = Instant::now();
    cache.request(&d);
    for _ in 0..180 {
        thread::sleep(Duration::from_millis(5));
        let t = Instant::now();
        if let Some(p) = cache.take(&d) {
            assert!(p.scene.current() && p.scene.window == front.0 as isize && !p.scaled.is_empty());
            println!(
                "background_ms={} retrieval_us={} ui={}",
                start.elapsed().as_millis(),
                t.elapsed().as_micros(),
                p.targets.nodes.len()
            );
            assert!(cache.take(&d).is_none());
            return;
        }
    }
    panic!("No current prepared frame");
}
