//! Stable channel. Freefall revisions are reviewed in CI, never executed here.
use super::settings::{digest, sha256};
use serde_json::Value;
use std::{
    ffi::c_void,
    fs,
    path::Path,
    sync::atomic::{AtomicBool, Ordering},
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
fn get(path: &str, max: usize, stop: &AtomicBool) -> Result<Option<Vec<u8>>, String> {
    let path: Vec<u16> = path.encode_utf16().chain([0]).collect();
    let null = PCWSTR::null();
    let p = std::ptr::null_mut();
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
        WinHttpReceiveResponse(request.0, p).map_err(|_| NETWORK)?;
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
        if status == 404 {
            return Ok(None);
        }
        if status != 200 {
            return Err(NETWORK.into());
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
            if read == 0 {
                break;
            }
            if bytes.len() + read as usize > max {
                return Err(INVALID.into());
            }
            bytes.extend_from_slice(&chunk[..read as usize]);
        }
        Ok(Some(bytes))
    }
}
fn verify(payload: &[u8], signature: &str) -> Result<(), String> {
    let decode = |s: &str| data_encoding::BASE64.decode(s.as_bytes()).map_err(|_| INVALID);
    let modulus = decode(
        PUBLIC
            .split_once("<Modulus>")
            .ok_or(INVALID)?
            .1
            .split('<')
            .next()
            .ok_or(INVALID)?,
    )?;
    let exponent = decode(
        PUBLIC
            .split_once("<Exponent>")
            .ok_or(INVALID)?
            .1
            .split('<')
            .next()
            .ok_or(INVALID)?,
    )?;
    let sig = decode(signature)?;
    if modulus.len() < 256 || modulus.len() != sig.len() {
        return Err(INVALID.into());
    }
    let mut blob = Vec::new();
    for n in [
        0x31415352,
        (modulus.len() * 8) as u32,
        exponent.len() as u32,
        modulus.len() as u32,
        0,
        0,
    ] {
        blob.extend(n.to_le_bytes())
    }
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
    if items.next().is_some() {
        return Err(INVALID.into());
    }
    Ok(v)
}
pub fn authenticate(json: &[u8]) -> Result<(String, String), String> {
    let v: Value = serde_json::from_slice(json).map_err(|_| INVALID)?;
    if v["product"] != PRODUCT {
        return Err(INVALID.into());
    }
    let ver = v["version"].as_str().ok_or(INVALID)?;
    if let Some((base, n)) = ver.split_once("-rc") {
        version(base)?;
        if n.is_empty() || n.len() > 5 || !n.bytes().all(|c| c.is_ascii_digit()) {
            return Err(INVALID.into());
        }
    } else {
        version(ver)?;
    }
    let hash = v["sha256"].as_str().ok_or(INVALID)?;
    if hash.len() != 64 || !hash.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(INVALID.into());
    }
    verify(
        format!("{PRODUCT}\n{ver}\n{hash}").as_bytes(),
        v["signature"].as_str().ok_or(INVALID)?,
    )?;
    Ok((ver.into(), hash.to_lowercase()))
}
mod cache;
mod replace;
use self::replace::replace;
use std::{
    sync::Mutex,
    time::{Duration, Instant},
};
const MAX_FEED: usize = 8192;
const MAX_IMAGE: usize = 48 * 1024 * 1024;
const INTERVAL: Duration = Duration::from_secs(6 * 3600);
const RETRY: Duration = Duration::from_secs(15 * 60);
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

