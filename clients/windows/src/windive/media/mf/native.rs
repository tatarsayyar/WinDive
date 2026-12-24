//! Lazy System32 imports: an N edition without the Media Feature Pack can
//! still launch the app and use all non-MF features.
use super::*;
use std::{
    ffi::{CStr, c_void},
    os::windows::ffi::OsStrExt,
    ptr::null_mut,
};
use windows::Win32::System::Com::{COINIT_MULTITHREADED, CoInitializeEx, CoUninitialize};
use windows::core::{HRESULT, Interface};

type P = *mut c_void;
type Hr = HRESULT;
type Factory = unsafe extern "system" fn(*mut P) -> Hr;
type Buffer = unsafe extern "system" fn(u32, *mut P) -> Hr;
type Reader = unsafe extern "system" fn(*const u16, P, *mut P) -> Hr;
type Writer = unsafe extern "system" fn(*const u16, P, P, *mut P) -> Hr;
type Startup = unsafe extern "system" fn(u32, u32) -> Hr;
type Shutdown = unsafe extern "system" fn() -> Hr;

#[link(name = "kernel32")]
unsafe extern "system" {
    fn LoadLibraryExW(path: *const u16, file: P, flags: u32) -> P;
    fn GetProcAddress(module: P, name: *const u8) -> P;
    fn FreeLibrary(module: P) -> i32;
}
struct Module(P);
impl Module {
    fn system(name: &str) -> M<Self> {
        let path: Vec<_> = name.encode_utf16().chain([0]).collect();
        // SAFETY: only the two fixed DLL names below, LOAD_LIBRARY_SEARCH_SYSTEM32.
        let dll = unsafe { LoadLibraryExW(path.as_ptr(), null_mut(), 0x800) };
        if dll.is_null() {
            return Err(bad());
        }
        Ok(Self(dll))
    }
    fn get(&self, name: &CStr) -> M<P> {
        let ptr = unsafe { GetProcAddress(self.0, name.as_ptr().cast()) };
        if ptr.is_null() {
            return Err(bad());
        }
        Ok(ptr)
    }
}
impl Drop for Module {
    fn drop(&mut self) {
        unsafe {
            FreeLibrary(self.0);
        }
    }
}

pub(super) struct Apartment(bool);
impl Apartment {
    pub(super) fn init() -> M<Self> {
        let result = unsafe { CoInitializeEx(None, COINIT_MULTITHREADED) };
        if result == windows::Win32::Foundation::RPC_E_CHANGED_MODE {
            return Ok(Self(false));
        }
        result.ok()?;
        Ok(Self(true))
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        if self.0 {
            unsafe {
                CoUninitialize();
            }
        }
    }
}
pub(super) struct Runtime {
    shutdown: Shutdown,
    read: Reader,
    write: Writer,
    make_type: Factory,
    make_sample: Factory,
    make_buffer: Buffer,
    _rw: Module,
    _plat: Module,
    _com: Apartment,
}
impl Runtime {
    pub(super) fn new() -> Result<Self, String> {
        Self::load().map_err(|_| "Media Foundation недоступна. Проверьте компоненты мультимедиа Windows.".into())
    }
    fn load() -> M<Self> {
        let com = Apartment::init()?;
        let plat = Module::system("mfplat.dll")?;
        let rw = Module::system("mfreadwrite.dll")?;
        // SAFETY: signatures match the corresponding MF exports in windows 0.62.
        // Both module handles outlive the function pointers and all local COM references.
        unsafe {
            let start = std::mem::transmute::<P, Startup>(plat.get(c"MFStartup")?);
            let shutdown = std::mem::transmute::<P, Shutdown>(plat.get(c"MFShutdown")?);
            let read = std::mem::transmute::<P, Reader>(rw.get(c"MFCreateSourceReaderFromURL")?);
            let write = std::mem::transmute::<P, Writer>(rw.get(c"MFCreateSinkWriterFromURL")?);
            let make_type = std::mem::transmute::<P, Factory>(plat.get(c"MFCreateMediaType")?);
            let make_sample = std::mem::transmute::<P, Factory>(plat.get(c"MFCreateSample")?);
            let make_buffer = std::mem::transmute::<P, Buffer>(plat.get(c"MFCreateMemoryBuffer")?);
            start(MF_VERSION, MFSTARTUP_NOSOCKET).ok()?;
            Ok(Self {
                shutdown,
                read,
                write,
                make_type,
                make_sample,
                make_buffer,
                _rw: rw,
                _plat: plat,
                _com: com,
            })
        }
    }
    pub(super) fn reader(&self, path: &Path) -> M<IMFSourceReader> {
        let url: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut p = null_mut();
        unsafe {
            (self.read)(url.as_ptr(), null_mut(), &mut p).ok()?;
            if p.is_null() {
                return Err(bad());
            }
            Ok(IMFSourceReader::from_raw(p))
        }
    }
    pub(super) fn writer(&self, path: &Path) -> M<IMFSinkWriter> {
        let url: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
        let mut p = null_mut();
        unsafe {
            (self.write)(url.as_ptr(), null_mut(), null_mut(), &mut p).ok()?;
            if p.is_null() {
                return Err(bad());
            }
            Ok(IMFSinkWriter::from_raw(p))
        }
    }
    pub(super) fn media_type(&self, kind: GUID, subtype: GUID) -> M<IMFMediaType> {
        let mut p = null_mut();
        unsafe {
            (self.make_type)(&mut p).ok()?;
            if p.is_null() {
                return Err(bad());
            }
            let ty = IMFMediaType::from_raw(p);
            ty.SetGUID(&MF_MT_MAJOR_TYPE, &kind)?;
            ty.SetGUID(&MF_MT_SUBTYPE, &subtype)?;
            Ok(ty)
        }
    }
    pub(super) fn sample(&self, bytes: &[u8]) -> M<IMFSample> {
        let n = u32::try_from(bytes.len()).map_err(|_| bad())?;
        if n == 0 {
            return Err(bad());
        }
        let (mut p, mut q) = (null_mut(), null_mut());
        // SAFETY: the new MF buffer is independent of the input and locked
        // until copying finishes. The sample takes its own COM reference.
        unsafe {
            (self.make_sample)(&mut p).ok()?;
            if p.is_null() {
                return Err(bad());
            }
            let s = IMFSample::from_raw(p);
            (self.make_buffer)(n, &mut q).ok()?;
            if q.is_null() {
                return Err(bad());
            }
            let buf = IMFMediaBuffer::from_raw(q);
            let (mut dst, mut cap) = (null_mut(), 0);
            buf.Lock(&mut dst, Some(&mut cap), None)?;
            if dst.is_null() || cap < n {
                let _ = buf.Unlock();
                return Err(bad());
            }
            std::ptr::copy_nonoverlapping(bytes.as_ptr(), dst, bytes.len());
            buf.Unlock()?;
            buf.SetCurrentLength(n)?;
            s.AddBuffer(&buf)?;
            Ok(s)
        }
    }
}
impl Drop for Runtime {
    fn drop(&mut self) {
        unsafe {
            let _ = (self.shutdown)();
        }
    }
}
