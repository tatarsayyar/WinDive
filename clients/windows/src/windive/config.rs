//! Configuration, protected storage and verification of the bundled trust roots.
use crate::{R, require, root};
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

const GO: &str = "https://opencode.ai/inference/go/openai/v1";
const GOOGLE: &str = "https://generativelanguage.googleapis.com";
pub const ROUTERAI: usize = 3;
pub const ROUTER_BEARER: &str = "google-decisions-bearer";
pub const PRESETS: &[(&str, &str, &str)] = &[
    ("OpenCode Go", GO, "deepseek-v4.1-flash-fast"),
    ("OpenRouter", "https://openrouter.ai/api/v1", "google/gemini-3.5-flash"),
    ("DeepSeek", "https://api.deepseek.com/v1", "deepseek-chat"),
    ("RouterAI", "https://routerai.ru/api/v1", "google/gemini-decision-2"),
    ("Google", GOOGLE, "gemini-3.5-flash-lite"),
    ("OpenAI", "https://api.openai.com/v1", "gpt-4o"),
    ("LM Studio", "http://127.0.0.1:1234/v1", "local-model"),
];
pub fn tr<'a>(en: bool, ru: &'a str, eng: &'a str) -> &'a str {
    if en { eng } else { ru }
}
fn err(s: &'static str) -> Box<dyn std::error::Error + Send + Sync> {
    io::Error::new(io::ErrorKind::InvalidData, s).into()
}

mod win {
    use super::*;
    use std::{os::windows::ffi::OsStrExt, ptr};
    use windows::{
        Win32::{
            Foundation::{HLOCAL, LocalFree},
            Security::Cryptography::*,
            Storage::FileSystem::{MOVEFILE_REPLACE_EXISTING, MOVEFILE_WRITE_THROUGH, MoveFileExW},
        },
        core::PCWSTR,
    };

