use std::{
    ffi::{CStr, CString, c_char, c_void},
    fs,
    io::Read,
    os::windows::{ffi::OsStrExt, fs::OpenOptionsExt},
    path::Path,
};
use windows::{
    Win32::{
        Foundation::{FreeLibrary, HMODULE},
        System::LibraryLoader::{
            GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
        },
    },
    core::{PCSTR, PCWSTR},
};

const MODEL: &str = "vosk-model-small-ru-0.22";
const MANIFEST: &str = include_str!("vosk.sha256");

#[link(name = "kernel32")]
unsafe extern "system" {
    fn GetShortPathNameW(long: *const u16, short: *mut u16, size: u32) -> u32;
    fn GetACP() -> u32;
    fn WideCharToMultiByte(
        page: u32,
        flags: u32,
        text: *const u16,
        length: i32,
        dst: *mut u8,
        capacity: i32,
        replacement: *const u8,
        fallback: *mut i32,
    ) -> i32;
}

// Vosk 0.3.45's MinGW runtime opens model files via narrow paths. Use the
// process code page and reject lossy conversion instead of opening a lookalike.
fn narrow(path: &Path) -> Result<CString, String> {
    let value = path.to_str().ok_or("Недопустимый путь Vosk.")?;
    if value.is_ascii() || unsafe { GetACP() } == 65001 {
        return CString::new(value).map_err(|e| e.to_string());
    }
    let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
    let encode = |text: &[u16]| {
        let mut fallback = 0;
        let mut out = vec![0u8; text.len() * 4];
        // SAFETY: lengths (including terminator) match their allocations.
        let count = unsafe {
            WideCharToMultiByte(
                0,
                0x400,
                text.as_ptr(),
                text.len() as i32,
                out.as_mut_ptr(),
                out.len() as i32,
                std::ptr::null(),
                &mut fallback,
            )
        };
        if count <= 0 || fallback != 0 {
            return None;
        }
        out.truncate(count as usize);
        CString::from_vec_with_nul(out).ok()
    };
    if let Some(result) = encode(&wide) {
        return Ok(result);
    }
    let mut buf = vec![0u16; 32768];
    // SAFETY: wide is NUL-terminated, buf length is in UTF-16 code units.
    let length = unsafe { GetShortPathNameW(wide.as_ptr(), buf.as_mut_ptr(), buf.len() as u32) } as usize;
    buf.get(..=length)
        .filter(|_| length > 0)
        .and_then(encode)
        .ok_or_else(|| "Переместите папку speech в путь без кириллицы и других специальных символов.".into())
}

// Lock files against replacement until the model and decoder have been destroyed.
fn verify(root: &Path) -> Result<Vec<fs::File>, String> {
    for entry in fs::read_dir(root).map_err(|_| "Не найден пакет Vosk. Выберите папку speech.")?
    {
        let name = entry.map_err(|e| e.to_string())?.file_name();
        let name = name.to_string_lossy().to_lowercase();
        if name.ends_with(".dll") && !MANIFEST.lines().any(|row| row[66..] == name) {
            return Err("В пакете Vosk обнаружена неизвестная DLL.".into());
        }
    }
    let mut files = Vec::new();
    for row in MANIFEST.lines() {
        let (hash, relative) = row.split_once("  ").expect("pinned Vosk manifest");
        let mut file = fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(root.join(relative))
            .map_err(|_| format!("Нет файла {relative}. Распакуйте пакет Vosk с папкой speech."))?;
        let mut bytes = Vec::new();
        (&mut file)
            .take(34_000_001)
            .read_to_end(&mut bytes)
            .map_err(|e| e.to_string())?;
        if bytes.len() > 34_000_000 || super::super::sha256(&bytes)? != hash {
            return Err(format!("Повреждён пакет Vosk ({relative})."));
        }
        files.push(file);
    }
    // Vosk can optionally load plugins' data or alternative FSTs. Only the listed
    // model and its readme belong here. Refuse unexpected files and junctions.
    let mut dirs = vec![root.join(MODEL)];
    while let Some(dir) = dirs.pop() {
        for entry in fs::read_dir(&dir).map_err(|e| e.to_string())? {
            let entry = entry.map_err(|e| e.to_string())?;
            let kind = entry.file_type().map_err(|e| e.to_string())?;
            let path = entry.path();
            let relative = path.strip_prefix(root).unwrap().to_string_lossy().replace('\\', "/");
            if kind.is_dir() && MANIFEST.lines().any(|r| r[66..].starts_with(&format!("{relative}/"))) {
                dirs.push(path);
            } else if !kind.is_file()
                || (!MANIFEST.lines().any(|r| r[66..] == relative) && relative != "vosk-model-small-ru-0.22/README")
            {
                return Err("В каталоге модели обнаружены неизвестные файлы.".to_string());
            }
        }
    }
    Ok(files)
}

