//! Construct the exact streaming ONNX graph from the pinned upstream Giga checkpoint.
//! No pickle interpreter. The embedded layout contains operator topology and tensor
//! offsets only. Every learned tensor is expanded from the local, SHA-verified file.
//! See LAYOUT.md and GigaAM-LICENSE. The input file stays locked for this operation.
use std::{
    ffi::c_void,
    fs::File,
    io::{BufWriter, Read, Seek, SeekFrom, Write},
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
};

const LAYOUT: &[u8] = include_bytes!("stream.layout");
const RAW_SIZE: usize = 1_075_552;
const INVALID: &str = "Схема преобразования GigaAM не прошла проверку.";
const DISK: &str = "Не удалось собрать GigaAM. Проверьте свободное место на диске.";
type R<T> = Result<T, String>;
#[link(name = "cabinet")]
unsafe extern "system" {
    fn CreateDecompressor(algorithm: u32, alloc: *const c_void, handle: *mut *mut c_void) -> i32;
    fn Decompress(
        handle: *mut c_void,
        input: *const u8,
        len: usize,
        output: *mut u8,
        capacity: usize,
        used: *mut usize,
    ) -> i32;
    fn CloseDecompressor(handle: *mut c_void) -> i32;
}
fn unpack(rnnt: bool, recipe: &serde_json::Value) -> R<Vec<u8>> {
    // Optional replacement topology. Its bytes are already covered by both
    // signatures, and the generated ONNX files must also match their hashes.
    let custom;
    let (source, size) = if let Some(layout) = recipe.get("layout") {
        custom = data_encoding::BASE64
            .decode(layout["xpress"].as_str().ok_or(INVALID)?.as_bytes())
            .map_err(|_| INVALID)?;
        if custom.is_empty()
            || custom.len() > 512 * 1024
            || super::super::sha256(&custom)? != layout["sha256"].as_str().ok_or(INVALID)?
        {
            return Err(INVALID.into());
        }
        let size = layout["unpacked"]
            .as_u64()
            .filter(|n| (1..=4_194_304).contains(n))
            .ok_or(INVALID)?;
        (custom.as_slice(), size as usize)
    } else {
        if rnnt {
            (&include_bytes!("rnnt.layout")[..], 1_085_805)
        } else {
            (LAYOUT, RAW_SIZE)
        }
    };
    expand(source, size)
}

pub(super) fn expand(source: &[u8], size: usize) -> R<Vec<u8>> {
    let mut out = vec![0u8; size];
    let mut used = 0;
    let mut handle = std::ptr::null_mut();
    // SAFETY: XPRESS_HUFF (4) is provided by Windows. All pointers/lengths
    // refer to live allocations. Only the built-in graph layout reaches it.
    unsafe {
        if CreateDecompressor(4, std::ptr::null(), &mut handle) == 0 {
            return Err(INVALID.into());
        }
        let ok = Decompress(
            handle,
            source.as_ptr(),
            source.len(),
            out.as_mut_ptr(),
            out.len(),
            &mut used,
        );
        CloseDecompressor(handle);
        if ok == 0 || used != size {
            return Err(INVALID.into());
        }
    }
    Ok(out)
}

// Compile-time-independent IEEE binary16 -> binary32 expansion. ONNX expects
// the original exporter's IEEE bits, including signed zero and subnormals.
fn float(h: u16) -> f32 {
    let exp = (h >> 10) & 31;
    let fraction = u32::from(h & 1023);
    let sign = u32::from(h & 0x8000) << 16;
    let magnitude = match exp {
        0 => (fraction as f32 * (1.0 / 16777216.0)).to_bits(),
        31 => 0x7f800000 | (fraction << 13),
        _ => ((u32::from(exp) + 112) << 23) | (fraction << 13),
    };
    f32::from_bits(sign | magnitude)
}
fn word(data: &mut &[u8]) -> R<usize> {
    let Some((n, rest)) = data.split_at_checked(4) else {
        return Err(INVALID.into());
    };
    *data = rest;
    Ok(u32::from_le_bytes(n.try_into().unwrap()) as usize)
}
fn literal(data: &mut &[u8], out: &mut impl Write) -> R<()> {
    let size = word(data)?;
    let (bytes, rest) = data.split_at_checked(size).ok_or(INVALID)?;
    out.write_all(bytes).map_err(|_| DISK)?;
    *data = rest;
    Ok(())
}

