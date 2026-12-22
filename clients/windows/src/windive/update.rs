//! Stable channel. Upstream revisions are reviewed in CI, never executed here.
mod cache;
#[cfg(test)]
mod prune;
mod replace;

use self::replace::replace;
use super::VERSION;
use super::i18n::bi;
use super::settings::{digest, sha256};
use serde_json::Value;
use std::{
    ffi::c_void,
    fs,
    path::{Path, PathBuf},
    sync::{
        Mutex,
        atomic::{AtomicBool, Ordering},
    },
    time::{Duration, Instant},
};
use windows::{
    Win32::{Networking::WinHttp::*, Security::Cryptography::*},
    core::{PCWSTR, w},
};

const PUBLIC: &str = include_str!("../../desktop/updates.pub");
const PRODUCT: &str = "WinDive-Rust-Windows-x64";
const INVALID: &str = "Неверная подпись обновления WinDive";
const NETWORK: &str = "Не удалось проверить обновление на GitHub";
const FEED: &str = "/tatarsayyar/WinDive/releases/latest/download/WinDive-Rust.json";
const MAX_FEED: usize = 8192;
const MAX_IMAGE: usize = 48 * 1024 * 1024;
const INTERVAL: Duration = Duration::from_secs(6 * 3600);
const RETRY: Duration = Duration::from_secs(15 * 60);

