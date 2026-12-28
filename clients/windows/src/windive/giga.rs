//! Russian streaming GigaAM v4. Same 160 ms CTC model as the optional 0.8
//! pack. Uses only the native ONNX runtime and model files, no Python or NumPy.
//! Model and streaming layout by Giga (MIT), see GigaAM-LICENSE in the pack.
mod materialize;
mod stamp;

use data_encoding::HEXLOWER;
use serde_json::Value;
use std::{
    ffi::{CStr, CString, c_void},
    io::Read,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::Path,
    ptr::null_mut,
    rc::Rc,
};
use windows::{
    Win32::Security::Cryptography::{
        BCRYPT_ALG_HANDLE, BCRYPT_HASH_HANDLE, BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS, BCRYPT_SHA256_ALGORITHM,
        BCryptCloseAlgorithmProvider, BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash, BCryptHashData,
        BCryptOpenAlgorithmProvider,
    },
    core::PCWSTR,
};

pub(crate) mod registry;
use registry::Registry;
const INVALID: &str = "Пакет GigaAM v4 повреждён или несовместим.";
const ORT: &str = "Ошибка ONNX Runtime при распознавании GigaAM v4.";
type R<T> = Result<T, String>;
type P = *mut c_void;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(path: *const u16, file: P, flags: u32) -> P;
    fn GetProcAddress(module: P, name: *const u8) -> P;
    fn FreeLibrary(module: P) -> i32;

}

// Stream-hash large ONNX/DLL files in 64 KiB chunks while holding a FILE_SHARE_READ
// lock so we verify SHA-256 without allocating a ~542 MiB Vec<u8> copy in RAM
// (which previously caused ~1.5 GB spikes and Windows RADAR_PRE_LEAK_64 warnings).
pub(super) fn verified_file(path: &Path, expected: &str, max: u64) -> R<std::fs::File> {
    let file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(path)
        .map_err(|_| INVALID)?;
    if file.metadata().map_err(|_| INVALID)?.len() > max {
        return Err(INVALID.into());
    }
    verify_digest(&file, expected)?;
    Ok(file)
}

fn verify_digest(mut file: &std::fs::File, expected: &str) -> R<()> {
    let mut digest = [0u8; 32];
    // SAFETY: standard CNG SHA-256 streaming hash; handles always released before return.
    unsafe {
        let mut alg = BCRYPT_ALG_HANDLE::default();
        BCryptOpenAlgorithmProvider(
            &mut alg,
            BCRYPT_SHA256_ALGORITHM,
            PCWSTR::null(),
            BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0),
        )
        .ok()
        .map_err(|_| INVALID)?;
        struct AlgGuard(BCRYPT_ALG_HANDLE);
        impl Drop for AlgGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = BCryptCloseAlgorithmProvider(self.0, 0);
                }
            }
        }
        let _alg = AlgGuard(alg);

        let mut hash = BCRYPT_HASH_HANDLE::default();
        BCryptCreateHash(alg, &mut hash, None, None, 0)
            .ok()
            .map_err(|_| INVALID)?;
        struct HashGuard(BCRYPT_HASH_HANDLE);
        impl Drop for HashGuard {
            fn drop(&mut self) {
                unsafe {
                    let _ = BCryptDestroyHash(self.0);
                }
            }
        }
        let _hash = HashGuard(hash);

        let mut buf = vec![0u8; 64 * 1024];
        loop {
            let n = file.read(&mut buf).map_err(|_| INVALID)?;
            if n == 0 {
                break;
            }
            BCryptHashData(hash, &buf[..n], 0).ok().map_err(|_| INVALID)?;
        }
        BCryptFinishHash(hash, &mut digest, 0).ok().map_err(|_| INVALID)?;
    }
    if !HEXLOWER.encode(&digest).eq_ignore_ascii_case(expected) {
        return Err(INVALID.into());
    }
    Ok(())
}

// Lock a small file (JSON/NPY) for reading while verifying its SHA-256 in memory.
fn verified(path: &Path, expected: &str, max: u64) -> R<(std::fs::File, Vec<u8>)> {
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(path)
        .map_err(|_| INVALID)?;
    if file.metadata().map_err(|_| INVALID)?.len() > max {
        return Err(INVALID.into());
    }
    let mut buf = Vec::new();
    file.read_to_end(&mut buf).map_err(|_| INVALID)?;
    if !super::sha256(&buf)?.eq_ignore_ascii_case(expected) {
        return Err(INVALID.into());
    }
    Ok((file, buf))
}

