pub mod routes;
pub(crate) mod registry;
#[cfg(test)]
mod compatibility;
use super::i18n::Lang;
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
const ROUTER_API: &str = "https://routerapi.ru/api/v1";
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
pub(crate) fn local() -> Result<PathBuf, String> {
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
        match id {
            Some("voice_2") => Self::Male,
            _ => Self::Female,
        }
    }
    pub(crate) fn id(self) -> &'static str {
        match self {
            Self::Female => "voice_1",
            Self::Male => "voice_2",
        }
    }
    #[cfg(test)]
    pub(crate) fn speaker(self) -> i32 {
        match self {
            Self::Female => 0,
            Self::Male => 1,
        }
    }
    pub(crate) fn next(self) -> Self {
        match self {
            Self::Female => Self::Male,
            Self::Male => Self::Female,
        }
    }
}

pub(crate) fn valid_word(s: &str) -> bool {
    s.chars().count() <= 48 && s.chars().filter(|c| c.is_alphanumeric()).count() >= 3
        && s.chars().all(|c| c.is_alphanumeric() || " -’'".contains(c))
}

pub(crate) const DEFAULT_CONTROL_WORD: &str = "Ракомакафо";
pub(crate) const DEFAULT_PAUSE_WORD: &str = "пауза диктовки";
pub(crate) const DEFAULT_AGENT_WORD: &str = "спроси агента";
pub(crate) const DEFAULT_UNDO_WORD: &str = "отмени фразу";

#[derive(Clone)]
pub(crate) struct AudioPrefs {
    pub tiny_speech: bool,
    pub win_ocr: bool,
    pub google_speech: bool,
    pub spoken: bool,
    pub spoken_explicit: bool,
    pub hints: bool,
    pub fast_live: bool,
    /// 0 = ask "Управление или диктовка?", 1 = direct dictation (default), 2 = direct commands.
    pub hotkey_mode: u8,
    pub custom_key: u16,
    pub agent_mode: u8,
    pub harness_id: String,
    pub mission_isolated: bool,
    pub hotkey_mode_set: bool,
    pub control_word: String,
    pub pause_word: String,
    pub agent_word: String,
    pub undo_word: String,
    pub earcons: bool,
    pub narrate_delta: bool,
    pub always_on_kws: bool,
    pub mic: String,
    pub tts_voice: TtsVoice,
}
impl Default for AudioPrefs {
    fn default() -> Self {
        Self {
            tiny_speech: false,
            win_ocr: false,
            google_speech: false,
            spoken: false,
            spoken_explicit: false,
            hints: false,
            fast_live: false,
            agent_mode: 0,
            harness_id: String::new(),
            mission_isolated: false,
            custom_key: 0,
            hotkey_mode: 1,
            hotkey_mode_set: false,
            control_word: DEFAULT_CONTROL_WORD.to_owned(),
            pause_word: DEFAULT_PAUSE_WORD.to_owned(),
            agent_word: DEFAULT_AGENT_WORD.to_owned(),
            undo_word: DEFAULT_UNDO_WORD.to_owned(),
            earcons: false,
            narrate_delta: false,
            always_on_kws: false,
            mic: String::new(),
            tts_voice: TtsVoice::default(),
        }
    }
}
impl AudioPrefs {
    pub(crate) fn control_word_display(&self) -> &str {
        let trimmed = self.control_word.trim();
        if trimmed.is_empty() { DEFAULT_CONTROL_WORD } else { trimmed }
    }
    pub(crate) fn pause_word_display(&self) -> &str {
        let trimmed = self.pause_word.trim();
        if trimmed.is_empty() { DEFAULT_PAUSE_WORD } else { trimmed }
    }
    pub(crate) fn agent_word_display(&self) -> &str {
        let trimmed = self.agent_word.trim();
        if trimmed.is_empty() { DEFAULT_AGENT_WORD } else { trimmed }
    }
    pub(crate) fn undo_word_display(&self) -> &str {
        let trimmed = self.undo_word.trim();
        if trimmed.is_empty() { DEFAULT_UNDO_WORD } else { trimmed }
    }
    pub(crate) fn all_codewords(&self) -> Vec<String> {
        vec![
            self.control_word_display().to_owned(),
            self.pause_word_display().to_owned(),
            self.agent_word_display().to_owned(),
            self.undo_word_display().to_owned(),
        ]
    }
    /// Active external harness ID ("" = built-in Fast API cascade).
    pub(crate) fn active_harness(&self) -> &str {
        let id = self.harness_id.trim();
        if !id.is_empty() {
            return id;
        }
        match self.agent_mode {
            1 => "antigravity",
            2 => "codex",
            3 => "inbox",
            _ => "",
        }
    }
}