fn profile() -> Option<std::path::PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(std::path::PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join("WinDive"))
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
        drop(pending);
        if let Ok(hash) = current_hash() {
            cache::clear(&dir, &hash);
        }
        Ok(false)
    } else {
        fs::remove_file(flag).map_err(|_| err)?;
        *NEXT.lock().map_err(|_| err)? = None;
        background();
        Ok(true)
    }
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
fn later(delay: Duration) {
    if let Ok(mut next) = NEXT.lock() {
        *next = Some(Instant::now() + delay);
    }
}
fn remaining(marker: &Path, current: &str) -> Option<Duration> {
    let meta = fs::metadata(marker).ok()?;
    if meta.len() != current.len() as u64 || fs::read(marker).ok()? != current.as_bytes() {
        return None;
    }
    INTERVAL.checked_sub(meta.modified().ok()?.elapsed().ok()?)
}
fn restore(root: &Path, current: &str) {
    if pending_version().is_some() || !root.join("Updates").is_dir() || !auto_enabled() {
        return;
    }
    let Ok(original) = current_hash() else { return };
    if let Some(p) = cache::load(root, current, &original) {
        if let Ok(mut pending) = PENDING.lock() {
            if pending.is_none() && auto_enabled() {
                *pending = Some(p);
            }
        }
    }
}
pub fn background() {
    {
        let Ok(mut next) = NEXT.lock() else { return };
        if next.is_some_and(|t| t > Instant::now()) {
            return;
        }
        *next = Some(Instant::now() + RETRY);
    }
    let _ = std::thread::Builder::new().name("release-check".into()).spawn(|| {
        let Some(dir) = profile() else { return };
        if !auto_enabled() {
            return;
        }
        restore(&dir, super::VERSION);
        if let Some(delay) = remaining(&dir.join("updates.checked"), super::VERSION) {
            later(delay);
            return;
        }
        let _ = stage(&AtomicBool::new(false), &mut |_| {}, true, super::VERSION);
    });
}
pub fn check(stop: &AtomicBool, emit: &mut impl FnMut(String)) -> Result<(), String> {
    stage(stop, emit, false, super::VERSION).map(|_| ())
}

