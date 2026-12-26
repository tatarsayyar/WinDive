use std::{
    collections::BTreeMap,
    path::{Component, Path, PathBuf, Prefix},
    sync::OnceLock,
};
use windows::{
    Win32::{
        Foundation::RPC_E_CHANGED_MODE,
        System::{
            Com::{
                CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize,
                IPersistFile, STGM_READ,
            },
            Registry::*,
        },
        UI::Shell::{IShellLinkW, SLGP_RAWPATH, ShellLink},
    },
    core::{Interface, PCWSTR, PWSTR, w},
};
type Map = BTreeMap<String, String>;

fn is_valid_exe(path: &Path) -> bool {
    let Some(value) = path.to_str() else { return false };
    path.is_absolute()
        && matches!(path.components().next(), Some(Component::Prefix(p)) if matches!(p.kind(), Prefix::Disk(_)))
        && value.to_lowercase().ends_with(".exe")
        && path.is_file()
}

// SLGP_RAWPATH can return e.g. %windir%\system32\charmap.exe. Expand only a
// known leading directory, never a command line, arbitrary variable or UNC path.
fn shortcut_target(raw: &str) -> Option<PathBuf> {
    let raw = raw.trim();
    let raw = if let Some(quoted) = raw.strip_prefix('"') {
        quoted.strip_suffix('"')?
    } else {
        raw
    };
    if raw.contains('"') {
        return None;
    }
    let Some(input) = raw.strip_prefix('%') else {
        return Some(PathBuf::from(raw));
    };
    let (name, tail) = input.split_once('%')?;
    let key = match name.to_ascii_lowercase().as_str() {
        "windir" | "systemroot" => "SystemRoot",
        "programfiles" => "ProgramFiles",
        "programfiles(x86)" => "ProgramFiles(x86)",
        "programw6432" => "ProgramW6432",
        "localappdata" => "LOCALAPPDATA",
        "appdata" => "APPDATA",
        "programdata" => "ProgramData",
        "userprofile" => "USERPROFILE",
        _ => return None,
    };
    let tail = tail.strip_prefix(['\\', '/'])?;
    if tail.is_empty()
        || tail.contains(['%', ':'])
        || !Path::new(tail).components().all(|c| matches!(c, Component::Normal(_)))
    {
        return None;
    }
    Some(PathBuf::from(std::env::var_os(key)?).join(tail))
}

fn add(map: &mut Map, path: &Path, label: Option<String>) {
    if !is_valid_exe(path) {
        return;
    }
    let Some(value) = path.to_str() else { return };
    let stem = path.file_stem().unwrap().to_string_lossy().to_lowercase();
    if matches!(
        stem.as_str(),
        "cmd"
            | "powershell"
            | "powershell_ise"
            | "pwsh"
            | "wt"
            | "windowsterminal"
            | "wscript"
            | "cscript"
            | "mshta"
            | "regedit"
            | "rundll32"
            | "msiexec"
            | "regsvr32"
            | "windive"
            | "freefallopenai"
    ) || stem.starts_with("unins")
    {
        return;
    }
    for name in [Some(stem), label].into_iter().flatten() {
        let slot = map.entry(name.to_lowercase()).or_insert_with(|| value.to_owned());
        if !slot.eq_ignore_ascii_case(value) {
            slot.clear()
        }
    }
}