static AUDIO_CACHE: std::sync::Mutex<Option<(PathBuf, AudioPrefs)>> = std::sync::Mutex::new(None);

pub(crate) fn audio() -> AudioPrefs {
    let Ok(root) = local() else { return AudioPrefs::default(); };
    if let Ok(guard) = AUDIO_CACHE.lock()
        && let Some((cached_root, prefs)) = guard.as_ref()
        && cached_root == &root
    {
        return prefs.clone();
    }
    let parsed = fs::read(root.join(r"WinDive\audio-v1.json"))
        .ok()
        .and_then(|b| serde_json::from_slice::<serde_json::Value>(&b).ok())
        .unwrap_or_default();
    let prefs = audio_from_json(&parsed);
    if let Ok(mut guard) = AUDIO_CACHE.lock() {
        *guard = Some((root, prefs.clone()));
    }
    prefs
}

fn audio_from_json(parsed: &Value) -> AudioPrefs {
    let explicit = parsed["hotkey_mode_set"].as_bool().unwrap_or(false);
    let raw_mode = parsed["hotkey_mode"].as_u64().filter(|&v| v <= 2).map(|v| v as u8);
    // Default Ctrl+Win is direct Dictation (1). Respect explicit user selection
    // (including Ask=0 or Commands=2) once saved with hotkey_mode_set=true.
    let hotkey_mode = match (raw_mode, explicit) {
        (Some(m), true) => m,
        (Some(2), false) => 2,
        _ => 1,
    };
    let read_word = |key: &str, default: &str| {
        parsed[key]
            .as_str()
            .map(str::trim)
            .filter(|s| valid_word(s))
            .unwrap_or(default)
            .to_owned()
    };
    let control_word = read_word("control_word", DEFAULT_CONTROL_WORD);
    let pause_word = read_word("pause_word", DEFAULT_PAUSE_WORD);
    let agent_word = read_word("agent_word", DEFAULT_AGENT_WORD);
    let undo_word = read_word("undo_word", DEFAULT_UNDO_WORD);
    let spoken_explicit = parsed["spoken_explicit"].as_bool().unwrap_or(false);
    // Spoken narration is strictly OFF by default until explicitly opted in.
    let spoken = spoken_explicit && parsed["spoken"].as_bool().unwrap_or(false);
    let agent_mode = parsed["agent_mode"].as_u64().filter(|v| *v <= 3).unwrap_or(0) as u8;
    let harness_id = parsed["harness_id"]
        .as_str()
        .map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 32 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .map(str::to_owned)
        .unwrap_or_else(|| match agent_mode {
            1 => "antigravity".into(),
            2 => "codex".into(),
            3 => "inbox".into(),
            _ => String::new(),
        });
    AudioPrefs {
        tts_voice: TtsVoice::from_id(parsed["tts_voice"].as_str()),
        hints: parsed["hints"].as_bool().unwrap_or(false),
        tiny_speech: parsed["tiny_speech"].as_bool().unwrap_or(false),
        win_ocr: parsed["win_ocr"].as_bool().unwrap_or(false),
        google_speech: parsed["google_speech"].as_bool().unwrap_or(false),
        fast_live: parsed["fast_live"].as_bool().unwrap_or(false),
        agent_mode,
        harness_id,
        mission_isolated: parsed["mission_isolated"].as_bool().unwrap_or(false),
        custom_key: parsed["custom_key"].as_u64().and_then(|v| u16::try_from(v).ok()).unwrap_or_default(),
        hotkey_mode,
        hotkey_mode_set: explicit,
        control_word,
        pause_word,
        agent_word,
        undo_word,
        earcons: parsed["earcons"].as_bool().unwrap_or(false),
        narrate_delta: parsed["narrate_delta"].as_bool().unwrap_or(false),
        always_on_kws: parsed["always_on_kws"].as_bool().unwrap_or(false),
        spoken,
        spoken_explicit,
        mic: parsed["mic"].as_str().unwrap_or_default().to_owned(),
    }
}

