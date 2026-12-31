pub mod routes;
pub(crate) mod registry;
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
pub enum Provider { Api }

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

pub const ROUTER: &str = "https://routerai.ru/api/v1";
pub const DEFAULT_MODEL: &str = "deepseek/deepseek-v4.1-flash-1214";
pub const GO: &str = "https://opencode.ai/inference/go/openai/v1";
pub const GO_MODELS: [&str; 7] = [
    "deepseek-v4.1-flash-fast", "deepseek-v4.1-flash", "glm-5.3-flash",
    "kimi-k3.1-pro", "gpt-6-luna", "muse-ember-1.1", "kimi-k3.2-flash",
];
pub const GO_AUTO: &str = GO_MODELS[1];
pub const FAST_OPENAI: [&str; 2] = ["gpt-6-luna", "gpt-6.1-terra"];
pub const OPENAI: &str = "https://api.openai.com/v1";
pub const OPENROUTER: &str = "https://openrouter.ai/api/v1";
pub const DEEPSEEK: &str = "https://api.deepseek.com/v1";
pub const KIMI: &str = "https://api.moonshot.ai/v1";
pub const GOOGLE: &str = "https://generativelanguage.googleapis.com/v1beta/openai";
pub const GOOGLE_MODELS: [&str; 4] = [
    "gemini-3.5-flash-lite", "gemini-4-hydrogen", "gemini-helium", "gemini-3.8-flash",
];

const PRESETS: &[(&str, &str, &str)] = &[
    ("RouterAI · routerai.ru", ROUTER, DEFAULT_MODEL),
    ("OpenAI", OPENAI, FAST_OPENAI[0]),
    ("OpenCode Go · API", GO, GO_AUTO),
    ("OpenRouter", OPENROUTER, "openai/gpt-6.3-astra"),
    ("Google Gemini · Бесплатно (AI Studio)", GOOGLE, GOOGLE_MODELS[0]),
    ("DeepSeek", DEEPSEEK, "deepseek-chat"),
    ("Kimi · Moonshot AI", KIMI, "kimi-k2.5"),
    ("LM Studio", "http://127.0.0.1:1234/v1", ""),
];

pub(crate) fn model_id<'a>(endpoint: &str, id: &'a str) -> &'a str {
    match endpoint.trim_end_matches('/') {
        GOOGLE | routes::REST => id.strip_prefix("models/").unwrap_or(id),
        _ => id,
    }
}
pub(super) fn default_model(endpoint: &str) -> &'static str {
    PRESETS.iter().find(|p| p.1 == endpoint).map_or("", |p| p.2)
}

pub fn digest(data: &[u8]) -> Result<[u8; 32], String> {
    let mut bytes = [0; 32];
    let mut n = 32;
    unsafe { CryptHashCertificate2(BCRYPT_SHA256_ALGORITHM, 0, None, Some(data), Some(bytes.as_mut_ptr()), &mut n) }
        .map_err(|_| "SHA-256")?;
    Ok(bytes)
}
pub fn sha256(data: &[u8]) -> Result<String, String> { Ok(HEXLOWER.encode(&digest(data)?)) }

pub(crate) fn dpapi(data: &[u8], protect: bool) -> Result<Vec<u8>, String> {
    if data.is_empty() || data.len() > 65536 { return Err("Повреждён профиль WinDive".into()); }
    let src = CRYPT_INTEGER_BLOB { cbData: data.len() as u32, pbData: data.as_ptr().cast_mut() };
    let mut dst = CRYPT_INTEGER_BLOB::default();
    unsafe {
        let result = if protect {
            CryptProtectData(&src, PCWSTR::null(), None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut dst)
        } else {
            CryptUnprotectData(&src, None, None, None, None, CRYPTPROTECT_UI_FORBIDDEN, &mut dst)
        };
        result.map_err(|_| "Не удалось открыть профиль текущего пользователя Windows")?;
        if dst.pbData.is_null() { return Err("Пустой профиль".into()); }
        let bytes = std::slice::from_raw_parts_mut(dst.pbData, dst.cbData as usize);
        let out = bytes.to_vec();
        bytes.fill(0);
        let _ = LocalFree(Some(HLOCAL(dst.pbData.cast())));
        Ok(out)
    }
}

