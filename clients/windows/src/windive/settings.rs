#[cfg(test)]
mod compatibility;
pub(crate) mod registry;
pub mod routes;

use super::{
    brain::validate_endpoint,
    i18n::{Lang, bi},
};
use data_encoding::HEXLOWER;
use serde_json::{Value, json};
use std::{
    collections::BTreeSet,
    env, fs,
    io::{ErrorKind, Write},
    path::{Path, PathBuf},
    sync::{
        Mutex, MutexGuard, OnceLock,
        atomic::{AtomicBool, Ordering},
    },
};
use windows::{
    Win32::{
        Foundation::{HLOCAL, LocalFree},
        Security::Cryptography::*,
    },
    core::PCWSTR,
};

const ACTIVE: &str = r"WinDive\active-v2.dpapi";
const LEGACY: &str = r"WinDive\profile-v1.dpapi";
const PROVIDERS: &str = r"WinDive\providers-v2";
const AUDIO: &str = r"WinDive\audio-v1.json";
const MODELS: &str = r"WinDive\Models";
const UI_ROUTE: &str = r"WinDive/ui-route";

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Provider {
    Api,
    Codex,
    OpenCode,
}

#[derive(Clone)]
pub struct Settings {
    pub endpoint: String,
    pub model: String,
    pub key: String,
    pub speech: String,
    pub provider: Provider,
    pub opencode_model: String,
    pub light: bool,
    pub lang: Option<Lang>,
    pub ui_lang: Option<Lang>,
}

impl Settings {
    fn with_api(self, api: Self, provider: Provider) -> Self {
        Self { endpoint: api.endpoint, key: api.key, model: api.model, provider, ..self }
    }
}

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
pub(crate) fn dpapi(data: &[u8], protect: bool) -> Result<Vec<u8>, String> {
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

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TtsVoice {
    #[default]
    Female,
    Male,
}
impl TtsVoice {
    fn from_id(id: Option<&str>) -> Self {
        if id == Some(Self::Male.id()) { Self::Male } else { Self::Female }
    }
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Female => "voice_1",
            Self::Male => "voice_2",
        }
    }
    pub(crate) fn speaker(self) -> i32 {
        i32::from(self == Self::Male)
    }
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Female => Self::Male,
            Self::Male => Self::Female,
        }
    }
}

#[derive(Default)]
pub(crate) struct AudioPrefs {
    pub spoken: bool,
    pub hints: bool,
    pub fast_live: bool,
    pub mic: String,
    pub tts_voice: TtsVoice,
    memory_generation: u64,
}
impl AudioPrefs {
    fn from_json(parsed: &Value, fast_default: impl FnOnce() -> bool) -> Self {
        Self {
            memory_generation: crate::memory::generation(),
            tts_voice: TtsVoice::from_id(parsed["tts_voice"].as_str()),
            hints: parsed["hints"].as_bool().unwrap_or_default(),
            fast_live: fast_live_choice(parsed, fast_default),
            spoken: parsed["spoken"].as_bool().unwrap_or_default(),
            mic: parsed["mic"].as_str().unwrap_or_default().to_owned(),
        }
    }
}

static AUDIO_IO: Mutex<()> = Mutex::new(());
fn lock_audio() -> MutexGuard<'static, ()> {
    AUDIO_IO.lock().unwrap_or_else(|e| e.into_inner())
}
pub(crate) fn audio() -> AudioPrefs {
    audio_for(None)
}
pub(crate) fn audio_for(endpoint: Option<&str>) -> AudioPrefs {
    let _guard = lock_audio();
    let root = local().ok();
    let parsed = root.as_ref()
        .and_then(|root| fs::read(root.join(AUDIO)).ok())
        .and_then(|bytes| serde_json::from_slice::<Value>(&bytes).ok())
        .unwrap_or_default();
    let mut prefs = AudioPrefs::from_json(&parsed, || root.as_deref().is_some_and(|root| {
        let loaded;
        let endpoint = match endpoint {
            Some(endpoint) => endpoint,
            None => {
                loaded = load().endpoint;
                &loaded
            }
        };
        !explicit_live_route_at(root, endpoint)
    }));
    let legacy = parsed.get("tts_voice").map(|_| prefs.tts_voice);
    let (voice, saved) = crate::memory::voice(legacy);
    prefs.tts_voice = voice;
    if saved && legacy.is_some() && let Some(root) = root {
        let _ = retire_audio_voice_at(&root.join(AUDIO));
    }
    prefs
}

