//! Immutable WGC generation. The unmasked monitor is only a local reference.
//! Fuse cropping, black masking and box filtering into the model-sized output.
use super::*;
use std::{
    cell::RefCell,
    sync::{Arc, Mutex, mpsc},
    time::{Duration, Instant},
};

// A single producer per capture apartment. Reuse the worker's COM apartment
// and WIC factory across turns. The worker never receives a window handle,
// capture device, key or task; each reply belongs to one immutable generation.
thread_local! {
    static WORKER: RefCell<Option<mpsc::SyncSender<Job>>> = const { RefCell::new(None) };
}
pub(super) fn clear() {
    WORKER.with(|slot| {
        slot.borrow_mut().take();
    });
}
type Output = Result<(Vec<u8>, u128), String>;
struct Job {
    raw: Arc<Reference>,
    region: [usize; 4],
    limit: u32,
    fine: bool,
    start: Instant,
    reply: mpsc::Sender<Output>,
}
fn worker() -> Result<mpsc::SyncSender<Job>, String> {
    let (tx, rx) = mpsc::sync_channel::<Job>(1);
    std::thread::Builder::new()
        .name("WinDive WIC".into())
        .spawn(move || {
            let Ok(_apt) = crate::Apartment::new() else {
                return;
            };
            while let Ok(job) = rx.recv() {
                let image = job.raw.reduced(job.region, job.limit);
                let encoded = encode_planner(&image, job.limit, job.fine);
                drop(job.raw);
                let _ = job
                    .reply
                    .send(encoded.map(|jpeg| (jpeg, job.start.elapsed().as_millis())));
            }
        })
        .map_err(|_| CHANGED)?;
    Ok(tx)
}
pub(crate) struct Scale(mpsc::Receiver<Output>);
impl Scale {
    pub(crate) fn finish(self, mut check: impl FnMut() -> Result<(), String>) -> Output {
        let deadline = Instant::now() + Duration::from_secs(4);
        loop {
            check()?;
            match self.0.recv_timeout(Duration::from_millis(10)) {
                Ok(result) => return result,
                Err(mpsc::RecvTimeoutError::Timeout) if Instant::now() < deadline => continue,
                Err(_) => {
                    clear();
                    return Err(CHANGED.to_owned());
                }
            }
        }
    }
}
impl Scene {
    pub(crate) fn start_scale(&self, limit: u32, fine: bool) -> Result<Scale, String> {
        let start = Instant::now();
        let raw = self.raw.as_ref().ok_or(CHANGED)?.clone();
        let (reply, rx) = mpsc::channel();
        let job = Job {
            raw,
            region: self.region,
            limit,
            fine,
            start,
            reply,
        };
        WORKER.with(|slot| {
            let mut sender = slot.borrow_mut();
            if sender.is_none() {
                *sender = Some(worker()?);
            }
            if sender.as_ref().ok_or(CHANGED)?.try_send(job).is_err() {
                sender.take();
                return Err(CHANGED.to_owned());
            }
            Ok(Scale(rx))
        })
    }
}

// A cache belongs to exactly one immutable generation, never to the device.
// Keep the planner and reflex resolutions without retaining prior frames.
// Every resampling starts from the original, even after a smaller preview.
#[derive(Default)]
pub(super) struct Reductions(Mutex<Vec<Reduction>>);

struct Reduction {
    region: [usize; 4],
    limit: u32,
    image: Arc<Bgra>,
}

impl Reductions {
    pub fn get(&self, region: [usize; 4], limit: u32, make: impl FnOnce() -> Bgra) -> Arc<Bgra> {
        let mut images = self.0.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(item) = images.iter().find(|i| i.region == region && i.limit == limit) {
            return item.image.clone();
        }
        if images.len() >= 2 {
            images.remove(0);
        }
        let image = Arc::new(make());
        images.push(Reduction {
            region,
            limit,
            image: image.clone(),
        });
        image
    }
}

pub(super) struct Reference {
    pub pixels: Arc<Bgra>,
    pub small: Reductions,
    pub clip: [usize; 4], // absolute [left, top, right, bottom)
}