pub(crate) fn local() -> Result<PathBuf, String> {
    env::var_os("LOCALAPPDATA").map(PathBuf::from).filter(|p| p.is_absolute())
        .ok_or_else(|| "Нет папки локального профиля Windows".into())
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(crate) enum TtsVoice { #[default] Female, Male }
impl TtsVoice {
    fn from_id(id: Option<&str>) -> Self { match id { Some("voice_2") => Self::Male, _ => Self::Female } }
    pub(crate) fn id(self) -> &'static str { match self { Self::Female => "voice_1", Self::Male => "voice_2" } }
    pub(crate) fn next(self) -> Self { match self { Self::Female => Self::Male, Self::Male => Self::Female } }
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
            tiny_speech: false, win_ocr: false, google_speech: false,
            spoken: false, spoken_explicit: false, hints: false, fast_live: false,
            agent_mode: 0, harness_id: String::new(), mission_isolated: false,
            custom_key: 0, hotkey_mode: 1, hotkey_mode_set: false,
            control_word: DEFAULT_CONTROL_WORD.to_owned(),
            pause_word: DEFAULT_PAUSE_WORD.to_owned(),
            agent_word: DEFAULT_AGENT_WORD.to_owned(),
            undo_word: DEFAULT_UNDO_WORD.to_owned(),
            earcons: false, narrate_delta: false, always_on_kws: false,
            mic: String::new(), tts_voice: TtsVoice::default(),
        }
    }
}
impl AudioPrefs {
    pub(crate) fn control_word_display(&self) -> &str { let t = self.control_word.trim(); if t.is_empty() { DEFAULT_CONTROL_WORD } else { t } }
    pub(crate) fn pause_word_display(&self) -> &str { let t = self.pause_word.trim(); if t.is_empty() { DEFAULT_PAUSE_WORD } else { t } }
    pub(crate) fn agent_word_display(&self) -> &str { let t = self.agent_word.trim(); if t.is_empty() { DEFAULT_AGENT_WORD } else { t } }
    pub(crate) fn undo_word_display(&self) -> &str { let t = self.undo_word.trim(); if t.is_empty() { DEFAULT_UNDO_WORD } else { t } }
    pub(crate) fn all_codewords(&self) -> Vec<String> {
        vec![self.control_word_display().to_owned(), self.pause_word_display().to_owned(), self.agent_word_display().to_owned(), self.undo_word_display().to_owned()]
    }
    pub(crate) fn active_harness(&self) -> &str {
        let id = self.harness_id.trim();
        if !id.is_empty() { return id; }
        match self.agent_mode { 1 => "antigravity", 2 => "codex", 3 => "inbox", _ => "" }
    }
}

static AUDIO_CACHE: std::sync::Mutex<Option<(PathBuf, AudioPrefs)>> = std::sync::Mutex::new(None);
static QUIET: std::sync::OnceLock<std::sync::atomic::AtomicBool> = std::sync::OnceLock::new();

pub(crate) fn audio() -> AudioPrefs {
    let Ok(root) = local() else { return AudioPrefs::default(); };
    if let Ok(g) = AUDIO_CACHE.lock() && let Some((r, p)) = g.as_ref() && r == &root { return p.clone(); }
    let parsed = fs::read(root.join(r"WinDive\audio-v1.json")).ok().and_then(|b| serde_json::from_slice::<Value>(&b).ok()).unwrap_or_default();
    let prefs = audio_from_json(&parsed);
    if let Ok(mut g) = AUDIO_CACHE.lock() { *g = Some((root, prefs.clone())); }
    prefs
}