// Older profiles may have an explicit Live WS route without an audio choice.
// Treat unreadable markers conservatively rather than switching providers.
fn explicit_live_route_at(root: &Path, endpoint: &str) -> bool {
    root.join(r"WinDive\live-provider").try_exists().unwrap_or(true)
        || routes::path(root, endpoint.trim_end_matches('/'))
            .map_or(true, |path| path.try_exists().unwrap_or(true))
}

// Retire only the legacy voice, preserving unrelated audio preferences.
pub(crate) fn retire_audio_voice() -> Result<(), String> {
    let _guard = lock_audio();
    retire_audio_voice_at(&local()?.join(AUDIO))
}
fn retire_audio_voice_at(path: &Path) -> Result<(), String> {
    const ERROR: &str = "Не удалось обновить настройки голоса.";
    let bytes = match fs::read(path) {
        Ok(bytes) => bytes,
        Err(e) if e.kind() == ErrorKind::NotFound => return Ok(()),
        Err(_) => return Err(ERROR.into()),
    };
    let mut parsed: Value = serde_json::from_slice(&bytes).map_err(|_| ERROR)?;
    if parsed.as_object_mut().ok_or(ERROR)?.remove("tts_voice").is_some() {
        write_bytes(path, parsed.to_string().into_bytes())?;
    }
    Ok(())
}
fn fast_live_choice(parsed: &Value, default: impl FnOnce() -> bool) -> bool {
    match parsed.get("fast_live") {
        None | Some(Value::Null) => default(),
        Some(value) => value.as_bool().unwrap_or_default(),
    }
}

// Publish changes only after the preferences have been persisted.
static QUIET: OnceLock<AtomicBool> = OnceLock::new();
pub(crate) fn quiet() -> bool {
    QUIET.get_or_init(|| AtomicBool::new(!audio().hints)).load(Ordering::Relaxed)
}
pub(crate) fn save_audio(p: &AudioPrefs) -> Result<(), String> {
    let guard = lock_audio();
    // Do not restore a stale AudioPrefs voice after a concurrent memory reset.
    crate::memory::set_voice_if_current(p.tts_voice, p.memory_generation)?;
    let bytes = audio_disk_json(p).to_string().into_bytes();
    let path = local()?.join(AUDIO);
    if !fs::read(&path).is_ok_and(|old| old == bytes) {
        write_bytes(&path, bytes)?;
    }
    drop(guard);
    QUIET.get_or_init(Default::default).store(!p.hints, Ordering::Relaxed);
    Ok(())
}
fn audio_disk_json(p: &AudioPrefs) -> Value {
    json!({"spoken": p.spoken, "mic": p.mic, "hints": p.hints, "fast_live": p.fast_live})
}

