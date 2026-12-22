//! Offline GigaAM and GigaEdge inference. Only pinned local assets reach native code.
#[path = "audio.rs"]
pub mod audio;
#[path = "installer.rs"]
pub mod installer;
use crate::{CANCEL, R};
use serde_json::Value as Json;
use std::{
    collections::HashSet,
    ffi::{CStr, CString, c_char, c_void},
    fs::{File, OpenOptions},
    io::{Read, Seek, SeekFrom},
    os::windows::{
        ffi::OsStrExt,
        fs::{MetadataExt, OpenOptionsExt},
    },
    path::{Path, PathBuf},
    ptr::{self, NonNull},
    slice,
    sync::atomic::Ordering::Relaxed,
};
use windows::{
    Win32::{
        Foundation::{FreeLibrary, HMODULE},
        Security::Cryptography::{
            BCRYPT_HASH_HANDLE, BCRYPT_SHA256_ALG_HANDLE, BCryptCreateHash, BCryptDestroyHash, BCryptFinishHash,
            BCryptHashData,
        },
        System::LibraryLoader::{GetProcAddress, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW},
    },
    core::PCWSTR,
};

fn manifest() -> R<Json> {
    Ok(crate::config::registries()?.0)
}

fn wide_path(path: &Path) -> Vec<u16> {
    path.as_os_str().encode_wide().chain([0]).collect()
}

fn relative(name: &str) -> bool {
    name.split('/').all(|s| {
        !s.is_empty() && !s.ends_with('.') && s.bytes().all(|b| b.is_ascii_alphanumeric() || b"-_.".contains(&b))
    })
}

struct Hash(BCRYPT_HASH_HANDLE);
impl Drop for Hash {
    fn drop(&mut self) {
        unsafe { BCryptDestroyHash(self.0) };
    }
}

#[derive(Default)]
struct Pins {
    dirs: HashSet<PathBuf>,
    held: Vec<File>,
}
impl Pins {
    fn directory(&mut self, path: &Path) -> R {
        let parents: Vec<_> = path.ancestors().collect();
        for dir in parents.into_iter().rev() {
            if self.dirs.contains(dir) {
                continue;
            }
            let file = OpenOptions::new()
                .access_mode(0)
                .share_mode(3)
                .custom_flags(0x0220_0000) // BACKUP_SEMANTICS | OPEN_REPARSE_POINT
                .open(dir)?;
            let meta = file.metadata()?;
            if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {
                return Err("Invalid speech directory".into());
            }
            self.held.push(file); // no FILE_SHARE_DELETE: keep the verified path stable
            self.dirs.insert(dir.to_owned());
        }
        Ok(())
    }
    fn file(&mut self, base: &Path, name: &str, pin: &Json) -> R<(PathBuf, &mut File)> {
        if !relative(name) {
            return Err("Invalid speech file name".into());
        }
        let expected = pin["sha256"].as_str().ok_or("Missing speech file hash")?;
        let path = base.join(name);
        self.directory(path.parent().ok_or("Missing speech directory")?)?;
        let mut file = OpenOptions::new()
            .read(true)
            .share_mode(1)
            .custom_flags(0x0820_0000) // SEQUENTIAL_SCAN | OPEN_REPARSE_POINT
            .open(&path)?;
        let meta = file.metadata()?;
        if !meta.is_file() || meta.file_attributes() & 0x400 != 0 || Some(meta.len()) != pin["size"].as_u64() {
            return Err(format!("Invalid speech file: {name}").into());
        }
        // Stream the hash: an encoder graph is nearly 1 GB. Keep the same handle
        // open without write/delete sharing throughout inference (SDK reopens by path).
        let mut hash = BCRYPT_HASH_HANDLE::default();
        unsafe { BCryptCreateHash(BCRYPT_SHA256_ALG_HANDLE, &mut hash, None, None, 0).ok()? };
        let hash = Hash(hash);
        let mut buf = vec![0; 1024 * 1024];
        loop {
            let count = file.read(&mut buf)?;
            if count == 0 {
                break;
            }
            unsafe { BCryptHashData(hash.0, &buf[..count], 0).ok()? };
        }
        let mut digest = [0u8; 32];
        unsafe { BCryptFinishHash(hash.0, &mut digest, 0).ok()? };
        if data_encoding::HEXLOWER.encode(&digest) != expected {
            return Err(format!("Speech file hash mismatch: {name}").into());
        }
        file.seek(SeekFrom::Start(0))?;
        self.held.push(file);
        Ok((path, self.held.last_mut().unwrap()))
    }
    fn read(&mut self, base: &Path, name: &str, pins: &Json) -> R<Vec<u8>> {
        let (_, file) = self.file(base, name, &pins[name])?;
        let mut bytes = Vec::new();
        file.take(128 * 1024).read_to_end(&mut bytes)?;
        if bytes.len() as u64 != file.metadata()?.len() {
            return Err("Speech metadata exceeds size limit".into());
        }
        Ok(bytes)
    }
}