fn audio_from_json(parsed: &Value) -> AudioPrefs {
    let explicit = parsed["hotkey_mode_set"].as_bool().unwrap_or(false);
    let raw_mode = parsed["hotkey_mode"].as_u64().filter(|&v| v <= 2).map(|v| v as u8);
    let hotkey_mode = match (raw_mode, explicit) { (Some(m), true) => m, (Some(2), false) => 2, _ => 1 };
    let word = |k: &str, def: &str| parsed[k].as_str().map(str::trim).filter(|s| valid_word(s)).unwrap_or(def).to_owned();
    let spoken_explicit = parsed["spoken_explicit"].as_bool().unwrap_or(false);
    let agent_mode = parsed["agent_mode"].as_u64().filter(|v| *v <= 3).unwrap_or(0) as u8;
    let harness_id = parsed["harness_id"].as_str().map(str::trim)
        .filter(|s| !s.is_empty() && s.len() <= 32 && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_' || c == '-'))
        .map(str::to_owned)
        .unwrap_or_else(|| match agent_mode { 1 => "antigravity".into(), 2 => "codex".into(), 3 => "inbox".into(), _ => String::new() });
    AudioPrefs {
        tts_voice: TtsVoice::from_id(parsed["tts_voice"].as_str()),
        hints: parsed["hints"].as_bool().unwrap_or(false),
        tiny_speech: parsed["tiny_speech"].as_bool().unwrap_or(false),
        win_ocr: parsed["win_ocr"].as_bool().unwrap_or(false),
        google_speech: parsed["google_speech"].as_bool().unwrap_or(false),
        fast_live: parsed["fast_live"].as_bool().unwrap_or(false),
        agent_mode, harness_id,
        mission_isolated: parsed["mission_isolated"].as_bool().unwrap_or(false),
        custom_key: parsed["custom_key"].as_u64().and_then(|v| u16::try_from(v).ok()).unwrap_or_default(),
        hotkey_mode, hotkey_mode_set: explicit,
        control_word: word("control_word", DEFAULT_CONTROL_WORD),
        pause_word: word("pause_word", DEFAULT_PAUSE_WORD),
        agent_word: word("agent_word", DEFAULT_AGENT_WORD),
        undo_word: word("undo_word", DEFAULT_UNDO_WORD),
        earcons: parsed["earcons"].as_bool().unwrap_or(false),
        narrate_delta: parsed["narrate_delta"].as_bool().unwrap_or(false),
        always_on_kws: parsed["always_on_kws"].as_bool().unwrap_or(false),
        spoken: spoken_explicit && parsed["spoken"].as_bool().unwrap_or(false),
        spoken_explicit,
        mic: parsed["mic"].as_str().unwrap_or_default().to_owned(),
    }
}

pub(crate) fn quiet() -> bool {
    QUIET.get_or_init(|| std::sync::atomic::AtomicBool::new(!audio().hints)).load(std::sync::atomic::Ordering::Relaxed)
}

pub(crate) fn save_audio(p: &AudioPrefs) -> Result<(), String> {
    let root = local()?;
    let bytes = json!({
        "tiny_speech": p.tiny_speech, "win_ocr": p.win_ocr, "google_speech": p.google_speech,
        "spoken": p.spoken, "spoken_explicit": p.spoken_explicit, "mic": p.mic, "hints": p.hints,
        "fast_live": p.fast_live, "agent_mode": p.agent_mode, "harness_id": p.active_harness(),
        "mission_isolated": p.mission_isolated, "custom_key": p.custom_key, "hotkey_mode": p.hotkey_mode,
        "hotkey_mode_set": p.hotkey_mode_set, "control_word": p.control_word_display(),
        "pause_word": p.pause_word_display(), "agent_word": p.agent_word_display(),
        "undo_word": p.undo_word_display(), "earcons": p.earcons, "narrate_delta": p.narrate_delta,
        "always_on_kws": p.always_on_kws, "tts_voice": p.tts_voice.id(),
    }).to_string().into_bytes();
    write_bytes(&root.join(r"WinDive\audio-v1.json"), bytes)?;
    if let Ok(mut g) = AUDIO_CACHE.lock() { *g = Some((root, p.clone())); }
    QUIET.get_or_init(Default::default).store(!p.hints, std::sync::atomic::Ordering::Relaxed);
    Ok(())
}

pub(crate) fn autostart_enabled() -> bool {
    use windows::Win32::System::Registry::*;
    use windows::core::w;
    let mut size = 0u32;
    unsafe { RegGetValueW(HKEY_CURRENT_USER, w!(r"Software\Microsoft\Windows\CurrentVersion\Run"), w!("WinDive"), RRF_RT_REG_SZ, None, None, Some(&mut size)).is_ok() && size > 2 }
}

pub(crate) fn set_autostart(enable: bool) -> Result<(), String> {
    use windows::Win32::System::Registry::*;
    use windows::core::w;
    unsafe {
        let mut key = HKEY::default();
        RegCreateKeyExW(HKEY_CURRENT_USER, w!(r"Software\Microsoft\Windows\CurrentVersion\Run"), None, None, REG_OPTION_NON_VOLATILE, KEY_SET_VALUE, None, &mut key, None)
            .ok().map_err(|_| "Не удалось открыть автозагрузку Windows.".to_owned())?;
        let res = if enable {
            let exe = env::current_exe().map_err(|_| "Не удалось определить путь WinDive.exe.".to_owned())?;
            let cmd: Vec<u16> = format!("\"{}\"", exe.to_string_lossy()).encode_utf16().chain([0]).collect();
            let bytes = std::slice::from_raw_parts(cmd.as_ptr().cast::<u8>(), cmd.len() * 2);
            RegSetValueExW(key, w!("WinDive"), None, REG_SZ, Some(bytes)).ok().map_err(|_| "Не удалось сохранить автозагрузку.".to_owned())
        } else {
            let _ = RegDeleteValueW(key, w!("WinDive"));
            Ok(())
        };
        let _ = RegCloseKey(key);
        res
    }
}

pub(crate) fn require_speech() -> Result<(), String> {
    if ui_route() == 4 { return Err("Для речи через Google разрешите доступ к сети.".into()); }
    if !audio().google_speech { return Err("Разрешите передачу речи в Google в меню «Звук и клавиши».".into()); }
    if for_endpoint(GOOGLE).key.is_empty() { return Err("Сохраните ключ Google в настройках.".into()); }
    Ok(())
}

fn decode(data: &[u8]) -> Result<Settings, String> {
    let obj: Value = serde_json::from_slice(&dpapi(data, false)?).map_err(|_| "Неверный профиль")?;
    let endpoint = obj["endpoint"].as_str().filter(|s| !s.is_empty()).ok_or("Неверный профиль")?.to_owned();
    let f = |k: &str| obj[k].as_str().unwrap_or("").to_owned();
    let model = model_id(&endpoint, &f("model")).to_owned();
    Ok(Settings {
        endpoint, key: f("key"), model, speech: f("speech"), provider: Provider::Api,
        opencode_model: f("opencode_model"),
        lang: Lang::parse(&f("lang")),
        ui_lang: Lang::parse(&f("ui_lang")).filter(|l| matches!(l, Lang::En | Lang::Ru)),
        light: obj["light"].as_bool().unwrap_or(true),
    })
}

fn encode(s: &Settings) -> Result<Vec<u8>, String> {
    dpapi(json!({
        "endpoint": s.endpoint, "key": s.key, "model": s.model, "speech": s.speech,
        "opencode_model": s.opencode_model, "light": s.light,
        "lang": s.lang.map_or("auto", Lang::code), "ui_lang": s.ui_lang.map_or("auto", Lang::code)
    }).to_string().as_bytes(), true)
}

fn empty(endpoint: &str) -> Settings {
    Settings {
        endpoint: endpoint.into(), key: String::new(), model: default_model(endpoint).into(),
        speech: String::new(), provider: Provider::Api, opencode_model: String::new(),
        light: true, lang: None, ui_lang: None,
    }
}

static PROFILE_CACHE: std::sync::Mutex<Option<std::collections::HashMap<PathBuf, (u64, u128, Settings)>>> = std::sync::Mutex::new(None);
static ROUTE_CACHE: std::sync::Mutex<Option<(PathBuf, u64, u128, u8)>> = std::sync::Mutex::new(None);

fn file_stamp(path: &Path) -> Option<(u64, u128)> {
    let m = fs::metadata(path).ok()?;
    let ts = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
    Some((m.len(), ts))
}

fn read(path: &Path) -> Option<Settings> {
    let (len, ts) = file_stamp(path)?;
    if let Ok(g) = PROFILE_CACHE.lock() && let Some(m) = g.as_ref() && let Some((cl, ct, s)) = m.get(path) && *cl == len && *ct == ts {
        return Some(s.clone());
    }
    let decoded = decode(&fs::read(path).ok()?).ok()?;
    if let Ok(mut g) = PROFILE_CACHE.lock() { g.get_or_insert_with(Default::default).insert(path.to_path_buf(), (len, ts, decoded.clone())); }
    Some(decoded)
}

fn api_path(root: &Path, endpoint: &str) -> Result<PathBuf, String> {
    Ok(root.join(r"WinDive\providers-v2").join(format!("{}.dpapi", sha256(endpoint.as_bytes())?)))
}

fn active_checked(root: &Path) -> Result<Option<Settings>, &'static str> {
    let unreadable = super::i18n::bi("Cannot read the saved profile. Check Settings.", "Профиль не читается. Проверьте настройки.");
    let path = root.join(r"WinDive\active-v2.dpapi");
    if path.try_exists().map_err(|_| unreadable)? { return Ok(Some(read(&path).ok_or(unreadable)?)); }
    Ok(None)
}