impl Reference {
    pub fn reduced(&self, region: [usize; 4], limit: u32) -> Arc<Bgra> {
        self.small.get(region, limit, || self.reduce(region, limit))
    }
    pub(super) fn reduce(&self, [left, top, width, height]: [usize; 4], limit: u32) -> Bgra {
        let stride = self.pixels.width as usize;
        let [l, t, r, b] = self.clip;
        let w = (width * limit as usize / width.max(height)).clamp(1, width);
        let h = (height * w / width).max(1);
        let mut out = Bgra::black(w as u32, h as u32);
        let src = &self.pixels.data;
        if w == width {
            // The clip is contained in the validated crop. Copy only its rows.
            for y in t..b {
                let start = 4 * (y * stride + l);
                let dst = 4 * ((y - top) * width + l - left);
                let bytes = 4 * (r - l);
                out.data[dst..dst + bytes].copy_from_slice(&src[start..start + bytes]);
            }
            return out;
        }
        // Match frame::downscale_ref exactly. Edge bins include the *weight*
        // of masked pixels (black), but never read any of their channels.
        let columns: Vec<_> = (0..w)
            .map(|x| {
                let x0 = left + x * width / w;
                let x1 = left + (x + 1) * width / w;
                (x0.max(l), x1.min(r), x1 - x0)
            })
            .collect();
        for y in 0..h {
            let y0 = top + y * height / h;
            let y1 = top + (y + 1) * height / h;
            let rows = y0.max(t)..y1.min(b);
            if rows.is_empty() {
                continue;
            }
            for (x, &(a, z, span)) in columns.iter().enumerate() {
                if a >= z {
                    continue;
                }
                let mut sums = [0u64; 3];
                for row in rows.clone() {
                    let line = &src[4 * (row * stride + a)..4 * (row * stride + z)];
                    for px in line.chunks_exact(4) {
                        for c in 0..3 {
                            sums[c] += u64::from(px[c]);
                        }
                    }
                }
                let count = (span * (y1 - y0)) as u64;
                for c in 0..3 {
                    out.data[4 * (y * w + x) + c] = (sums[c] / count) as u8;
                }
            }
        }
        out
    }
}

#[test]
fn shared_capture_is_masked_before_resampling_even_at_edges() {
    let mut img = Bgra::black(109, 83);
    let mut masked = Bgra::black(109, 83);
    let mut cropped = Bgra::black(70, 59);
    for y in 0..83 {
        for x in 0..109 {
            let off = 4 * (y * 109 + x);
            let col = [x as u8, y as u8, 173, 255];
            img.data[off..off + 4].copy_from_slice(&col);
            if (17..87).contains(&x) && (7..66).contains(&y) {
                masked.data[off..off + 4].copy_from_slice(&col);
                let cut = 4 * ((y - 7) * 70 + x - 17);
                cropped.data[cut..cut + 4].copy_from_slice(&col);
            }
        }
    }
    let reference = Reference {
        pixels: img.into(),
        clip: [17, 7, 87, 66],
        small: Default::default(),
    };
    for limit in [39, 1024] {
        assert!(*reference.reduced([0, 0, 109, 83], limit) == downscale_ref(&masked, limit));
        assert!(*reference.reduced([17, 7, 70, 59], limit) == downscale_ref(&cropped, limit));
    }
}

#[test]
fn preview_does_not_degrade_the_planner_or_reuse_a_different_crop() {
    let region = [0, 0, 120, 90];
    let capture = || Reference {
        pixels: Bgra::black(120, 90).into(),
        clip: [5, 5, 95, 85],
        small: Default::default(),
    };
    let a = capture();
    let preview = a.reduced(region, 48);
    let plan = a.reduced(region, 96);
    assert_eq!((preview.width, preview.height), (48, 36));
    assert_eq!((plan.width, plan.height), (96, 72));
    assert!(Arc::ptr_eq(&preview, &a.reduced(region, 48)));
    assert!(Arc::ptr_eq(&plan, &a.reduced(region, 96)));
    assert_eq!(a.reduced([5, 5, 90, 80], 96).width, 90);
    assert!(!Arc::ptr_eq(&plan, &capture().reduced(region, 96)));
}

#[test]
fn interrupted_scale_never_returns_queued_pixels() {
    let (tx, rx) = mpsc::channel();
    tx.send(Ok((vec![1], 0))).unwrap();
    assert!(Scale(rx).finish(|| Err(CHANGED.to_owned())).is_err());
}