type P = *mut c_void;
type Str = *const c_char;
#[derive(Clone, Copy)]
struct Api(*const *const c_void);
// OrtApi v20 pointer table, indexed according to the vendored onnxruntime_c_api.h.
macro_rules! ort_slots {
    ($($slot:literal $name:ident ($($arg:ident: $ty:ty),*) ;)*) => { impl Api {
        $(fn $name(self, $($arg: $ty),*) -> R {
            let call: unsafe extern "system" fn($($ty),*) -> P = unsafe { std::mem::transmute(*self.0.add($slot)) };
            let status = unsafe { call($($arg),*) };
            if status.is_null() { return Ok(()); }
            self.release(93, status);
            Err(concat!("ONNX Runtime: ", stringify!($name)).into())
        })*
    } };
}
ort_slots! {
    3 create_env(level:i32, id:Str, out:&mut P);
    6 disable_telemetry(env:P);
    7 create_session(env:P, path:*const u16, opts:P, out:&mut P);
    9 run(session:P, opts:P, inputs:*const Str, values:*const P, n:usize, outputs:*const Str, m:usize, out:*mut P);
    10 options(out:&mut P);
    23 optimization(opts:P, level:i32);
    24 intra_threads(opts:P, n:i32);
    25 inter_threads(opts:P, n:i32);
    30 input_count(session:P, n:&mut usize);
    31 output_count(session:P, n:&mut usize);
    36 input_name(session:P, n:usize, alloc:P, out:&mut P);
    37 output_name(session:P, n:usize, alloc:P, out:&mut P);
    48 create_tensor(alloc:P, shape:*const i64, rank:usize, element:i32, out:&mut P);
    51 tensor_data(value:P, out:&mut P);
    60 element_type(info:P, out:&mut i32);
    61 rank(info:P, out:&mut usize);
    62 dimensions(info:P, out:*mut i64, n:usize);
    65 tensor_info(tensor:P, out:&mut P);
    76 allocator_free(alloc:P, data:P);
    78 allocator(out:&mut P);
    130 session_config(opts:P, name:Str, value:Str);
}
impl Api {
    fn release(self, slot: usize, p: P) {
        let release: unsafe extern "system" fn(P) = unsafe { std::mem::transmute(*self.0.add(slot)) };
        unsafe { release(p) };
    }
    fn own(self, slot: usize, p: P) -> R<Owned> {
        Ok(Owned {
            api: self,
            slot,
            ptr: NonNull::new(p).ok_or("Null ONNX Runtime handle")?,
        })
    }
}
struct Owned {
    api: Api,
    slot: usize,
    ptr: NonNull<c_void>,
}
impl Owned {
    fn raw(&self) -> P {
        self.ptr.as_ptr()
    }
}
impl Drop for Owned {
    fn drop(&mut self) {
        self.api.release(self.slot, self.raw());
    }
}

struct Library(HMODULE);
impl Drop for Library {
    fn drop(&mut self) {
        let _ = unsafe { FreeLibrary(self.0) };
    }
}
struct Ort {
    api: Api,
    env: Owned,
    alloc: P,
    _dll: Library,
    _pins: Pins,
}
impl Ort {
    fn new(pack: &Path, pins: &Json) -> R<Self> {
        const DLL: &str = "runtime/onnxruntime/capi/onnxruntime.dll";
        const SHARED: &str = "runtime/onnxruntime/capi/onnxruntime_providers_shared.dll";
        let mut held = Pins::default();
        held.file(pack, SHARED, &pins[SHARED])?;
        let (path, _) = held.file(pack, DLL, &pins[DLL])?;
        let name = wide_path(&path);
        let dll = Library(unsafe { LoadLibraryExW(PCWSTR(name.as_ptr()), None, LOAD_LIBRARY_SEARCH_SYSTEM32)? });
        #[repr(C)]
        struct Base {
            get_api: unsafe extern "system" fn(u32) -> *const *const c_void,
            _version_string: unsafe extern "system" fn() -> Str,
        }
        let symbol = unsafe { GetProcAddress(dll.0, windows::core::PCSTR(c"OrtGetApiBase".as_ptr().cast())) }
            .ok_or("Missing ONNX Runtime entry point")?;
        let base: unsafe extern "system" fn() -> *const Base = unsafe { std::mem::transmute(symbol) };
        let base = unsafe { base().as_ref() }.ok_or("Missing ONNX Runtime API base")?;
        let api = Api(unsafe { (base.get_api)(20) });
        if api.0.is_null() {
            return Err("Missing ONNX Runtime API v20".into());
        }
        let mut env = ptr::null_mut();
        api.create_env(4, c"WinDive".as_ptr(), &mut env)?;
        let env = api.own(92, env)?;
        api.disable_telemetry(env.raw())?;
        let mut alloc = ptr::null_mut();
        api.allocator(&mut alloc)?;
        if alloc.is_null() {
            return Err("Missing ONNX Runtime allocator".into());
        }
        Ok(Self {
            api,
            env,
            alloc,
            _dll: dll,
            _pins: held,
        })
    }
}