fn speech() -> PathBuf {
    // Never fall back to a legacy speech engine installed by an old MSI.
    let Ok(root) = local() else { return Path::new(MODELS).join("gigaam-v4") };
    let models = root.join(MODELS);
    let near = env::current_exe().unwrap_or_default().with_file_name("gigaam-v4");
    [crate::speech_setup::default_pack(&models), near].into_iter()
        .find(|dir| dir.join("network/streaming.json").is_file() && dir.join("manifest.json").is_file())
        .unwrap_or_else(|| models.join("gigaam-v4"))
}
fn decode(data: &[u8]) -> Result<Settings, String> {
    let obj: Value = serde_json::from_slice(&dpapi(data, false)?).map_err(|_| "Неверный профиль")?;
    let field = |k: &str| obj[k].as_str().unwrap_or_default();
    let endpoint = field("endpoint");
    if endpoint.is_empty() {
        return Err("Неверный профиль".into());
    }
    Ok(Settings {
        endpoint: endpoint.into(),
        key: field("key").into(),
        model: field("model").into(),
        speech: field("speech").into(),
        provider: if obj["opencode"] == true {
            Provider::OpenCode
        } else if obj["codex"] == true {
            Provider::Codex
        } else {
            Provider::Api
        },
        opencode_model: field("opencode_model").into(),
        lang: Lang::parse(field("lang")),
        ui_lang: Lang::parse(field("ui_lang")).filter(|l| matches!(l, Lang::En | Lang::Ru)),
        light: obj["light"].as_bool().unwrap_or(true),
    })
}
fn encode(s: &Settings) -> Result<Vec<u8>, String> {
    encode_record(s, &s.endpoint, &s.key, &s.model)
}
fn encode_record(s: &Settings, endpoint: &str, key: &str, model: &str) -> Result<Vec<u8>, String> {
    let doc = json!({
        "endpoint": endpoint, "key": key, "model": model, "speech": s.speech,
        "codex": s.provider == Provider::Codex, "opencode": s.provider == Provider::OpenCode,
        "opencode_model": s.opencode_model, "light": s.light,
        "lang": s.lang.map_or("auto", Lang::code), "ui_lang": s.ui_lang.map_or("auto", Lang::code),
    });
    dpapi(doc.to_string().as_bytes(), true)
}

const ROUTER_API: &str = "https://routerapi.ru/api/v1";
pub const ROUTER: &str = "https://routerai.ru/api/v1";
pub const DEFAULT_MODEL: &str = "deepseek/deepseek-v4.1-flash-1214";
// Go subscription only. Console without /go/ is billed separately.
pub const GO: &str = "https://opencode.ai/inference/go/openai/v1";
pub const GO_MODELS: [&str; 6] = [
    "deepseek-v4.1-flash-fast", "deepseek-v4.1-flash", "glm-5.3-flash",
    "kimi-k3.1-pro", "gpt-6-luna", "muse-ember-1.1",
];
pub fn go_effort(model: &str) -> Option<&'static str> {
    registry::effort(GO, model)
}
pub const FAST_OPENAI: [&str; 2] = ["gpt-6-luna", "gpt-6.1-terra"];
pub const OPENAI: &str = "https://api.openai.com/v1";
pub(crate) const OPENROUTER: &str = "https://openrouter.ai/api/v1";
pub(crate) const DEEPSEEK: &str = "https://api.deepseek.com/v1";
pub const GOOGLE: &str = "https://generativelanguage.googleapis.com/v1beta/openai";
pub const GOOGLE_MODELS: [&str; 4] = [
    "gemini-3.5-flash-lite", "gemini-4-hydrogen", "gemini-helium", "gemini-3.8-flash",
];
pub const DECISION: &str = "gemini-decision-2";
const PRESETS: &[(&str, &str, &str)] = &[
    ("RouterAI · routerai.ru", ROUTER, DEFAULT_MODEL),
    ("RouterAPI · routerapi.ru", ROUTER_API, ""),
    ("OpenAI", OPENAI, FAST_OPENAI[0]),
    ("OpenCode Go · API", GO, GO_MODELS[0]),
    ("OpenRouter", OPENROUTER, "deepseek/deepseek-chat"),
    ("Google Gemini", GOOGLE, GOOGLE_MODELS[0]),
    ("DeepSeek", DEEPSEEK, "deepseek-chat"),
    ("LM Studio", "http://127.0.0.1:1234/v1", ""),
];
fn preset(endpoint: &str) -> Option<(&'static str, &'static str)> {
    PRESETS.iter().find_map(|&(label, url, model)| (url == endpoint).then_some((label, model)))
}
fn empty(endpoint: &str) -> Settings {
    Settings {
        endpoint: endpoint.into(),
        key: String::new(),
        model: preset(endpoint).map_or("", |(_, model)| model).into(),
        speech: speech().display().to_string(),
        provider: Provider::Api,
        opencode_model: String::new(),
        light: true,
        lang: None,
        ui_lang: None,
    }
}
fn read(path: &Path) -> Option<Settings> {
    decode(&fs::read(path).ok()?).ok()
}
fn api_path(root: &Path, endpoint: &str) -> Result<PathBuf, String> {
    Ok(root.join(PROVIDERS).join(format!("{}.dpapi", sha256(endpoint.as_bytes())?)))
}
// An inaccessible selector is not a new installation. Do not fall back to an
// unrelated legacy provider or overwrite a damaged selector on a preference update.
fn active_checked(root: &Path) -> Result<Option<Settings>, &'static str> {
    let unreadable = bi(
        "Cannot read the saved profile. Check Settings and your Windows account.",
        "Профиль не читается. Проверьте настройки и учётную запись Windows.",
    );
    for name in [ACTIVE, LEGACY] {
        let path = root.join(name);
        if path.try_exists().map_err(|_| unreadable)? {
            let mut state = read(&path).ok_or(unreadable)?;
            // Retire obsolete ASR paths before any consumer opens or persists them.
            if state.speech.is_empty() || Path::new(&state.speech.to_ascii_lowercase()).ends_with(r"asr\model") {
                state.speech = speech().display().to_string();
            }
            return Ok(Some(state));
        }
    }
    Ok(None)
}
fn active(root: &Path) -> Option<Settings> {
    active_checked(root).ok().flatten()
}