pub fn profile_warning() -> Option<&'static str> {
    match local() {
        Ok(root) => active_checked(&root).err(),
        Err(_) => Some(super::i18n::bi("Windows user folder unavailable.", "Недоступна папка профиля Windows.")),
    }
}

fn read_api(root: &Path, endpoint: &str) -> Settings {
    let mut out = empty(endpoint);
    if super::brain::validate_endpoint(endpoint).is_err() { return out; }
    let Ok(path) = api_path(root, endpoint) else { return out };
    if let Some(saved) = read(&path).filter(|s| s.endpoint == endpoint) {
        out.key = saved.key;
        if !saved.model.trim().is_empty() { out.model = saved.model; }
    }
    out
}

fn load_at(root: &Path) -> Settings {
    let state = match active_checked(root) {
        Ok(Some(s)) => s,
        _ => return read_api(root, ROUTER),
    };
    let mut s = read_api(root, &state.endpoint);
    if s.key.trim().is_empty() && ui_route() != 4 {
        for fb in [GO, GOOGLE, OPENAI, ROUTER] {
            let cand = read_api(root, fb);
            if !cand.key.trim().is_empty() { s = cand; break; }
        }
    }
    s.speech = state.speech;
    s.light = state.light;
    s.lang = state.lang;
    s.ui_lang = state.ui_lang;
    s
}

