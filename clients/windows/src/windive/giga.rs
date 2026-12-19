//! Russian streaming GigaAM v4. Same 160 ms CTC model as the optional 0.8
//! pack. Uses only the native ONNX runtime and model files, no Python or NumPy.
//! Model and streaming layout by Giga (MIT), see GigaAM-LICENSE in the pack.
mod materialize;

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

const MANIFEST: &str = "2c2b70bef8e4c3e4580fe580316104dae0798aad19e6a7a3ec6315785fa9af89";
const NATIVE: &str = "2a83cac62023f02f84ce835aa9cdfae9b092f11da2150b02ec3126bd219359de";
const NATIVE_INDEX: &[u8] = include_bytes!("giga/manifest.json");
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
    let mut file = std::fs::OpenOptions::new()
        .read(true)
        .share_mode(1)
        .open(path)
        .map_err(|_| INVALID)?;
    if file.metadata().map_err(|_| INVALID)?.len() > max {
        return Err(INVALID.into());
    }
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
    if HEXLOWER.encode(&digest) != expected {
        return Err(INVALID.into());
    }
    Ok(file)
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
    if super::sha256(&buf)? != expected {
        return Err(INVALID.into());
    }
    Ok((file, buf))
}

fn read_manifest(pack: &Path) -> R<Value> {
    let file = pack.join("manifest.json");
    let (_, bytes) = verified(&file, NATIVE, 100_000).or_else(|_| verified(&file, MANIFEST, 100_000))?;
    serde_json::from_slice(&bytes).map_err(|_| INVALID.into())
}
pub(super) fn verify_pack(pack: &Path, stop: &std::sync::atomic::AtomicBool) -> R<()> {
    let index = read_manifest(pack)?;
    let native: Value = serde_json::from_slice(NATIVE_INDEX).map_err(|_| INVALID)?;
    for (name, hash) in native.as_object().ok_or(INVALID)? {
        if stop.load(std::sync::atomic::Ordering::Acquire) {
            return Err("Установка GigaAM отменена.".into());
        }
        if index[name] != *hash {
            return Err(INVALID.into());
        }
        verified_file(&pack.join(name), hash.as_str().ok_or(INVALID)?, 1_000_000_000)
            .map_err(|_| format!("Не совпала контрольная сумма GigaAM · {name}"))?;
    }
    Ok(())
}
pub(super) fn assemble(
    input: &mut std::fs::File,
    pack: &Path,
    stop: &std::sync::atomic::AtomicBool,
    emit: &mut impl FnMut(String),
) -> R<()> {
    use std::io::Write;
    let network = pack.join("network");
    std::fs::create_dir(&network).map_err(|e| e.to_string())?;
    materialize::assemble(input, &network, stop, emit)?;
    // The verified v4 checkpoint stores the two fp32 arrays in separate ZIP entries.
    use std::io::{Read, Seek, SeekFrom};
    let mut head = vec![0; 449096];
    input
        .seek(SeekFrom::Start(471924736))
        .and_then(|_| input.read_exact(&mut head[..448512]))
        .and_then(|_| input.seek(SeekFrom::Start(472373376)))
        .and_then(|_| input.read_exact(&mut head[448512..]))
        .map_err(|_| INVALID)?;
    if super::sha256(&head)? != E2E_HASH {
        return Err(INVALID.into());
    }
    std::fs::write(network.join("e2e.f32"), head).map_err(|_| INVALID)?;
    for (name, data) in [
        ("GigaAM-LICENSE", &include_bytes!("giga/GigaAM-LICENSE")[..]),
        ("manifest.json", NATIVE_INDEX),
    ] {
        std::fs::File::create_new(pack.join(name))
            .and_then(|mut f| f.write_all(data))
            .map_err(|e| e.to_string())?;
    }
    emit("Проверяю 13 файлов GigaAM…".into());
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
impl Api {
    fn load(path: &Path) -> R<Rc<Self>> {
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
struct Fft320 {
    window: [f32; 320],
    tw64: [(f32, f32); 32],
    tw320: [[(f32, f32); 64]; 5],
    tw5: [[(f32, f32); 5]; 5],
}

impl Fft320 {
    fn new(win: &[f32]) -> R<Self> {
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

    fn power(&self, audio: &[i16], out: &mut [f32; 161]) {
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

const E2E_HASH: &str = "6cac74681f939aebd7d97988ec10ed49ce27cba2800c3b67c400d0b0037ce22f";
const E2E: &str = r#" !"%&'+,-./0123456789:;?ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz°ЁАБВГДЕЖЗИЙКЛМНОПРСТУФХЦЧШЩЪЫЬЭЮЯабвгдежзийклмнопрстуфхцчшщъыьэюяё—№"#;

pub struct Giga {
    pub dictation: bool,
    e2e: Vec<f32>,
    front: Vec<Obj>,
    cache: Vec<Obj>,
    frontend: Session,
    encoder: Session,
    head: Session,
    env: Obj,
    pcm: Vec<i16>,
    fft: Fft320,
    mel: Vec<f32>,
    cfg: Value,
    vocab: Vec<String>,
    text: String,
    last: Option<usize>,
}
impl Giga {
    pub fn new(pack: &Path) -> R<Self> {
        let pack = pack.canonicalize().map_err(|_| INVALID)?;
        let manifest = read_manifest(&pack)?;
        let load = |name: &str, max: u64| verified(&pack.join(name), manifest[name].as_str().ok_or(INVALID)?, max);
        let lock_file =
            |name: &str, max: u64| verified_file(&pack.join(name), manifest[name].as_str().ok_or(INVALID)?, max);
        let dll = "runtime/onnxruntime/capi/onnxruntime.dll";
        let lock = lock_file(dll, 100_000_000)?;
        let a = Api::load(&pack.join(dll))?;
        drop(lock);
        let mut p = null_mut();
        ort!(a, 3, (i32, *const i8, *mut P), 3, c"WinDive".as_ptr(), &mut p);
        let env = Obj(p, a.clone(), 92);
        ort!(a, 6, (P), env.0);
        ort!(a, 10, (*mut P), &mut p);
        let opts = Obj(p, a.clone(), 100);
        ort!(a, 24, (P, i32), opts.0, 2);
        ort!(a, 25, (P, i32), opts.0, 1);
        ort!(
            a,
            130,
            (P, *const i8, *const i8),
            opts.0,
            c"session.intra_op.allow_spinning".as_ptr(),
            c"0".as_ptr()
        );
        let session = |name: &str| -> R<Session> {
            let full = pack.join(name);
            let _lock = lock_file(name, 1_000_000_000)?;
            Session::from_path(&env, &opts, &full)
        };
        let window = npy(&load("network/window.npy", 4096)?.1, 320)?;
        let mel = npy(&load("network/mel.npy", 65536)?.1, 161 * 64)?;
        let fft = Fft320::new(&window)?;
        let cfg = serde_json::from_slice(&load("network/streaming.json", 65536)?.1).map_err(|_| INVALID)?;
        let e2e_file = pack.join("network/e2e.f32");
        let e2e = if e2e_file.is_file() {
            let (_, bytes) = verified(&e2e_file, E2E_HASH, 449096)?;
            bytes
                .chunks_exact(4)
                .map(|b| f32::from_le_bytes([b[0], b[1], b[2], b[3]]))
                .collect()
        } else {
            Vec::new()
        };
        let vocab = serde_json::from_slice(&load("network/raw.json", 4096)?.1).map_err(|_| INVALID)?;
        Ok(Self {
            dictation: false,
            e2e,
            frontend: session("network/v4_ctc_160ms_stream_frontend.onnx")?,
            encoder: session("network/v4_ctc_160ms_stream_step.onnx")?,
            head: session("network/v4_ctc_160ms_raw_ctc.onnx")?,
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
    pub fn reset(&mut self) {
        self.front.clear();
        self.cache.clear();
        self.last = None;
        self.text.clear();
        self.pcm.clear();
    }
    pub(crate) fn partial(&self)->&str { &self.text }
    pub fn accept(&mut self, audio: &[i16]) -> R<()> {
        self.pcm.extend_from_slice(audio);
        while self.pcm.len() >= 2720 {
            self.step(16)?;
            self.pcm.drain(..2560);
        }
        Ok(())
    }
    pub fn finish(&mut self) -> R<String> {
        let frames = (self.pcm.len() / 160).saturating_sub(1);
        let result = if frames > 0 { self.step(frames) } else { Ok(()) };
        let text = self.text.trim().to_string();
        self.reset();
        result.map(|_| text)
    }
    fn features(&self, frames: usize) -> [f32; 1024] {
        let mut out = [0.; 1024];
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
                out[i * 16 + index] = b.clamp(1e-9, 1e9).ln();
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
            Obj::tensor(a, &[1, 64, 16], &self.features(frames))?,
            Obj::tensor(a, &[1], &[frames as i64])?,
        ];
        input.append(&mut self.front);
        let mut front = self.frontend.run(&input)?;
        self.front = front.split_off(2);
        front.append(&mut self.cache);
        let mut enc = self.encoder.run(&front)?;
        self.cache = enc.split_off(2);
        let rows = enc[1].read::<i64>()?[0] as usize;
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
