use data_encoding::HEXLOWER;
use serde_json::{Value, json};
use std::{
    env, fs,
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::Cryptography::*,
    },
    core::PCWSTR,
};

#[derive(Clone)]
pub struct Settings {
    pub endpoint: String,
    pub model: String,
    pub key: String,
    pub speech: String,
    pub codex: bool,
    pub light: bool,
}
pub const ROUTER: &str = "https://routerai.ru/api/v1";
pub const DEFAULT_MODEL: &str = "deepseek/deepseek-v4.1-flash-1214";
pub fn digest(data: &[u8]) -> Result<[u8; 32], String> {
    let mut bytes = [0; 32];
    let mut n = 32;
    unsafe {
        CryptHashCertificate2(
            BCRYPT_SHA256_ALGORITHM,
            0,
            None,
            Some(data),
            Some(bytes.as_mut_ptr()),
            &mut n,
        )
    }
    .map_err(|_| "SHA-256")?;
    Ok(bytes)
}
pub fn sha256(data: &[u8]) -> Result<String, String> {
    Ok(HEXLOWER.encode(&digest(data)?))
}
fn dpapi(data: &[u8], protect: bool) -> Result<Vec<u8>, String> {
    if data.is_empty() || data.len() > 65536 {
        return Err("Повреждён профиль WinDive".into());
    }
    let src = CRYPT_INTEGER_BLOB {
        cbData: data.len() as u32,
        pbData: data.as_ptr().cast_mut(),
    };
    let mut dst = CRYPT_INTEGER_BLOB::default();
    // DPAPI binds the entire profile, including its destination, to this Windows user.
    unsafe {
        let result = if protect {
            CryptProtectData(
                &src,
                PCWSTR::null(),
                None,
                None,
                None,
                CRYPTPROTECT_UI_FORBIDDEN,
                &mut dst,
            )
        } else {
            CryptUnprotectData(&src, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut dst)
        };
        result.map_err(|_| "Не удалось открыть профиль текущего пользователя Windows")?;
        if dst.pbData.is_null() {
            return Err("Пустой профиль".into());
        }
        let bytes = std::slice::from_raw_parts_mut(dst.pbData, dst.cbData as usize);
        let out = bytes.to_vec();
        bytes.fill(0);
        let _ = LocalFree(Some(HLOCAL(dst.pbData.cast())));
        Ok(out)
    }
}
fn local() -> Result<PathBuf, String> {
    env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or_else(|| "Нет папки локального профиля Windows".into())
}
fn speech() -> PathBuf {
    let near = env::current_exe().unwrap_or_default().with_file_name("speech");
    if let Ok(appdata) = local() {
        for folder in [
            near.with_file_name("gigaam-v4"),
            appdata.join(r"WinDive\Models\gigaam-v4"),
            appdata.join(r"Freefall\Models\gigaam-v4"),
        ] {
            if folder.join("network/streaming.json").is_file() && folder.join("manifest.json").is_file() {
                return folder;
            }
        }
    }
    let candidates = [
        near.clone(),
        local().unwrap_or_default().join(r"WinDive\speech"),
        PathBuf::from(env::var_os("ProgramFiles").unwrap_or_default()).join(r"WinDive\speech"),
    ];
    candidates
        .into_iter()
        .find(|p| p.join("libvosk.dll").is_file())
        .unwrap_or(near)
}
fn decode(data: &[u8]) -> Result<Settings, String> {
    let obj: Value = serde_json::from_slice(&dpapi(data, false)?).map_err(|_| "Неверный профиль")?;
    let field = |k: &str| obj[k].as_str().unwrap_or("").to_owned();
    Ok(Settings {
        endpoint: field("endpoint"),
        key: field("key"),
        model: field("model"),
        speech: field("speech"),
        codex: obj["codex"].as_bool().unwrap_or(false),
        light: obj["light"].as_bool().unwrap_or(false),
    })
}
fn encode(s: &Settings) -> Result<Vec<u8>, String> {
    dpapi(
        json!({"endpoint":s.endpoint,"key":s.key,"model":s.model,"speech":s.speech,"codex":s.codex,"light":s.light})
            .to_string()
            .as_bytes(),
        true,
    )
}
const OPENAI: &str = "https://api.openai.com/v1";
const OPENROUTER: &str = "https://openrouter.ai/api/v1";
const PRESETS: &[(&str, &str, &str)] = &[
    ("RouterAI", ROUTER, DEFAULT_MODEL),
    ("OpenAI", OPENAI, "gpt-6.3-astra"),
    ("OpenRouter", OPENROUTER, "openai/gpt-6.3-astra"),
    (
        "Google Gemini",
        "https://generativelanguage.googleapis.com/v1beta/openai",
        "gemini-3.8-flash",
    ),
    ("DeepSeek", "https://api.deepseek.com/v1", ""),
    ("LM Studio", "http://127.0.0.1:1234/v1", ""),
];