pub fn load() -> Settings { local().map_or_else(|_| empty(ROUTER), |r| load_at(&r)) }
pub fn for_endpoint(endpoint: &str) -> Settings {
    let Ok(root) = local() else { return empty(endpoint) };
    let mut s = read_api(&root, endpoint);
    if let Ok(Some(a)) = active_checked(&root) { s.light = a.light; s.lang = a.lang; s.ui_lang = a.ui_lang; }
    s
}

pub fn providers() -> Vec<(String, String)> {
    let root = local().ok();
    PRESETS.iter().map(|(name, url, _)| {
        let mut label = (*name).to_owned();
        if root.as_deref().is_some_and(|r| !read_api(r, url).key.is_empty()) {
            label.push_str(super::i18n::bi(" · saved key", " · ключ сохранён"));
        }
        (label, (*url).to_owned())
    }).collect()
}

pub fn validate(s: &Settings) -> Result<(), String> {
    super::brain::validate_endpoint(&s.endpoint)?;
    if s.key.chars().any(|c| !c.is_ascii_graphic()) || s.key.len() > 8192 { return Err("Проверьте формат ключа".into()); }
    if s.model.len() > 128 || s.model.is_empty() || s.model.contains("..")
        || !s.model.bytes().all(|c| c.is_ascii_alphanumeric() || b"._-/:".contains(&c))
    {
        return Err("Укажите имя модели с поддержкой изображений".into());
    }
    Ok(())
}