pub(super) fn verify_pack(pack: &Path, stop: &std::sync::atomic::AtomicBool) -> R<()> {
    let registry = Registry::installed(pack)?;
    for name in registry.data["files"].as_object().ok_or(INVALID)?.keys() {
        if stop.load(std::sync::atomic::Ordering::Acquire) {
            return Err("Установка GigaAM отменена.".into());
        }
        if name == "network/e2e.f32" && registry.legacy && !pack.join(name).exists() {
            continue;
        }
        let (hash, size) = registry.file(name)?;
        verified_file(&pack.join(name), hash, size)
            .map_err(|_| format!("Не совпала контрольная сумма GigaAM · {name}"))?;
    }
    if pack.join("dictation").exists() {
        for name in registry
            .rnnt()?
            .into_iter()
            .chain(["mel.npy", "window.npy", "streaming.json", "raw.json"])
        {
            if stop.load(std::sync::atomic::Ordering::Acquire) {
                return Err(INVALID.into());
            }
            let name = format!("dictation/{name}");
            let (hash, size) = registry.file(&name)?;
            verified_file(&pack.join(name), hash, size)?;
        }
    }
    Ok(())
}
pub(super) fn enhance(
    reg: &Registry,
    input: &mut std::fs::File,
    pack: &Path,
    stop: &std::sync::atomic::AtomicBool,
    emit: &mut impl FnMut(String),
) -> R<()> {
    let dir = pack.join("dictation");
    std::fs::create_dir(&dir).map_err(|_| INVALID)?;
    materialize::assemble(
        input,
        &dir,
        &reg.rnnt()?,
        &reg.data["profiles"]["dictation"]["source"],
        stop,
        emit,
    )?;
    verify_pack(pack, stop)
}
pub(super) fn assemble(
    registry: &Registry,
    input: &mut std::fs::File,
    pack: &Path,
    stop: &std::sync::atomic::AtomicBool,
    emit: &mut impl FnMut(String),
) -> R<()> {
    use std::io::Write;
    let network = pack.join("network");
    std::fs::create_dir(&network).map_err(|e| e.to_string())?;
    materialize::assemble(
        input,
        &network,
        &registry.graphs()?,
        &registry.data["source"],
        stop,
        emit,
    )?;
    // The verified v4 checkpoint stores the two fp32 arrays in separate ZIP entries.
    use std::io::{Read, Seek, SeekFrom};
    let mut head = vec![0; 449096];
    let mut cursor = 0;
    for (offset, length) in registry.e2e_ranges()? {
        input.seek(SeekFrom::Start(offset))
            .and_then(|_| input.read_exact(&mut head[cursor..cursor+length]))
            .map_err(|_| INVALID)?;
        cursor += length;
    }
    if super::sha256(&head)? != registry.file("network/e2e.f32")?.0 {
        return Err(INVALID.into());
    }
    std::fs::write(network.join("e2e.f32"), head).map_err(|_| INVALID)?;
    for (name, data) in [
        ("GigaAM-LICENSE", &include_bytes!("giga/GigaAM-LICENSE")[..]),
        ("manifest.json", registry.envelope.as_slice()),
    ] {
        std::fs::File::create_new(pack.join(name))
            .and_then(|mut f| f.write_all(data))
            .map_err(|e| e.to_string())?;
    }
    emit("Проверяю файлы GigaAM…".into());
    verify_pack(pack, stop)
}

struct Library(P);
impl Drop for Library {
    fn drop(&mut self) {
        unsafe {
            FreeLibrary(self.0);
        }
    }
}
struct Api {
    table: *const P,
    alloc: P,
    _lib: Library,
}

// Ordinals in the stable OrtApi C v20 table (onnxruntime_c_api.h). All
// function signatures use the Windows x64 ABI. Do not reorder or use a
// different DLL without validating its version and manifest first.
macro_rules! call {
    ($api:expr,$slot:expr,$ty:ty,$($arg:expr),* ) => {{
        unsafe {
            let f=std::mem::transmute::<P,$ty>(*($api).table.add($slot));
            f($($arg),*)
        }
    }}
}
macro_rules! ort {
    ($api:expr,$slot:expr,($($ty:ty),*),$($arg:expr),*) => {{
        let status=call!($api,$slot,unsafe extern "system" fn($($ty),*)->P,$($arg),*);
        $api.check(status)?
    }}
}
pub(crate) mod edge;
mod endpoint;
impl Api {
    fn load(path: &Path, verified: &std::fs::File) -> R<Rc<Self>> {
        let _parents = stamp::pin_parents(path, verified).ok_or(INVALID)?;
        let wide: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: verified absolute DLL path, dependencies restricted to System32.
        unsafe {
            let dll = LoadLibraryExW(wide.as_ptr(), null_mut(), 0x800);
            if dll.is_null() {
                return Err(
                    "Не удалось загрузить ONNX Runtime. Проверьте Microsoft Visual C++ Redistributable x64.".into(),
                );
            }
            let lib = Library(dll);
            let p = GetProcAddress(dll, c"OrtGetApiBase".as_ptr().cast());
            if p.is_null() {
                return Err(ORT.into());
            }
            let base = std::mem::transmute::<P, unsafe extern "system" fn() -> *const P>(p)();
            if base.is_null() {
                return Err(ORT.into());
            }
            let table = std::mem::transmute::<P, unsafe extern "system" fn(u32) -> *const P>(*base)(20);
            if table.is_null() {
                return Err(ORT.into());
            }
            let mut api = Api {
                table,
                alloc: null_mut(),
                _lib: lib,
            };
            let get = std::mem::transmute::<P, unsafe extern "system" fn(*mut P) -> P>(*table.add(78));
            let status = get(&mut api.alloc);
            api.check(status)?;
            Ok(Rc::new(api))
        }
    }
    fn check(&self, status: P) -> R<()> {
        if status.is_null() {
            return Ok(());
        }
        call!(self, 93, unsafe extern "system" fn(P), status);
        Err(ORT.into())
    }
}

