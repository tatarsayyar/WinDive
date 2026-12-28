pub(crate) struct Fft320 {
    window: [f32; 320],
    tw64: [(f32, f32); 32],
    tw320: [[(f32, f32); 64]; 5],
    tw5: [[(f32, f32); 5]; 5],
}

impl Fft320 {
    pub(crate) fn new(win: &[f32]) -> R<Self> {
        let window: [f32; 320] = win.try_into().map_err(|_| INVALID)?;
        let mut tw64 = [(0.0f32, 0.0f32); 32];
        for (k, slot) in tw64.iter_mut().enumerate() {
            let angle = -std::f64::consts::TAU * k as f64 / 64.0;
            let (s, c) = angle.sin_cos();
            *slot = (c as f32, s as f32);
        }
        let mut tw320 = [[(0.0f32, 0.0f32); 64]; 5];
        for n1 in 0..5 {
            for k2 in 0..64 {
                let angle = -std::f64::consts::TAU * (n1 * k2) as f64 / 320.0;
                let (s, c) = angle.sin_cos();
                tw320[n1][k2] = (c as f32, s as f32);
            }
        }
        let mut tw5 = [[(0.0f32, 0.0f32); 5]; 5];
        for k1 in 0..5 {
            for n1 in 0..5 {
                let angle = -std::f64::consts::TAU * (k1 * n1) as f64 / 5.0;
                let (s, c) = angle.sin_cos();
                tw5[k1][n1] = (c as f32, s as f32);
            }
        }
        Ok(Self {
            window,
            tw64,
            tw320,
            tw5,
        })
    }

    fn fft64(&self, buf: &mut [(f32, f32); 64]) {
        // Bit-reversal permutation for N = 64 (6 bits).
        for i in 0..64usize {
            let j = i.reverse_bits() >> (usize::BITS - 6);
            if i < j {
                buf.swap(i, j);
            }
        }
        let mut half = 1usize;
        let mut step = 32usize;
        while half < 64 {
            let len = half * 2;
            for start in (0..64).step_by(len) {
                for k in 0..half {
                    let (wr, wi) = self.tw64[k * step];
                    let (ur, ui) = buf[start + k];
                    let (vr, vi) = buf[start + k + half];
                    let tr = vr * wr - vi * wi;
                    let ti = vr * wi + vi * wr;
                    buf[start + k] = (ur + tr, ui + ti);
                    buf[start + k + half] = (ur - tr, ui - ti);
                }
            }
            half = len;
            step >>= 1;
        }
    }

    pub(crate) fn power(&self, audio: &[i16], out: &mut [f32; 161]) {
        let mut sub = [[(0.0f32, 0.0f32); 64]; 5];
        for n1 in 0..5 {
            let row = &mut sub[n1];
            for n2 in 0..64 {
                let idx = 5 * n2 + n1;
                row[n2] = (audio[idx] as f32 * (1.0 / 32768.0) * self.window[idx], 0.0);
            }
            self.fft64(row);
            if n1 > 0 {
                for k2 in 0..64 {
                    let (xr, xi) = row[k2];
                    let (wr, wi) = self.tw320[n1][k2];
                    row[k2] = (xr * wr - xi * wi, xr * wi + xi * wr);
                }
            }
        }
        for (k, slot) in out.iter_mut().enumerate() {
            let k2 = k & 63;
            let k1 = k >> 6;
            let (mut re, mut im) = sub[0][k2];
            for n1 in 1..5 {
                let (xr, xi) = sub[n1][k2];
                let (wr, wi) = self.tw5[k1][n1];
                re += xr * wr - xi * wi;
                im += xr * wi + xi * wr;
            }
            *slot = re * re + im * im;
        }
    }
}