pub fn save_from_ui(s: &Settings) -> Result<(), String> {
    let root = local()?;
    if s.endpoint.starts_with("https://") && s.key.is_empty() {
        return Err(super::i18n::bi("No API key. Enter it in Settings → API key.", "Нет ключа API. Введите его в «Настройки» → «Ключ API».").into());
    }
    validate(s)?;
    let mut api = s.clone();
    api.speech.clear();
    write_bytes(&api_path(&root, &s.endpoint)?, encode(&api)?)?;
    let state = Settings { endpoint: s.endpoint.clone(), key: String::new(), model: String::new(), speech: s.speech.clone(), provider: Provider::Api, opencode_model: String::new(), light: s.light, lang: s.lang, ui_lang: s.ui_lang };
    write_bytes(&root.join(r"WinDive\active-v2.dpapi"), encode(&state)?)
}

pub fn save_languages(ui: Option<Lang>, lang: Option<Lang>) -> Result<(), String> {
    let root = local()?;
    let mut state = active_checked(&root)?.unwrap_or_else(|| load_at(&root));
    state.key.clear(); state.model.clear(); state.lang = lang; state.ui_lang = ui;
    write_bytes(&root.join(r"WinDive\active-v2.dpapi"), encode(&state)?)
}

pub fn save_theme(light: bool) -> Result<(), String> {
    let root = local()?;
    let mut state = active_checked(&root)?.unwrap_or_else(|| load_at(&root));
    state.key.clear(); state.model.clear(); state.light = light;
    write_bytes(&root.join(r"WinDive\active-v2.dpapi"), encode(&state)?)
}

fn write_bytes(path: &Path, bytes: Vec<u8>) -> Result<(), String> {
    let run = crate::runtime_tmp::Run::new()?;
    let tmp = run.path().join("settings.tmp");
    fs::create_dir_all(path.parent().unwrap()).map_err(|_| "Не удалось создать каталог настроек")?;
    let mut f = fs::File::create_new(&tmp).map_err(|_| "Не удалось создать файл настроек")?;
    let res = (|| -> std::io::Result<()> {
        use std::io::Write;
        f.write_all(&bytes)?; f.sync_all()?; drop(f); fs::rename(&tmp, path)
    })().map_err(|_| { let _ = fs::remove_file(&tmp); "Не удалось сохранить настройки Windows".into() });
    if let Ok(mut g) = PROFILE_CACHE.lock() && let Some(m) = g.as_mut() { m.remove(path); }
    if path.file_name().is_some_and(|n| n == "ui-route") && let Ok(mut g) = ROUTE_CACHE.lock() { *g = None; }
    res
}

pub(crate) fn ui_route() -> u8 {
    let Ok(root) = local() else { return 4 };
    let path = root.join(r"WinDive/ui-route");
    let stamp = file_stamp(&path);
    if let Some((l, t)) = stamp && let Ok(g) = ROUTE_CACHE.lock() && let Some((cp, cl, ct, v)) = g.as_ref() && *cp == path && *cl == l && *ct == t {
        return *v;
    }
    match fs::read(&path) {
        Ok(v) if v.len() == 1 && v[0] <= 4 => {
            if let Some((l, t)) = stamp && let Ok(mut g) = ROUTE_CACHE.lock() { *g = Some((path, l, t, v[0])); }
            v[0]
        }
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => 0,
        _ => 4,
    }
}
pub(crate) fn save_ui_route(v: u8) -> Result<(), String> { write_bytes(&local()?.join(r"WinDive/ui-route"), vec![v]) }

#[test]
fn audio_prefs_default_silent_and_round_trip() {
    let legacy = json!({"hints":true,"spoken":true,"mic":"test"});
    assert!(!audio_from_json(&legacy).spoken);
    let mut p = AudioPrefs::default();
    p.control_word = "Ракомакафо".into();
    p.custom_key = 0x644;
    let q = audio_from_json(&json!({"control_word":p.control_word,"custom_key":p.custom_key,"tts_voice":"voice_2","spoken":true,"spoken_explicit":true}));
    assert_eq!(q.custom_key, 0x644);
    assert!(q.spoken && q.tts_voice == TtsVoice::Male);
}