// Each released pointer keeps the API and DLL alive until after its destructor.
struct Obj(P, Rc<Api>, usize);
impl Drop for Obj {
    fn drop(&mut self) {
        if !self.0.is_null() {
            call!(self.1, self.2, unsafe extern "system" fn(P), self.0);
        }
    }
}
impl Obj {
    fn tensor<T: Scalar>(a: &Rc<Api>, shape: &[i64], data: &[T]) -> R<Self> {
        let mut p = null_mut();
        let size: usize = shape.iter().map(|v| *v as usize).product();
        if !data.is_empty() && data.len() != size {
            return Err(INVALID.into());
        }
        ort!(
            a,
            48,
            (P, *const i64, usize, i32, *mut P),
            a.alloc,
            shape.as_ptr(),
            shape.len(),
            T::CODE,
            &mut p
        );
        let val = Self(p, a.clone(), 96);
        let mut ptr = null_mut();
        ort!(a, 51, (P, *mut P), p, &mut ptr);
        // SAFETY: CreateTensorAsOrtValue allocated exactly size elements of T.
        unsafe {
            if data.is_empty() {
                ptr.cast::<T>().write_bytes(0, size)
            } else {
                ptr.cast::<T>().copy_from_nonoverlapping(data.as_ptr(), size)
            }
        }
        Ok(val)
    }
    fn read<T: Scalar>(&self) -> R<&[T]> {
        let a = &self.1;
        let mut p = null_mut();
        ort!(a, 65, (P, *mut P), self.0, &mut p);
        let info = Self(p, a.clone(), 99);
        let mut len = 0;
        let mut code = 0;
        ort!(a, 60, (P, *mut i32), info.0, &mut code);
        ort!(a, 64, (P, *mut usize), info.0, &mut len);
        if code != T::CODE || len > 10_000_000 {
            return Err(INVALID.into());
        }
        if len == 0 {
            return Ok(&[]);
        }
        let mut ptr = null_mut();
        ort!(a, 51, (P, *mut P), self.0, &mut ptr);
        // SAFETY: runtime has confirmed the element count and scalar type.
        Ok(unsafe { std::slice::from_raw_parts(ptr.cast::<T>(), len) })
    }
}
trait Scalar: Copy {
    const CODE: i32;
}
impl Scalar for f32 {
    const CODE: i32 = 1;
}
impl Scalar for i64 {
    const CODE: i32 = 7;
}