struct Session {
    handle: Owned,
    ins: Vec<CString>,
    outs: Vec<CString>,
}
impl Session {
    fn new(rt: &Ort, path: &Path, n: usize, m: usize) -> R<Self> {
        let api = rt.api;
        let mut p = ptr::null_mut();
        api.options(&mut p)?;
        let opts = api.own(100, p)?;
        api.optimization(opts.raw(), 1)?;
        let threads = std::thread::available_parallelism().map_or(1, |n| n.get().min(4)) as i32;
        api.intra_threads(opts.raw(), threads)?;
        api.inter_threads(opts.raw(), 1)?;
        api.session_config(opts.raw(), c"session.intra_op.allow_spinning".as_ptr(), c"0".as_ptr())?;
        let path = wide_path(path);
        p = ptr::null_mut();
        api.create_session(rt.env.raw(), path.as_ptr(), opts.raw(), &mut p)?;
        let handle = api.own(95, p)?;
        let names = |input, expected| -> R<Vec<CString>> {
            let mut count = 0;
            if input {
                api.input_count(p, &mut count)?
            } else {
                api.output_count(p, &mut count)?
            }
            if count != expected {
                return Err("Unexpected speech graph signature".into());
            }
            (0..count)
                .map(|i| {
                    let mut name = ptr::null_mut();
                    if input {
                        api.input_name(p, i, rt.alloc, &mut name)?
                    } else {
                        api.output_name(p, i, rt.alloc, &mut name)?
                    }
                    if name.is_null() {
                        return Err("Unnamed speech graph tensor".into());
                    }
                    let value = unsafe { CStr::from_ptr(name.cast()) }.to_owned();
                    api.allocator_free(rt.alloc, name)?;
                    Ok(value)
                })
                .collect()
        };
        Ok(Self {
            handle,
            ins: names(true, n)?,
            outs: names(false, m)?,
        })
    }
    fn run<'a>(&self, inputs: impl IntoIterator<Item = &'a Owned>) -> R<Vec<Owned>> {
        let api = self.handle.api;
        let inputs: Vec<_> = inputs.into_iter().map(Owned::raw).collect();
        if inputs.len() != self.ins.len() {
            return Err("Incorrect speech graph input count".into());
        }
        let ins: Vec<_> = self.ins.iter().map(|s| s.as_ptr()).collect();
        let outs: Vec<_> = self.outs.iter().map(|s| s.as_ptr()).collect();
        let mut raw = vec![ptr::null_mut(); outs.len()];
        let status = api.run(
            self.handle.raw(),
            ptr::null_mut(),
            ins.as_ptr(),
            inputs.as_ptr(),
            inputs.len(),
            outs.as_ptr(),
            outs.len(),
            raw.as_mut_ptr(),
        );
        let owned: Vec<_> = raw.into_iter().map(|p| api.own(96, p)).collect();
        status?; // release any partially produced values if Run failed
        owned.into_iter().collect()
    }
}

trait Elem: Copy + Default {
    const TYPE: i32;
}
impl Elem for f32 {
    const TYPE: i32 = 1;
}
impl Elem for i64 {
    const TYPE: i32 = 7;
}
fn elements(shape: &[i64]) -> R<usize> {
    shape.iter().try_fold(1_usize, |n, &d| {
        if !(0..=20_000_000).contains(&d) {
            return Err("Invalid speech tensor dimension".into());
        }
        n.checked_mul(d as usize)
            .filter(|&n| n <= 20_000_000)
            .ok_or_else(|| "Speech tensor exceeds size limit".into())
    })
}
fn tensor<T: Elem>(rt: &Ort, shape: &[i64], data: &[T]) -> R<Owned> {
    if elements(shape)? != data.len() {
        return Err("Incorrect speech tensor shape".into());
    }
    let mut p = ptr::null_mut();
    rt.api
        .create_tensor(rt.alloc, shape.as_ptr(), shape.len(), T::TYPE, &mut p)?;
    let value = rt.api.own(96, p)?;
    if !data.is_empty() {
        let mut dst = ptr::null_mut();
        rt.api.tensor_data(value.raw(), &mut dst)?;
        if dst.is_null() {
            return Err("Missing speech tensor data".into());
        }
        unsafe { ptr::copy_nonoverlapping(data.as_ptr(), dst.cast(), data.len()) };
    }
    Ok(value)
}
impl Owned {
    fn read<T: Elem>(&self) -> R<(Vec<i64>, &[T])> {
        let mut p = ptr::null_mut();
        self.api.tensor_info(self.raw(), &mut p)?;
        let info = self.api.own(99, p)?;
        let (mut rank, mut ty) = (0, 0);
        self.api.rank(info.raw(), &mut rank)?;
        self.api.element_type(info.raw(), &mut ty)?;
        if rank > 8 || ty != T::TYPE {
            return Err("Unexpected speech tensor format".into());
        }
        let mut shape = vec![0; rank];
        self.api.dimensions(info.raw(), shape.as_mut_ptr(), rank)?;
        let n = elements(&shape)?;
        if n == 0 {
            return Ok((shape, &[]));
        }
        self.api.tensor_data(self.raw(), &mut p)?;
        if p.is_null() {
            return Err("Missing speech tensor output".into());
        }
        Ok((shape, unsafe { slice::from_raw_parts(p.cast(), n) }))
    }
    fn scalar<T: Elem>(&self) -> R<T> {
        let (_, data) = self.read::<T>()?;
        match data {
            [v] => Ok(*v),
            _ => Err("Expected scalar speech output".into()),
        }
    }
}

const HOP: usize = 160;
const FRAME: usize = 2 * HOP;
const MELS: usize = 64;
const ENCODER: usize = 768;
const PREDICTOR: usize = 320;

fn npy(bytes: &[u8], shape: &str, n: usize) -> R<Vec<f32>> {
    if !bytes.starts_with(b"\x93NUMPY\x01\x00") || bytes.len() < 10 {
        return Err("Invalid NumPy feature table".into());
    }
    let start = 10 + u16::from_le_bytes([bytes[8], bytes[9]]) as usize;
    let header = std::str::from_utf8(bytes.get(10..start).ok_or("Truncated NumPy header")?)?;
    if !header.contains("'descr': '<f4'")
        || !header.contains("'fortran_order': False")
        || !header.contains(shape)
        || bytes.len() - start != n * 4
    {
        return Err("Unexpected NumPy feature table format".into());
    }
    let values: Vec<_> = bytes[start..]
        .chunks_exact(4)
        .map(|b| f32::from_le_bytes(b.try_into().unwrap()))
        .collect();
    if !values.iter().all(|v| v.is_finite()) {
        return Err("Non-finite feature table".into());
    }
    Ok(values)
}