fn reg_string(hive: HKEY, subkey: &str, value_name: Option<&str>) -> Option<String> {
    let sub: Vec<u16> = subkey.encode_utf16().chain([0]).collect();
    let val: Option<Vec<u16>> = value_name.map(|s| s.encode_utf16().chain([0]).collect());
    let mut data = [0u16; 2048];
    let mut bytes = (data.len() * 2) as u32;
    // SAFETY: read-only Windows registry query into stack buffer.
    let ok = unsafe {
        RegGetValueW(
            hive,
            PCWSTR(sub.as_ptr()),
            val.as_ref().map_or(PCWSTR::null(), |v| PCWSTR(v.as_ptr())),
            RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
            None,
            Some(data.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
        .is_ok()
    };
    if !ok || bytes < 2 {
        return None;
    }
    let s = String::from_utf16_lossy(&data[..(bytes as usize / 2)]);
    Some(s.trim_end_matches('\0').to_owned())
}

fn extract_exe_from_command(cmd: &str) -> Option<String> {
    let trimmed = cmd.trim();
    let candidate = if let Some(rest) = trimmed.strip_prefix('"') {
        rest.split_once('"')?.0
    } else {
        let lower = trimmed.to_ascii_lowercase();
        let idx = lower.find(".exe")?;
        &trimmed[..idx + 4]
    };
    let path = Path::new(candidate.trim());
    is_valid_exe(path).then(|| candidate.trim().to_owned())
}

fn detect_default_browser(apps: &Map) -> Option<String> {
    if let Some(prog_id) = reg_string(
        HKEY_CURRENT_USER,
        r"Software\Microsoft\Windows\Shell\Associations\UrlAssociations\https\UserChoice",
        Some("ProgId"),
    ) && !prog_id.is_empty()
    {
        for (hive, subkey) in [
            (HKEY_CLASSES_ROOT, format!(r"{prog_id}\shell\open\command")),
            (
                HKEY_LOCAL_MACHINE,
                format!(r"SOFTWARE\Classes\{prog_id}\shell\open\command"),
            ),
        ] {
            if let Some(cmd) = reg_string(hive, &subkey, None)
                && let Some(exe) = extract_exe_from_command(&cmd)
            {
                return Some(exe);
            }
        }
    }
    for candidate in ["chrome", "msedge", "firefox", "browser"] {
        if let Some(path) = apps.get(candidate)
            && !path.is_empty()
        {
            return Some(path.clone());
        }
    }
    for fallback in [
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
    ] {
        if is_valid_exe(Path::new(fallback)) {
            return Some(fallback.to_owned());
        }
    }
    None
}

fn paths(map: &mut Map, hive: HKEY) {
    unsafe {
        let mut root = HKEY::default();
        if RegOpenKeyExW(
            hive,
            w!(r"SOFTWARE\Microsoft\Windows\CurrentVersion\App Paths"),
            None,
            KEY_READ,
            &mut root,
        )
        .is_err()
        {
            return;
        }
        for i in 0..4096 {
            let mut name = [0u16; 512];
            let mut n = 511;
            if RegEnumKeyExW(root, i, Some(PWSTR(name.as_mut_ptr())), &mut n, None, None, None, None).is_err() {
                break;
            }
            let mut data = [0u16; 4096];
            let mut bytes = 8192;
            if RegGetValueW(
                root,
                PCWSTR(name.as_ptr()),
                PCWSTR::null(),
                RRF_RT_REG_SZ | RRF_RT_REG_EXPAND_SZ,
                None,
                Some(data.as_mut_ptr().cast()),
                Some(&mut bytes),
            )
            .is_ok()
            {
                let text = String::from_utf16_lossy(&data[..bytes as usize / 2]);
                add(map, Path::new(text.trim_end_matches('\0').trim_matches('"')), None);
            }
        }
        let _ = RegCloseKey(root);
    }
}

fn menu(map: &mut Map, dir: &Path, depth: u8) {
    if depth == 0 {
        return;
    }
    let Ok(files) = std::fs::read_dir(dir) else { return };
    for file in files.flatten() {
        let path = file.path();
        if path.is_symlink() {
            continue;
        }
        if path.is_dir() {
            menu(map, &path, depth - 1);
            continue;
        }
        if !path.extension().is_some_and(|s| s.eq_ignore_ascii_case("lnk")) {
            continue;
        }
        // Inspect the raw target without resolving offline UNC paths or executing shortcuts.
        unsafe {
            let Ok(link): Result<IShellLinkW, _> = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) else {
                continue;
            };
            let Ok(file) = link.cast::<IPersistFile>() else {
                continue;
            };
            let wide: Vec<u16> = path.as_os_str().to_string_lossy().encode_utf16().chain([0]).collect();
            if file.Load(PCWSTR(wide.as_ptr()), STGM_READ).is_err() {
                continue;
            }
            let mut data = [0u16; 2048];
            if link
                .GetPath(&mut data, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)
                .is_err()
            {
                continue;
            }
            let Some(end) = data.iter().position(|&c| c == 0) else {
                continue;
            };
            let Ok(raw) = String::from_utf16(&data[..end]) else {
                continue;
            };
            if let Some(target) = shortcut_target(&raw) {
                add(map, &target, path.file_stem().map(|s| s.to_string_lossy().into_owned()));
            }
        }
    }
}

pub fn init() {
    static ONCE: OnceLock<()> = OnceLock::new();
    ONCE.get_or_init(|| {
        // IShellLinkW is an STA object; initialize STA when running on a fresh thread.
        let sta_owned = unsafe {
            let hr = CoInitializeEx(None, COINIT_APARTMENTTHREADED);
            hr.is_ok() && hr != RPC_E_CHANGED_MODE
        };
        let mut apps = Map::new();
        for hive in [HKEY_LOCAL_MACHINE, HKEY_CURRENT_USER] {
            paths(&mut apps, hive)
        }
        for root in ["APPDATA", "ProgramData"] {
            if let Some(p) = std::env::var_os(root) {
                menu(
                    &mut apps,
                    &PathBuf::from(p).join(r"Microsoft\Windows\Start Menu\Programs"),
                    6,
                )
            }
        }
        if sta_owned {
            unsafe {
                CoUninitialize();
            }
        }
        apps.retain(|_, value| !value.is_empty());

        // Restore curated Windows core apps so duplicate Start Menu shortcuts
        // can never blank them out.
        apps.extend(crate::platform::win::input::system_apps().clone());

        let default_browser = detect_default_browser(&apps);
        register_aliases(&mut apps);
        if let Some(browser) = default_browser {
            apps.insert("браузер".into(), browser.clone());
            apps.insert("browser".into(), browser);
        }
        crate::platform::win::input::set_apps(apps);
    });
}

struct App {
    exe: &'static str,
    aliases: &'static [&'static str],
    browser: bool,
}