struct Session {
    session: Obj,
    inputs: Vec<CString>,
    outputs: Vec<CString>,
}
impl Session {
    // Hash a receipt miss through the same FILE_SHARE_READ handle. Pin every
    // ancestor and recheck physical identity before ORT reopens the path.
    // No second full-size mapping or 948 MB array on either path.
    fn from_encoder(env: &Obj, options: &Obj, path: &Path, hash: &str, size: u64) -> R<Self> {
        let started = std::time::Instant::now();
        let file = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(path)
            .map_err(|_| INVALID)?;
        if !(1..=registry::GRAPH_LIMIT).contains(&size) || file.metadata().map_err(|_| INVALID)?.len() != size {
            return Err(INVALID.into());
        }
        let receipt = stamp::Receipt::new(&file, hash);
        let hit = receipt.as_ref().is_some_and(stamp::Receipt::matches);
        if !hit {
            verify_digest(&file, hash)?;
        }
        let _parents = stamp::pin_parents(path, &file).ok_or(INVALID)?;
        let trace = std::env::args_os().nth(1).is_some_and(|s| s=="--test-dictation-wav" || s=="--test-asr");
        if trace { println!("encoder_verified_ms={} verified_stamp={hit}", started.elapsed().as_millis()); }
        let inference = std::time::Instant::now();
        let loaded = Self::from_path(env, options, path)?;
        if !hit && let Some(r) = receipt { r.publish(); }
        if trace { println!("encoder_init_ms={} native_path=true", inference.elapsed().as_millis()); }
        Ok(loaded)
    }
    fn from_path(env: &Obj, options: &Obj, path: &Path) -> R<Self> {
        let a = &env.1;
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut p = null_mut();
        // OrtApi slot 7: CreateSession(env, const wchar_t* model_path, options, &session).
        // Loads directly from the read-locked file without copying 542 MiB into Rust heap.
        ort!(
            a,
            7,
            (P, *const u16, P, *mut P),
            env.0,
            wide.as_ptr(),
            options.0,
            &mut p
        );
        Self::describe(a, p)
    }
    fn describe(a: &Rc<Api>, p: P) -> R<Self> {
        let session = Obj(p, a.clone(), 95);
        let names = |output: usize| -> R<Vec<CString>> {
            let mut count = 0;
            ort!(a, 30 + output, (P, *mut usize), p, &mut count);
            (0..count)
                .map(|idx| {
                    let mut text = null_mut();
                    ort!(a, 36 + output, (P, usize, P, *mut P), p, idx, a.alloc, &mut text);
                    let name = unsafe { CStr::from_ptr(text.cast()) }.to_owned();
                    ort!(a, 76, (P, P), a.alloc, text);
                    Ok(name)
                })
                .collect()
        };
        Ok(Self {
            session,
            inputs: names(0)?,
            outputs: names(1)?,
        })
    }
    fn run(&self, inputs: &[Obj]) -> R<Vec<Obj>> {
        self.run_refs(&inputs.iter().collect::<Vec<_>>())
    }
    fn run_refs(&self, inputs: &[&Obj]) -> R<Vec<Obj>> {
        if inputs.len() != self.inputs.len() {
            return Err(INVALID.into());
        }
        let a = &self.session.1;
        let names = |list: &[CString]| list.iter().map(|s| s.as_ptr()).collect::<Vec<_>>();
        let ins = names(&self.inputs);
        let outs = names(&self.outputs);
        let data: Vec<_> = inputs.iter().map(|obj| obj.0).collect();
        let mut results = vec![null_mut(); outs.len()];
        let status = call!(
            a,
            9,
            unsafe extern "system" fn(P, P, *const *const i8, *const P, usize, *const *const i8, usize, *mut P) -> P,
            self.session.0,
            null_mut(),
            ins.as_ptr(),
            data.as_ptr(),
            ins.len(),
            outs.as_ptr(),
            outs.len(),
            results.as_mut_ptr()
        );
        let values: Vec<_> = results.into_iter().map(|v| Obj(v, a.clone(), 96)).collect();
        a.check(status)?;
        Ok(values)
    }
}

fn npy(bytes: &[u8], size: usize) -> R<Vec<f32>> {
    if bytes.len() != 128 + 4 * size {
        return Err(INVALID.into());
    }
    Ok(bytes[128..]
        .chunks(4)
        .map(|s| f32::from_le_bytes(s.try_into().unwrap()))
        .collect())
}
// Fast 320-point real FFT (5 x 64 Cooley-Tukey decomposition) computing the
// exact same 161-bin power spectrum as the reference DFT, ~12x fewer FLOPs.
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

const E2E: &str = r#" !"%&'+,-./0123456789:;?ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz°ЁАБВГДЕЖЗИЙКЛМНОПРСТУФХЦЧШЩЪЫЬЭЮЯабвгдежзийклмнопрстуфхцчшщъыьэюяё—№"#;

// OrtApi v20 slots in onnxruntime_c_api.h. In particular, ORT_ENABLE_ALL
// (99) is *not* a thread count. Passing it to slot 24 creates 98 workers
// per session, including each of the four RNN-T graphs.
fn session_options(a: &Rc<Api>, threads: i32, optimization: i32) -> R<Obj> {
    const SET_GRAPH_OPTIMIZATION: usize = 23;
    const SET_INTRA_OP_THREADS: usize = 24;
    const SET_INTER_OP_THREADS: usize = 25;
    if !(1..=4).contains(&threads) || !matches!(optimization, 0 | 1 | 2 | 99) {
        return Err(INVALID.into());
    }
    let mut p = null_mut();
    ort!(a, 10, (*mut P), &mut p);
    let opts = Obj(p, a.clone(), 100);
    ort!(a, SET_GRAPH_OPTIMIZATION, (P, i32), opts.0, optimization);
    ort!(a, SET_INTRA_OP_THREADS, (P, i32), opts.0, threads);
    ort!(a, SET_INTER_OP_THREADS, (P, i32), opts.0, 1);
    ort!(
        a,
        130,
        (P, *const i8, *const i8),
        opts.0,
        c"session.intra_op.allow_spinning".as_ptr(),
        c"0".as_ptr()
    );
    Ok(opts)
}