type Complex = (f32, f32);
fn mul((a, b): Complex, (c, d): Complex) -> Complex {
    (a * c - b * d, a * d + b * c)
}
struct Mel {
    roots: Vec<Complex>,
    window: Vec<f32>,
    weights: Vec<f32>,
    power: bool,
}
impl Mel {
    fn new(n: usize, window: Vec<f32>, weights: Vec<f32>, power: bool) -> Self {
        let roots = (0..n)
            .map(|j| {
                let angle = -std::f64::consts::TAU * j as f64 / n as f64;
                (angle.cos() as f32, angle.sin() as f32)
            })
            .collect();
        Self {
            roots,
            window,
            weights,
            power,
        }
    }
    fn eou() -> Self {
        let window = (0..FRAME)
            .map(|i| 0.5 - 0.5 * (std::f32::consts::TAU * i as f32 / (FRAME - 1) as f32).cos())
            .collect();
        let mel = |hz: f32| 2595.0 * (1.0 + hz / 700.0).log10();
        let spacing = mel(8000.0) / (MELS + 1) as f32;
        let weights = (0..=256)
            .flat_map(|k| {
                let x = mel(k as f32 * 16000.0 / 512.0) / spacing;
                (1..=MELS).map(move |i| (1.0 - (x - i as f32).abs()).max(0.0))
            })
            .collect();
        Self::new(512, window, weights, false)
    }
    fn frame(&self, pcm: &[f32]) -> [f32; MELS] {
        let n = self.roots.len();
        // 320 = 5 * 64 for GigaAM; EOU uses a zero-padded radix-2 transform.
        let size = 1_usize << n.trailing_zeros();
        let lanes = n / size;
        let mut buf = [(0.0, 0.0); 512];
        for lane in 0..lanes {
            let part = &mut buf[lane * size..(lane + 1) * size];
            for (i, zi) in (0..size).zip((0..size).map(|i| i.reverse_bits() >> (usize::BITS - size.ilog2()))) {
                let j = lane + i * lanes;
                if j < FRAME {
                    part[zi].0 = pcm[j] * self.window[j];
                }
            }
            let mut width = 2;
            while width <= size {
                for chunk in part.chunks_exact_mut(width) {
                    let (left, right) = chunk.split_at_mut(width / 2);
                    for (j, (a, b)) in left.iter_mut().zip(right).enumerate() {
                        let (x, y) = mul(*b, self.roots[j * (n / width)]);
                        *b = (a.0 - x, a.1 - y);
                        *a = (a.0 + x, a.1 + y);
                    }
                }
                width *= 2;
            }
        }
        let mut out = [0.0; MELS];
        for (k, w) in self.weights.chunks_exact(MELS).enumerate() {
            let (mut re, mut im) = buf[k % size];
            for lane in 1..lanes {
                let (r, i) = mul(buf[lane * size + k % size], self.roots[k * lane % n]);
                re += r;
                im += i;
            }
            let p = re * re + im * im;
            let v = if self.power { p } else { p.sqrt() };
            for (sum, w) in out.iter_mut().zip(w) {
                *sum += v * w;
            }
        }
        out.map(|v| v.clamp(if self.power { 1e-9 } else { f32::EPSILON }, 1e9).ln())
    }
}

fn shapes(spec: &Json) -> R<Vec<Vec<i64>>> {
    spec.as_array()
        .ok_or("Missing speech graph state shapes")?
        .iter()
        .map(|s| {
            if s["dtype"] != "float32" {
                return Err("Unexpected speech state type".into());
            }
            Ok(serde_json::from_value(s["shape"].clone())?)
        })
        .collect()
}
fn zeros(rt: &Ort, shapes: &[Vec<i64>]) -> R<Vec<Owned>> {
    shapes
        .iter()
        .map(|shape| tensor(rt, shape, &vec![0.0_f32; elements(shape)?]))
        .collect()
}
fn best(scores: &[f32]) -> R<usize> {
    scores
        .iter()
        .copied()
        .enumerate()
        .filter(|(_, s)| s.is_finite())
        .reduce(|a, b| if b.1 > a.1 { b } else { a })
        .map(|(i, _)| i)
        .ok_or_else(|| "Invalid speech decoder scores".into())
}
fn ctc_token(previous: &mut usize, token: usize, blank: usize) -> Option<usize> {
    let last = std::mem::replace(previous, token);
    (token != last && token != blank).then_some(token)
}

struct Transducer {
    decoder: Session,
    joint: Session,
    pred: Vec<Owned>,
}
impl Transducer {
    fn predict(&mut self, rt: &Ort, token: usize) -> R {
        let x = tensor(rt, &[1, 1], &[token as i64])?;
        let shape = [1, 1, PREDICTOR as i64];
        let initial;
        let state = if self.pred.is_empty() {
            initial = [
                tensor(rt, &shape, &[0.0_f32; PREDICTOR])?,
                tensor(rt, &shape, &[0.0_f32; PREDICTOR])?,
            ];
            &initial[..]
        } else {
            &self.pred[1..]
        };
        let mut prediction = self.decoder.run([&x].into_iter().chain(state))?;
        let (_, dec) = prediction[0].read::<f32>()?;
        prediction[0] = tensor(rt, &[1, PREDICTOR as i64, 1], dec)?;
        self.pred = prediction;
        Ok(())
    }
    fn decode(&mut self, rt: &Ort, encoded: &Owned, rows: usize, vocab: &[String], text: &mut String) -> R {
        let (shape, data) = encoded.read::<f32>()?;
        let &[1, channels, stride] = shape.as_slice() else {
            return Err("Unexpected encoder output layout".into());
        };
        let stride = usize::try_from(stride)?;
        if channels != ENCODER as i64 || rows > stride {
            return Err("Unexpected encoder output dimensions".into());
        }
        let blank = vocab.len();
        if self.pred.is_empty() {
            self.predict(rt, blank)?;
        }
        let mut frame = [0.0_f32; ENCODER];
        for t in 0..rows {
            for (c, x) in frame.iter_mut().enumerate() {
                *x = data[c * stride + t];
            }
            let enc = tensor(rt, &[1, ENCODER as i64, 1], &frame)?;
            for _ in 0..10 {
                let out = self.joint.run([&enc, &self.pred[0]])?;
                let (_, scores) = out[0].read::<f32>()?;
                if scores.len() != blank + 1 {
                    return Err("Unexpected RNN-T vocabulary size".into());
                }
                let i = best(scores)?;
                if i == blank {
                    break;
                }
                if vocab[i] != "<unk>" {
                    text.push_str(&vocab[i]);
                }
                self.predict(rt, i)?;
            }
        }
        Ok(())
    }
}