    struct Key(BCRYPT_KEY_HANDLE);
    impl Drop for Key {
        fn drop(&mut self) {
            let _ = unsafe { BCryptDestroyKey(self.0) };
        }
    }
    pub fn digest(input: &[u8]) -> R<[u8; 32]> {
        u32::try_from(input.len()).map_err(|_| err("input too large"))?;
        let mut out = [0; 32];
        unsafe { BCryptHash(BCRYPT_SHA256_ALG_HANDLE, None, input, &mut out) }
            .ok()
            .map_err(|_| err("CNG hash failed"))?;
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
            BCRYPT_RSAPUBLIC_MAGIC.0,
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
        let mut key = BCRYPT_KEY_HANDLE::default();
        unsafe { BCryptImportKeyPair(BCRYPT_RSA_ALG_HANDLE, None, BCRYPT_RSAPUBLIC_BLOB, &mut key, &blob, 0) }
            .ok()
            .map_err(|_| err("CNG key import failed"))?;
        let key = Key(key);
        let digest = digest(message)?;
        let padding = BCRYPT_PKCS1_PADDING_INFO {
            pszAlgId: BCRYPT_SHA256_ALGORITHM,
        };
        u32::try_from(sig.len()).map_err(|_| err("invalid signature"))?;
        unsafe {
            BCryptVerifySignature(
                key.0,
                Some((&padding as *const BCRYPT_PKCS1_PADDING_INFO).cast()),
                &digest,
                sig,
                BCRYPT_PAD_PKCS1,
            )
        }
        .ok()
        .map_err(|_| err("invalid signature"))?;
        Ok(())
    }
    // Only this boundary handles DPAPI allocations; decrypted buffers are wiped before LocalFree.
    pub fn protect(input: &[u8], encrypt: bool) -> R<Vec<u8>> {
        let input = CRYPT_INTEGER_BLOB {
            cbData: u32::try_from(input.len()).map_err(|_| err("input too large"))?,
            pbData: input.as_ptr() as *mut u8,
        };
        let mut out = CRYPT_INTEGER_BLOB::default();
        unsafe {
            if encrypt {
                CryptProtectData(
                    &input,
                    PCWSTR::null(),
                    None,
                    None,
                    None,
                    CRYPTPROTECT_UI_FORBIDDEN,
                    &mut out,
                )
            } else {
                CryptUnprotectData(&input, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut out)
            }
            .map_err(|_| err("DPAPI operation failed"))?;
            let bytes = if out.cbData == 0 {
                Vec::new()
            } else {
                std::slice::from_raw_parts(out.pbData, out.cbData as usize).to_vec()
            };
            if !encrypt {
                for i in 0..out.cbData as usize {
                    ptr::write_volatile(out.pbData.add(i), 0);
                }
            }
            let _ = LocalFree(Some(HLOCAL(out.pbData.cast())));
            Ok(bytes)
        }
    }
    pub fn replace(from: &Path, to: &Path) -> R {
        let a: Vec<u16> = from.as_os_str().encode_wide().chain([0]).collect();
        let b: Vec<u16> = to.as_os_str().encode_wide().chain([0]).collect();
        unsafe {
            MoveFileExW(
                PCWSTR(a.as_ptr()),
                PCWSTR(b.as_ptr()),
                MOVEFILE_REPLACE_EXISTING | MOVEFILE_WRITE_THROUGH,
            )?;
        }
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
fn profile_path(base: &Path, dir: &str, ep: &str) -> R<std::path::PathBuf> {
    Ok(base.join(dir).join(format!("{}.dpapi", sha(ep.as_bytes())?)))
}
fn provider_at(base: &Path, ep: &str) -> R<Option<V>> {
    let record = protected_read(&profile_path(base, "providers-v2", ep)?)?;
    if let Some(v) = &record
        && endpoint(v)? != ep
    {
        return Err(err("provider endpoint mismatch"));
    }
    Ok(record)
}
fn route_path_at(base: &Path, ep: &str) -> R<std::path::PathBuf> {
    profile_path(base, "routes-v3", ep.trim_end_matches('/'))
}
fn default_routes(ep: &str) -> V {
    let (_, base, model) = PRESETS[ROUTERAI];
    json!({"endpoint":ep,"router":{"protocol":ROUTER_BEARER,"base_url":base,"api_key":"","model_id":model},"live":{"protocol":"google-live","base_url":"wss://generativelanguage.googleapis.com/ws/google.ai.generativelanguage.v1beta.GenerativeService.BidiGenerateContent","api_key":"","model_id":"gemini-4-live"},"native":false,"level":"none"})
}
fn valid_service_url(url: &str, scheme: &str, host: &str) -> bool {
    url.is_empty()
        || (url.len() <= 2048 && url.starts_with(scheme) && crate::brain::origin_matches(url, host, scheme == "wss://"))
}
fn validate_routes(v: &V, ep: &str) -> R {
    if v["endpoint"].as_str().map(|s| s.trim_end_matches('/')) != Some(ep.trim_end_matches('/')) {
        return Err(err("route endpoint mismatch"));
    }
    let levels = ["none", "minimal", "low", "medium", "high"];
    let valid = v["native"].is_boolean() && levels.iter().any(|&l| v["level"] == l);
    require(valid, "unsupported route configuration")?;
    for (name, scheme) in [("router", "https://"), ("live", "wss://")] {
        let route = &v[name];
        let url = route["base_url"].as_str().ok_or("invalid route URL")?;
        let valid = route["api_key"].is_string() && route["model_id"].is_string();
        require(valid, "invalid route")?;
        let host = match (name, route["protocol"].as_str()) {
            ("router", Some("off")) => continue,
            ("router", Some(ROUTER_BEARER)) => "routerai.ru",
            ("router", Some("google-decisions")) | ("live", Some("google-live")) => "generativelanguage.googleapis.com",
            ("live", Some("openai-realtime")) => "api.openai.com",
            _ => return Err(err("unsupported route configuration")),
        };
        require(valid_service_url(url, scheme, host), "route service mismatch")?;
    }
    Ok(())
}
fn fill_router_key(base: &Path, ep: &str, routes: &mut V) {
    let router = &mut routes["router"];
    if ep.trim_end_matches('/') == GO
        && router["protocol"] == ROUTER_BEARER
        && router["base_url"]
            .as_str()
            .is_some_and(|url| !url.is_empty() && valid_service_url(url, "https://", "routerai.ru"))
        && router["api_key"] == ""
        && let Ok(Some(saved)) = provider_at(base, PRESETS[ROUTERAI].1)
        && saved.get("protocol").is_none_or(|p| p.as_str() == Some(ROUTER_BEARER))
        && let Some(key) = saved["key"].as_str()
        && !key.is_empty()
        && !key.chars().any(|c| c.is_whitespace() || c.is_control())
        && let Ok(fingerprint) = sha(key.as_bytes())
    {
        router["api_key"] = json!(key);
        router["_borrowed_key"] = json!(fingerprint);
    }
}
fn routes_at(base: &Path, ep: &str) -> R<V> {
    let mut routes = protected_read(&route_path_at(base, ep)?)?.unwrap_or_else(|| default_routes(ep));
    validate_routes(&routes, ep)?;
    routes["router"].as_object_mut().unwrap().remove("_borrowed_key");
    fill_router_key(base, ep, &mut routes);
    Ok(routes)
}
static CONFIG_LOCK: Mutex<()> = Mutex::new(());
fn defaults() -> V {
    json!({"endpoint":PRESETS[0].1,"key":"","model":PRESETS[0].2,"speech":"","codex":false,"opencode":false,"opencode_model":"","light":true,"lang":"auto","ui_lang":"auto","mode":"control","quiet":false})
}
fn with_defaults(mut v: V) -> R<V> {
    endpoint(&v)?;
    let obj = v.as_object_mut().ok_or_else(|| err("invalid active config"))?;
    for (k, val) in defaults().as_object().unwrap() {
        let current = obj.entry(k.clone()).or_insert_with(|| val.clone());
        if matches!(k.as_str(), "lang" | "ui_lang" | "mode") && current.as_str() == Some("") {
            *current = val.clone();
        }
    }
    Ok(v)
}
// Shared audio defaults and legacy mode fallback; no provider or route reads.
fn audio_at(base: &Path, mode: Option<&V>) -> R<V> {
    let mut audio = json!({"spoken":true,"mic":"","hints":true,"fast_live":false});
    if let Some(saved) = json_read(&base.join("audio-v1.json"), 65536)? {
        let V::Object(saved) = saved else {
            return Err(err("invalid audio config"));
        };
        audio.as_object_mut().unwrap().extend(saved);
    }
    let mode = match mode {
        None if audio["fast_live"] == true => json!("live"),
        None => json!("control"),
        Some(v) if v == "" => json!("control"),
        Some(v) => v.clone(),
    };
    Ok(json!({"audio":audio,"mode":mode}))
}
fn load_at(base: &Path) -> R<V> {
    let active = protected_read(&base.join("active-v2.dpapi"))?;
    let mode = active.as_ref().and_then(|v| v.get("mode")).cloned();
    let mut v = with_defaults(active.unwrap_or_else(defaults))?;
    v["routes"] = routes_at(base, endpoint(&v)?)?;
    let mut local = audio_at(base, mode.as_ref())?;
    v["audio"] = local["audio"].take();
    v["mode"] = local["mode"].take();
    v["updates"] = json!(!base.join("updates.off").exists());
    for (key, file, choices) in MARKERS {
        let bytes = read_limited(&base.join(file), 32)?;
        let s = std::str::from_utf8(bytes.as_deref().unwrap_or(choices[0].as_bytes()))?;
        require(choices.contains(&s), "invalid preference")?;
        v[key] = json!(s);
    }
    Ok(v)
}
const MARKERS: [(&str, &str, [&str; 2]); 2] = [
    ("live_provider", "live-provider", ["google", "openai"]),
    ("hotkey", "dictation-hotkey", ["Ctrl+Win", "Ctrl+Alt+D"]),
];
pub fn local_audio() -> R<V> {
    let _g = CONFIG_LOCK.lock().map_err(|_| err("config lock poisoned"))?;
    let base = root();
    // The active record is optional here: only its mode is relevant.
    let active = protected_read(&base.join("active-v2.dpapi")).ok().flatten();
    let mode = active
        .as_ref()
        .and_then(|v| v.get("mode"))
        .filter(|v| matches!(v.as_str(), Some("control" | "live" | "dictation" | "")));
    audio_at(&base, mode)
}
pub fn load_read_only() -> R<V> {
    let _g = CONFIG_LOCK.lock().map_err(|_| err("config lock poisoned"))?;
    load_at(&root())
}
pub fn load() -> R<V> {
    let _g = CONFIG_LOCK.lock().map_err(|_| err("config lock poisoned"))?;
    let v = load_at(&root())?;
    crate::memory::migrate_audio()?;
    Ok(v)
}
pub fn save(v: &V) -> R {
    let _g = CONFIG_LOCK.lock().map_err(|_| err("config lock poisoned"))?;
    save_at(&root(), v)
}
fn save_at(base: &Path, v: &V) -> R {
    let ep = endpoint(v)?;
    validate_routes(&v["routes"], ep)?;
    let audio = &v["audio"];
    let toggles = ["spoken", "hints", "fast_live"];
    let valid = toggles.iter().all(|&k| audio[k].is_boolean()) && audio["mic"].is_string();
    require(valid, "invalid audio config")?;
    for (key, _, choices) in MARKERS {
        require(choices.iter().any(|&s| v[key] == s), "invalid preference")?;
    }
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
    let routes = routes_for_save(&v["routes"])?;
    protected_write(&profile_path(base, "providers-v2", ep)?, &active)?;
    protected_write(&route_path_at(base, ep)?, &routes)?;
    atomic(&base.join("audio-v1.json"), &serde_json::to_vec(&clean_audio)?)?;
    for (key, file, _) in MARKERS {
        atomic(&base.join(file), v[key].as_str().unwrap().as_bytes())?;
    }
    let marker = base.join("updates.off");
    if updates {
        match fs::remove_file(marker) {
            Ok(()) => (),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
    } else {
        atomic(&marker, b"")?;
    }
    protected_write(&base.join("active-v2.dpapi"), &active)
}
// Compare with the borrowed value at load time, even if the source has since rotated.
fn routes_for_save(value: &V) -> R<V> {
    let mut routes = value.clone();
    let router = routes["router"].as_object_mut().ok_or_else(|| err("invalid router"))?;
    if let Some(mark) = router.remove("_borrowed_key")
        && let Some(key) = router.get("api_key").and_then(V::as_str)
        && mark == sha(key.as_bytes())?
    {
        router.insert("api_key".into(), json!(""));
    }
    Ok(routes)
}
pub fn select(v: &mut V, index: usize) -> R {
    let _g = CONFIG_LOCK.lock().map_err(|_| err("config lock poisoned"))?;
    select_at(&root(), v, index)
}
fn select_at(base: &Path, v: &mut V, index: usize) -> R {
    let &(_, ep, model) = PRESETS.get(index).ok_or_else(|| err("invalid provider index"))?;
    if v["endpoint"].as_str() == Some(ep) {
        if let Some(routes) = v.get_mut("routes") {
            validate_routes(routes, ep)?;
            fill_router_key(base, ep, routes);
        }
        return Ok(());
    }
    let profile = provider_at(base, ep)?.unwrap_or_else(|| json!({"endpoint":ep,"model":model}));
    let mut next = with_defaults(profile)?;
    let workspace = "speech lang ui_lang mode quiet audio live_provider updates hotkey light activation";
    for k in workspace.split_whitespace() {
        if let Some(x) = v.get(k) {
            next[k] = x.clone();
        }
    }
    next["routes"] = routes_at(base, ep)?;
    *v = next;
    Ok(())
}

fn b64(s: &V, key: &str) -> R<Vec<u8>> {
    let s = s[key].as_str().ok_or_else(|| err("invalid signed envelope"))?;
    Ok(BASE64.decode(s.as_bytes())?)
}
pub fn version(s: &str) -> Option<[u32; 3]> {
    let mut parts = s.split('.').map(str::parse);
    let v = [parts.next()?.ok()?, parts.next()?.ok()?, parts.next()?.ok()?];
    parts.next().is_none().then_some(v)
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
    if let Some(m) = v.get("min_app_version")
        && version(m.as_str().unwrap_or("")).ok_or_else(|| err("invalid minimum version"))?
            > version(crate::VERSION).ok_or_else(|| err("invalid app version"))?
    {
        return Err(err("registry requires newer application"));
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
#[cfg(any(test, not(feature = "microsoft-store")))]
pub fn verify_update(feed: &[u8], exe: &[u8]) -> R<String> {
    require(exe.len() <= 48 * 1024 * 1024, "update too large")?;
    let (ver, hash) = verify_update_metadata(feed)?;
    require(sha(exe)?.eq_ignore_ascii_case(&hash), "update hash mismatch")?;
    Ok(ver)
}

#[cfg(any(test, not(feature = "microsoft-store")))]
fn verify_update_metadata(feed: &[u8]) -> R<(String, String)> {
    require(feed.len() <= 8192, "update too large")?;
    let v: V = serde_json::from_slice(feed).map_err(|_| err("invalid update feed"))?;
    let product = "WinDive-Rust-Windows-x64";
    require(v["product"] == product, "invalid update product")?;
    let ver = v["version"].as_str().ok_or("missing version")?;
    require(version(ver).is_some(), "invalid update version")?;
    let hash = v["sha256"].as_str().ok_or("missing update hash")?;
    let hex = hash.len() == 64 && hash.bytes().all(|b| b.is_ascii_hexdigit());
    require(hex, "invalid update hash")?;
    win::rsa(format!("{product}\n{ver}\n{hash}").as_bytes(), &b64(&v, "signature")?)?;
    Ok((ver.to_owned(), hash.to_owned()))
}

#[cfg(test)]
mod tests {
    use super::*;
    fn temp() -> std::path::PathBuf {
        let seq = SEQ.fetch_add(1, Ordering::Relaxed);
        std::env::temp_dir().join(format!("windive-config-{}-{seq}", std::process::id()))
    }
    #[test]
    fn languages_and_presets() {
        assert_eq!(tr(false, "да", "yes"), "да");
        assert_eq!(tr(true, "да", "yes"), "yes");
        assert_eq!(PRESETS.len(), 7);
    }
    #[test]
    fn empty_ui_fields_use_defaults_without_replacing_credentials() -> R {
        let ep = PRESETS[1].1;
        let c = with_defaults(json!({"endpoint":ep,"key":"","lang":"","ui_lang":"","mode":""}))?;
        assert_eq!(c["lang"], "auto");
        assert_eq!(c["ui_lang"], "auto");
        assert_eq!(c["mode"], "control");
        assert_eq!(c["endpoint"], ep);
        assert_eq!(c["key"], "");
        assert!(with_defaults(json!({"endpoint":"","ui_lang":""})).is_err());
        Ok(())
    }
    #[test]
    fn go_borrows_only_the_decision_key() -> R {
        let dir = temp();
        let ep = PRESETS[ROUTERAI].1;
        let provider = profile_path(&dir, "providers-v2", ep)?;
        let mut profile = load_at(&dir)?;
        select_at(&dir, &mut profile, ROUTERAI)?;
        profile["key"] = json!("decision");
        save_at(&dir, &profile)?;
        let saved = provider_at(&dir, ep)?.unwrap();
        assert!(saved.get("protocol").is_none());
        let active = dir.join("active-v2.dpapi");
        protected_write(&active, &json!({"key":"go"}))?;
        assert!(load_at(&dir).is_err());
        protected_write(&active, &json!({"endpoint":GO,"key":"go"}))?;
        assert_eq!(load_at(&dir)?["routes"]["router"]["api_key"], "decision");
        for protocol in [json!("google-decisions"), V::Null] {
            let mut conflict = saved.clone();
            conflict["protocol"] = protocol;
            protected_write(&provider, &conflict)?;
            assert_eq!(load_at(&dir)?["routes"]["router"]["api_key"], "");
        }
        let mut mismatch = saved;
        mismatch["endpoint"] = json!(GO);
        protected_write(&provider, &mismatch)?;
        assert!(provider_at(&dir, ep).is_err());
        assert_eq!(load_at(&dir)?["routes"]["router"]["api_key"], "");
        protected_write(
            &provider,
            &json!({"endpoint":ep,"protocol":ROUTER_BEARER,"key":"decision"}),
        )?;
        let mut c = load_at(&dir)?;
        assert_eq!(c["key"], "go");
        assert_eq!(c["routes"]["router"]["api_key"], "decision");
        let clean = routes_for_save(&c["routes"])?;
        assert_eq!(clean["router"]["api_key"], "");
        assert!(clean["router"].get("_borrowed_key").is_none());
        let mut explicit = default_routes(GO);
        explicit["router"]["api_key"] = json!("decision");
        assert_eq!(routes_for_save(&explicit)?, explicit);
        c["routes"]["router"]["api_key"] = json!("override");
        assert_eq!(routes_for_save(&c["routes"])?["router"]["api_key"], "override");
        select_at(&dir, &mut c, 0)?;
        assert_eq!(c["routes"]["router"]["api_key"], "override");
        select_at(&dir, &mut c, 1)?;
        assert_eq!(c["routes"]["router"]["api_key"], "");
        fs::remove_dir_all(dir)?;
        Ok(())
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
    #[test]
    fn legacy_fast_live_only_applies_without_an_explicit_mode() {
        let dir = temp();
        fs::create_dir(&dir).unwrap();
        let active = dir.join("active-v2.dpapi");
        let audio = dir.join("audio-v1.json");
        fs::write(&audio, br#"{"fast_live":true,"mic":"test-device"}"#).unwrap();
        assert_eq!(load_at(&dir).unwrap()["mode"], "live");
        fs::write(&active, b"broken").unwrap();
        assert!(load_at(&dir).is_err());
        let local = audio_at(&dir, None).unwrap();
        assert_eq!(local["audio"]["mic"], "test-device");
        assert_eq!(local["mode"], "live");
        protected_write(&active, &json!({"endpoint":GO,"key":"test"})).unwrap();
        assert_eq!(load_at(&dir).unwrap()["mode"], "live");
        for mode in ["control", "live", "dictation"] {
            protected_write(&active, &json!({"endpoint":GO,"mode":mode})).unwrap();
            assert_eq!(load_at(&dir).unwrap()["mode"], mode);
        }
        protected_write(&active, &json!({"endpoint":GO,"mode":null})).unwrap();
        assert!(load_at(&dir).unwrap()["mode"].is_null());
        protected_write(&active, &json!({"endpoint":GO})).unwrap();
        fs::write(&audio, br#"{"fast_live":false}"#).unwrap();
        assert_eq!(load_at(&dir).unwrap()["mode"], "control");
        fs::write(&audio, b"{}").unwrap();
        assert_eq!(load_at(&dir).unwrap()["mode"], "control");
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn protected_storage_never_writes_plaintext() {
        let dir = temp();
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
        let at_limit = json!({"data":"x".repeat(65536 - 11)});
        assert_eq!(serde_json::to_vec(&at_limit).unwrap().len(), 65536);
        protected_write(&path, &at_limit).unwrap();
        assert_eq!(protected_read(&path).unwrap(), Some(at_limit));
        assert!(protected_write(&path, &json!({"data":"x".repeat(65536 - 10)})).is_err());
        fs::write(&path, vec![0; 131073]).unwrap();
        assert!(protected_read(&path).is_err());
        fs::remove_dir_all(dir).unwrap();
    }
    #[test]
    fn signed_update_fixture_and_tampering() {
        let feed = include_str!("../../packaging/test-feed.json").as_bytes();
        assert_eq!(verify_update_metadata(feed).unwrap().0, "3.2.1");
        assert_eq!(
            verify_update(feed, b"wrong binary").unwrap_err().to_string(),
            "update hash mismatch"
        );
        let original: V = serde_json::from_slice(feed).unwrap();
        let mut changed = original.clone();
        changed["version"] = json!("9.9.9");
        assert_eq!(
            verify_update_metadata(&serde_json::to_vec(&changed).unwrap())
                .unwrap_err()
                .to_string(),
            "invalid signature"
        );
        let mut signature = b64(&original, "signature").unwrap();
        signature[0] ^= 1;
        changed = original;
        changed["signature"] = json!(BASE64.encode(&signature));
        assert_eq!(
            verify_update_metadata(&serde_json::to_vec(&changed).unwrap())
                .unwrap_err()
                .to_string(),
            "invalid signature"
        );
    }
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
