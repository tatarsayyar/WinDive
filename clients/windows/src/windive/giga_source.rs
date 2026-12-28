//! Pinned Sber checkpoint and Microsoft CPU runtime. The caller owns the
//! exclusive staging directory and removes it on failure or cancellation.
use std::{
    ffi::{OsString, c_void},
    fs::{self, File},
    io::{Seek, Write},
    os::windows::{ffi::OsStringExt, fs::OpenOptionsExt, process::CommandExt},
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Networking::WinHttp::*,
        System::{SystemInformation::GetSystemDirectoryW, Threading::CREATE_NO_WINDOW},
    },
    core::{PCWSTR, w},
};

use super::giga::verified_file;

struct Source<'a> {
    label: &'static str,
    host: &'static str,
    path: &'a str,
    file: &'a str,
    size: u64,
    digest: &'a str,
}
const RUNTIME: Source = Source {
    label: "ONNX Runtime",
    host: "files.pythonhosted.org",
    path: "/packages/4a/93/aba75358133b3a941d736816dd392f687e7eab77215a6e429879080b76b6/onnxruntime-1.23.2-cp313-cp313-win_amd64.whl",
    file: "onnxruntime.whl",
    size: 13_470_276,
    digest: "1f9cc0a55349c584f083c1c076e611a7c35d5b867d5d6e6d6c823bf821978088",
};
pub(super) const ORT_SHA256: &str = "c23ac24e40ef4f94201d2b9265482ec211a28dfbf2c480273de35db97a38adbb";
// Only native binaries, their license and accompanying notices. No Python code.
#[rustfmt::skip]
const MEMBERS: &[(&str, u64, &str)] = &[
    ("onnxruntime/capi/onnxruntime.dll", 15_709_728, ORT_SHA256),
    ("onnxruntime/capi/onnxruntime_providers_shared.dll", 22_048, "bc86bd4cb1bb500d0b081150aaba714d329378a4d02b0388bff112675dfb89bc"),
    ("onnxruntime/LICENSE", 1_094, "c250d6278f0b47a6439fb7592b08b58a55eb9f535aa49a1db63211c3f982b674"),
    ("onnxruntime/ThirdPartyNotices.txt", 333_022, "e00f828e0a33de591a355ae6606d2625f5758da7d2c844db7821c9dd3e3647b6"),
    ("onnxruntime/Privacy.md", 2_490, "bfb7712b075f3f07e3ebee5dc2a296d1de32dbf71ad28663f73d1538cb6c3b08"),
];
const CANCELLED: &str = "Загрузка отменена.";
const DISK: &str = "Не удалось сохранить модель. Проверьте свободное место и доступ к папке.";
const UNPACK: &str = "Не удалось распаковать ONNX Runtime. Проверьте наличие tar.exe в System32.";

fn check(stop: &AtomicBool) -> Result<(), String> {
    if stop.load(Ordering::Acquire) {
        Err(CANCELLED.into())
    } else {
        Ok(())
    }
}

struct Http(*mut c_void);
impl Drop for Http {
    fn drop(&mut self) {
        // SAFETY: the uniquely owned synchronous handle is released exactly once.
        unsafe {
            let _ = WinHttpCloseHandle(self.0);
        }
    }
}