enum Decoder {
    Ctc(Session, usize),
    Rnnt(Box<Transducer>),
}
struct Asr {
    front: Session,
    encoder: Session,
    decoder: Decoder,
    front_shapes: Vec<Vec<i64>>,
    cache_shapes: Vec<Vec<i64>>,
    front_state: Vec<Owned>,
    step_state: Vec<Owned>,
    vocab: Vec<String>,
    mel: Mel,
    chunk: usize,
    pcm: Vec<f32>,
    text: String,
}
impl Asr {
    fn new(rt: &Ort, held: &mut Pins, pack: &Path, dictation: bool, manifest: &Json) -> R<Self> {
        let directory = if dictation { "dictation" } else { "network" };
        let dir = pack.join(directory);
        let pins = if dictation {
            &manifest["profiles"]["dictation"]["files"]
        } else {
            &manifest["files"]
        };
        let read = |held: &mut Pins, name: &str| {
            if dictation {
                held.read(&dir, name, pins)
            } else {
                held.read(pack, &format!("{directory}/{name}"), pins)
            }
        };
        let graph = |held: &mut Pins, name: &str, n, m| -> R<Session> {
            let (path, _) = if dictation {
                held.file(&dir, name, &pins[name])?
            } else {
                let name = format!("{directory}/{name}");
                held.file(pack, &name, &pins[&name])?
            };
            Session::new(rt, &path, n, m)
        };
        let meta: Json = serde_json::from_slice(&read(held, "streaming.json")?)?;
        let vocab: Vec<String> = serde_json::from_slice(&read(held, "raw.json")?)?;
        let model = if dictation { "v4_rnnt_160ms" } else { "v4_ctc_160ms" };
        if meta["model_name"] != model
            || meta["batched"] != false
            || meta["encoder_dim"] != ENCODER
            || vocab.len() != if dictation { 1024 } else { 60 }
        {
            return Err("Unexpected GigaAM model profile".into());
        }
        let context = meta["future_context_ms"]
            .as_u64()
            .filter(|&x| x == 160)
            .ok_or("Invalid GigaAM context")?;
        let chunk = context as usize / 10;
        let window = npy(&read(held, "window.npy")?, "'shape': (320,)", FRAME)?;
        let weights = npy(&read(held, "mel.npy")?, "'shape': (161, 64)", (FRAME / 2 + 1) * MELS)?;
        let front_shapes = shapes(&meta["frontend"]["states"])?;
        let cache_shapes = shapes(&meta["states"])?;
        let front = graph(
            held,
            meta["frontend"]["file"].as_str().ok_or("Missing frontend graph")?,
            front_shapes.len() + 2,
            front_shapes.len() + 2,
        )?;
        let decoder = if dictation {
            Decoder::Rnnt(Box::new(Transducer {
                decoder: graph(held, &format!("{model}_e2e_decoder.onnx"), 3, 3)?,
                joint: graph(held, &format!("{model}_e2e_joint.onnx"), 2, 1)?,
                pred: Vec::new(),
            }))
        } else {
            Decoder::Ctc(graph(held, &format!("{model}_raw_ctc.onnx"), 1, 1)?, vocab.len())
        };
        let encoder = graph(
            held,
            meta["step"]["file"].as_str().ok_or("Missing encoder graph")?,
            cache_shapes.len() + 4,
            cache_shapes.len() + 4,
        )?;
        Ok(Self {
            front,
            encoder,
            decoder,
            front_shapes,
            cache_shapes,
            front_state: Vec::new(),
            step_state: Vec::new(),
            vocab,
            mel: Mel::new(FRAME, window, weights, true),
            chunk,
            pcm: Vec::with_capacity((chunk + 1) * HOP),
            text: String::new(),
        })
    }
    fn step(&mut self, rt: &Ort, valid: usize) -> R {
        let mut log_mel = vec![0.0; MELS * self.chunk];
        for t in 0..self.chunk {
            let frame = self.mel.frame(&self.pcm[t * HOP..t * HOP + FRAME]);
            for (bin, v) in frame.into_iter().enumerate() {
                log_mel[bin * self.chunk + t] = v;
            }
        }
        if self.front_state.is_empty() {
            self.front_state = zeros(rt, &self.front_shapes)?;
            self.step_state = vec![tensor(rt, &[1], &[0_i64])?, tensor(rt, &[1], &[0_i64])?];
            self.step_state.extend(zeros(rt, &self.cache_shapes)?);
        }
        let x = tensor(rt, &[1, MELS as i64, self.chunk as i64], &log_mel)?;
        let n = tensor(rt, &[1], &[valid as i64])?;
        let mut front = self.front.run([&x, &n].into_iter().chain(&self.front_state))?;
        self.front_state = front.split_off(2);
        // The export returns next_position and next_cache_valid before the float caches.
        let mut enc = self.encoder.run(front.iter().chain(&self.step_state))?;
        self.step_state = enc.split_off(2);
        let rows = usize::try_from(enc[1].scalar::<i64>()?)?;
        if rows == 0 {
            return Ok(());
        }
        match &mut self.decoder {
            Decoder::Ctc(head, previous) => {
                let out = head.run([&enc[0]])?;
                let (shape, logits) = out[0].read::<f32>()?;
                let blank = self.vocab.len();
                let classes = blank + 1;
                if !matches!(shape.as_slice(), [1, stride, c] if *stride >= rows as i64 && *c == classes as i64) {
                    return Err("Unexpected CTC output dimensions".into());
                }
                for frame in logits.chunks_exact(classes).take(rows) {
                    if let Some(i) = ctc_token(previous, best(frame)?, blank) {
                        self.text.push_str(&self.vocab[i]);
                    }
                }
                Ok(())
            }
            Decoder::Rnnt(rnnt) => rnnt.decode(rt, &enc[0], rows, &self.vocab, &mut self.text),
        }
    }
    fn feed(&mut self, rt: &Ort, mut pcm: &[i16]) -> R {
        let block = (self.chunk + 1) * HOP;
        while !pcm.is_empty() {
            let n = pcm.len().min(block - self.pcm.len());
            self.pcm.extend(pcm[..n].iter().map(|&x| f32::from(x) / 32768.0));
            pcm = &pcm[n..];
            if self.pcm.len() == block {
                self.step(rt, self.chunk)?;
                self.pcm.drain(..self.chunk * HOP);
            }
        }
        Ok(())
    }
    fn finish(&mut self, rt: &Ort) -> R<String> {
        let result = if self.pcm.is_empty() {
            Ok(())
        } else {
            let valid = self.pcm.len().div_ceil(HOP).min(self.chunk);
            self.pcm.resize((self.chunk + 1) * HOP, 0.0);
            self.step(rt, valid)
        };
        self.pcm.clear();
        self.front_state.clear();
        self.step_state.clear();
        match &mut self.decoder {
            Decoder::Ctc(_, token) => *token = self.vocab.len(),
            Decoder::Rnnt(rnnt) => rnnt.pred.clear(),
        }
        let text = std::mem::take(&mut self.text);
        result?;
        Ok(text.trim().to_owned())
    }
}

