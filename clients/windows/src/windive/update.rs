//! Stable channel. Freefall revisions are reviewed in CI, never executed here.
use super::settings::{digest, sha256};
use serde_json::Value;
use std::{
    ffi::c_void,
    fs,
    io::Write,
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
fn replace(exe: &Path, data: &[u8], hash: &str) -> Result<(), String> {
    if sha256(data)? != hash || !data.starts_with(b"MZ") {
        return Err(INVALID.into());
    }
    let temp = exe.with_extension(format!("{}.pending", std::process::id()));
    let old = exe.with_extension(format!("{}.previous", super::VERSION));
    if old.exists() {
        return Err("Сохранён предыдущий EXE. Освободите имя резервного файла".into());
    }
    let mut file = fs::File::create_new(&temp).map_err(|_| "Нет прав на обновление в папке WinDive")?;
    let result = (|| -> std::io::Result<()> {
        file.write_all(data)?;
        file.sync_all()?;
        drop(file);
        fs::rename(exe, &old)?;
        if let Err(err) = fs::rename(&temp, exe) {
            fs::rename(&old, exe)?;
            return Err(err);
        }
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(temp);
        return Err("Ошибка обновления. Проверьте файл .previous рядом с программой".into());
    }
    Ok(())
}
struct Prepared {
    bytes: Vec<u8>,
    hash: String,
    original: String,
    automatic: bool,
}

static PENDING: std::sync::Mutex<Option<Prepared>> = std::sync::Mutex::new(None);
static CHECKING: AtomicBool = AtomicBool::new(false);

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
    let path = dir.join("updates.off");
    let enable = !auto_enabled();
    let err = "Не удалось сохранить настройку обновлений";
    if enable {
        fs::remove_file(path).map_err(|_| err)?;
    } else {
        fs::create_dir_all(dir).map_err(|_| err)?;
        fs::File::create_new(path).map_err(|_| err)?;
        let mut pending = PENDING.lock().map_err(|_| err)?;
        if pending.as_ref().is_some_and(|p| p.automatic) {
            pending.take();
        }
    }
    Ok(enable)
}
pub fn background() {
    let Some(dir) = profile() else { return };
    if !auto_enabled() {
        return;
    }
    let marker = dir.join("updates.checked");
    if fs::metadata(&marker)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.elapsed().ok())
        .is_some_and(|age| age.as_secs() < 86_400)
    {
        return;
    }
    let _ = std::thread::Builder::new().name("release-check".into()).spawn(move || {
        if matches!(stage(&AtomicBool::new(false), &mut |_| {}, true), Ok(false)) && auto_enabled() {
            let _ = fs::create_dir_all(dir);
            let _ = fs::write(marker, []);
        }
    });
}
fn newer(v: &str, current: &str) -> Result<bool, String> {
    let base = current.split('-').next().ok_or(INVALID)?;
    Ok(version(v)? > version(base)? || (v == base && current.contains("-rc")))
}
fn image_hash(path: &Path) -> Result<String, String> {
    sha256(&fs::read(path).map_err(|_| "Не удалось прочитать WinDive.exe")?)
}
pub fn check(stop: &AtomicBool, emit: &mut impl FnMut(String)) -> Result<(), String> {
    stage(stop, emit, false).map(|_| ())
}
fn stage(stop: &AtomicBool, emit: &mut impl FnMut(String), automatic: bool) -> Result<bool, String> {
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
    if PENDING.lock().map_err(|_| INVALID)?.is_some() {
        emit("Обновление уже готово. Для установки выберите «Выйти из WinDive» в трее.".into());
        return Ok(true);
    }
    emit("Проверяю подписанный выпуск…".into());
    let Some(feed) = get(FEED, 8192, stop)? else {
        emit("В стабильном канале нет выпуска для Rust".into());
        return Ok(false);
    };
    let (v, hash) = authenticate(&feed)?;
    if !newer(&v, super::VERSION)? {
        emit("Установлена актуальная версия".into());
        return Ok(false);
    }
    let original = image_hash(&std::env::current_exe().map_err(|_| NETWORK)?)?;
    emit(format!("Загружаю WinDive {v}…"));
    let bytes = get(
        &format!("/tatarsayyar/WinDive/releases/download/v{v}/WinDive.exe"),
        48 * 1024 * 1024,
        stop,
    )?
    .ok_or(NETWORK)?;
    if !bytes.starts_with(b"MZ") || sha256(&bytes)? != hash {
        return Err(INVALID.into());
    }
    let mut pending = PENDING.lock().map_err(|_| INVALID)?;
    if stop.load(Ordering::Acquire) || (automatic && !auto_enabled()) {
        return Err("Отменено".into());
    }
    *pending = Some(Prepared {
        bytes,
        hash,
        original,
        automatic,
    });
    emit(format!("Версия {v} проверена. Для установки выйдите через трей или Ctrl+Q."));
    Ok(true)
}
fn install(path: &Path, p: Prepared) -> Result<(), String> {
    if image_hash(path)? != p.original {
        return Err("WinDive.exe уже изменён. Обновление пропущено.".into());
    }
    replace(path, &p.bytes, &p.hash)
}
pub fn on_exit() -> Result<(), String> {
    let Some(p) = PENDING.lock().map_err(|_| INVALID)?.take() else {
        return Ok(());
    };
    if p.automatic && !auto_enabled() {
        return Ok(());
    }
    install(&std::env::current_exe().map_err(|_| NETWORK)?, p)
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