// The overlay reads an atomic on the hot path. Load defaults once, publish
// changes only after the preferences have been persisted.
static QUIET: std::sync::OnceLock<std::sync::atomic::AtomicBool> = std::sync::OnceLock::new();
pub(crate) fn quiet() -> bool {
    QUIET.get_or_init(|| std::sync::atomic::AtomicBool::new(!audio().hints))
        .load(std::sync::atomic::Ordering::Relaxed)
}
pub(crate) fn save_audio(p: &AudioPrefs) -> Result<(), String> {
    let root = local()?;
    let bytes = audio_json(p).to_string().into_bytes();
    write_bytes(&root.join(r"WinDive\audio-v1.json"), bytes)?;
    if let Ok(mut guard) = AUDIO_CACHE.lock() {
        *guard = Some((root, p.clone()));
    }
    QUIET.get_or_init(Default::default).store(!p.hints, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

fn audio_json(p: &AudioPrefs) -> Value {
    json!({
        "tiny_speech": p.tiny_speech,
        "win_ocr": p.win_ocr,
        "google_speech": p.google_speech,
        "spoken": p.spoken,
        "spoken_explicit": p.spoken_explicit,
        "mic": p.mic,
        "hints": p.hints,
        "fast_live": p.fast_live,
        "agent_mode": p.agent_mode,
        "harness_id": p.active_harness(),
        "mission_isolated": p.mission_isolated,
        "custom_key": p.custom_key,
        "hotkey_mode": p.hotkey_mode,
        "hotkey_mode_set": p.hotkey_mode_set,
        "control_word": p.control_word_display(),
        "pause_word": p.pause_word_display(),
        "agent_word": p.agent_word_display(),
        "undo_word": p.undo_word_display(),
        "earcons": p.earcons,
        "narrate_delta": p.narrate_delta,
        "always_on_kws": p.always_on_kws,
        "tts_voice": p.tts_voice.id(),
    })
}

/// Optional per-user Windows startup entry (HKCU\...\Run\WinDive). Strictly OFF unless opted in.
pub(crate) fn autostart_enabled() -> bool {
    use windows::Win32::System::Registry::*;
    use windows::core::w;
    let mut size = 0u32;
    unsafe {
        RegGetValueW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Run"),
            w!("WinDive"),
            RRF_RT_REG_SZ,
            None,
            None,
            Some(&mut size),
        )
        .is_ok()
            && size > 2
    }
}

pub(crate) fn set_autostart(enable: bool) -> Result<(), String> {
    use windows::Win32::System::Registry::*;
    use windows::core::w;
    unsafe {
        let mut key = HKEY::default();
        RegCreateKeyExW(
            HKEY_CURRENT_USER,
            w!(r"Software\Microsoft\Windows\CurrentVersion\Run"),
            None,
            None,
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut key,
            None,
        )
        .ok()
        .map_err(|_| "Не удалось открыть автозагрузку Windows.".to_owned())?;
        let res = if enable {
            let exe = env::current_exe().map_err(|_| "Не удалось определить путь WinDive.exe.".to_owned())?;
            let cmd: Vec<u16> = format!("\"{}\"", exe.to_string_lossy()).encode_utf16().chain([0]).collect();
            let bytes = std::slice::from_raw_parts(cmd.as_ptr().cast::<u8>(), cmd.len() * 2);
            RegSetValueExW(key, w!("WinDive"), None, REG_SZ, Some(bytes))
                .ok()
                .map_err(|_| "Не удалось сохранить автозагрузку.".to_owned())
        } else {
            let _ = RegDeleteValueW(key, w!("WinDive"));
            Ok(())
        };
        let _ = RegCloseKey(key);
        res
    }
}

#[test]
fn custom_audio_round_trip() {
    let mut p=AudioPrefs::default();
    p.control_word="Серебряная летающая тарелочка".into();
    p.custom_key=0x644;
    let q=audio_from_json(&audio_json(&p));
    assert_eq!(q.custom_key,p.custom_key);
    assert_eq!(q.control_word,p.control_word);
}
#[test]
fn audio_prefs_migrate_without_resetting_other_values() {
    let legacy = json!({"hints":true,"spoken":true,"fast_live":true,"mic":"test endpoint"});
    let legacy_prefs = audio_from_json(&legacy);
    assert!(!legacy_prefs.spoken); // legacy unconfirmed spoken resets to silent by default
    assert!(legacy_prefs.hints && legacy_prefs.fast_live);

    let old = json!({"hints":true,"spoken":true,"spoken_explicit":true,"fast_live":true,"mic":"test endpoint"});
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

pub(crate) fn require_speech()->Result<(),String>{
    if ui_route()==4 {return Err("Для речи через Google разрешите доступ к сети.".into())}
    if !audio().google_speech {return Err("Разрешите передачу речи в Google в меню «Звук и клавиши».".into())}
    if for_endpoint(GOOGLE).key.is_empty(){return Err("Сохраните ключ Google в настройках.".into())}
    Ok(())
}
fn speech()->PathBuf{PathBuf::new()}
fn decode(data: &[u8]) -> Result<Settings, String> {
    let obj: Value = serde_json::from_slice(&dpapi(data, false)?).map_err(|_| "Неверный профиль")?;
    if !obj["endpoint"].as_str().is_some_and(|s| !s.is_empty()) {
        return Err("Неверный профиль".into());
    }
    let field = |k: &str| obj[k].as_str().unwrap_or("").to_owned();
    let endpoint = field("endpoint");
    let model = model_id(&endpoint, &field("model")).to_owned();
    Ok(Settings {
        endpoint, key: field("key"), model,
        speech: field("speech"),
        provider: if obj["opencode"] == true {
            Provider::OpenCode
        } else if obj["codex"] == true {
            Provider::Codex
        } else {
            Provider::Api
        },
        opencode_model: field("opencode_model"),
        lang: Lang::parse(&field("lang")),
        ui_lang: Lang::parse(&field("ui_lang")).filter(|l|matches!(l,Lang::En|Lang::Ru)),
        light: obj["light"].as_bool().unwrap_or(true),
    })
}
fn encode(s: &Settings) -> Result<Vec<u8>, String> {
    dpapi(
        json!({"endpoint":s.endpoint,"key":s.key,"model":s.model,"speech":s.speech,"codex":s.provider == Provider::Codex, "opencode":s.provider == Provider::OpenCode,"opencode_model":s.opencode_model,"light":s.light,"lang":s.lang.map_or("auto",Lang::code),"ui_lang":s.ui_lang.map_or("auto",Lang::code)})
            .to_string()
            .as_bytes(),
        true,
    )
}
// Go subscription only. Console without /go/ is billed separately.
pub const GO: &str = "https://opencode.ai/inference/go/openai/v1";
pub const GO_MODELS: [&str; 7] = [
    "deepseek-v4.1-flash-fast", "deepseek-v4.1-flash", "glm-5.3-flash",
    "kimi-k3.1-pro", "gpt-6-luna", "muse-ember-1.1", "kimi-k3.2-flash",
];
// OpenCode Go publishes Flash 1214 under this ID. Fast is a distinct quota.
pub const GO_AUTO: &str = GO_MODELS[1];
pub fn go_effort(model: &str) -> Option<&'static str> {
    registry::effort(GO, model).or_else(|| (model == "kimi-k3.2-flash").then_some("none"))
}
pub const FAST_OPENAI: [&str; 2] = ["gpt-6-luna", "gpt-6.1-terra"];
pub const OPENAI: &str = "https://api.openai.com/v1";
pub const OPENROUTER: &str = "https://openrouter.ai/api/v1";
pub const DEEPSEEK: &str = "https://api.deepseek.com/v1";
pub const KIMI: &str = "https://api.moonshot.ai/v1";
pub const GOOGLE: &str = "https://generativelanguage.googleapis.com/v1beta/openai";
pub const GOOGLE_MODELS: [&str; 4] = [
    "gemini-3.5-flash-lite",
    "gemini-4-hydrogen",
    "gemini-helium",
    "gemini-3.8-flash",
];
pub(crate) fn model_id<'a>(endpoint: &str, id: &'a str) -> &'a str {
    match endpoint.trim_end_matches('/') {
        GOOGLE | routes::REST => id.strip_prefix("models/").unwrap_or(id),
        _ => id,
    }
}
pub const GOOGLE_FREE: [&str; 4] = [
    GOOGLE_MODELS[0], "gemini-flash-lite-latest", "gemini-3.1-flash-lite", "gemini-3-flash-preview",
];
const PRESETS: &[(&str, &str, &str)] = &[
    ("RouterAI · routerai.ru", ROUTER, DEFAULT_MODEL),
    ("RouterAPI · routerapi.ru", ROUTER_API, ""),
    ("OpenAI", OPENAI, FAST_OPENAI[0]),
    ("OpenCode Go · API", GO, GO_AUTO),
    ("OpenRouter", OPENROUTER, "openai/gpt-6.3-astra"),
    ("Google Gemini · Бесплатно (AI Studio)", GOOGLE, GOOGLE_MODELS[0]),
    ("DeepSeek", DEEPSEEK, "deepseek-chat"),
    ("Kimi · Moonshot AI", KIMI, "kimi-k2.5"),
    ("LM Studio", "http://127.0.0.1:1234/v1", ""),
];