fn ort_config(rnnt: bool) -> (i32, i32) {
    if !rnnt {
        return (1, 2);
    }
    let cores = std::thread::available_parallelism().map_or(2, std::num::NonZeroUsize::get);
    let threads = if cores >= 8 {
        4
    } else if cores >= 4 {
        3
    } else {
        2
    };
    // A/B overrides apply only to explicit file-based diagnostics, never to Live.
    if std::env::args_os()
        .nth(1)
        .is_some_and(|arg| arg == "--test-dictation-wav" || arg == "--test-asr")
    {
        let threads = std::env::var("WINDIVE_ORT_THREADS")
            .ok()
            .and_then(|t| t.parse().ok())
            .filter(|t| (1..=4).contains(t))
            .unwrap_or(threads);
        let opt = std::env::var("WINDIVE_ORT_OPT").ok().and_then(|s|s.parse().ok())
            .filter(|n|matches!(n, 0 | 1 | 2 | 99)).unwrap_or(2);
        return (threads, opt);
    }
    // Benchmarked on GigaAM v4 RNN-T (904 MiB): 4 intra-op threads + ORT_ENABLE_EXTENDED (2)
    // cuts streaming inference RTF by ~25% while also minimizing cold load latency.
    (threads, 2)
}

// The encoder treats a short final block as EOF. While VAD is still
// deciding, retain the pre-flush tensors by ownership (no tensor copies).
struct Checkpoint {
    front: Vec<Obj>,
    cache: Vec<Obj>,
    prediction: Option<Vec<Obj>>,
    text_len: usize,
    last: Option<usize>,
    pcm_len: usize,
}

