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
            panorama::Scene::capture_mode(cap, self.screen.number().ok()?, true).ok()?;
        #[cfg(test)]
        println!("capture_elapsed_ms={}", self.at.elapsed().as_millis());
        if self.guard.window != scene.window || !self.fresh() {
            return None;
        }
        let view = self.screen.bind(scene.window).ok()?;
        self.guard.view = Some(view);
        let (targets,scaled)=thread::scope(|scope| {
            let worker=scope.spawn(|| {
                let _apt=crate::Apartment::new().ok()?;
                scene.scale(&frame,1024).ok()
            });
            let targets=Targets::read(nav,&scene,&view,&self.guard,false,"");
            Some((targets,worker.join().ok()??))
        })?;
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
    endpoint: String,
    last_head: Mutex<Option<Instant>>,
    last: Arc<Mutex<Option<Prepared>>>,
}
impl Cache {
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
        Some(Self { tx, last, endpoint, last_head: Mutex::new(None) })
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
        if guard.valid() && let Ok(mut last) = self.last_head.try_lock()
            && last.is_none_or(|t| t.elapsed() >= Duration::from_secs(15)) {
            *last=Some(Instant::now());
            let ep=self.endpoint.clone();
            let stop=d.stop.clone();
            let _=thread::Builder::new().name("WinDive TLS".into())
                .spawn(move || brain::warm(&ep, &stop));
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