fn stage(stop: &AtomicBool, emit: &mut impl FnMut(String), automatic: bool, current: &str) -> Result<bool, String> {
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
    if let Some(dir) = profile() {
        restore(&dir, current);
    }
    let result = download(stop, emit, automatic, current);
    if result.is_ok() && auto_enabled() {
        let durable = PENDING.lock().is_ok_and(|p| p.as_ref().is_none_or(|v| v.cached));
        if let Some(dir) = profile() {
            let marker = dir.join("updates.checked");
            if durable {
                let _ = fs::create_dir_all(&dir);
                let _ = fs::write(marker, current.as_bytes());
            } else {
                let _ = fs::remove_file(marker);
            }
        }
        later(INTERVAL);
    } else if result.is_err() {
        later(RETRY);
    }
    result
}
fn download(stop: &AtomicBool, emit: &mut impl FnMut(String), automatic: bool, current: &str) -> Result<bool, String> {
    emit("Проверяю подписанный выпуск…".into());
    let feed = get(FEED, MAX_FEED, stop)?.ok_or(NETWORK)?;
    let (v, hash) = authenticate(&feed)?;
    if let Some(old) = pending_version() {
        if !newer(&v, &old)? {
            emit(format!(
                "Версия {old} готова. В трее выберите «Обновить и перезапустить»."
            ));
            return Ok(true);
        }
    }
    if !newer(&v, current)? {
        emit("Установлена актуальная версия".into());
        return Ok(false);
    }
    let original = current_hash()?;
    emit(format!("Загружаю WinDive {v}…"));
    let bytes = get(
        &format!("/tatarsayyar/WinDive/releases/download/v{v}/WinDive.exe"),
        MAX_IMAGE,
        stop,
    )?
    .ok_or(NETWORK)?;
    if !bytes.starts_with(b"MZ") || sha256(&bytes)? != hash {
        return Err(INVALID.into());
    }
    let cancelled = || stop.load(Ordering::Acquire) || (automatic && !auto_enabled());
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
    if let Some(dir) = profile().filter(|_| auto_enabled()) {
        next.cached = cache::save(&dir, &feed, &next).is_ok();
    }
    let mut pending = PENDING.lock().map_err(|_| INVALID)?;
    if cancelled() {
        if next.cached
            && let Some(dir) = profile()
        {
            cache::clear(&dir, &next.original);
        }
        return Err("Отменено".into());
    }
    *pending = Some(next);
    drop(pending);
    emit(format!(
        "Версия {v} готова. В трее выберите «Обновить и перезапустить»."
    ));
    Ok(true)
}
fn install(path: &Path, p: Prepared) -> Result<(), String> {
    if image_hash(path)? != p.original {
        return Err("WinDive.exe уже изменён. Обновление пропущено.".into());
    }
    replace(path, &p.bytes, &p.hash)
}
pub fn on_exit() -> Result<bool, String> {
    // A restart can happen before the first timer fires.
    if let Some(dir) = profile() {
        restore(&dir, super::VERSION);
    }
    let Some(p) = PENDING.lock().map_err(|_| INVALID)?.take() else {
        return Ok(false);
    };
    if p.automatic && !auto_enabled() {
        return Ok(false);
    }
    let original = p.original.clone();
    install(&std::env::current_exe().map_err(|_| NETWORK)?, p)?;
    if let Some(dir) = profile() {
        cache::clear(&dir, &original);
        let _ = fs::remove_file(dir.join("updates.checked"));
    }
    Ok(true)
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn validation() {
        assert!(newer("1.0.10", "1.0.9").unwrap());
        assert!(newer("1.0.1", "1.0.1-rc1").unwrap());
        assert!(!newer("1.0.1", "1.0.1").unwrap());
        assert!(!newer("1.0.0", "1.0.1").unwrap());
        assert!(newer("1.1.0-rc1", "1.0.1").is_err());
        assert!(version("1.0.0/../../").is_err());
        assert!(version("1.2.0.0").is_err());
        assert!(authenticate(b"{}").is_err());
        assert!(verify(b"unsigned", "AA==").is_err());
    }
    #[test]
    fn swap() {
        let dir = std::env::temp_dir().join(format!("windive-test-swap-{}", std::process::id()));
        fs::create_dir(&dir).unwrap();
        let file = dir.join("test.exe");
        fs::write(&file, b"previous").unwrap();
        let data = b"MZfixture";
        assert!(replace(&file, data, "incorrect").is_err());
        let prepare = |original: &[u8]| Prepared {
            bytes: data.to_vec(),
            hash: sha256(data).unwrap(),
            original: sha256(original).unwrap(),
            automatic: false,
            version: "9.9.9".into(),
            cached: false,
        };
        assert!(install(&file, prepare(b"changed")).is_err());
        assert_eq!(fs::read(&file).unwrap(), b"previous");
        install(&file, prepare(b"previous")).unwrap();
        assert!(install(&file, prepare(data)).is_err());
        let old = file.with_extension(format!("{}.previous", super::super::VERSION));
        assert_eq!(fs::read(&old).unwrap(), b"previous");
        assert_eq!(fs::read(&file).unwrap(), data);
        fs::remove_file(old).unwrap();
        fs::remove_file(file).unwrap();
        fs::remove_dir(dir).unwrap();
    }
}
#[cfg(test)]
mod integration {
    use super::*;
    use std::process::Command;
    struct Scratch(std::path::PathBuf);
    impl Scratch {
        fn new() -> Self {
            let unique = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos();
            let path = std::env::temp_dir().join(format!("WD update {} {unique}", std::process::id()));
            fs::create_dir(&path).unwrap();
            Self(path)
        }
    }
    impl Drop for Scratch {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }
    #[test]
    fn previous_release_does_not_suppress_check() {
        let home = Scratch::new();
        let marker = home.0.join("updates.checked");
        assert_eq!(remaining(&marker, "1.0.7"), None);
        fs::write(&marker, []).unwrap();
        assert_eq!(remaining(&marker, "1.0.7"), None);
        fs::write(&marker, b"1.0.6").unwrap();
        assert_eq!(remaining(&marker, "1.0.7"), None);
        fs::write(&marker, b"1.0.7").unwrap();
        let time = remaining(&marker, "1.0.7").unwrap();
        assert!(time > RETRY && time <= INTERVAL);
    }
    #[test]
    #[ignore = "Fetches the signed WinDive public release and replaces a private test executable only"]
    fn public_update() {
        let scratch = Scratch::new();
        let this = std::env::current_exe().unwrap();
        let target = scratch.0.join("WinDive.exe");
        fs::copy(&this, &target).unwrap();
        let before = image_hash(&target).unwrap();
        let child = |phase: &str| {
            let output = Command::new(&target)
                .args(["--ignored", "--exact", "update::integration::child", "--nocapture"])
                .env("LOCALAPPDATA", &scratch.0)
                .env("WINDIVE_TEST_UPDATE", phase)
                .current_dir(&scratch.0)
                .output()
                .unwrap();
            println!("{}", String::from_utf8_lossy(&output.stdout));
            assert!(output.status.success(), "{}", String::from_utf8_lossy(&output.stderr));
        };
        child("download");
        assert_eq!(image_hash(&target).unwrap(), before);
        let cache = scratch.0.join("WinDive/Updates").join(format!("{before}.bundle"));
        let mut bundle = fs::read(&cache).unwrap();
        let expected = cache::load(&scratch.0.join("WinDive"), "1.0.0", &before).unwrap();
        assert!(cache::load(&scratch.0.join("WinDive"), &expected.version, &before).is_none());
        assert!(cache::load(&scratch.0.join("WinDive"), "1.0.0", &"0".repeat(64)).is_none());
        let idx = bundle.len() - 1;
        bundle[idx] ^= 1;
        fs::write(&cache, &bundle).unwrap();
        assert!(cache::load(&scratch.0.join("WinDive"), "1.0.0", &before).is_none());
        bundle[idx] ^= 1;
        fs::write(&cache, &bundle).unwrap();
        child("offline");
        assert_eq!(image_hash(&target).unwrap(), expected.hash);
        assert!(!cache.exists());
        let saved = fs::read_dir(&scratch.0)
            .unwrap()
            .flatten()
            .map(|e| e.path())
            .filter(|p| p.extension().is_some_and(|x| x == "previous"))
            .collect::<Vec<_>>();
        assert!(!saved.is_empty());
        for p in &saved {
            assert_eq!(image_hash(p).unwrap(), before);
        }
        assert!(
            !fs::read_dir(&scratch.0)
                .unwrap()
                .flatten()
                .any(|e| e.path().extension().is_some_and(|x| x == "pending"))
        );
        let output = Command::new(&target)
            .env("LOCALAPPDATA", &scratch.0)
            .arg("--self-test")
            .output()
            .unwrap();
        assert!(output.status.success());
        println!(
            "Verified {} {} backup copies {}. {}",
            expected.version,
            expected.hash,
            saved.len(),
            String::from_utf8_lossy(&output.stdout)
        );
    }
    #[test]
    #[ignore = "Child of public_update, never changes the normal test binary"]
    fn child() {
        let Ok(phase) = std::env::var("WINDIVE_TEST_UPDATE") else {
            return;
        };
        let exe = std::env::current_exe().unwrap();
        let root = profile().unwrap();
        assert_eq!(exe.file_name().unwrap(), "WinDive.exe");
        assert!(
            exe.parent()
                .unwrap()
                .file_name()
                .unwrap()
                .to_string_lossy()
                .starts_with("WD update ")
        );
        assert_eq!(
            root.parent().unwrap().canonicalize().unwrap(),
            exe.parent().unwrap().canonicalize().unwrap()
        );
        let base = "1.0.0";
        assert!(auto_enabled());
        if phase == "download" {
            assert!(stage(&AtomicBool::new(false), &mut |s| println!("{s}"), true, base).unwrap());
            assert!(pending_version().is_some());
        } else {
            assert_eq!(phase, "offline");
            assert!(pending_version().is_none());
            restore(&root, base);
            assert!(pending_version().is_some());
            assert!(on_exit().unwrap());
        }
    }
}