pub struct Giga {
    endpoint: Option<Option<endpoint::Detector>>,
    speculative: Option<Checkpoint>,
    pub dictation: bool,
    chunk: usize,
    e2e: Vec<f32>,
    front: Vec<Obj>,
    cache: Vec<Obj>,
    frontend: Session,
    encoder: Session,
    head: Session,
    joint: Option<Session>,
    prediction: Vec<Obj>,
    env: Obj,
    pcm: Vec<i16>,
    fft: Fft320,
    mel: Vec<f32>,
    cfg: Value,
    vocab: Vec<String>,
    text: String,
    last: Option<usize>,
    // Drop this lease after all the sessions.
    _manifest: std::fs::File,
}
impl Giga {
    #[cfg(feature = "desktop-lab")]
    pub fn new(pack: &Path) -> R<Self> {
        Self::profile(pack, false)
    }
    pub fn profile(pack: &Path, dictation: bool) -> R<Self> {
        let pack = pack.canonicalize().map_err(|_| INVALID)?;
        // Prune obsolete sibling gigaam-v4-r* pack directories (e.g. old 1.9 GB r2) in background.
        if let (Some(parent), Some(cur)) = (pack.parent(), pack.file_name().and_then(|s| s.to_str()))
            && cur.starts_with("gigaam-v4-")
            && let Ok(entries) = std::fs::read_dir(parent)
        {
            for entry in entries.flatten() {
                let name = entry.file_name();
                let name_str = name.to_string_lossy();
                if name_str.starts_with("gigaam-v4-") && name_str != cur && entry.path().is_dir() {
                    let _ = std::fs::remove_dir_all(entry.path());
                }
            }
        }
        let manifest = std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(pack.join("manifest.json"))
            .map_err(|_| INVALID)?;
        let registry = Registry::installed(&pack)?;
        let rnnt = dictation
            && pack.join("dictation").is_dir()
            && registry.data["profiles"]["dictation"]["head"] == "e2e_rnnt";
        let prefix = if rnnt { "dictation" } else { "network" };
        let [raw, front, encoder] = if rnnt {
            let [dec, _, f, e] = registry.rnnt()?;
            [dec, f, e]
        } else {
            registry.graphs()?
        }
        .map(|s| format!("{prefix}/{s}"));
        let load = |name: &str, max: u64| {
            let (hash, size) = registry.file(name)?;
            verified(&pack.join(name), hash, max.min(size))
        };
        let lock_file = |name: &str, max: u64| {
            let (hash, size) = registry.file(name)?;
            verified_file(&pack.join(name), hash, max.min(size))
        };
        let dll = "runtime/onnxruntime/capi/onnxruntime.dll";
        let lock = lock_file(dll, 100_000_000)?;
        let a = Api::load(&pack.join(dll), &lock)?;
        drop(lock);
        let mut p = null_mut();
        ort!(a, 3, (i32, *const i8, *mut P), 3, c"WinDive".as_ptr(), &mut p);
        let env = Obj(p, a.clone(), 92);
        ort!(a, 6, (P), env.0);
        let (threads, optimization) = ort_config(rnnt);
        // These graphs run serially. Only the encoder has work for a pool.
        let opts = session_options(&a, 1, optimization)?;
        let session = |name: &str| -> R<Session> {
            let full = pack.join(name);
            if name == encoder {
                let (hash, size) = registry.file(name)?;
                let parallel = session_options(&a, threads, optimization)?;
                return Session::from_encoder(&env, &parallel, &full, hash, size);
            }
            let lock = lock_file(name, registry::GRAPH_LIMIT)?;
            let _parents = stamp::pin_parents(&full, &lock).ok_or(INVALID)?;
            Session::from_path(&env, &opts, &full)
        };
        let window = npy(&load(&format!("{prefix}/window.npy"), 4096)?.1, 320)?;
        let mel = npy(&load(&format!("{prefix}/mel.npy"), 65536)?.1, 161 * 64)?;
        let fft = Fft320::new(&window)?;
        let cfg: Value =
            serde_json::from_slice(&load(&format!("{prefix}/streaming.json"), 65536)?.1).map_err(|_| INVALID)?;
        let e2e_file = pack.join("network/e2e.f32");
        if cfg["future_context_ms"].as_u64() != Some(registry.profile_context(rnnt) as u64) {
            return Err(INVALID.into());
        }
        let e2e = if !rnnt
            && registry.data["profiles"]["dictation"]["head"] != "raw_ctc"
            && (!registry.legacy || e2e_file.is_file())
        {
            let (_, bytes) = load("network/e2e.f32", 449096)?;
            if bytes.len() != 449096 {
                return Err(INVALID.into());
            }
            bytes
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect()
        } else {
            Vec::new()
        };
        let vocab = serde_json::from_slice(&load(&format!("{prefix}/raw.json"), 65536)?.1).map_err(|_| INVALID)?;
        Ok(Self {
            endpoint: None,
            _manifest: manifest,
            speculative: None,
            dictation,
            prediction: Vec::new(),
            joint: if rnnt {
                Some(session(&format!("dictation/{}", registry.rnnt()?[1]))?)
            } else {
                None
            },
            e2e,
            chunk: registry.profile_context(rnnt) / 10,
            frontend: session(&front)?,
            encoder: session(&encoder)?,
            head: session(&raw)?,
            env,
            pcm: Vec::new(),
            fft,
            mel,
            cfg,
            vocab,
            text: String::new(),
            last: None,
            front: vec![],
            cache: vec![],
        })
    }
    pub(crate) fn prime(&mut self) -> R<()> {
        self.accept(&vec![0; (self.chunk+1) * 160])?;
        self.reset();
        Ok(())
    }
    pub(crate) fn phrase_ended(&mut self, pcm:&[i16;320]) -> Option<bool> {
        if self.endpoint.is_none() {
            self.endpoint=Some(endpoint::Detector::load(&self.env).ok());
        }
        let detector=self.endpoint.as_mut()?.as_mut()?;
        match detector.feed(pcm) {
            Ok(status)=>status,
            Err(_)=>{self.endpoint=Some(None);None}
        }
    }

