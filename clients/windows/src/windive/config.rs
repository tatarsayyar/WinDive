//! Configuration, protected storage and verification of the bundled trust roots.
use crate::{R, root};
use data_encoding::BASE64;
use ed25519_dalek::{Signature, VerifyingKey};
use serde_json::{Value as V, json};
use std::{
    fs,
    io::{self, Read, Write},
    path::Path,
    sync::{
        Mutex,
        atomic::{AtomicU64, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

pub const PRESETS: &[(&str, &str, &str)] = &[
    (
        "RouterAI",
        "https://routerai.ru/api/v1",
        "deepseek/deepseek-v4.1-flash-1214",
    ),
    ("OpenRouter", "https://openrouter.ai/api/v1", "google/gemini-3.5-flash"),
    ("DeepSeek", "https://api.deepseek.com/v1", "deepseek-chat"),
    (
        "OpenCode Go",
        "https://opencode.ai/inference/go/openai/v1",
        "deepseek-v4.1-flash",
    ),
    (
        "Google",
        "https://generativelanguage.googleapis.com",
        "gemini-3.5-flash-lite",
    ),
    ("OpenAI", "https://api.openai.com/v1", "gpt-4o"),
    ("LM Studio", "http://127.0.0.1:1234/v1", "local-model"),
];
pub fn tr<'a>(en: bool, ru: &'a str, eng: &'a str) -> &'a str {
    if en { eng } else { ru }
}
fn err(s: &'static str) -> Box<dyn std::error::Error + Send + Sync> {
    io::Error::new(io::ErrorKind::InvalidData, s).into()
}

#[cfg(windows)]
mod win {
    use super::*;
    use std::{ffi::c_void, ptr};
    type Handle = *mut c_void;
    #[repr(C)]
    struct Blob {
        len: u32,
        data: *mut u8,
    }
    #[repr(C)]
    struct Padding {
        algorithm: *const u16,
    }
    #[link(name = "bcrypt")]
    unsafe extern "system" {
        fn BCryptOpenAlgorithmProvider(out: *mut Handle, id: *const u16, implementation: *const u16, flags: u32)
        -> i32;
        fn BCryptCloseAlgorithmProvider(handle: Handle, flags: u32) -> i32;
        fn BCryptHash(
            handle: Handle,
            secret: *const u8,
            secret_len: u32,
            input: *const u8,
            input_len: u32,
            output: *mut u8,
            output_len: u32,
        ) -> i32;
        fn BCryptImportKeyPair(
            algorithm: Handle,
            import: Handle,
            kind: *const u16,
            key: *mut Handle,
            input: *const u8,
            len: u32,
            flags: u32,
        ) -> i32;
        fn BCryptVerifySignature(
            key: Handle,
            padding: *const Padding,
            hash: *const u8,
            hash_len: u32,
            signature: *const u8,
            signature_len: u32,
            flags: u32,
        ) -> i32;
        fn BCryptDestroyKey(key: Handle) -> i32;
    }
    #[link(name = "crypt32")]
    unsafe extern "system" {
        fn CryptProtectData(
            input: *const Blob,
            description: *const u16,
            entropy: *const Blob,
            reserved: Handle,
            prompt: Handle,
            flags: u32,
            output: *mut Blob,
        ) -> i32;
        fn CryptUnprotectData(
            input: *const Blob,
            description: *mut *mut u16,
            entropy: *const Blob,
            reserved: Handle,
            prompt: Handle,
            flags: u32,
            output: *mut Blob,
        ) -> i32;
    }
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn LocalFree(memory: Handle) -> Handle;
        fn MoveFileExW(existing: *const u16, new: *const u16, flags: u32) -> i32;
    }
    struct Alg(Handle);
    impl Drop for Alg {
        fn drop(&mut self) {
            unsafe {
                BCryptCloseAlgorithmProvider(self.0, 0);
            }
        }
    }
    struct Key(Handle);
    impl Drop for Key {
        fn drop(&mut self) {
            unsafe {
                BCryptDestroyKey(self.0);
            }
        }
    }
    fn algorithm(name: &str) -> R<Alg> {
        let mut h = ptr::null_mut();
        if unsafe { BCryptOpenAlgorithmProvider(&mut h, crate::wide(name).as_ptr(), ptr::null(), 0) } < 0 {
            return Err(err("CNG provider unavailable"));
        }
        Ok(Alg(h))
    }
    pub fn digest(input: &[u8]) -> R<[u8; 32]> {
        let len = u32::try_from(input.len()).map_err(|_| err("input too large"))?;
        let alg = algorithm("SHA256")?;
        let mut out = [0; 32];
        if unsafe { BCryptHash(alg.0, ptr::null(), 0, input.as_ptr(), len, out.as_mut_ptr(), 32) } < 0 {
            return Err(err("CNG hash failed"));
        }
        Ok(out)
    }
    pub fn rsa(message: &[u8], sig: &[u8]) -> R {
        let xml = include_str!("../../desktop/updates.pub");
        let field = |a: &str, b: &str| -> R<Vec<u8>> {
            let s = xml
                .split_once(a)
                .and_then(|(_, t)| t.split_once(b))
                .ok_or_else(|| err("invalid RSA key"))?
                .0;
            Ok(BASE64.decode(s.as_bytes())?)
        };
        let modulus = field("<Modulus>", "</Modulus>")?;
        let exponent = field("<Exponent>", "</Exponent>")?;
        let mut blob = Vec::new();
        for x in [
            0x31415352u32,
            (modulus.len() * 8) as u32,
            exponent.len() as u32,
            modulus.len() as u32,
            0,
            0,
        ] {
            blob.extend_from_slice(&x.to_le_bytes());
        }
        blob.extend_from_slice(&exponent);
        blob.extend_from_slice(&modulus);
        let alg = algorithm("RSA")?;
        let mut key = ptr::null_mut();
        if unsafe {
            BCryptImportKeyPair(
                alg.0,
                ptr::null_mut(),
                crate::wide("RSAPUBLICBLOB").as_ptr(),
                &mut key,
                blob.as_ptr(),
                blob.len() as u32,
                0,
            )
        } < 0
        {
            return Err(err("CNG key import failed"));
        }
        let key = Key(key);
        let digest = digest(message)?;
        let name = crate::wide("SHA256");
        let padding = Padding {
            algorithm: name.as_ptr(),
        };
        let len = u32::try_from(sig.len()).map_err(|_| err("invalid signature"))?;
        if unsafe { BCryptVerifySignature(key.0, &padding, digest.as_ptr(), 32, sig.as_ptr(), len, 2) } < 0 {
            return Err(err("invalid signature"));
        }
        Ok(())
    }
    pub fn protect(input: &[u8], encrypt: bool) -> R<Vec<u8>> {
        let input = Blob {
            len: u32::try_from(input.len()).map_err(|_| err("input too large"))?,
            data: input.as_ptr() as *mut u8,
        };
        let mut out = Blob {
            len: 0,
            data: ptr::null_mut(),
        };
        let ok = unsafe {
            if encrypt {
                CryptProtectData(
                    &input,
                    ptr::null(),
                    ptr::null(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    1,
                    &mut out,
                )
            } else {
                CryptUnprotectData(
                    &input,
                    ptr::null_mut(),
                    ptr::null(),
                    ptr::null_mut(),
                    ptr::null_mut(),
                    1,
                    &mut out,
                )
            }
        };
        if ok == 0 {
            return Err(err("DPAPI operation failed"));
        }
        let bytes = unsafe { std::slice::from_raw_parts(out.data, out.len as usize) }.to_vec();
        unsafe {
            if !encrypt {
                for i in 0..out.len as usize {
                    ptr::write_volatile(out.data.add(i), 0);
                }
            }
            LocalFree(out.data.cast());
        }
        Ok(bytes)
    }
    pub fn replace(from: &Path, to: &Path) -> R {
        use std::os::windows::ffi::OsStrExt;
        let a: Vec<u16> = from.as_os_str().encode_wide().chain([0]).collect();
        let b: Vec<u16> = to.as_os_str().encode_wide().chain([0]).collect();
        if unsafe { MoveFileExW(a.as_ptr(), b.as_ptr(), 1 | 8) } == 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(())
    }
}
#[cfg(not(windows))]
mod win {
    use super::*;
    pub fn digest(_: &[u8]) -> R<[u8; 32]> {
        Err(err("Windows CNG required"))
    }
    pub fn rsa(_: &[u8], _: &[u8]) -> R {
        Err(err("Windows CNG required"))
    }
    pub fn protect(_: &[u8], _: bool) -> R<Vec<u8>> {
        Err(err("Windows DPAPI required"))
    }
    pub fn replace(from: &Path, to: &Path) -> R {
        fs::rename(from, to)?;
        Ok(())
    }
}
pub fn sha(bytes: &[u8]) -> R<String> {
    Ok(win::digest(bytes)?.iter().map(|b| format!("{b:02x}")).collect())
}

// Same-directory create-new + durable close + atomic replacement. Never writes plaintext credentials.
static SEQ: AtomicU64 = AtomicU64::new(0);
pub(crate) fn atomic(path: &Path, bytes: &[u8]) -> R {
    let parent = path.parent().ok_or_else(|| err("invalid storage path"))?;
    fs::create_dir_all(parent)?;
    for _ in 0..32 {
        let temp = parent.join(format!(
            ".wd-{}-{}.tmp",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        match fs::OpenOptions::new().write(true).create_new(true).open(&temp) {
            Ok(mut file) => {
                let result = (|| -> R {
                    file.write_all(bytes)?;
                    file.sync_all()?;
                    drop(file);
                    win::replace(&temp, path)
                })();
                if result.is_err() {
                    let _ = fs::remove_file(&temp);
                }
                return result;
            }
            Err(e) if e.kind() == io::ErrorKind::AlreadyExists => continue,
            Err(e) => return Err(e.into()),
        }
    }
    Err(err("cannot create temporary file"))
}
pub(crate) fn read_limited(path: &Path, limit: usize) -> R<Option<Vec<u8>>> {
    let file = match fs::File::open(path) {
        Ok(f) => f,
        Err(e) if e.kind() == io::ErrorKind::NotFound => return Ok(None),
        Err(e) => return Err(e.into()),
    };
    let mut data = Vec::new();
    file.take((limit + 1) as u64).read_to_end(&mut data)?;
    if data.len() > limit {
        return Err(err("storage limit exceeded"));
    }
    Ok(Some(data))
}
fn protected_read(path: &Path) -> R<Option<V>> {
    let Some(enc) = read_limited(path, 131072)? else {
        return Ok(None);
    };
    let mut plain = win::protect(&enc, false)?;
    let result = if plain.len() > 65536 {
        Err(err("protected data too large"))
    } else {
        serde_json::from_slice(&plain).map_err(|_| err("invalid protected data"))
    };
    plain.fill(0);
    result.map(Some)
}
fn protected_write(path: &Path, value: &V) -> R {
    let mut plain = serde_json::to_vec(value)?;
    if plain.len() > 65536 {
        plain.fill(0);
        return Err(err("protected data too large"));
    }
    let encrypted = win::protect(&plain, true);
    plain.fill(0);
    atomic(path, &encrypted?)
}
fn json_read(path: &Path, limit: usize) -> R<Option<V>> {
    read_limited(path, limit)?
        .map(|b| serde_json::from_slice(&b).map_err(|_| err("invalid JSON storage")))
        .transpose()
}
fn endpoint(v: &V) -> R<&str> {
    v.get("endpoint")
        .and_then(V::as_str)
        .filter(|s| !s.is_empty() && s.len() <= 2048 && !s.chars().any(char::is_control))
        .ok_or_else(|| err("invalid endpoint"))
}
fn provider_path(ep: &str) -> R<std::path::PathBuf> {
    Ok(root()
        .join("providers-v2")
        .join(format!("{}.dpapi", sha(ep.as_bytes())?)))
}
fn route_path(ep: &str) -> R<std::path::PathBuf> {
    Ok(root()
        .join("routes-v3")
        .join(format!("{}.dpapi", sha(ep.trim_end_matches('/').as_bytes())?)))
}
fn default_routes(ep: &str) -> V {
    let google = ep.trim_end_matches('/') == PRESETS[4].1;
    let (protocol, base, model) = if google {
        (
            "google-decisions",
            "https://generativelanguage.googleapis.com",
            "gemini-decision-2",
        )
    } else {
        (
            "google-decisions-bearer",
            "https://routerai.ru/api/v1",
            "google/gemini-decision-2",
        )
    };
    json!({"endpoint":ep,"router":{"protocol":protocol,"base_url":base,"api_key":"","model_id":model},"live":{"protocol":"google-live","base_url":"wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent","api_key":"","model_id":"gemini-4-live"},"native":false,"level":"none"})
}
fn valid_service_url(url: &str, scheme: &str, host: &str) -> bool {
    if url.is_empty() {
        return true;
    }
    if url.len() > 2048 || !url.bytes().all(|b| b.is_ascii_graphic() && !matches!(b, b'\\' | b'#')) {
        return false;
    }
    let Some(rest) = url.strip_prefix(scheme) else {
        return false;
    };
    let authority = rest.split(['/', '?']).next().unwrap_or("");
    authority.eq_ignore_ascii_case(host) || authority.eq_ignore_ascii_case(&format!("{host}:443"))
}
fn validate_routes(v: &V, ep: &str) -> R {
    if v["endpoint"].as_str().map(|s| s.trim_end_matches('/')) != Some(ep.trim_end_matches('/')) {
        return Err(err("route endpoint mismatch"));
    }
    if !matches!(
        v["router"]["protocol"].as_str(),
        Some("off" | "google-decisions" | "google-decisions-bearer")
    ) || !matches!(v["live"]["protocol"].as_str(), Some("google-live" | "openai-realtime"))
        || !matches!(
            v["level"].as_str(),
            Some("none" | "minimal" | "low" | "medium" | "high")
        )
        || !v["native"].is_boolean()
    {
        return Err(err("unsupported route configuration"));
    }
    for route in [&v["router"], &v["live"]] {
        for name in ["base_url", "api_key", "model_id"] {
            if !route[name].is_string() {
                return Err(err("invalid route configuration"));
            }
        }
    }
    let router_host = match v["router"]["protocol"].as_str().unwrap() {
        "google-decisions" => Some("generativelanguage.googleapis.com"),
        "google-decisions-bearer" => Some("routerai.ru"),
        _ => None,
    };
    if router_host.is_some_and(|host| !valid_service_url(v["router"]["base_url"].as_str().unwrap(), "https://", host)) {
        return Err(err("router service mismatch"));
    }
    let live_host = if v["live"]["protocol"] == "google-live" {
        "generativelanguage.googleapis.com"
    } else {
        "api.openai.com"
    };
    if !valid_service_url(v["live"]["base_url"].as_str().unwrap(), "wss://", live_host) {
        return Err(err("live service mismatch"));
    }
    Ok(())
}
static CONFIG_LOCK: Mutex<()> = Mutex::new(());
fn defaults() -> V {
    json!({"endpoint":PRESETS[0].1,"key":"","model":PRESETS[0].2,"speech":"","codex":false,"opencode":false,"opencode_model":"","light":true,"lang":"auto","ui_lang":"auto","mode":"control","quiet":false})
}
fn with_defaults(mut v: V) -> R<V> {
    let obj = v.as_object_mut().ok_or_else(|| err("invalid active config"))?;
    for (k, val) in defaults().as_object().unwrap() {
        obj.entry(k.clone()).or_insert_with(|| val.clone());
    }
    endpoint(&v)?;
    Ok(v)
}
fn load_inner() -> R<V> {
    let mut v = with_defaults(protected_read(&root().join("active-v2.dpapi"))?.unwrap_or_else(defaults))?;
    let ep = endpoint(&v)?.to_owned();
    let routes = protected_read(&route_path(&ep)?)?.unwrap_or_else(|| default_routes(&ep));
    validate_routes(&routes, &ep)?;
    v["routes"] = routes;
    v["audio"] = json_read(&root().join("audio-v1.json"), 65536)?
        .unwrap_or_else(|| json!({"spoken":true,"mic":"","hints":true,"fast_live":false}));
    let audio = v["audio"].as_object_mut().ok_or_else(|| err("invalid audio config"))?;
    for (key, value) in [
        ("spoken", json!(true)),
        ("mic", json!("")),
        ("hints", json!(true)),
        ("fast_live", json!(false)),
    ] {
        audio.entry(key.to_owned()).or_insert(value);
    }
    let live = read_limited(&root().join("live-provider"), 32)?.unwrap_or_else(|| b"google".to_vec());
    v["live_provider"] = match live.as_slice() {
        b"google" => json!("google"),
        b"openai" => json!("openai"),
        _ => return Err(err("invalid live provider")),
    };
    v["updates"] = json!(!root().join("updates.off").exists());
    let hotkey = read_limited(&root().join("dictation-hotkey"), 32)?.unwrap_or_else(|| b"Ctrl+Win".to_vec());
    v["hotkey"] = match hotkey.as_slice() {
        b"Ctrl+Win" => json!("Ctrl+Win"),
        b"Ctrl+Alt+D" => json!("Ctrl+Alt+D"),
        _ => return Err(err("invalid hotkey")),
    };
    Ok(v)
}
pub fn load() -> R<V> {
    let _g = CONFIG_LOCK.lock().map_err(|_| err("config lock poisoned"))?;
    let v = load_inner()?;
    crate::memory::migrate_audio()?;
    Ok(v)
}
fn save_inner(v: &V) -> R {
    let ep = endpoint(v)?;
    validate_routes(&v["routes"], ep)?;
    let audio = &v["audio"];
    if !audio["spoken"].is_boolean()
        || !audio["mic"].is_string()
        || !audio["hints"].is_boolean()
        || !audio["fast_live"].is_boolean()
    {
        return Err(err("invalid audio config"));
    }
    let live = v["live_provider"]
        .as_str()
        .filter(|s| matches!(*s, "google" | "openai"))
        .ok_or_else(|| err("invalid live provider"))?;
    let hotkey = v["hotkey"]
        .as_str()
        .filter(|s| matches!(*s, "Ctrl+Win" | "Ctrl+Alt+D"))
        .ok_or_else(|| err("invalid hotkey"))?;
    let updates = v["updates"].as_bool().ok_or_else(|| err("invalid update preference"))?;
    if !matches!(v["mode"].as_str(), Some("control" | "live" | "dictation")) || !v["quiet"].is_boolean() {
        return Err(err("invalid mode"));
    }
    let mut active = v.clone();
    let obj = active.as_object_mut().ok_or_else(|| err("invalid active config"))?;
    for k in ["routes", "audio", "live_provider", "updates", "hotkey"] {
        obj.remove(k);
    }
    let clean_audio =
        json!({"spoken":audio["spoken"],"mic":audio["mic"],"hints":audio["hints"],"fast_live":audio["fast_live"]});
    // Persist the active record last, so partial failures cannot associate an old key with a new endpoint.
    protected_write(&provider_path(ep)?, &active)?;
    protected_write(&route_path(ep)?, &v["routes"])?;
    atomic(&root().join("audio-v1.json"), &serde_json::to_vec(&clean_audio)?)?;
    atomic(&root().join("live-provider"), live.as_bytes())?;
    atomic(&root().join("dictation-hotkey"), hotkey.as_bytes())?;
    let marker = root().join("updates.off");
    if updates {
        match fs::remove_file(marker) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    } else {
        atomic(&marker, b"")?;
    }
    protected_write(&root().join("active-v2.dpapi"), &active)
}
pub fn save(v: &V) -> R {
    let _g = CONFIG_LOCK.lock().map_err(|_| err("config lock poisoned"))?;
    save_inner(v)
}
pub fn select(v: &mut V, index: usize) -> R {
    let _g = CONFIG_LOCK.lock().map_err(|_| err("config lock poisoned"))?;
    let &(_, ep, model) = PRESETS.get(index).ok_or_else(|| err("invalid provider index"))?;
    if v["endpoint"].as_str() == Some(ep) {
        return Ok(());
    }
    let mut next = if let Some(p) = protected_read(&provider_path(ep)?)? {
        if endpoint(&p)? != ep {
            return Err(err("provider endpoint mismatch"));
        }
        with_defaults(p)?
    } else {
        let mut p = defaults();
        p["endpoint"] = json!(ep);
        p["model"] = json!(model);
        p
    };
    for k in [
        "speech",
        "lang",
        "ui_lang",
        "mode",
        "quiet",
        "audio",
        "live_provider",
        "updates",
        "hotkey",
    ] {
        if let Some(x) = v.get(k) {
            next[k] = x.clone();
        }
    }
    let r = protected_read(&route_path(ep)?)?.unwrap_or_else(|| default_routes(ep));
    validate_routes(&r, ep)?;
    next["routes"] = r;
    *v = next;
    Ok(())
}

fn b64(s: &V, key: &str) -> R<Vec<u8>> {
    let s = s[key].as_str().ok_or_else(|| err("invalid signed envelope"))?;
    Ok(BASE64.decode(s.as_bytes())?)
}
pub fn version(s: &str) -> Option<[u32; 3]> {
    let mut p = s.split('.');
    let a = p.next()?.parse().ok()?;
    let b = p.next()?.parse().ok()?;
    let c = p.next()?.parse().ok()?;
    if p.next().is_some() {
        return None;
    }
    Some([a, b, c])
}
fn registry(envelope: &[u8], domain: &str, expected: &[u8], revision: u64, schema: V) -> R<V> {
    if envelope.len() > 131072 {
        return Err(err("registry too large"));
    }
    let e: V = serde_json::from_slice(envelope).map_err(|_| err("invalid signed envelope"))?;
    let signer = e["signer"].as_str().ok_or_else(|| err("invalid signer"))?;
    let payload = e["payload"].as_str().ok_or_else(|| err("invalid payload"))?;
    // This release has no key_id in either registry. Pin the exact bundled signed identity.
    let trusted: V = serde_json::from_slice(expected)?;
    if signer != trusted["signer"].as_str().unwrap_or("") || payload != trusted["payload"].as_str().unwrap_or("") {
        return Err(err("unrecognized registry identity"));
    }
    win::rsa(
        format!("{domain}~{signer}~{payload}").as_bytes(),
        &b64(&e, "authorization")?,
    )?;
    let key: [u8; 32] = b64(&e, "signer")?.try_into().map_err(|_| err("invalid signer"))?;
    let signature = Signature::from_slice(&b64(&e, "ed25519")?).map_err(|_| err("invalid signature"))?;
    let data = b64(&e, "payload")?;
    VerifyingKey::from_bytes(&key)
        .map_err(|_| err("invalid signer"))?
        .verify_strict(&data, &signature)
        .map_err(|_| err("invalid signature"))?;
    let v: V = serde_json::from_slice(&data).map_err(|_| err("invalid registry payload"))?;
    if v["schema"] != schema || v["revision"].as_u64() != Some(revision) {
        return Err(err("unsupported registry revision"));
    }
    if let Some(t) = v.get("not_after") {
        let expiry = t.as_u64().ok_or_else(|| err("invalid registry expiry"))?;
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_secs();
        if now >= expiry {
            return Err(err("registry expired"));
        }
    }
    if let Some(m) = v.get("min_app_version") {
        if version(m.as_str().unwrap_or("")).ok_or_else(|| err("invalid minimum version"))?
            > version(crate::VERSION).ok_or_else(|| err("invalid app version"))?
        {
            return Err(err("registry requires newer application"));
        }
    }
    Ok(v)
}
pub fn registries() -> R<(V, V)> {
    let models = include_bytes!("giga/models.json");
    let routes = include_bytes!("settings/models-routes.json");
    Ok((
        registry(models, "WinDive-Models-v1", models, 3, json!(1))?,
        registry(routes, "WinDive-Routes-v1", routes, 6, json!("WinDive-Routes-v2"))?,
    ))
}
pub fn verify_update(feed: &[u8], exe: &[u8]) -> R<String> {
    if feed.len() > 8192 || exe.len() > 48 * 1024 * 1024 {
        return Err(err("update too large"));
    }
    let v: V = serde_json::from_slice(feed).map_err(|_| err("invalid update feed"))?;
    let product = v["product"]
        .as_str()
        .filter(|s| *s == "WinDive-Rust-Windows-x64")
        .ok_or_else(|| err("invalid update product"))?;
    let ver = v["version"]
        .as_str()
        .filter(|s| version(s).is_some())
        .ok_or_else(|| err("invalid update version"))?;
    let hash = v["sha256"]
        .as_str()
        .filter(|s| s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or_else(|| err("invalid update hash"))?;
    win::rsa(format!("{product}\n{ver}\n{hash}").as_bytes(), &b64(&v, "signature")?)?;
    if !sha(exe)?.eq_ignore_ascii_case(hash) {
        return Err(err("update hash mismatch"));
    }
    Ok(ver.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn languages_and_presets() {
        assert_eq!(tr(false, "да", "yes"), "да");
        assert_eq!(tr(true, "да", "yes"), "yes");
        assert_eq!(PRESETS.len(), 7);
    }
    #[test]
    fn route_validation() {
        let r = default_routes(PRESETS[0].1);
        assert!(validate_routes(&r, PRESETS[0].1).is_ok());
        let mut bad = r;
        bad["router"]["protocol"] = json!("openai-router-fallback");
        assert!(validate_routes(&bad, PRESETS[0].1).is_err());
        let mut bad = default_routes(PRESETS[0].1);
        bad["router"]["base_url"] = json!("https://routerai.ru.attacker.invalid/api");
        assert!(validate_routes(&bad, PRESETS[0].1).is_err());
        bad["router"]["base_url"] = json!("https://generativelanguage.googleapis.com/v1beta");
        assert!(validate_routes(&bad, PRESETS[0].1).is_err());
        bad = default_routes(PRESETS[0].1);
        bad["live"]["base_url"] = json!("wss://api.openai.com/v1/realtime");
        assert!(validate_routes(&bad, PRESETS[0].1).is_err());
    }
    #[cfg(windows)]
    #[test]
    fn protected_storage_never_writes_plaintext() {
        let dir = std::env::temp_dir().join(format!(
            "windive-dpapi-test-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let path = dir.join("profile.dpapi");
        let v = json!({"endpoint":"https://example.invalid", "key":"TEST_SECRET_SENTINEL"});
        protected_write(&path, &v).unwrap();
        let data = fs::read(&path).unwrap();
        assert!(
            !data
                .windows(b"TEST_SECRET_SENTINEL".len())
                .any(|w| w == b"TEST_SECRET_SENTINEL")
        );
        assert_eq!(protected_read(&path).unwrap(), Some(v));
        let mut broken = data;
        let i = broken.len() / 2;
        broken[i] ^= 1;
        fs::write(&path, broken).unwrap();
        assert!(protected_read(&path).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
    #[cfg(windows)]
    #[test]
    fn signed_update_fixture_and_tampering() {
        let feed = include_bytes!("../../packaging/out/WinDive-3.2.1/WinDive-Rust.json");
        let exe = include_bytes!("../../packaging/out/WinDive-3.2.1/WinDive.exe");
        assert_eq!(verify_update(feed, exe).unwrap(), "3.2.1");
        assert!(verify_update(feed, &exe[..exe.len() - 1]).is_err());
        let mut changed: V = serde_json::from_slice(feed).unwrap();
        changed["version"] = json!("9.9.9");
        assert!(verify_update(&serde_json::to_vec(&changed).unwrap(), exe).is_err());
    }
    #[cfg(windows)]
    #[test]
    fn real_signed_assets_and_hash() {
        assert_eq!(
            sha(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
        let (m, r) = registries().unwrap();
        assert_eq!(m["revision"], 3);
        assert_eq!(r["revision"], 6);
    }
    #[cfg(windows)]
    #[test]
    fn tampering_is_rejected() {
        let data = include_bytes!("giga/models.json");
        let mut v: V = serde_json::from_slice(data).unwrap();
        v["payload"] = json!("e30=");
        assert!(registry(&serde_json::to_vec(&v).unwrap(), "WinDive-Models-v1", data, 3, json!(1)).is_err());
        v = serde_json::from_slice(data).unwrap();
        v["ed25519"] = json!(BASE64.encode(&[0; 64]));
        assert!(registry(&serde_json::to_vec(&v).unwrap(), "WinDive-Models-v1", data, 3, json!(1)).is_err());
    }
}
