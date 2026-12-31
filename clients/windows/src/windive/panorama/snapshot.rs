//! Immutable WGC generation. Fuse cropping, black masking and box filtering into output.
use super::*;
use std::sync::{Arc, Mutex};

pub(super) fn clear() {}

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