#[derive(Default)]
struct End {
    armed: bool,
}
impl End {
    fn tick(&mut self, active: bool, scores: Option<(f32, f32)>, fresh: &mut bool) {
        if active || scores.is_some_and(|(_, vad)| vad >= 0.5) {
            self.armed = true;
            *fresh = false; // cancel even an EOU from earlier in this same feed
        } else if self.armed && scores.is_some_and(|(end, vad)| end >= 0.65 && vad <= 0.25) {
            self.armed = false;
            *fresh = true;
        }
    }
}

struct Eou {
    graph: Session,
    mel: Mel,
    pcm: Vec<f32>,
    frames: Vec<f32>,
    state: Vec<Owned>,
    end: End,
    rng: u32,
    active: bool,
}
impl Eou {
    fn new(rt: &Ort, held: &mut Pins, dir: &Path, pins: &Json) -> R<Option<Self>> {
        if !dir.try_exists()? {
            return Ok(None);
        } // ASR-only packs still support manual finish
        let name = "model/eou.onnx";
        let (path, _) = held.file(dir, name, &pins["files"][name])?;
        Ok(Some(Self {
            graph: Session::new(rt, &path, 3, 4)?,
            mel: Mel::eou(),
            pcm: Vec::with_capacity(FRAME),
            frames: Vec::with_capacity(10 * MELS),
            state: Vec::new(),
            end: End::default(),
            rng: 1,
            active: false,
        }))
    }
    fn reset(&mut self) {
        self.pcm.clear();
        self.frames.clear();
        self.state.clear();
        self.end = End::default();
        self.rng = 1;
        self.active = false;
    }
    fn feed(&mut self, rt: &Ort, mut pcm: &[i16]) -> R<bool> {
        const QUIET_RMS: f32 = 0.006;
        fn active(samples: &[f32]) -> bool {
            samples.iter().map(|x| x * x).sum::<f32>() > samples.len() as f32 * QUIET_RMS * QUIET_RMS
        }
        let mut fresh = false;
        while !pcm.is_empty() {
            let n = pcm.len().min(FRAME - self.pcm.len());
            self.pcm.extend(pcm[..n].iter().map(|&x| f32::from(x) / 32768.0));
            pcm = &pcm[n..];
            if self.pcm.len() < FRAME {
                break;
            }
            let speech = active(&self.pcm[HOP..]);
            self.active |= speech;
            self.end.tick(speech, None, &mut fresh);
            let mut emphasized = [0.0; FRAME];
            let mut prev = 0.0;
            for (i, (&sample, x)) in self.pcm.iter().zip(&mut emphasized).enumerate() {
                self.rng ^= self.rng << 13;
                self.rng ^= self.rng >> 17;
                self.rng ^= self.rng << 5;
                let dithered = sample + (self.rng as i32 as f32 / i32::MAX as f32) * 1e-8;
                if i == 0 {
                    prev = dithered;
                }
                *x = dithered - 0.97 * prev;
                prev = dithered;
            }
            self.frames.extend(self.mel.frame(&emphasized));
            self.pcm.drain(..HOP);
            if self.frames.len() != 10 * MELS {
                continue;
            }
            let features = tensor(rt, &[1, 1, (10 * MELS) as i64], &self.frames)?;
            if self.state.is_empty() {
                self.state = zeros(rt, &[vec![2, 1, 128], vec![2, 1, 128]])?;
            }
            let mut out = self.graph.run([&features].into_iter().chain(&self.state))?;
            self.state = out.split_off(2);
            let scores = Some((out[0].scalar()?, out[1].scalar()?));
            self.end.tick(self.active, scores, &mut fresh);
            self.frames.clear();
            self.active = false;
        }
        // A partial hop can already contain resumed speech; never surface a
        // positive status across that boundary or on a later call with no tick.
        if fresh && self.pcm.get(HOP..).is_some_and(active) {
            self.end.tick(true, None, &mut fresh);
        }
        Ok(fresh)
    }
}