    pub fn reset(&mut self) {
        if let Some(Some(endpoint))=self.endpoint.as_mut() {endpoint.reset();}
        self.speculative = None;
        self.prediction.clear();
        self.front.clear();
        self.cache.clear();
        self.last = None;
        self.text.clear();
        self.pcm.clear();
    }
    pub(crate) fn partial(&self) -> &str {
        &self.text
    }
    pub fn accept(&mut self, audio: &[i16]) -> R<()> {
        if let Some(state) = self.speculative.take() {
            self.front = state.front;
            self.cache = state.cache;
            if let Some(prediction) = state.prediction {self.prediction = prediction;}
            self.text.truncate(state.text_len);
            self.last = state.last;
            self.pcm.truncate(state.pcm_len);
        }
        self.pcm.extend_from_slice(audio);
        while self.pcm.len() >= (self.chunk + 1) * 160 {
            self.step(self.chunk)?;
            self.pcm.drain(..self.chunk * 160);
        }
        Ok(())
    }
    // Offline WAV comparison only, never used by Live.
    #[cfg(feature = "desktop-lab")]
    pub(crate) fn reference_tail(&mut self) -> R<String> {
        let n = (self.pcm.len() / 160).saturating_sub(1);
        if n > 0 {
            self.step(n)?;
        }
        let text = self.text.trim().to_owned();
        self.reset();
        Ok(text)
    }
    pub fn finish(&mut self) -> R<String> {
        self.finish_after_quiet(0)
    }
    // Run the tail while VAD is still deciding whether this is a pause.
    // Keep the decoder and RNN-T predictor state for a continuing utterance.
    pub(crate) fn drain_quiet(&mut self) -> R<()> {
        if self.pcm.is_empty() || self.speculative.is_some() { return Ok(()); }
        // Consume only complete, non-speculative chunks with real lookahead.
        while self.pcm.len() >= (self.chunk + 1) * 160 {
            if let Err(e) = self.step(self.chunk) { self.reset(); return Err(e); }
            self.pcm.drain(..self.chunk * 160);
        }
        // A partial lookahead cannot be discarded if the speaker resumes.
        // Compact speculative input uses a separate PCM backup in that case.
        let frames = self.pcm.len().div_ceil(160);
        self.speculative = Some(Checkpoint {
            front: Vec::new(), cache: Vec::new(), prediction: None,
            text_len: self.text.len(), last: self.last, pcm_len: self.pcm.len(),
        });
        self.pcm.resize((frames + 1) * 160, 0);
        let saved = (frames > self.chunk).then(||self.pcm.clone());
        let mut left = frames;
        while left > 0 {
            let n = left.min(self.chunk);
            if let Err(e) = self.step(n) {
                self.reset();
                return Err(e);
            }
            left -= n;
            if left > 0 { self.pcm.drain(..n*160); }
        }
        if let Some(pcm) = saved { self.pcm=pcm; }
        Ok(())
    }
    pub(crate) fn finish_after_quiet(&mut self, quiet_ms: u32) -> R<String> {
        if self.speculative.take().is_some() { self.pcm.clear(); }
        let result = (|| {
            // Empty PCM can also mean an exact chunk boundary with live state.
            let mut frames = tail_frames(self.pcm.len(), quiet_ms, !self.cache.is_empty());
            if frames == 0 {
                return Ok(());
            }
            // One additional hop is lookahead for the 320-sample FFT window.
            self.pcm.resize((frames + 1) * 160, 0);
            while frames > 0 {
                let n = frames.min(self.chunk);
                self.step(n)?;
                self.pcm.drain(..n * 160);
                frames -= n;
            }
            Ok(())
        })();
        let text = self.text.trim().to_string();
        self.reset();
        result.map(|_| text)
    }
    fn features(&self, frames: usize) -> Vec<f32> {
        let mut out = vec![(1e-9_f32).ln(); 64 * self.chunk];
        let mut power = [0f32; 161];
        for index in 0..frames {
            let audio = &self.pcm[index * 160..][..320];
            self.fft.power(audio, &mut power);
            let mut bands = [0f32; 64];
            for (&p, filters) in power.iter().zip(self.mel.chunks_exact(64)) {
                for (band, f) in bands.iter_mut().zip(filters) {
                    *band += f * p;
                }
            }
            for (i, b) in bands.iter().enumerate() {
                out[i * self.chunk + index] = b.clamp(1e-9, 1e9).ln();
            }
        }
        out
    }
    fn step(&mut self, frames: usize) -> R<()> {
        let a = &self.env.1;
        let zeroes = |states: &Value| -> R<Vec<Obj>> {
            states
                .as_array()
                .ok_or(INVALID)?
                .iter()
                .map(|s| {
                    let dims: Vec<i64> = serde_json::from_value(s["shape"].clone()).map_err(|_| INVALID)?;
                    Obj::tensor::<f32>(a, &dims, &[])
                })
                .collect()
        };
        if self.front.is_empty() {
            self.front = zeroes(&self.cfg["frontend"]["states"])?;
            self.cache = vec![Obj::tensor(a, &[1], &[0i64])?, Obj::tensor(a, &[1], &[0i64])?];
            self.cache.extend(zeroes(&self.cfg["states"])?);
        }
        let mut input = vec![
            Obj::tensor(a, &[1, 64, self.chunk as i64], &self.features(frames))?,
            Obj::tensor(a, &[1], &[frames as i64])?,
        ];
        input.append(&mut self.front);
        let mut front = self.frontend.run(&input)?;
        self.front = front.split_off(2);
        front.append(&mut self.cache);
        let mut enc = self.encoder.run(&front)?;
        self.cache = enc.split_off(2);
        if let Some(state) = &mut self.speculative && state.front.is_empty() {
            state.front = input.split_off(2);
            state.cache = front.split_off(2);
        }
        let rows = enc[1].read::<i64>()?[0] as usize;
        if let Some(joint) = &self.joint {
            let src = enc[0].read::<f32>()?;
            let stride = src.len() / 768;
            let blank = self.vocab.len();
            if stride < rows || src.len() != stride * 768 || blank != 1024 {
                return Err(INVALID.into());
            }
            let predict = |id: usize, state: &[Obj]| -> R<Vec<Obj>> {
                let x = Obj::tensor(a, &[1, 1], &[id as i64])?;
                if state.is_empty() {
                    let zero = Obj::tensor::<f32>(a, &[1, 1, 320], &[])?;
                    self.head.run_refs(&[&x, &zero, &zero])
                } else {
                    self.head.run_refs(&[&x, &state[1], &state[2]])
                }
            };
            if self.prediction.is_empty() {
                if let Some(state) = &mut self.speculative { state.prediction = Some(Vec::new()); }
                self.prediction = predict(blank, &[])?;
            }
            for t in 0..rows {
                let frame: [f32; 768] = std::array::from_fn(|i| src[i * stride + t]);
                let x = Obj::tensor(a, &[1, 768, 1], &frame)?;
                // Official greedy RNN-T decoder advances on blank, otherwise
                // retains state across chunks and emits at most ten symbols.
                for _ in 0..10 {
                    if self.prediction.len() != 3 {
                        return Err(INVALID.into());
                    }
                    let y = Obj::tensor(a, &[1, 320, 1], self.prediction[0].read::<f32>()?)?;
                    let result = joint.run_refs(&[&x, &y])?;
                    let scores = result.first().ok_or(INVALID)?.read::<f32>()?;
                    if scores.len() != blank + 1 {
                        return Err(INVALID.into());
                    }
                    let (id, _) = scores
                        .iter()
                        .enumerate()
                        .max_by(|a, b| a.1.total_cmp(b.1))
                        .ok_or(INVALID)?;
                    if id == blank {
                        break;
                    }
                    self.text.push_str(&self.vocab[id]);
                    let next = predict(id, &self.prediction)?;
                    let prev = std::mem::replace(&mut self.prediction, next);
                    if let Some(state) = &mut self.speculative {
                        state.prediction.get_or_insert(prev);
                    }
                }
            }
            return Ok(());
        }
        if self.dictation && !self.e2e.is_empty() {
            // GigaAM v4 CTC head is a 1x1 convolution over [1,768,T].
            // Greedy decoding needs only argmax, which is unchanged by log-softmax.
            let src = enc[0].read::<f32>()?;
            let stride = src.len() / 768;
            if stride < rows || src.len() != stride * 768 {
                return Err(INVALID.into());
            }
            let (weight, bias) = self.e2e.split_at(146 * 768);
            for t in 0..rows {
                let mut best = 0;
                let mut high = f32::NEG_INFINITY;
                for (k, w) in weight.chunks_exact(768).enumerate() {
                    let score = w
                        .iter()
                        .enumerate()
                        .fold(bias[k], |acc, (j, v)| acc + v * src[j * stride + t]);
                    if score > high {
                        best = k;
                        high = score;
                    }
                }
                if self.last != Some(best)
                    && let Some(c) = E2E.chars().nth(best)
                {
                    self.text.push(c);
                }
                self.last = Some(best);
            }
            return Ok(());
        }
        let scores = self.head.run(&enc[..1])?;
        for row in scores[0].read::<f32>()?.chunks_exact(self.vocab.len() + 1).take(rows) {
            let best = row
                .iter()
                .enumerate()
                .max_by(|a, b| a.1.total_cmp(b.1))
                .ok_or(INVALID)?
                .0;
            if Some(best) != self.last && best < self.vocab.len() {
                self.text.push_str(&self.vocab[best]);
            }
            self.last = Some(best);
        }
        Ok(())
    }
}

fn tail_frames(samples: usize, quiet_ms: u32, has_state: bool) -> usize {
    if samples == 0 && !has_state {
        return 0;
    }
    samples.div_ceil(160) + 20usize.saturating_sub((quiet_ms / 10) as usize)
}
#[test]
fn finish_boundary_reuses_silence_from_gate() {
    assert_eq!(tail_frames(0, 0, false), 0);
    assert_eq!(tail_frames(0, 0, true), 20);
    assert_eq!(tail_frames(0, 120, true), 8);
    assert_eq!(tail_frames(0, 240, true), 0);
    assert_eq!(tail_frames(1, 240, true), 1);
    assert_eq!(tail_frames(160, 180, true), 3);
    assert_eq!(tail_frames(161, 240, true), 2);
}
#[test]
fn last_hop_and_partial_frame_survive() {
    for n in [1, 159, 160, 161, 320, 2559, 2560, 2719, 10239] {
        assert_eq!(tail_frames(n, 0, false) - 20, (n - 1) / 160 + 1);
        assert!((tail_frames(n, 0, false) + 1) * 160 >= n + 3200 + 160);
    }
}