struct Handle(*mut c_void);
impl Drop for Handle {
    fn drop(&mut self) {
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}
fn handle(raw: *mut c_void) -> Result<Handle, String> {
    if raw.is_null() {
        Err(NETWORK.into())
    } else {
        Ok(Handle(raw))
    }
}
pub(crate) fn get(path: &str, max: usize, stop: &AtomicBool) -> Result<Option<Vec<u8>>, String> {
    let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
    let null = PCWSTR::null();
    unsafe {
        let session = handle(WinHttpOpen(
            w!("WinDive/1.0"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null,
            null,
            0,
        ))?;
        WinHttpSetTimeouts(session.0, 4500, 6000, 8000, 18000).map_err(|_| NETWORK)?;
        let host = handle(WinHttpConnect(session.0, w!("github.com"), 443, 0))?;
        let request = handle(WinHttpOpenRequest(
            host.0,
            w!("GET"),
            PCWSTR(path.as_ptr()),
            null,
            null,
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        WinHttpSendRequest(request.0, None, None, 0, 0, 0).map_err(|_| NETWORK)?;
        WinHttpReceiveResponse(request.0, std::ptr::null_mut()).map_err(|_| NETWORK)?;
        let mut status = 0u32;
        WinHttpQueryHeaders(
            request.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null,
            Some((&mut status as *mut u32).cast()),
            &mut 4,
            std::ptr::null_mut(),
        )
        .map_err(|_| NETWORK)?;
        match status {
            200 => (),
            404 => return Ok(None),
            _ => return Err(NETWORK.into()),
        }
        let mut bytes = Vec::new();
        let mut chunk = [0u8; 32768];
        loop {
            if stop.load(Ordering::Acquire) {
                return Err("Загрузка отменена".into());
            }
            let mut read = 0;
            WinHttpReadData(request.0, chunk.as_mut_ptr().cast(), chunk.len() as u32, &mut read)
                .map_err(|_| NETWORK)?;
            let read = read as usize;
            if read == 0 {
                break;
            }
            if bytes.len() + read > max {
                return Err(INVALID.into());
            }
            bytes.extend_from_slice(&chunk[..read]);
        }
        Ok(Some(bytes))
    }
}
pub(crate) fn verify(payload: &[u8], signature: &str) -> Result<(), String> {
    let decode = |s: &str| data_encoding::BASE64.decode(s.as_bytes()).map_err(|_| INVALID);
    let component = |tag| {
        let (_, value) = PUBLIC.split_once(tag).ok_or(INVALID)?;
        decode(value.split('<').next().ok_or(INVALID)?)
    };
    let modulus = component("<Modulus>")?;
    let exponent = component("<Exponent>")?;
    let sig = decode(signature)?;
    if modulus.len() < 256 || modulus.len() != sig.len() {
        return Err(INVALID.into());
    }
    let header = [
        0x31415352,
        (modulus.len() * 8) as u32,
        exponent.len() as u32,
        modulus.len() as u32,
        0,
        0,
    ];
    let mut blob: Vec<_> = header.into_iter().flat_map(u32::to_le_bytes).collect();
    blob.extend(exponent);
    blob.extend(modulus);
    let hash = digest(payload)?;
    unsafe {
        let mut alg = BCRYPT_ALG_HANDLE::default();
        let mut key = BCRYPT_KEY_HANDLE::default();
        BCryptOpenAlgorithmProvider(
            &mut alg,
            BCRYPT_RSA_ALGORITHM,
            PCWSTR::null(),
            BCRYPT_OPEN_ALGORITHM_PROVIDER_FLAGS(0),
        )
        .ok()
        .map_err(|_| INVALID)?;
        let r = BCryptImportKeyPair(alg, None, BCRYPT_RSAPUBLIC_BLOB, &mut key, &blob, 0);
        let _ = BCryptCloseAlgorithmProvider(alg, 0);
        r.ok().map_err(|_| INVALID)?;
        let pad = BCRYPT_PKCS1_PADDING_INFO {
            pszAlgId: BCRYPT_SHA256_ALGORITHM,
        };
        let result = BCryptVerifySignature(
            key,
            Some(std::ptr::from_ref(&pad).cast()),
            &hash,
            &sig,
            BCRYPT_PAD_PKCS1,
        );
        let _ = BCryptDestroyKey(key);
        result.ok().map_err(|_| INVALID.to_string())
    }
}
fn version(s: &str) -> Result<[u32; 3], String> {
    let mut v = [0; 3];
    let mut items = s.split('.');
    for n in &mut v {
        let text = items.next().ok_or(INVALID)?;
        *n = text.parse().map_err(|_| INVALID)?;
        if n.to_string() != text {
            return Err(INVALID.into());
        }
    }
    items.next().is_none().then_some(v).ok_or_else(|| INVALID.into())
}
pub fn authenticate(json: &[u8]) -> Result<(String, String), String> {
    let v: Value = serde_json::from_slice(json).map_err(|_| INVALID)?;
    if v["product"] != PRODUCT {
        return Err(INVALID.into());
    }
    let field = |name: &str| v[name].as_str().ok_or(INVALID);
    let ver = field("version")?;
    let (base, rc) = ver.split_once("-rc").unzip();
    version(base.unwrap_or(ver))?;
    if rc.is_some_and(|n| n.is_empty() || n.len() > 5 || !n.bytes().all(|c| c.is_ascii_digit())) {
        return Err(INVALID.into());
    }
    let hash = field("sha256")?;
    if hash.len() != 64 || !hash.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(INVALID.into());
    }
    verify(format!("{PRODUCT}\n{ver}\n{hash}").as_bytes(), field("signature")?)?;
    Ok((ver.into(), hash.to_lowercase()))
}

struct Prepared {
    version: String,
    bytes: Vec<u8>,
    hash: String,
    original: String,
    automatic: bool,
    cached: bool,
}
static PENDING: Mutex<Option<Prepared>> = Mutex::new(None);
static CHECKING: AtomicBool = AtomicBool::new(false);
static NEXT: Mutex<Option<Instant>> = Mutex::new(None);

pub fn pending_version() -> Option<String> {
    PENDING.lock().ok()?.as_ref().map(|p| p.version.clone())
}

fn profile() -> Option<PathBuf> {
    let local = PathBuf::from(std::env::var_os("LOCALAPPDATA")?);
    local.is_absolute().then(|| local.join("WinDive"))
}
pub fn auto_enabled() -> bool {
    profile().is_some_and(|p| matches!(p.join("updates.off").try_exists(), Ok(false)))
}
pub fn toggle_auto() -> Result<bool, String> {
    let dir = profile().ok_or("Недоступен профиль")?;
    let flag = dir.join("updates.off");
    let err = "Не удалось сохранить настройку обновлений";
    if auto_enabled() {
        fs::create_dir_all(&dir).map_err(|_| err)?;
        fs::File::create_new(flag).map_err(|_| err)?;
        let mut pending = PENDING.lock().map_err(|_| err)?;
        if pending.as_ref().is_some_and(|p| p.automatic) {
            pending.take();
        }
        return Ok(false);
    }
    // Only the explicit user toggle can remove our empty opt-out flag.
    if !cache::plain(&flag).is_some_and(|m| m.len() == 0 && m.is_file()) {
        return Err(err.into());
    }
    fs::remove_file(flag).map_err(|_| err)?;
    *NEXT.lock().map_err(|_| err)? = None;
    background();
    Ok(true)
}
fn newer(v: &str, current: &str) -> Result<bool, String> {
    let base = current.split('-').next().ok_or(INVALID)?;
    Ok(version(v)? > version(base)? || (v == base && current.contains("-rc")))
}
fn image_hash(path: &Path) -> Result<String, String> {
    sha256(&fs::read(path).map_err(|_| "Не удалось прочитать WinDive.exe")?)
}
fn current_hash() -> Result<String, String> {
    image_hash(&std::env::current_exe().map_err(|_| NETWORK)?)
}

// One timer is shared by idle, hidden and Live windows. No filesystem,
// networking or signature verification runs on the voice thread.
enum Schedule {
    Replace,
    IfDue,
}
fn schedule(delay: Duration, mode: Schedule) -> bool {
    let Ok(mut next) = NEXT.lock() else { return false };
    if matches!(mode, Schedule::IfDue) && next.is_some_and(|t| t > Instant::now()) {
        return false;
    }
    *next = Some(Instant::now() + delay);
    true
}
fn remaining(marker: &Path, current: &str) -> Option<Duration> {
    let meta = cache::plain(marker).filter(|m| m.is_file())?;
    if meta.len() != current.len() as u64 || fs::read(marker).ok()? != current.as_bytes() {
        return None;
    }
    INTERVAL.checked_sub(meta.modified().ok()?.elapsed().ok()?)
}
fn load_cached(root: &Path) -> Result<Option<Prepared>, String> {
    Ok(cache::load(root, VERSION, &current_hash()?))
}
fn restore(root: Option<&Path>) {
    if let Some(root) = root
        && pending_version().is_none()
        && root.join("Updates").is_dir()
        && auto_enabled()
        && let Ok(Some(p)) = load_cached(root)
        && let Ok(mut pending) = PENDING.lock()
        && pending.is_none()
        && auto_enabled()
    {
        *pending = Some(p);
    }
}
pub fn background() {
    if crate::STORE || !schedule(RETRY, Schedule::IfDue) {
        return;
    }
    let _ = std::thread::Builder::new().name("release-check".into()).spawn(|| {
        let Some(dir) = profile().filter(|_| auto_enabled()) else {
            return;
        };
        restore(Some(&dir));
        if let Some(delay) = remaining(&dir.join("updates.checked"), VERSION) {
            schedule(delay, Schedule::Replace);
        } else {
            let _ = stage(&AtomicBool::new(false), &mut |_| {}, true);
        }
    });
}
pub fn check(stop: &AtomicBool, emit: &mut impl FnMut(String)) -> Result<(), String> {
    if crate::STORE {
        return Err("Microsoft Store".into());
    }
    stage(stop, emit, false)
}

fn stage(stop: &AtomicBool, emit: &mut impl FnMut(String), automatic: bool) -> Result<(), String> {
    if CHECKING.swap(true, Ordering::AcqRel) {
        return Err("Проверка уже идёт".into());
    }
    struct Guard;
    impl Drop for Guard {
        fn drop(&mut self) {
            CHECKING.store(false, Ordering::Release);
        }
    }
    let _guard = Guard;
    restore(profile().as_deref());
    let result = download(stop, emit, automatic);
    if result.is_err() {
        schedule(RETRY, Schedule::Replace);
    } else if auto_enabled() {
        if PENDING.lock().is_ok_and(|p| p.as_ref().is_none_or(|v| v.cached))
            && let Some(dir) = profile()
        {
            let _ = cache::mark_checked(&dir, VERSION);
        }
        schedule(INTERVAL, Schedule::Replace);
    }
    result
}
fn ready_message(version: &str) -> String {
    let en = "is ready. Choose Update and restart.";
    let ru = "готов. Выберите «Обновить и перезапустить».";
    format!("WinDive {version} {}", bi(en, ru))
}

fn download(stop: &AtomicBool, emit: &mut impl FnMut(String), automatic: bool) -> Result<(), String> {
    let fetch = |path: &str, max| get(path, max, stop).and_then(|bytes| bytes.ok_or_else(|| NETWORK.into()));
    emit(bi("Checking for WinDive updates…", "Проверяю обновления WinDive…").into());
    let feed = fetch(FEED, MAX_FEED)?;
    let (v, hash) = authenticate(&feed)?;
    if let Some(old) = pending_version()
        && !newer(&v, &old)?
    {
        emit(ready_message(&old));
        return Ok(());
    }
    if !newer(&v, VERSION)? {
        let message = bi("is up to date.", "обновлён до последней версии.");
        emit(format!("WinDive {VERSION} {message}"));
        return Ok(());
    }
    let original = current_hash()?;
    emit(format!("{} WinDive {v}…", bi("Downloading", "Загружаю")));
    let asset = format!("/tatarsayyar/WinDive/releases/download/v{v}/WinDive.exe");
    let bytes = fetch(&asset, MAX_IMAGE)?;
    if !bytes.starts_with(b"MZ") || sha256(&bytes)? != hash {
        return Err(INVALID.into());
    }
    let opted_out = || automatic && !auto_enabled();
    let cancelled = || stop.load(Ordering::Acquire) || opted_out();
    if cancelled() {
        return Err("Отменено".into());
    }
    let mut next = Prepared {
        version: v.clone(),
        bytes,
        hash,
        original,
        automatic,
        cached: false,
    };
    // The final cancellation check runs before the atomic commit. Never
    // unlink an existing signed cache entry to clean up an aborted write.
    if let Some(dir) = profile().filter(|_| auto_enabled() || super::install::machine_here()) {
        next.cached = cache::save(&dir, &feed, &next, cancelled).is_ok();
    }
    let mut pending = PENDING.lock().map_err(|_| INVALID)?;
    if (!next.cached && cancelled()) || opted_out() {
        return Err("Отменено".into());
    }
    *pending = Some(next);
    drop(pending);
    emit(ready_message(&v));
    Ok(())
}
fn install(path: &Path, p: Prepared) -> Result<String, String> {
    if image_hash(path)? != p.original {
        return Err("WinDive.exe уже изменён. Обновление пропущено.".into());
    }
    replace(path, &p.bytes, &p.hash)?;
    Ok(p.version)
}
pub fn apply_machine() -> Result<(), String> {
    if !super::install::machine_here() {
        return Err(INVALID.into());
    }
    let dir = profile().ok_or(INVALID)?;
    // Re-authenticate the signed feed and the image inside the elevated process.
    let p = load_cached(&dir)?.ok_or(INVALID)?;
    let path = super::install::machine_target()?;
    let version = install(&path, p)?;
    // The image is already committed. Retry registration from its GUI on restart.
    let _ = super::install::apps::machine(&path, &version);
    Ok(())
}

pub fn on_exit(requested: bool) -> Result<bool, String> {
    if crate::STORE {
        return Ok(false);
    }
    // A restart can happen before the first timer fires.
    restore(profile().as_deref());
    let Some(p) = PENDING.lock().map_err(|_| INVALID)?.take() else {
        return Ok(false);
    };
    if p.automatic && !auto_enabled() {
        return Ok(false);
    }
    if super::install::machine_here() {
        // Background checks may stage a signed image, never prompt on ordinary exit.
        if !requested {
            return Ok(false);
        }
        if !p.cached {
            return Err("Не удалось сохранить обновление для Program Files".into());
        }
        super::install::elevate(true)?;
    } else {
        install(&std::env::current_exe().map_err(|_| NETWORK)?, p)?;
    }
    // The next build has a different version and image digest, so the old
    // marker and cache entry are naturally ignored. Rollback data is retained.
    Ok(true)
}