impl App {
    fn stem(&self) -> &'static str {
        self.exe.trim_end_matches(".exe")
    }
}

const fn app(exe: &'static str, aliases: &'static [&'static str]) -> App {
    App {
        exe,
        aliases,
        browser: false,
    }
}

const fn browser(exe: &'static str, aliases: &'static [&'static str]) -> App {
    App {
        exe,
        aliases,
        browser: true,
    }
}

// One mapping for the installer index, native window tools and launch verification.
const APPS: &[App] = &[
    app("codex.exe", &["кодекс", "codex desktop", "кодекс десктоп"]),
    app("chatgpt.exe", &["чат джипити", "чат гпт", "чат gpt", "чат джи пи ти"]),
    app("antigravity.exe", &["антигравити", "антигравитация"]),
    app("code.exe", &["vs code", "vscode", "visual studio code"]),
    app("notepad.exe", &["блокнот", "блок нот", "блок-нот"]),
    app(
        "calc.exe",
        &[
            "калькулятор",
            "calculator",
            "calculator.exe",
            "calculatorapp.exe",
            "win32calc.exe",
        ],
    ),
    app("mspaint.exe", &["paint", "рисование", "пейнт"]),
    app("explorer.exe", &["проводник", "проводнике", "file explorer"]),
    app("winword.exe", &["ворд", "word", "microsoft word"]),
    app("excel.exe", &["эксель", "microsoft excel"]),
    app("charmap.exe", &["таблица символов", "таблицу символов"]),
    app("telegram.exe", &["телеграм", "телеграмм", "телеграме", "телегу", "телега"]),
    browser("chrome.exe", &["хром", "гугл хром", "гугл", "хроме", "google chrome"]),
    browser("msedge.exe", &["эдж", "эджи", "edge", "microsoft edge"]),
    browser("firefox.exe", &["firefox", "mozilla firefox", "фаерфокс", "лису"]),
    browser("brave.exe", &["brave", "брейв"]),
    browser("opera.exe", &["opera", "оперу", "опера"]),
    browser("vivaldi.exe", &["vivaldi", "вивальди"]),
    browser("browser.exe", &["яндекс браузер", "яндекс", "yandex browser"]),
];

fn lookup(name: &str) -> Option<&'static App> {
    let name = name.trim().to_lowercase();
    APPS.iter()
        .find(|a| name == a.exe || (name == a.stem() && name != "browser") || a.aliases.contains(&name.as_str()))
}
pub(crate) fn alias(name: &str) -> Option<&'static str> {
    lookup(name).map(|a| a.exe)
}
pub(crate) fn is_browser_exe(image: &str) -> bool {
    let name = image.rsplit(['/', '\\']).next().unwrap_or_default();
    APPS.iter().any(|a| a.browser && a.exe.eq_ignore_ascii_case(name))
}
#[cfg(any(test, feature="desktop-lab"))]
pub(crate) fn is_calc_exe(image: &str) -> bool {
    alias(image.rsplit(['/', '\\']).next().unwrap_or_default()) == Some("calc.exe")
}

fn register_aliases(apps: &mut Map) {
    for app in APPS {
        // A shortcut's label alone must never remap Codex to ChatGPT, etc.
        let path = apps
            .get(app.stem())
            .filter(|p| {
                p.rsplit(['/', '\\'])
                    .next()
                    .is_some_and(|file| alias(file) == Some(app.exe))
            })
            .cloned();
        for name in app.aliases.iter().copied().chain([app.stem(), app.exe]) {
            if let Some(path) = &path {
                apps.insert(name.to_owned(), path.clone());
            } else {
                apps.remove(name);
            }
        }
    }
}