fn tensor(data: &mut &[u8], input: &mut File, out: &mut impl Write, table: &[f32]) -> R<()> {
    let op = word(data)?;
    let offset = word(data)?;
    let n = word(data)?;
    let width = word(data)?;
    let factor = f32::from_bits(word(data)? as u32);
    if n == 0 || n > 8_388_608 {
        return Err(INVALID.into());
    }
    let size = match op {
        0 => n,
        1 | 2 | 4 => n * 2,
        5 => n * 4,
        3 if matches!(width, 1 | 3) && n % width == 0 => ((n / width - 1) * 5 + width) * 2,
        _ => return Err(INVALID.into()),
    };
    let mut buffer = vec![0u8; size];
    input.seek(SeekFrom::Start(offset as u64)).map_err(|_| DISK)?;
    input.read_exact(&mut buffer).map_err(|_| DISK)?;
    if op == 0 {
        return out.write_all(&buffer).map_err(|_| DISK.into());
    }
    let half = |i: usize| table[u16::from_le_bytes([buffer[i * 2], buffer[i * 2 + 1]]) as usize];
    let mut values = vec![0f32; n];
    match op {
        1 => {
            for (i, y) in values.iter_mut().enumerate() {
                *y = half(i) * factor;
            }
        }
        2 | 5 if width > 0 && n % width == 0 => {
            // Blocked transpose bounds cache misses on the large MatMul weights.
            let cols = n / width;
            for base in (0..width).step_by(32) {
                for col in 0..cols {
                    for row in base..(base + 32).min(width) {
                        values[row * cols + col] = if op == 5 {
                            let i = (col * width + row) * 4;
                            f32::from_le_bytes(buffer[i..i + 4].try_into().map_err(|_| INVALID)?)
                        } else {
                            half(col * width + row) * factor
                        };
                    }
                }
            }
        }
        3 => {
            for (i, y) in values.iter_mut().enumerate() {
                *y = half(i / width * 5 + i % width);
            }
        }
        4 if n == 1 => values[0] = half(0) * half(0),
        _ => return Err(INVALID.into()),
    }
    // SAFETY: only little-endian Windows x64 is packaged. This immutable
    // byte slice is bounded by the initialized f32 vector and never escapes.
    let bytes = unsafe { std::slice::from_raw_parts(values.as_ptr().cast::<u8>(), values.len() * 4) };
    out.write_all(bytes).map_err(|_| DISK.into())
}

pub(super) fn assemble(
    input: &mut File,
    network: &Path,
    graphs: &[&str],
    recipe: &serde_json::Value,
    stop: &AtomicBool,
    emit: &mut impl FnMut(String),
) -> R<()> {
    let rnnt = graphs.len() == 4;
    let decoded = unpack(rnnt, recipe)?;
    let total = if let Some(spec) = recipe.get("layout") {
        spec["tensors"]
            .as_u64()
            .filter(|v| (1..=4096).contains(v))
            .ok_or(INVALID)? as usize
    } else if rnnt {
        404
    } else {
        383
    };
    let mut data = decoded.as_slice();
    let table: Vec<f32> = (0..=u16::MAX).map(float).collect();
    let mut completed = 0;
    let mut last = 0;
    for name in graphs
        .iter()
        .copied()
        .chain(["window.npy", "mel.npy", "streaming.json", "raw.json"])
    {
        let mut file = BufWriter::new(File::create_new(network.join(name)).map_err(|_| DISK)?);
        let count = word(&mut data)?;
        for _ in 0..count {
            if stop.load(Ordering::Acquire) {
                return Err("Установка GigaAM отменена.".into());
            }
            literal(&mut data, &mut file)?;
            tensor(&mut data, input, &mut file, &table)?;
            completed += 1;
            if completed > total {
                return Err(INVALID.into());
            }
            let pct = completed * 100 / total;
            if pct >= last + 5 {
                emit(format!("Подготовка GigaAM v4 · {pct} %"));
                last = pct;
            }
        }
        literal(&mut data, &mut file)?;
        file.flush().and_then(|_| file.get_ref().sync_all()).map_err(|_| DISK)?;
    }
    if !data.is_empty() || completed != total {
        return Err(INVALID.into());
    }
    Ok(())
}