pub(super) fn default_model(endpoint: &str) -> &'static str {
    PRESETS.iter().find(|p| p.1 == endpoint).map_or("", |p| p.2)
}
fn empty(endpoint: &str) -> Settings {
    Settings {
        endpoint: endpoint.into(),
        key: String::new(),
        model: default_model(endpoint).into(),
        speech: speech().display().to_string(),
        provider: Provider::Api,
        opencode_model: String::new(),
        light: true,
        lang: None,
        ui_lang: None,
    }
}
static PROFILE_CACHE: std::sync::Mutex<Option<std::collections::HashMap<PathBuf, (u64, u128, Settings)>>> =
    std::sync::Mutex::new(None);
static ROUTE_CACHE: std::sync::Mutex<Option<(PathBuf, u64, u128, u8)>> = std::sync::Mutex::new(None);

fn file_stamp(path: &Path) -> Option<(u64, u128)> {
    let m = fs::metadata(path).ok()?;
    let ts = m.modified().ok()
        .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_nanos());
    Some((m.len(), ts))
}

fn read(path: &Path) -> Option<Settings> {
    let (len, ts) = file_stamp(path)?;
    if let Ok(guard) = PROFILE_CACHE.lock()
        && let Some(map) = guard.as_ref()
        && let Some((clen, cts, cached)) = map.get(path)
        && *clen == len
        && *cts == ts
    {
        return Some(cached.clone());
    }
    let decoded = decode(&fs::read(path).ok()?).ok()?;
    if let Ok(mut guard) = PROFILE_CACHE.lock() {
        guard.get_or_insert_with(Default::default).insert(path.to_path_buf(), (len, ts, decoded.clone()));
    }
    Some(decoded)
}
fn api_path(root: &Path, endpoint: &str) -> Result<PathBuf, String> {
    Ok(root
        .join(r"WinDive\providers-v2")
        .join(format!("{}.dpapi", sha256(endpoint.as_bytes())?)))
}
// An inaccessible selector is not a new installation. Do not silently fall
// back to an unrelated legacy provider or overwrite a damaged selector.
fn active_checked(root: &Path) -> Result<Option<Settings>, &'static str> {
    let unreadable = super::i18n::bi(
        "Cannot read the saved profile. Check Settings and your Windows account.",
        "Профиль не читается. Проверьте настройки и учётную запись Windows.",
    );
    let path = root.join(r"WinDive\active-v2.dpapi");
    for file in [path, root.join(r"WinDive\profile-v1.dpapi")] {
        if file.try_exists().map_err(|_| unreadable)? {
            let mut state = read(&file).ok_or(unreadable)?;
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

pub fn profile_warning() -> Option<&'static str> {
    registry::background();
    match local() {
        Ok(root) => profile_warning_at(&root),
        Err(_) => Some(super::i18n::bi("Windows user folder unavailable.", "Недоступна папка профиля Windows.")),
    }
}
fn profile_warning_at(root: &Path) -> Option<&'static str> {
    let state = match active_checked(root) {
        Ok(Some(s)) if s.provider == Provider::Api => s,
        Err(e) => return Some(e),
        _ => return None,
    };
    let path = api_path(root, &state.endpoint).ok()?;
    if path.try_exists().unwrap_or(true)
        && !read(&path).is_some_and(|s| s.endpoint == state.endpoint && s.provider == Provider::Api)
    {
        return Some(super::i18n::bi(
            "Cannot read the saved provider. Check Settings → API key.",
            "Профиль провайдера не читается. Проверьте «Настройки» → «Ключ API».",
        ));
    }
    if routes::Routes::load_at(root, &state).is_err() {
        return Some(super::i18n::bi(
            "Cannot read AI connections. Check Settings → API key → Connections.",
            "Маршруты ИИ не читаются. Проверьте «Настройки» → «Ключ API» → «Три контура».",
        ));
    }
    if read(&path).is_some_and(|p|registry::deprecated(&p.endpoint, &p.model)) {
        return Some(super::i18n::bi("An older model is selected. Choose Auto to follow updates.",
            "Выбрана устаревшая модель. Для обновлений выберите Auto."));
    }
    None
}
fn read_api(root: &Path, endpoint: &str) -> Settings {
    let mut out = empty(endpoint);
    if super::brain::validate_endpoint(endpoint).is_err() {
        return out;
    }
    let Ok(path) = api_path(root, endpoint) else { return out };
    if path.try_exists().unwrap_or(true) {
        // A damaged or swapped file must not reactivate a legacy credential.
        if let Some(saved) = read(&path).filter(|s| s.endpoint == endpoint && s.provider == Provider::Api) {
            out.key = saved.key;
            if !saved.model.trim().is_empty() { out.model = saved.model; }
        }
        return out;
    }
    if let Some(old) = read(&root.join(r"WinDive\profile-v1.dpapi")).filter(|s| s.endpoint == endpoint) {
        out.key = old.key;
        if !old.model.trim().is_empty() { out.model = old.model; }
        return out;
    }
    out
}
// Imported only on explicit selection of the same service. Never replace
// a saved (including deliberately cleared) profile or activate it in background.
pub(super) fn portable_key(endpoint: &str) -> Option<String> {
    let field = match endpoint { GO => "WINDIVE_GO", ROUTER => "WINDIVE_ROUTER", _ => return None };
    let root = local().ok()?;
    active_checked(&root).ok()?;
    if api_path(&root,endpoint).ok()?.try_exists().ok()? {return None;}
    let old = root.join(r"WinDive\profile-v1.dpapi");
    if old.try_exists().ok()? && read(&old)?.endpoint == endpoint {return None;}
    let path = root.join(r"WinDive\connections-v5.bin");
    let meta = fs::symlink_metadata(&path).ok()?;
    if !meta.is_file() || meta.len() > 65536 {return None;}
    let mut data = dpapi(&fs::read(path).ok()?,false).ok()?;
    let parsed = serde_json::from_slice::<Value>(&data);
    data.fill(0);
    if let Value::String(key)=parsed.ok()?[field].take()
        && (1..=4096).contains(&key.len()) && key.bytes().all(|b|b.is_ascii_graphic()) {
        Some(key)
    } else {None}
}
fn load_at(root: &Path) -> Settings {
    let state = match active_checked(root) {
        Err(_) => return empty(ROUTER),
        Ok(None) => {
            let previous = read_api(root, ROUTER);
            if !previous.key.is_empty(){return previous;}
            let legacy=read_api(root, ROUTER_API);
            return if legacy.key.is_empty() { read_api(root, PRESETS[0].1) } else {legacy};
        }
        Ok(Some(s)) => s,
    };
    let mut s = read_api(root, &state.endpoint);
    if s.provider == Provider::Api && s.key.trim().is_empty() && ui_route() != 4 {
        for fallback in [GO, GOOGLE, OPENAI, ROUTER] {
            let candidate = read_api(root, fallback);
            if candidate.provider == Provider::Api && !candidate.key.trim().is_empty() {
                s = candidate;
                break;
            }
        }
    }
    s.speech = state.speech;
    s.provider = state.provider;
    s.opencode_model = state.opencode_model;
    s.light = state.light;
    s.lang = state.lang;
    s.ui_lang = state.ui_lang;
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
        s.opencode_model = a.opencode_model;
        s.light = a.light;
        s.lang = a.lang;
        s.ui_lang = a.ui_lang;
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
                label.push_str(super::i18n::bi(" · saved key", " · ключ сохранён"))
            }
            (label, url)
        })
        .collect()
}
pub fn providers() -> Vec<(String, String)> {
    list_at(local().ok().as_deref())
}
pub fn valid_opencode_model(id: &str) -> bool {
    id.len() <= 160
        && !id.contains("..")
        && id
            .split_once('/')
            .is_some_and(|(provider, name)| !provider.is_empty() && !name.is_empty() && !provider.starts_with('-'))
        && id.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-/:".contains(&c))
}
pub fn validate(s: &Settings) -> Result<(), String> {
    if s.provider == Provider::Codex {
        return Ok(());
    }
    if s.provider == Provider::OpenCode {
        if !valid_opencode_model(&s.opencode_model) {
            return Err("Введите название из OpenCode в формате провайдер/модель.".into());
        }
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
    // Model availability is decided by the configured endpoint, not a build date.
    Ok(())
}
fn check_cloud_key(root: &Path, s: &Settings, required: bool) -> Result<(), String> {
    if s.provider != Provider::Api || !s.endpoint.starts_with("https://") || !s.key.is_empty() {
        return Ok(());
    }
    if !required {
        let path = api_path(root, &s.endpoint)?;
        let blank = if path.try_exists().unwrap_or(true) {
            read(&path).is_some_and(|p| p.provider == Provider::Api && p.endpoint == s.endpoint && p.key.is_empty())
        } else {
            read_api(root, &s.endpoint).key.is_empty()
        };
        if blank {
            return Ok(());
        }
    }
    Err(super::i18n::bi(
        "No API key. Enter it in Settings → API key. Saved settings are unchanged.",
        "Нет ключа API. Введите его в «Настройки» → «Ключ API». Настройки не изменены.",
    ).into())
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
    // The encrypted selector carries only global preferences. Switching to
    // ChatGPT must never persist the contents of inactive API edit controls.
    let endpoint = if s.provider != Provider::Api {
        active(root).map_or_else(|| ROUTER.to_owned(), |s| s.endpoint)
    } else {
        let mut api = s.clone();
        api.speech.clear();
        api.opencode_model.clear();
        write_profile(&api_path(root, &s.endpoint)?, &api)?;
        s.endpoint.clone()
    };
    let state = Settings {
        endpoint,
        key: String::new(),
        model: String::new(),
        speech: s.speech.clone(),
        provider: s.provider,
        opencode_model: s.opencode_model.clone(),
        light: s.light,
        lang: s.lang,
        ui_lang: s.ui_lang,
    };
    write_profile(&root.join(r"WinDive\active-v2.dpapi"), &state)
}
// A speech-only change must not validate or replace any provider's key.
#[cfg(test)]
fn save_speech_at(root: &Path, pack: &Path) -> Result<(), String> {
    let dest = root.join(r"WinDive\active-v2.dpapi");
    let mut state = active_checked(root)?.unwrap_or_else(|| load_at(root));
    state.key.clear();
    state.model.clear();
    state.speech = pack.to_str().ok_or("Недопустимое имя папки речи.")?.into();
    write_profile(&dest, &state)
}

// Only update the selector. Never validate or write draft connection fields.
pub fn save_languages(ui: Option<Lang>, lang: Option<Lang>) -> Result<(), String> {
    save_languages_at(&local()?, ui, lang)
}
fn save_languages_at(root: &Path, ui: Option<Lang>, lang: Option<Lang>) -> Result<(), String> {
    let path = root.join(r"WinDive\active-v2.dpapi");
    let mut state = active_checked(root)?.unwrap_or_else(|| load_at(root));
    state.key.clear();
    state.model.clear();
    state.lang = lang;
    state.ui_lang = ui;
    write_profile(&path, &state)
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

pub fn save_theme(light: bool) -> Result<(), String> {
    save_theme_at(&local()?, light)
}
fn save_theme_at(root: &Path, light: bool) -> Result<(), String> {
    let mut state = active_checked(root)?.unwrap_or_else(|| load_at(root));
    state.light = light;
    state.key.clear();
    state.model.clear();
    write_profile(&root.join(r"WinDive\active-v2.dpapi"), &state)
}
fn write_profile(path: &Path, s: &Settings) -> Result<(), String> {
    write_bytes(path, encode(s)?)
}
fn write_bytes(path: &Path, bytes: Vec<u8>) -> Result<(), String> {
    let run = crate::runtime_tmp::Run::new()?;
    let tmp = run.path().join("settings.tmp");
    fs::create_dir_all(path.parent().unwrap()).map_err(|_| "Не удалось создать каталог настроек")?;
    let mut f = fs::File::create_new(&tmp).map_err(|_| "Не удалось создать файл настроек")?;
    let write = || -> std::io::Result<()> {
        use std::io::Write;
        f.write_all(&bytes)?;
        f.sync_all()?;
        drop(f);
        fs::rename(&tmp, path)
    };
    let res = write().map_err(|_| {
        let _ = fs::remove_file(&tmp);
        "Не удалось сохранить настройки Windows".into()
    });
    if let Ok(mut guard) = PROFILE_CACHE.lock()
        && let Some(map) = guard.as_mut()
    {
        map.remove(path);
    }
    if path.file_name().is_some_and(|n| n == "ui-route")
        && let Ok(mut guard) = ROUTE_CACHE.lock()
    {
        *guard = None;
    }
    res
}

// Keep the selected UI route independent of the user's encrypted provider profiles.
// If the selection cannot be read, stay local rather than silently enable cloud work.
pub(crate) fn ui_route() -> u8 {
    let Ok(root) = local() else { return 4 };
    let path = root.join(r"WinDive/ui-route");
    let stamp = file_stamp(&path);
    if let Some((len, ts)) = stamp
        && let Ok(guard) = ROUTE_CACHE.lock()
        && let Some((cpath, clen, cts, v)) = guard.as_ref()
        && *cpath == path
        && *clen == len
        && *cts == ts
    {
        return *v;
    }
    match fs::read(&path) {
        Ok(v) if v.len()==1 && v[0]<=4 => {
            if let Some((len, ts)) = stamp
                && let Ok(mut guard) = ROUTE_CACHE.lock()
            {
                *guard = Some((path, len, ts, v[0]));
            }
            v[0]
        }
        Err(e) if e.kind()==std::io::ErrorKind::NotFound => 0,
        _=>4,
    }
}
pub(crate) fn save_ui_route(v:u8)->Result<(),String>{
    write_bytes(&local()?.join(r"WinDive/ui-route"),vec![v])
}