pub struct Engine {
    asr: Asr,
    eou: Option<Eou>,
    // All sessions and OrtValues must drop before their environment and DLL.
    rt: Ort,
    _pins: Pins,
}
impl Engine {
    pub fn new(pack: &Path, dictation: bool) -> R<Self> {
        let pack = std::path::absolute(pack)?;
        let m = manifest()?;
        let rt = Ort::new(&pack, &m["files"])?;
        let mut pins = Pins::default();
        let edge = pack.with_file_name("gigaedge-tts");
        let eou = Eou::new(&rt, &mut pins, &edge.join("eou"), &m["gigaedge"]["eou"])?;
        let asr = Asr::new(&rt, &mut pins, &pack, dictation, &m)?;
        Ok(Self {
            asr,
            eou,
            rt,
            _pins: pins,
        })
    }
    pub fn feed(&mut self, pcm: &[i16]) -> R<bool> {
        self.asr.feed(&self.rt, pcm)?;
        self.eou.as_mut().map_or(Ok(false), |eou| eou.feed(&self.rt, pcm))
    }
    pub fn finish(&mut self) -> R<String> {
        if let Some(eou) = &mut self.eou {
            eou.reset();
        }
        self.asr.finish(&self.rt)
    }
}

unsafe extern "C" {
    fn wd_edge_voice_new(root: *const u16, files: *const u8, files_size: usize, api: *const c_void, env: P) -> P;
    fn wd_edge_voice_free(engine: P);
    fn wd_edge_voice_speak(
        engine: P,
        text: *const u8,
        size: usize,
        speaker: i32,
        emit: extern "C" fn(P, *const i16, usize) -> i32,
        context: P,
    ) -> i32;
}
struct Emission<'a> {
    emit: &'a mut dyn FnMut(&[i16]) -> bool,
    failed: bool,
}
extern "C" fn emit_pcm(context: P, pcm: *const i16, samples: usize) -> i32 {
    let ctx = unsafe { &mut *context.cast::<Emission<'_>>() };
    if CANCEL.load(Relaxed) || ctx.failed {
        return 1;
    }
    if samples == 0 {
        return 0;
    }
    if pcm.is_null() || !pcm.is_aligned() || samples > isize::MAX as usize / 2 {
        ctx.failed = true;
        return 1;
    }
    let pcm = unsafe { slice::from_raw_parts(pcm, samples) };
    // Never let consumer unwinding cross the native callback boundary.
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| (ctx.emit)(pcm))) {
        Ok(proceed) => i32::from(!proceed),
        Err(_) => {
            ctx.failed = true;
            1
        }
    }
}