pub(crate) fn system_apps() -> Map {
    let mut apps = Map::new();
    if let Some(root) = std::env::var_os("SystemRoot") {
        for a in APPS {
            let directory = match a.exe {
                "notepad.exe" | "mspaint.exe" | "calc.exe" => "System32",
                "explorer.exe" => "",
                _ => continue,
            };
            let path = Path::new(&root).join(directory).join(a.exe);
            if is_valid_exe(&path) {
                for name in a.aliases.iter().copied().chain([a.stem(), a.exe]) {
                    apps.insert(name.to_owned(), path.display().to_string());
                }
            }
        }
    }
    apps
}

pub(crate) fn package_family(pid: u32) -> Option<String> {
    use windows::Win32::{
        Foundation::{CloseHandle, HANDLE},
        System::Threading::{OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
    };
    #[link(name = "kernel32")]
    unsafe extern "system" {
        fn GetPackageFamilyName(process: HANDLE, length: *mut u32, name: *mut u16) -> i32;
    }
    let mut name = [0u16; 128];
    let mut length = name.len() as u32;
    // SAFETY: read-only query on the owning process. Windows supplies the
    // installed package identity independently of the user's install drive.
    let result = unsafe {
        let process = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, pid).ok()?;
        let result = GetPackageFamilyName(process, &mut length, name.as_mut_ptr());
        let _ = CloseHandle(process);
        result
    };
    if result != 0 {
        return None;
    }
    String::from_utf16(&name[..name.iter().position(|&c| c == 0)?]).ok()
}

pub(crate) fn target_image(target: &str, image: &str, family: impl FnOnce() -> Option<String>) -> bool {
    let Some(file) = Path::new(image).file_name().and_then(|s| s.to_str()) else {
        return false;
    };
    let Some(expected_exe) = alias(target) else {
        return false;
    };
    if alias(file) != Some(expected_exe) {
        return false;
    }
    let expected = match expected_exe {
        "notepad.exe" => "Microsoft.WindowsNotepad_8wekyb3d8bbwe",
        "calc.exe" => "Microsoft.WindowsCalculator_8wekyb3d8bbwe",
        "mspaint.exe" => "Microsoft.Paint_8wekyb3d8bbwe",
        "explorer.exe" => return false, // shell: only allow the registered, exact path
        _ => return true,
    };
    if let Some(root) = std::env::var_os("SystemRoot").map(std::path::PathBuf::from)
        && root.is_absolute()
        && (root
            .join("System32")
            .join(file)
            .to_string_lossy()
            .eq_ignore_ascii_case(image)
            || expected_exe == "notepad.exe" && root.join(file).to_string_lossy().eq_ignore_ascii_case(image))
    {
        return true;
    }
    family().is_some_and(|actual| actual.eq_ignore_ascii_case(expected))
}

#[test]
fn aliases_do_not_confuse_shells_or_electron_with_chromium() {
    assert_eq!(alias("Кодекс"), Some("codex.exe"));
    assert_eq!(alias("ChatGPT.exe"), Some("chatgpt.exe"));
    assert_ne!(alias("кодекс"), alias("чат гпт"));
    assert_eq!(alias("Антигравити"), Some("antigravity.exe"));
    assert_eq!(alias("CalculatorApp.exe"), Some("calc.exe"));
    for app in APPS {
        assert_eq!(alias(app.exe), Some(app.exe));
        for name in app.aliases {
            assert_eq!(alias(name), Some(app.exe));
        }
    }
    for name in [
        "Code.exe",
        "Codex.exe",
        "ChatGPT.exe",
        "Antigravity.exe",
        "fakechrome.exe",
    ] {
        assert!(!is_browser_exe(name));
    }
    for name in [r"C:\Apps\CHROME.EXE", "firefox.exe", "msedge.exe", "brave.exe"] {
        assert!(is_browser_exe(name));
    }
}

#[test]
fn launcher_aliases_require_the_target_executable() {
    let mut apps = Map::from([
        ("codex".into(), r"C:\example\ChatGPT.exe".into()),
        ("кодекс".into(), r"C:\example\ChatGPT.exe".into()),
        ("chatgpt".into(), r"C:\example\ChatGPT.exe".into()),
    ]);
    register_aliases(&mut apps);
    assert!(!apps.contains_key("codex"));
    assert!(!apps.contains_key("кодекс"));
    assert_eq!(apps["чат гпт"], r"C:\example\ChatGPT.exe");
    assert!(is_calc_exe(r"C:\apps\CalculatorApp.exe"));
    assert!(!is_calc_exe("calculator-helper.exe"));
}