type Ptr = *mut c_void;
type Free = unsafe extern "C" fn(Ptr);
type Load = unsafe extern "C" fn(*const c_char) -> Ptr;
type Start = unsafe extern "C" fn(Ptr, f32) -> Ptr;
type Accept = unsafe extern "C" fn(Ptr, *const c_char, i32) -> i32;
type Final = unsafe extern "C" fn(Ptr) -> *const c_char;
type Log = unsafe extern "C" fn(i32);

struct Library(HMODULE);
impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: LoadLibraryExW succeeded and all Vosk objects have been freed.
        unsafe {
            let _ = FreeLibrary(self.0);
        }
    }
}

pub(super) struct Model {
    handle: Ptr,
    free: Free,
    new_rec: Start,
    free_rec: Free,
    accept: Accept,
    finish: Final,
    _lib: Library,
    _files: Vec<fs::File>,
}

impl Drop for Model {
    fn drop(&mut self) {
        // SAFETY: self owns the model, the library is still loaded and decoders borrow self.
        unsafe {
            (self.free)(self.handle);
        }
    }
}

impl Model {
    pub fn open(root: &Path) -> Result<Self, String> {
        let root = std::path::absolute(root).map_err(|e| e.to_string())?;
        let files = verify(&root)?;
        let dll: Vec<u16> = root.join("libvosk.dll").as_os_str().encode_wide().chain([0]).collect();
        let model = narrow(&root.join(MODEL))?;
        // SAFETY: Only the hash-pinned x64 Vosk 0.3.45 library is loaded, with DLL
        // search restricted to its own directory and System32. Types follow vosk_api.h.
        unsafe {
            let lib = Library(
                LoadLibraryExW(
                    PCWSTR(dll.as_ptr()),
                    None,
                    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
                .map_err(|e| format!("Vosk недоступен: {e}"))?,
            );
            macro_rules! symbol {
                ($sym:literal,$ty:ty) => {{
                    let f = GetProcAddress(lib.0, PCSTR(concat!("vosk_", $sym, "\0").as_ptr()))
                        .ok_or("Несовместимый Vosk.")?;
                    std::mem::transmute::<unsafe extern "system" fn() -> isize, $ty>(f)
                }};
            }
            let set_log = symbol!("set_log_level", Log);
            let load = symbol!("model_new", Load);
            let free = symbol!("model_free", Free);
            let new_rec = symbol!("recognizer_new", Start);
            let free_rec = symbol!("recognizer_free", Free);
            let accept = symbol!("recognizer_accept_waveform", Accept);
            let finish = symbol!("recognizer_final_result", Final);
            set_log(-1);
            let handle = load(model.as_ptr());
            if handle.is_null() {
                return Err("Не удалось открыть русскую модель Vosk. Проверьте путь к пакету.".into());
            }
            Ok(Self {
                handle,
                free,
                new_rec,
                free_rec,
                accept,
                finish,
                _lib: lib,
                _files: files,
            })
        }
    }
    pub fn decoder(&self, rate: u32) -> Result<Decoder<'_>, String> {
        // SAFETY: self owns the model for at least the decoder lifetime.
        let handle = unsafe { (self.new_rec)(self.handle, rate as f32) };
        if handle.is_null() {
            return Err("Не удалось запустить распознавание Vosk.".into());
        }
        Ok(Decoder { model: self, handle })
    }
}

pub(super) struct Decoder<'a> {
    model: &'a Model,
    handle: Ptr,
}

impl Drop for Decoder<'_> {
    fn drop(&mut self) {
        // SAFETY: the borrowed model remains live during decoder teardown.
        unsafe {
            (self.model.free_rec)(self.handle);
        }
    }
}
impl Decoder<'_> {
    pub fn reset(&mut self, rate: u32) -> Result<(), String> {
        *self = self.model.decoder(rate)?;
        Ok(())
    }
    pub fn accept(&mut self, pcm: &[i16]) -> Result<(), String> {
        let bytes = i32::try_from(size_of_val(pcm)).map_err(|e| e.to_string())?;
        // SAFETY: x64 Windows is little-endian. Vosk copies at most bytes from pcm.
        if unsafe { (self.model.accept)(self.handle, pcm.as_ptr().cast(), bytes) } < 0 {
            return Err("Ошибка распознавания Vosk.".into());
        }
        Ok(())
    }
    pub fn finish(&mut self) -> Result<String, String> {
        // SAFETY: Vosk owns this C string until the next call on this decoder.
        let raw = unsafe { (self.model.finish)(self.handle) };
        if raw.is_null() {
            return Err("Vosk не вернул результат.".into());
        }
        let json = unsafe { CStr::from_ptr(raw) };
        let value: serde_json::Value = serde_json::from_slice(json.to_bytes()).map_err(|e| e.to_string())?;
        Ok(value["text"].as_str().ok_or("Нет текста Vosk.")?.trim().to_owned())
    }
}