// Only definite absence permits fallback; a damaged or swapped provider file
// must not reactivate a legacy credential.
fn saved_api(path: &Path, endpoint: &str) -> Result<Option<Settings>, ()> {
    if matches!(path.try_exists(), Ok(false)) {
        return Ok(None);
    }
    read(path).filter(|s| s.endpoint == endpoint && s.provider == Provider::Api).map(Some).ok_or(())
}
fn api_credentials(root: &Path, endpoint: &str) -> Option<Settings> {
    validate_endpoint(endpoint).ok()?;
    saved_api(&api_path(root, endpoint).ok()?, endpoint).ok()?.or_else(|| {
        read(&root.join(LEGACY)).filter(|s| s.endpoint == endpoint)
    })
}
fn read_api(root: &Path, endpoint: &str) -> Settings {
    let mut out = empty(endpoint);
    if let Some(saved) = api_credentials(root, endpoint) {
        out.key = saved.key;
        if !saved.model.is_empty() {
            out.model = saved.model;
        }
    }
    out
}

pub fn profile_warning() -> Option<&'static str> {
    registry::background();
    local().map_or_else(
        |_| Some(bi("Windows user folder unavailable.", "Недоступна папка профиля Windows.")),
        |root| profile_warning_at(&root),
    )
}
fn profile_warning_at(root: &Path) -> Option<&'static str> {
    let state = match active_checked(root) {
        Ok(Some(s)) if s.provider == Provider::Api => s,
        Err(e) => return Some(e),
        _ => return None,
    };
    let path = api_path(root, &state.endpoint).ok()?;
    let Ok(saved) = saved_api(&path, &state.endpoint) else {
        return Some(bi(
            "Cannot read the saved provider. Check Settings → API key.",
            "Профиль провайдера не читается. Проверьте «Настройки» → «Ключ API».",
        ));
    };
    if routes::Routes::load_at(root, &state).is_err() {
        return Some(bi(
            "Cannot read AI connections. Check Settings → API key → Connections.",
            "Маршруты ИИ не читаются. Проверьте «Настройки» → «Ключ API» → «Три контура».",
        ));
    }
    saved.filter(|p| registry::deprecated(&p.endpoint, &p.model)).map(|_| bi(
        "An older model is selected. Choose Auto to follow updates.",
        "Выбрана устаревшая модель. Для обновлений выберите Auto.",
    ))
}
fn load_at(root: &Path) -> Settings {
    match active_checked(root) {
        Ok(Some(state)) => {
            let api = read_api(root, &state.endpoint);
            let provider = state.provider;
            state.with_api(api, provider)
        }
        Err(_) => empty(ROUTER),
        Ok(None) => {
            let previous = read_api(root, ROUTER);
            if !previous.key.is_empty() {
                return previous;
            }
            let legacy = read_api(root, ROUTER_API);
            if legacy.key.is_empty() { read_api(root, ROUTER) } else { legacy }
        }
    }
}
pub fn load() -> Settings {
    local().map_or_else(|_| empty(ROUTER), |root| load_at(&root))
}
pub fn for_endpoint(endpoint: &str) -> Settings {
    let Ok(root) = local() else { return empty(endpoint) };
    let api = read_api(&root, endpoint);
    match active(&root) {
        Some(state) => state.with_api(api, Provider::Api),
        None => api,
    }
}
fn list_at(root: Option<&Path>) -> Vec<(String, String)> {
    let mut custom = BTreeSet::new();
    if let Some(dir) = root {
        custom.extend(read(&dir.join(LEGACY)).map(|s| s.endpoint));
        if let Ok(files) = fs::read_dir(dir.join(PROVIDERS)) {
            for entry in files.flatten() {
                let path = entry.path();
                if path.extension().is_some_and(|ext| ext == "dpapi")
                    && let Some(s) = read(&path)
                    && api_path(dir, &s.endpoint).ok().as_ref() == Some(&path)
                {
                    custom.insert(s.endpoint);
                }
            }
        }
    }
    let urls = PRESETS.iter().map(|p| p.1.to_owned()).chain(custom.into_iter().filter(|url| {
        preset(url).is_none() && validate_endpoint(url).is_ok()
    }));
    urls.map(|url| {
        let mut label = preset(&url).map_or(url.as_str(), |(label, _)| label).to_owned();
        if root.and_then(|r| api_credentials(r, &url)).is_some_and(|s| !s.key.is_empty()) {
            label.push_str(bi(" · saved key", " · ключ сохранён"));
        }
        (label, url)
    }).collect()
}
pub fn providers() -> Vec<(String, String)> {
    list_at(local().ok().as_deref())
}