enum Failure {
    Network,
    Http(u32),
    Fatal(&'static str),
}
impl Http {
    fn new(p: *mut c_void) -> Result<Self, Failure> {
        if p.is_null() {
            Err(Failure::Network)
        } else {
            Ok(Self(p))
        }
    }
}

fn transfer(src: &Source, file: &mut File, stop: &AtomicBool, emit: &mut impl FnMut(String)) -> Result<(), Failure> {
    let host: Vec<_> = src.host.encode_utf16().chain([0]).collect();
    let path: Vec<_> = src.path.encode_utf16().chain([0]).collect();
    let network = |_| Failure::Network;
    let active = || {
        if stop.load(Ordering::Acquire) {
            Err(Failure::Fatal(CANCELLED))
        } else {
            Ok(())
        }
    };
    // SAFETY: all buffers live through the synchronous calls and the handles
    // drop in reverse order. Signed CDN URLs are required for the Hugging Face assets.
    unsafe {
        active()?;
        let null = PCWSTR::null();
        let session = Http::new(WinHttpOpen(
            w!("WinDive/1.0"),
            WINHTTP_ACCESS_TYPE_AUTOMATIC_PROXY,
            null,
            null,
            0,
        ))?;
        WinHttpSetTimeouts(session.0, 5000, 8000, 8000, 15000).map_err(network)?;
        let conn = Http::new(WinHttpConnect(session.0, PCWSTR(host.as_ptr()), 443, 0))?;
        let req = Http::new(WinHttpOpenRequest(
            conn.0,
            w!("GET"),
            PCWSTR(path.as_ptr()),
            null,
            null,
            std::ptr::null(),
            WINHTTP_FLAG_SECURE,
        ))?;
        let redirects = if src.host == "huggingface.co" {
            WINHTTP_OPTION_REDIRECT_POLICY_DISALLOW_HTTPS_TO_HTTP
        } else {
            WINHTTP_OPTION_REDIRECT_POLICY_NEVER
        };
        WinHttpSetOption(
            Some(req.0),
            WINHTTP_OPTION_REDIRECT_POLICY,
            Some(&redirects.to_ne_bytes()),
        )
        .map_err(network)?;
        let disabled = WINHTTP_DISABLE_COOKIES | WINHTTP_DISABLE_AUTHENTICATION;
        WinHttpSetOption(
            Some(req.0),
            WINHTTP_OPTION_DISABLE_FEATURE,
            Some(&disabled.to_ne_bytes()),
        )
        .map_err(network)?;
        active()?;
        WinHttpSendRequest(req.0, None, None, 0, 0, 0).map_err(network)?;
        active()?;
        WinHttpReceiveResponse(req.0, std::ptr::null_mut()).map_err(network)?;
        let mut status = 0u32;
        WinHttpQueryHeaders(
            req.0,
            WINHTTP_QUERY_STATUS_CODE | WINHTTP_QUERY_FLAG_NUMBER,
            null,
            Some((&mut status as *mut u32).cast()),
            &mut 4,
            std::ptr::null_mut(),
        )
        .map_err(network)?;
        if status != 200 {
            return Err(Failure::Http(status));
        }
        let mut buf = [0u8; 65536];
        let mut total = 0u64;
        let mut last = 0;
        loop {
            active()?;
            let mut n = 0;
            WinHttpReadData(req.0, buf.as_mut_ptr().cast(), buf.len() as u32, &mut n).map_err(network)?;
            if n == 0 {
                break;
            }
            total += u64::from(n);
            if total > src.size {
                return Err(Failure::Fatal("Получено больше данных, чем указано в описании модели."));
            }
            file.write_all(&buf[..n as usize]).map_err(|_| Failure::Fatal(DISK))?;
            let percent = total * 100 / src.size;
            if percent >= last + 2 || percent == 100 {
                emit(format!("{} · {percent} %", src.label));
                last = percent;
            }
        }
        if total != src.size {
            return Err(Failure::Network);
        }
    }
    Ok(())
}

fn download(src: &Source, dir: &Path, stop: &AtomicBool, emit: &mut impl FnMut(String)) -> Result<File, String> {
    check(stop)?;
    let path = dir.join(src.file);
    let mut file = File::options()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .open(&path)
        .map_err(|_| DISK)?;
    emit(format!("{} · подключение к {}", src.label, src.host));
    for attempt in 0..2 {
        let result = transfer(src, &mut file, stop, emit);
        check(stop)?;
        match result {
            Ok(()) => break,
            Err(Failure::Fatal(message)) => return Err(message.into()),
            Err(Failure::Network | Failure::Http(408 | 429 | 500..=599)) if attempt == 0 => {
                emit(format!("{} · повторная попытка загрузки", src.label));
                for _ in 0..10 {
                    check(stop)?;
                    std::thread::sleep(Duration::from_millis(100));
                }
                file.set_len(0).and_then(|_| file.rewind()).map_err(|_| DISK)?;
            }
            Err(Failure::Http(code)) => return Err(format!("{} · HTTP {code}. Загрузка остановлена.", src.host)),
            Err(Failure::Network) => {
                return Err(format!(
                    "Не удалось загрузить {}. Проверьте соединение с {}.",
                    src.label, src.host
                ));
            }
        }
    }
    file.sync_all().map_err(|_| DISK)?;
    drop(file);
    check(stop)?;
    emit(format!("{} · проверка SHA-256", src.label));
    let locked =
        verified_file(&path, src.digest, src.size).map_err(|_| format!("{} не прошёл проверку SHA-256.", src.label))?;
    check(stop)?;
    Ok(locked)
}

fn system_tar() -> Result<PathBuf, String> {
    let mut buf = [0u16; 32768];
    // SAFETY: the system receives the true size of the destination.
    let n = unsafe { GetSystemDirectoryW(Some(&mut buf)) } as usize;
    if n == 0 || n >= buf.len() {
        return Err(UNPACK.into());
    }
    let tar = PathBuf::from(OsString::from_wide(&buf[..n])).join("tar.exe");
    if !tar.is_absolute() || !tar.is_file() {
        return Err(UNPACK.into());
    }
    Ok(tar)
}

fn extract(tar: &Path, dir: &Path, stop: &AtomicBool) -> Result<(), String> {
    check(stop)?;
    let runtime = dir.join("runtime");
    fs::create_dir(&runtime).map_err(|_| DISK)?;
    let mut child = Command::new(tar)
        .current_dir(dir)
        .args(["-xf", RUNTIME.file, "-C", "runtime"])
        .args(MEMBERS.iter().map(|e| e.0))
        .creation_flags(CREATE_NO_WINDOW.0)
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| UNPACK)?;
    let start = Instant::now();
    loop {
        match child.try_wait() {
            Ok(Some(status)) if status.success() => break,
            Ok(Some(_)) => return Err(UNPACK.into()),
            Ok(None) if !stop.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(90) => {
                std::thread::sleep(Duration::from_millis(40));
            }
            _ => {
                let _ = child.kill();
                let _ = child.wait();
                check(stop)?;
                return Err(UNPACK.into());
            }
        }
    }
    for &(name, size, hash) in MEMBERS {
        check(stop)?;
        verified_file(&runtime.join(name), hash, size)
            .map_err(|_| format!("ONNX Runtime · файл {name} не прошёл проверку SHA-256."))?;
    }
    Ok(())
}