fn empty(endpoint: &str) -> Settings {
    Settings {
        endpoint: endpoint.into(),
        key: String::new(),
        model: PRESETS.iter().find(|p| p.1 == endpoint).map_or("", |p| p.2).into(),
        speech: speech().display().to_string(),
        codex: false,
        light: false,
    }
}
fn read(path: &Path) -> Option<Settings> {
    decode(&fs::read(path).ok()?).ok()
}
fn api_path(root: &Path, endpoint: &str) -> Result<PathBuf, String> {
    Ok(root
        .join(r"WinDive\providers-v2")
        .join(format!("{}.dpapi", sha256(endpoint.as_bytes())?)))
}
fn active(root: &Path) -> Option<Settings> {
    let path = root.join(r"WinDive\active-v2.dpapi");
    if path.exists() {
        read(&path)
    } else {
        read(&root.join(r"WinDive\profile-v1.dpapi"))
    }
}
fn read_api(root: &Path, endpoint: &str) -> Settings {
    let mut out = empty(endpoint);
    if super::brain::validate_endpoint(endpoint).is_err() {
        return out;
    }
    let Ok(path) = api_path(root, endpoint) else { return out };
    if path.exists() {
        // A damaged or swapped file must not reactivate a legacy credential.
        if let Some(saved) = read(&path).filter(|s| s.endpoint == endpoint && !s.codex) {
            out.key = saved.key;
            out.model = saved.model;
        }
        return out;
    }
    if let Some(old) = read(&root.join(r"WinDive\profile-v1.dpapi")).filter(|s| s.endpoint == endpoint) {
        out.key = old.key;
        out.model = old.model;
        return out;
    }
    let legacy = root.join(r"Freefall\Desktop");
    let named = match endpoint {
        OPENAI => Some("openai.dpapi"),
        OPENROUTER => Some("openrouter.dpapi"),
        _ => None,
    };
    let hashed = sha256(endpoint.as_bytes())
        .ok()
        .map(|id| format!("custom-{}.dpapi", id.to_ascii_uppercase()));
    for name in named.into_iter().chain(hashed.as_deref()) {
        if let Ok(raw) = fs::read(legacy.join(name))
            && let Ok(plain) = dpapi(&raw, false)
            && let Ok(k) = String::from_utf8(plain)
            && !k.is_empty()
        {
            out.key = k;
            if let Ok(m) = fs::read_to_string(legacy.join(name).with_extension("model")) {
                let mut candidate = out.clone();
                candidate.model = m.trim().to_owned();
                if validate(&candidate).is_ok() {
                    out.model = candidate.model
                }
            }
            break;
        }
    }
    out
}
fn load_at(root: &Path) -> Settings {
    let Some(state) = active(root) else {
        if root.join(r"WinDive\active-v2.dpapi").exists() || root.join(r"WinDive\profile-v1.dpapi").exists() {
            // Never reconnect to a different provider if preferences are unreadable.
            return empty(ROUTER);
        }
        return read_api(root, ROUTER);
    };
    let mut s = read_api(root, &state.endpoint);
    s.speech = state.speech;
    s.codex = state.codex;
    s.light = state.light;
    s
}
pub fn load() -> Settings {
    local().map_or_else(|_| empty(ROUTER), |root| load_at(&root))
}
pub fn for_endpoint(endpoint: &str) -> Settings {
    let Ok(root) = local() else { return empty(endpoint) };
    let mut s = read_api(&root, endpoint);
    if let Some(a) = active(&root) {
        s.speech = a.speech;
        s.light = a.light;
    }
    s
}
fn list_at(root: Option<&Path>) -> Vec<(String, String)> {
    let mut urls: Vec<String> = PRESETS.iter().map(|p| p.1.to_owned()).collect();
    let mut custom = std::collections::BTreeSet::new();
    if let Some(dir) = root {
        if let Some(s) = read(&dir.join(r"WinDive\profile-v1.dpapi")) {
            custom.insert(s.endpoint);
        }
        if let Ok(url) = fs::read_to_string(dir.join(r"Freefall\Desktop\compatible-endpoint.txt")) {
            custom.insert(url.trim().to_owned());
        }
        if let Ok(files) = fs::read_dir(dir.join(r"WinDive\providers-v2")) {
            for entry in files.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|x| x == "dpapi")
                    && let Some(s) = read(&path)
                    && api_path(dir, &s.endpoint).ok().as_ref() == Some(&path)
                {
                    custom.insert(s.endpoint);
                }
            }
        }
    }
    for url in custom {
        if super::brain::validate_endpoint(&url).is_ok() && !urls.contains(&url) {
            urls.push(url)
        }
    }
    urls.into_iter()
        .map(|url| {
            let mut label = PRESETS
                .iter()
                .find(|p| p.1 == url)
                .map_or(url.as_str(), |p| p.0)
                .to_owned();
            if root.is_some_and(|r| !read_api(r, &url).key.is_empty()) {
                label.push_str(" · ключ сохранён")
            }
            (label, url)
        })
        .collect()
}
pub fn providers() -> Vec<(String, String)> {
    list_at(local().ok().as_deref())
}
pub fn validate(s: &Settings) -> Result<(), String> {
    if s.codex {
        return Ok(());
    }
    super::brain::validate_endpoint(&s.endpoint)?;
    if s.key.chars().any(|c| !c.is_ascii_graphic()) || s.key.len() > 8192 {
        return Err("Проверьте формат ключа".into());
    }
    if s.model.len() > 128
        || s.model.is_empty()
        || !s
            .model
            .bytes()
            .all(|c| c.is_ascii_alphanumeric() || b"._-/:".contains(&c))
        || s.model.contains("..")
    {
        return Err("Укажите имя модели с поддержкой изображений".into());
    }
    if matches!(
        s.model.to_lowercase().as_str(),
        "qwen/qwen3-vl-8b-instruct"
            | "google/gemini-3.1-flash-lite"
            | "google/gemini-2.5-flash-lite"
            | "gigachat-2-pro"
    ) {
        return Err("Устаревшая модель. Выберите модель за последние четыре месяца".into());
    }
    if let Some((y, m, d)) = match s.model.as_str() {
        DEFAULT_MODEL => Some((2027, 4, 14)),
        "qwen/qwen4-35b-a3b" => Some((2027, 4, 4)),
        "gpt-6.2-sol" | "openai/gpt-6.2-sol" => Some((2027, 3, 17)),
        "gpt-6.3-astra" | "openai/gpt-6.3-astra" => Some((2027, 4, 11)),
        _ => None,
    } {
        let now = unsafe { windows::Win32::System::SystemInformation::GetSystemTime() };
        if (now.wYear, now.wMonth, now.wDay) > (y, m, d) {
            return Err("Модель старше четырёх месяцев. Выберите свежую модель".into());
        }
    }
    Ok(())
}
pub fn save(s: &Settings) -> Result<(), String> {
    save_at(&local()?, s)
}
fn save_at(root: &Path, s: &Settings) -> Result<(), String> {
    validate(s)?;
    // The encrypted selector carries only global preferences. Switching to
    // ChatGPT must never persist the contents of inactive API edit controls.
    let endpoint = if s.codex {
        active(root).map_or_else(|| ROUTER.to_owned(), |s| s.endpoint)
    } else {
        let mut api = s.clone();
        api.speech.clear();
        write_profile(&api_path(root, &s.endpoint)?, &api)?;
        s.endpoint.clone()
    };
    let state = Settings {
        endpoint,
        key: String::new(),
        model: String::new(),
        speech: s.speech.clone(),
        codex: s.codex,
        light: s.light,
    };
    write_profile(&root.join(r"WinDive\active-v2.dpapi"), &state)
}
// A speech-only change must not validate or replace any provider's key.
pub fn save_speech(pack: &Path) -> Result<(), String> {
    save_speech_at(&local()?, pack)
}
fn save_speech_at(root: &Path, pack: &Path) -> Result<(), String> {
    let dest = root.join(r"WinDive\active-v2.dpapi");
    let mut state = match active(root) {
        Some(existing) => existing,
        None if dest.exists() || root.join(r"WinDive\profile-v1.dpapi").exists() => {
            return Err("Не удалось открыть сохранённые настройки. Профиль оставлен без изменений.".into());
        }
        None => empty(ROUTER),
    };
    state.key.clear();
    state.model.clear();
    state.speech = pack.to_str().ok_or("Недопустимое имя папки речи.")?.into();
    write_profile(&dest, &state)
}