fn valid_model(id: &str, max_len: usize) -> bool {
    !id.is_empty() && id.len() <= max_len && !id.contains("..")
        && id.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-/:".contains(&c))
}
pub fn valid_opencode_model(id: &str) -> bool {
    valid_model(id, 160) && id.split_once('/').is_some_and(|(provider, name)| {
        !provider.is_empty() && !name.is_empty() && !provider.starts_with('-')
    })
}
pub fn validate(s: &Settings) -> Result<(), String> {
    match s.provider {
        Provider::Codex => Ok(()),
        Provider::OpenCode if valid_opencode_model(&s.opencode_model) => Ok(()),
        Provider::OpenCode => Err("Введите название из OpenCode в формате провайдер/модель.".into()),
        Provider::Api => {
            validate_endpoint(&s.endpoint)?;
            if s.key.len() > 8192 || s.key.bytes().any(|c| !c.is_ascii_graphic()) {
                return Err("Проверьте формат ключа".into());
            }
            // Model availability is decided by the configured endpoint, not a build date.
            if !valid_model(&s.model, 128) {
                return Err("Укажите имя модели с поддержкой изображений".into());
            }
            Ok(())
        }
    }
}
fn check_cloud_key(root: &Path, s: &Settings, required: bool) -> Result<(), String> {
    if s.provider != Provider::Api || !s.endpoint.starts_with("https://") || !s.key.is_empty() {
        return Ok(());
    }
    if !required {
        let path = api_path(root, &s.endpoint)?;
        let blank = match saved_api(&path, &s.endpoint) {
            Ok(Some(saved)) => saved.key.is_empty(),
            Ok(None) => api_credentials(root, &s.endpoint).is_none_or(|saved| saved.key.is_empty()),
            Err(()) => false,
        };
        if blank {
            return Ok(());
        }
    }
    Err(bi(
        "No API key. Enter it in Settings → API key. Saved settings are unchanged.",
        "Нет ключа API. Введите его в «Настройки» → «Ключ API». Настройки не изменены.",
    ).into())
}

