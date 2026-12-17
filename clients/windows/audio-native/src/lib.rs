//! WinDive audio v1. Stateless, synchronous calls, no retained buffers or allocation.
//! All PCM is mono little-endian signed 16-bit. Each call is independent.
use std::slice;

#[no_mangle]
pub extern "C" fn windive_audio_abi() -> u32 {
    1
}

#[inline]
fn sample(bytes: &[u8], i: usize) -> i32 {
    i16::from_le_bytes([bytes[2 * i], bytes[2 * i + 1]]) as i32
}

unsafe fn rms<const STEP: usize>(pcm: *const u8, len: usize) -> f64 {
    if pcm.is_null() || len < 2 || len > u32::MAX as usize || len > isize::MAX as usize {
        return 0.0;
    }
    let bytes = unsafe { slice::from_raw_parts(pcm, len) };
    let n = len / 2;
    let energy: u64 = (0..n)
        .step_by(STEP)
        .map(|i| {
            let s = sample(bytes, i);
            (s * s) as u64
        })
        .sum();
    (energy as f64 / n.div_ceil(STEP) as f64).sqrt()
}

/// Normalized RMS using every fourth sample, matching the Live detector.
///
/// # Safety
/// `pcm` must point to `len` readable bytes for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn windive_rms(pcm: *const u8, len: usize) -> f64 {
    unsafe { rms::<4>(pcm, len) / 32768.0 }
}

/// Full-resolution PCM16 energy in sample units for local ASR.
///
/// # Safety
/// `pcm` must point to `len` readable bytes for the duration of the call.
#[no_mangle]
pub unsafe extern "C" fn windive_rms_absolute(pcm: *const u8, len: usize) -> f64 {
    unsafe { rms::<1>(pcm, len) }
}

/// Linear resampling. `out_samples` is in samples, not bytes.
/// Keep the reference algorithm's division, multiplication and truncation order.
///
/// # Safety
/// `pcm` and `out` must be valid, non-overlapping readable and writable buffers
/// of `len` and `2 * out_samples` bytes respectively, with exclusive output access.
#[no_mangle]
pub unsafe extern "C" fn windive_resample(
    pcm: *const u8,
    len: usize,
    src: u32,
    dst: u32,
    out: *mut u8,
    out_samples: usize,
) -> i32 {
    if pcm.is_null()
        || out.is_null()
        || len < 2
        || src == 0
        || dst == 0
        || out_samples == 0
        || out_samples > isize::MAX as usize / 2
        || len > isize::MAX as usize
    {
        return 0;
    }
    let bytes = unsafe { slice::from_raw_parts(pcm, len) };
    let output = unsafe { slice::from_raw_parts_mut(out, 2 * out_samples) };
    let last = len / 2 - 1;
    let ratio = src as f64 / dst as f64;
    for (i, pair) in output.as_chunks_mut::<2>().0.iter_mut().enumerate() {
        let x = i as f64 * ratio;
        let j = (x as usize).min(last);
        let a = sample(bytes, j);
        let b = sample(bytes, (j + 1).min(last));
        let s = (a as f64 + (b - a) as f64 * (x - j as f64)) as i16;
        pair.copy_from_slice(&s.to_le_bytes());
    }
    1
}

const BINS: usize = 20;
const N: i64 = BINS as i64;
const SAMPLES_PER_MS: usize = 24;

fn is_echo(pcm: &[u8], history: &[u32]) -> bool {
    // Bound sums/products to i64. The last squared comparison needs i128.
    if history.len() < BINS || history.iter().any(|&v| v > 24 * 32768) {
        return false;
    }
    let mut x = [0i64; BINS];
    for (i, bin) in x.iter_mut().enumerate() {
        let start = i * SAMPLES_PER_MS;
        *bin = (start..start + SAMPLES_PER_MS)
            .map(|k| sample(pcm, k).abs() as i64)
            .sum();
    }
    let sx: i64 = x.iter().sum();
    if sx < N * 24 * 12 {
        return false;
    }
    let xx = N * x.iter().map(|v| v * v).sum::<i64>() - sx * sx;
    if xx < (N * 24 * 30).pow(2) {
        return false;
    }
    let threshold = (0.94f64 * 0.94) * xx as f64;
    for window in history.windows(BINS).rev() {
        let sy: i64 = window.iter().map(|&v| v as i64).sum();
        if sx > sy {
            continue;
        }
        let xy = N * x.iter().zip(window).map(|(&a, &b)| a * b as i64).sum::<i64>() - sx * sy;
        if xy <= 0 {
            continue;
        }
        let yy = N * window.iter().map(|&v| v as i64 * v as i64).sum::<i64>() - sy * sy;
        if (xy as i128 * xy as i128) as f64 > threshold * yy as f64 {
            return true;
        }
    }
    false
}

/// Check a 20 ms 24 kHz frame against up to 500 ms of playback envelopes.
///
/// # Safety
/// `pcm` must be readable for `len` bytes and `history` for `count` aligned u32
/// values. Neither buffer may be modified while the function is running.
#[no_mangle]
pub unsafe extern "C" fn windive_echo(pcm: *const u8, len: usize, history: *const u32, count: usize) -> i32 {
    if pcm.is_null() || history.is_null() || len != 2 * BINS * SAMPLES_PER_MS || count > 500 {
        return -1;
    }
    let bytes = unsafe { slice::from_raw_parts(pcm, len) };
    let bins = unsafe { slice::from_raw_parts(history, count) };
    is_echo(bytes, bins) as i32
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn extremes_and_partial_samples() {
        let bytes = [0, 128, 1];
        assert_eq!(unsafe { windive_rms(bytes.as_ptr(), bytes.len()) }, 1.0);
        let pulse = [0, 0, 0, 128, 0, 0, 0, 0];
        assert_eq!(unsafe { windive_rms_absolute(pulse.as_ptr(), pulse.len()) }, 16384.0);
        let mut out = [0; 4];
        assert_eq!(
            unsafe { windive_resample(bytes.as_ptr(), bytes.len(), 16000, 32000, out.as_mut_ptr(), 2) },
            1
        );
        assert_eq!(out, [0, 128, 0, 128]);
    }
    #[test]
    fn extreme_envelopes_and_silence() {
        let mut pcm = vec![0; 960];
        for sample in pcm[..480].as_chunks_mut::<2>().0 {
            sample[1] = 128;
        }
        let mut history = [0; 500];
        assert!(!is_echo(&pcm, &history));
        history[..10].fill(24 * 32768);
        assert!(is_echo(&pcm, &history));
        assert!(!is_echo(&[0; 960], &history));
    }
}