pub struct Voice {
    sdk: NonNull<c_void>,
    _rt: Ort,
    _pins: Pins,
}
impl Voice {
    pub fn new(pack: &Path) -> R<Self> {
        let pack = std::path::absolute(pack)?;
        let m = manifest()?;
        let mut held = Pins::default();
        let edge = pack.with_file_name("gigaedge-tts");
        let tts = &m["gigaedge"]["tts"];
        if tts["abi"] != "tts.oss.1.0.0" {
            return Err("Unexpected GigaEdge voice ABI".into());
        }
        let mut allow = Vec::new();
        for (name, pin) in tts["files"].as_object().ok_or("Missing GigaEdge voice pins")? {
            held.file(&edge, name, pin)?;
            if let Some(name) = name.strip_prefix("model/") {
                allow.push(name);
            }
        }
        let allow = allow.join("\n");
        let root = wide_path(&edge.join("model"));
        let rt = Ort::new(&pack, &m["files"])?;
        let sdk = unsafe {
            wd_edge_voice_new(
                root.as_ptr(),
                allow.as_ptr(),
                allow.len(),
                rt.api.0.cast(),
                rt.env.raw(),
            )
        };
        Ok(Self {
            sdk: NonNull::new(sdk).ok_or("GigaEdge voice initialization failed")?,
            _rt: rt,
            _pins: held,
        })
    }
    pub fn speak(&mut self, mut text: &str, speaker: i32, emit: &mut dyn FnMut(&[i16]) -> bool) -> R {
        if !(0..=1).contains(&speaker) || text.contains('\0') {
            return Err("Invalid GigaEdge voice input".into());
        }
        let mut context = Emission { emit, failed: false };
        while !text.trim().is_empty() && !CANCEL.load(Relaxed) {
            let mut end = text.len().min(3800);
            while !text.is_char_boundary(end) {
                end -= 1;
            }
            if end < text.len()
                && let Some(at) = text[..end].rfind(char::is_whitespace).filter(|&i| i > 0)
            {
                end = at;
            }
            let part = text[..end].trim();
            text = text[end..].trim_start();
            if part.is_empty() {
                continue;
            }
            let code = unsafe {
                wd_edge_voice_speak(
                    self.sdk.as_ptr(),
                    part.as_ptr(),
                    part.len(),
                    speaker,
                    emit_pcm,
                    (&mut context as *mut Emission<'_>).cast(),
                )
            };
            if context.failed {
                return Err("GigaEdge PCM callback failed".into());
            }
            match code {
                0 => (),
                2 => break,
                _ => return Err("GigaEdge voice synthesis failed".into()),
            }
        }
        Ok(())
    }
}
impl Drop for Voice {
    fn drop(&mut self) {
        unsafe { wd_edge_voice_free(self.sdk.as_ptr()) };
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fresh_end_never_survives_resumed_speech() {
        let mut gate = End::default();
        let mut fresh = false;
        let end = Some((0.8, 0.15));
        gate.tick(false, end, &mut fresh);
        assert!(!fresh, "silence alone cannot end an utterance");
        gate.tick(true, None, &mut fresh);
        gate.tick(false, end, &mut fresh);
        assert!(fresh);
        gate.tick(true, end, &mut fresh); // even within the same oversized input chunk
        assert!(!fresh);
        for _ in 0..27 {
            gate.tick(false, None, &mut fresh);
            assert!(!fresh);
        }
        gate.tick(false, Some((0.8, 0.26)), &mut fresh);
        assert!(!fresh);
        gate.tick(false, Some((0.65, 0.25)), &mut fresh);
        assert!(fresh);
        fresh = false; // next feed
        gate.tick(false, end, &mut fresh);
        assert!(!fresh);
    }

    #[test]
    fn ctc_collapses_across_chunks_and_blank_separates_repeats() {
        let mut prev = 2;
        let head = [0, 0];
        let tail = [0, 2, 0, 1, 1];
        let text: Vec<_> = head
            .into_iter()
            .chain(tail)
            .filter_map(|x| ctc_token(&mut prev, x, 2))
            .collect();
        assert_eq!(text, [0, 0, 1]);
        assert_eq!(best(&[0.2, 0.2, f32::NAN]).unwrap(), 0);
    }

    #[test]
    fn log_mel_matches_direct_dft() {
        let input: Vec<_> = (0..FRAME).map(|i| (0.332 * i as f32).sin()).collect();
        for (n, power) in [(320, true), (512, false)] {
            let k = 19;
            let mut weights = vec![0.0; (n / 2 + 1) * MELS];
            weights[k * MELS] = 1.0;
            let mel = Mel::new(n, vec![1.0; FRAME], weights, power);
            let frame = mel.frame(&input);
            let (mut re, mut im) = (0.0_f64, 0.0_f64);
            for (j, &sample) in input.iter().enumerate() {
                let phase = -std::f64::consts::TAU * (k * j) as f64 / n as f64;
                re += f64::from(sample) * phase.cos();
                im += f64::from(sample) * phase.sin();
            }
            let expected = re.hypot(im).ln() * if power { 2.0 } else { 1.0 };
            assert!((f64::from(frame[0]) - expected).abs() < 1e-4);
            let silence = mel.frame(&[0.0; FRAME]);
            assert!(silence.iter().all(|&v| v == silence[0] && v.is_finite()));
            assert!(silence[0] < -15.0);
        }
    }

    #[test]
    fn pins_reject_tampering_and_hold_open_verified_files() -> R {
        struct Temp(PathBuf);
        impl Drop for Temp {
            fn drop(&mut self) {
                let _ = std::fs::remove_dir_all(&self.0);
            }
        }
        let dir = Temp(std::env::temp_dir().join(format!("windive-speech-{}", std::process::id())));
        std::fs::create_dir(&dir.0)?;
        let file = dir.0.join("fixture");
        std::fs::write(&file, b"abc")?;
        let mut pins = Pins::default();
        let pin = serde_json::json!({"size": 3, "sha256": "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"});
        let mut bad = pin.clone();
        bad["sha256"] = Json::from("0".repeat(64));
        assert!(pins.file(&dir.0, "fixture", &bad).is_err());
        for name in ["../fixture", "a\\fixture", "C:/fixture", "a//fixture", "a/./fixture"] {
            assert!(!relative(name));
        }
        pins.file(&dir.0, "fixture", &pin)?;
        assert!(OpenOptions::new().write(true).open(&file).is_err());
        assert!(std::fs::rename(&file, dir.0.join("replacement")).is_err());
        drop(pins);
        std::fs::write(file, b"xyz")?;
        Ok(())
    }

    #[test]
    #[ignore = "requires WINDIVE_SPEECH_PACK pointing to an installed GigaAM pack and sibling GigaEdge"]
    fn installed_pack_roundtrip() -> R {
        let pack = PathBuf::from(std::env::var_os("WINDIVE_SPEECH_PACK").ok_or("Set WINDIVE_SPEECH_PACK")?);
        let mut voice = Voice::new(&pack)?;
        let mut chunks = 0;
        voice.speak("Проверка голоса.", 1, &mut |_| {
            chunks += 1;
            false
        })?;
        assert_eq!(chunks, 1);
        let mut samples = Vec::new();
        voice.speak("Привет. Как дела?", 0, &mut |pcm| {
            samples.extend_from_slice(pcm);
            true
        })?;
        assert!(samples.len() >= 12_000 && samples.iter().any(|&v| v.unsigned_abs() > 200));
        drop(voice);
        let mut pcm = Vec::new();
        for x in samples.chunks_exact(3) {
            pcm.extend([x[0], ((i32::from(x[1]) + i32::from(x[2])) / 2) as i16]);
        }
        for dictation in [false, true] {
            let mut engine = Engine::new(&pack, dictation)?;
            assert!(engine.eou.is_some());
            for samples in pcm.chunks(331) {
                engine.feed(samples)?;
            }
            let mut ends = 0;
            for _ in 0..20 {
                ends += usize::from(engine.feed(&[0; 1600])?);
            }
            assert!(ends <= 1);
            assert!(!engine.feed(&[])?);
            let text = engine.finish()?.to_lowercase();
            assert!(
                text.contains("привет") || text.contains("дела"),
                "Synthetic phrase not recognized: {text:?}"
            );
            assert!(engine.finish()?.is_empty());
            engine.feed(&pcm)?;
            let reset = engine.finish()?.to_lowercase();
            assert!(
                reset.contains("привет") || reset.contains("дела"),
                "Reset did not preserve recognition: {reset:?}"
            );
        }
        Ok(())
    }
}