#[cfg(feature = "desktop-lab")]
pub fn save(s: &Settings) -> Result<(), String> {
    save_at(&local()?, s)
}
// The main API form requires a key for cloud services. A separate Live
// connection can be saved without a planner key on the first setup.
pub fn save_from_ui(s: &Settings) -> Result<(), String> {
    let root = local()?;
    check_cloud_key(&root, s, true)?;
    save_at(&root, s)
}
fn save_at(root: &Path, s: &Settings) -> Result<(), String> {
    validate(s)?;
    check_cloud_key(root, s, false)?;
    // Switching away from API must never persist inactive API edit controls.
    let endpoint = if s.provider == Provider::Api {
        let mut api = s.clone();
        api.speech.clear();
        api.opencode_model.clear();
        write_profile(&api_path(root, &s.endpoint)?, &api)?;
        s.endpoint.clone()
    } else {
        active(root).map_or_else(|| ROUTER.to_owned(), |state| state.endpoint)
    };
    write_selector(root, &endpoint, s)
}

// Preference-only changes must not validate or replace any provider's key.
fn update_selector(root: &Path, edit: impl FnOnce(&mut Settings) -> Result<(), String>) -> Result<(), String> {
    let mut state = active_checked(root)?.unwrap_or_else(|| load_at(root));
    edit(&mut state)?;
    write_selector(root, &state.endpoint, &state)
}
fn write_selector(root: &Path, endpoint: &str, state: &Settings) -> Result<(), String> {
    write_bytes(&root.join(ACTIVE), encode_record(state, endpoint, "", "")?)
}
pub fn save_speech(pack: &Path) -> Result<(), String> {
    save_speech_at(&local()?, pack)
}
fn save_speech_at(root: &Path, pack: &Path) -> Result<(), String> {
    update_selector(root, |state| {
        state.speech = pack.to_str().ok_or("Недопустимое имя папки речи.")?.into();
        Ok(())
    })
}
pub fn save_languages(ui: Option<Lang>, lang: Option<Lang>) -> Result<(), String> {
    save_languages_at(&local()?, ui, lang)
}
fn save_languages_at(root: &Path, ui: Option<Lang>, lang: Option<Lang>) -> Result<(), String> {
    update_selector(root, |state| {
        state.lang = lang;
        state.ui_lang = ui;
        Ok(())
    })
}
pub fn save_theme(light: bool) -> Result<(), String> {
    save_theme_at(&local()?, light)
}
fn save_theme_at(root: &Path, light: bool) -> Result<(), String> {
    update_selector(root, |state| {
        state.light = light;
        Ok(())
    })
}
fn write_profile(path: &Path, s: &Settings) -> Result<(), String> {
    write_bytes(path, encode(s)?)
}
pub(crate) fn write_bytes(path: &Path, bytes: Vec<u8>) -> Result<(), String> {
    let run = crate::runtime_tmp::Run::new()?;
    let tmp = run.path().join("settings.tmp");
    fs::create_dir_all(path.parent().unwrap()).map_err(|_| "Не удалось создать каталог настроек")?;
    let mut file = fs::File::create_new(&tmp).map_err(|_| "Не удалось создать файл настроек")?;
    let written = file.write_all(&bytes).and_then(|()| file.sync_all());
    drop(file);
    written.and_then(|()| fs::rename(&tmp, path)).map_err(|_| {
        let _ = fs::remove_file(&tmp);
        "Не удалось сохранить настройки Windows".into()
    })
}