pub fn runtime(dir: &Path, stop: &AtomicBool, emit: &mut impl FnMut(String)) -> Result<(), String> {
    check(stop)?;
    let tar = system_tar()?;
    let wheel = download(&RUNTIME, dir, stop, emit)?;
    // verified_file denies writes and deletion until the extractor has exited.
    emit("Распаковываю ONNX Runtime…".into());
    extract(&tar, dir, stop)?;
    drop(wheel);
    fs::remove_file(dir.join(RUNTIME.file)).map_err(|_| DISK)?;
    Ok(())
}
pub fn voice_file(
    dir: &Path,
    file: &str,
    size: u64,
    digest: &str,
    stop: &AtomicBool,
    emit: &mut impl FnMut(String),
) -> Result<(), String> {
    // This path is exclusively from the embedded, hash-pinned file list.
    let remote = if file == "LICENSE.txt" || file.starts_with("eou/model/") {
        file.to_owned()
    } else {
        format!("tts/{file}")
    };
    let path = format!("/ai-sage/GigaEdge-Models/resolve/d73a095e41605a0c943b3058d37b63e62c77fb5f/{remote}");
    let src = Source {
        label: "GigaEdge TTS",
        host: "huggingface.co",
        path: &path,
        file,
        size,
        digest,
    };
    if let Some(parent) = dir.join(file).parent() {
        fs::create_dir_all(parent).map_err(|_| DISK)?;
    }
    download(&src, dir, stop, emit)?;
    Ok(())
}
pub fn fetch(reg:&super::giga::registry::Registry,rnnt:bool,dir: &Path, stop: &AtomicBool, emit: &mut impl FnMut(String)) -> Result<File, String> {
    if !rnnt{runtime(dir, stop, emit)?;}
    let src=if rnnt{&reg.data["profiles"]["dictation"]["source"]}else{&reg.data["source"]};
    let checkpoint=download(&Source{
        label:"GigaAM v4",host:"cdn.chatwm.opensmodel.sberdevices.ru",
        path:src["path"].as_str().ok_or(DISK)?,file:if rnnt{"rnnt.ckpt"}else{"giga.ckpt"},
        size:src["size"].as_u64().ok_or(DISK)?,digest:src["sha256"].as_str().ok_or(DISK)?,
    },dir,stop,emit)?;
    check(stop)?;
    Ok(checkpoint)
}