pub fn save_theme(light: bool) {
    let Ok(root) = local() else { return };
    let mut state = active(&root).unwrap_or_else(|| empty(ROUTER));
    state.light = light;
    state.key.clear();
    state.model.clear();
    let _ = write_profile(&root.join(r"WinDive\active-v2.dpapi"), &state);
}
fn write_profile(path: &Path, s: &Settings) -> Result<(), String> {
    let bytes = encode(s)?;
    use std::sync::atomic::{AtomicU64, Ordering};
    static SERIAL: AtomicU64 = AtomicU64::new(0);
    let id = SERIAL.fetch_add(1, Ordering::Relaxed);
    let tmp = path.with_extension(format!("{}-{id}.tmp", std::process::id()));
    fs::create_dir_all(path.parent().unwrap()).map_err(|_| "Не удалось создать каталог настроек")?;
    let mut f = fs::File::create_new(&tmp).map_err(|_| "Не удалось создать файл настроек")?;
    let write = || -> std::io::Result<()> {
        use std::io::Write;
        f.write_all(&bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    };
    write().map_err(|_| {
        let _ = fs::remove_file(&tmp);
        "Не удалось сохранить настройки Windows".into()
    })
}
#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn secure_roundtrip() {
        let mut s = Settings {
            endpoint: ROUTER.into(),
            key: "fake-sensitive-value".into(),
            model: DEFAULT_MODEL.into(),
            speech: "Модели".into(),
            codex: false,
            light: false,
        };
        let mut b = encode(&s).unwrap();
        assert!(!b.windows(s.key.len()).any(|w| w == s.key.as_bytes()));
        let r = decode(&b).unwrap();
        assert_eq!(s.endpoint, r.endpoint);
        assert_eq!(s.key, r.key);
        assert_eq!(s.speech, r.speech);
        let n = b.len();
        b[n - 2] ^= 1;
        assert!(decode(&b).is_err());
        s.model = "google/gemini-3.1-flash-lite".into();
        assert!(validate(&s).is_err());
    }
    #[test]
    fn separate_connections_survive_codex_and_v1_upgrade() {
        let root = env::temp_dir().join(format!(
            "windive-profiles-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        fs::create_dir(&root).unwrap();
        struct Clean(PathBuf);
        impl Drop for Clean {
            fn drop(&mut self) {
                let _ = fs::remove_dir_all(&self.0);
            }
        }
        let _cleanup = Clean(root.clone());
        let old = root.join(r"WinDive\profile-v1.dpapi");
        fs::create_dir_all(old.parent().unwrap()).unwrap();
        let v1 = json!({"endpoint":ROUTER,"key":"test-1","model":"demo","speech":"sample"});
        fs::write(&old, dpapi(v1.to_string().as_bytes(), true).unwrap()).unwrap();
        let mut s = load_at(&root);
        assert!(!s.codex && s.key == "test-1");
        let legacy = root.join(r"Freefall\Desktop");
        fs::create_dir_all(&legacy).unwrap();
        fs::write(legacy.join("openai.dpapi"), dpapi(b"synthetic", true).unwrap()).unwrap();
        assert_eq!(read_api(&root, OPENAI).key, "synthetic");
        assert!(read_api(&root, "https://api.openai.com/v1/other").key.is_empty());
        let url = "https://provider.example/v1";
        let f = format!("custom-{}.dpapi", sha256(url.as_bytes()).unwrap().to_ascii_uppercase());
        fs::write(legacy.join(f), dpapi(b"test-2", true).unwrap()).unwrap();
        assert_eq!(read_api(&root, url).key, "test-2");
        s.endpoint = url.into();
        s.model = "vision".into();
        s.key = "test-3".into();
        save_at(&root, &s).unwrap();
        s.codex = true;
        s.endpoint = "invalid text".into();
        s.model.clear();
        s.key.clear();
        save_at(&root, &s).unwrap();
        let c = load_at(&root);
        assert!(c.codex && c.key == "test-3" && c.endpoint == url && c.model == "vision");
        let provider = api_path(&root, url).unwrap();
        let bytes = fs::read(&provider).unwrap();
        save_speech_at(&root, Path::new(r"C:\Модели\speech")).unwrap();
        let voice = load_at(&root);
        assert!(voice.codex && voice.endpoint == url && voice.key == "test-3" && voice.model == "vision");
        assert_eq!(voice.speech, r"C:\Модели\speech");
        assert_eq!(fs::read(provider).unwrap(), bytes);
        assert_eq!(read_api(&root, ROUTER).key, "test-1");
        assert!(
            list_at(Some(&root))
                .iter()
                .any(|(n, u)| u == url && n.contains("ключ сохранён"))
        );
        let mut api = read_api(&root, url);
        api.key.clear();
        save_at(&root, &api).unwrap();
        assert!(load_at(&root).key.is_empty());
        fs::copy(api_path(&root, url).unwrap(), api_path(&root, OPENAI).unwrap()).unwrap();
        assert!(read_api(&root, OPENAI).key.is_empty());
    }
    #[test]
    fn digest_reference() {
        assert_eq!(
            sha256(b"abc").unwrap(),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        )
    }
}