// Keep the selected UI route independent of encrypted provider profiles.
// If the selection cannot be read, stay local rather than silently enable cloud work.
pub(crate) fn ui_route() -> u8 {
    let Ok(root) = local() else { return 4 };
    match fs::read(root.join(UI_ROUTE)).as_deref() {
        Ok(&[v @ 0..=4]) => v,
        Err(e) if e.kind() == ErrorKind::NotFound => 0,
        _ => 4,
    }
}
pub(crate) fn save_ui_route(v: u8) -> Result<(), String> {
    write_bytes(&local()?.join(UI_ROUTE), vec![v])
}

#[cfg(test)]
fn audio_from_json(parsed: &Value) -> AudioPrefs {
    AudioPrefs::from_json(parsed, || true)
}
#[cfg(test)]
fn audio_json(p: &AudioPrefs) -> Value {
    let mut doc = audio_disk_json(p);
    doc["tts_voice"] = p.tts_voice.id().into();
    doc
}
#[test]
fn audio_prefs_migrate_without_resetting_other_values() {
    let old = json!({"hints":true,"spoken":true,"fast_live":true,"mic":"test endpoint"});
    let mut prefs = audio_from_json(&old);
    assert_eq!(prefs.tts_voice, TtsVoice::Female);
    assert_eq!(prefs.tts_voice.speaker(), 0);
    prefs.tts_voice = prefs.tts_voice.next();
    assert_eq!(prefs.tts_voice.speaker(), 1);
    let saved = audio_json(&prefs);
    assert_eq!(saved["tts_voice"], "voice_2");
    assert!(prefs.spoken && prefs.hints && prefs.fast_live);
    assert_eq!(prefs.mic, "test endpoint");
    assert_eq!(audio_from_json(&saved).tts_voice, TtsVoice::Male);
    assert_eq!(audio_from_json(&json!({"tts_voice":"unknown"})).tts_voice, TtsVoice::Female);
}
#[test]
fn legacy_active_v2_language_defaults() {
    let old = dpapi(br#"{"endpoint":"https://example.invalid","light":false,"speech":"fixture","codex":true}"#, true).unwrap();
    let mut s = decode(&old).unwrap();
    assert_eq!((s.lang, s.ui_lang), (None, None));
    for lang in super::i18n::ALL {
        s.lang = Some(lang);
        s.ui_lang = Some(Lang::Ru);
        let copy = decode(&encode(&s).unwrap()).unwrap();
        assert_eq!((copy.lang, copy.ui_lang), (Some(lang), Some(Lang::Ru)));
        assert!(copy.provider == Provider::Codex && !copy.light && copy.speech == "fixture");
    }
}
#[test]
fn model_policies_keep_distinct_limits_and_opencode_shape() {
    assert!(valid_model(&"a".repeat(128), 128));
    assert!(!valid_model(&"a".repeat(129), 128));
    assert!(valid_opencode_model(&format!("p/{}", "a".repeat(158))));
    assert!(!valid_opencode_model(&format!("p/{}", "a".repeat(159))));
    assert!(valid_opencode_model("p/model-1.v2:custom/more"));
    for id in ["", "p/m..n", "p/m n", "p/m☃", "p/m\u{1b}"] {
        assert!(!valid_model(id, 128));
        assert!(!valid_opencode_model(id));
    }
    for id in ["plain", "/model", "p/", "-p/model"] {
        assert!(valid_model(id, 128));
        assert!(!valid_opencode_model(id));
    }
}
#[test]
fn live_default_is_lazy_and_only_applies_to_missing_or_null() {
    for choice in [json!({}), json!({"fast_live": null})] {
        assert!(fast_live_choice(&choice, || true));
        assert!(!fast_live_choice(&choice, || false));
    }
    for (choice, enabled) in [(json!(true), true), (json!(false), false), (json!("true"), false)] {
        assert_eq!(fast_live_choice(&json!({"fast_live": choice}), || panic!("saved choice")), enabled);
    }
}
