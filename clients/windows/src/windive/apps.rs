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
        if let Some(root) = std::env::var_os("SystemRoot") {
            for (aliases, rel) in [
                (&["notepad", "блокнот"][..], r"System32\notepad.exe"),
                (&["calc", "калькулятор"][..], r"System32\calc.exe"),
                (&["mspaint", "рисование", "paint"][..], r"System32\mspaint.exe"),
                (&["explorer", "проводник"][..], r"explorer.exe"),
            ] {
                let p = PathBuf::from(&root).join(rel);
                if p.is_file() {
                    let s = p.display().to_string();
                    for &alias in aliases {
                        apps.insert(alias.to_owned(), s.clone());
                    }
                }
            }
        }

        // Register default Windows browser (e.g. Chrome or Edge) under Russian/English aliases.
        if let Some(browser) = detect_default_browser(&apps) {
            apps.insert("браузер".into(), browser.clone());
            apps.entry("browser".into()).or_insert(browser);
        }
        for (alias, stem) in [
            ("хром", "chrome"),
            ("гугл хром", "chrome"),
            ("эдж", "msedge"),
            ("ворд", "winword"),
            ("эксель", "excel"),
            ("таблица символов", "charmap"),
            ("таблицу символов", "charmap"),
            ("телеграм", "telegram"),
        ] {
            if let Some(path) = apps.get(stem).cloned() {
                apps.entry(alias.into()).or_insert(path);
            }
        }

        freefall_windows::win::input::set_apps(apps);
    });
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn shortcut_expands_standard_roots_only() {
        let expected = PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"system32\charmap.exe");
        for raw in [
            r"%windir%\system32\charmap.exe",
            r#""%SYSTEMROOT%\system32\charmap.exe""#,
        ] {
            assert_eq!(shortcut_target(raw).unwrap(), expected);
        }
        for raw in [
            r"%PATH%\app.exe",
            r"%windir%\\server\share\app.exe",
            r"%windir%\..\app.exe",
            r"%windir%\D:\app.exe",
            r"%windir%\%UNKNOWN%\app.exe",
            r#""%windir%\system32\charmap.exe" /arg"#,
        ] {
            assert!(shortcut_target(raw).is_none(), "{raw}");
        }
        assert!(!is_valid_exe(Path::new("//server/share/app.exe")));
    }

    #[test]
    fn character_map_shortcut_resolves_without_launching() {
        let root = PathBuf::from(std::env::var_os("ProgramData").unwrap())
            .join(r"Microsoft\Windows\Start Menu\Programs\Accessories\System Tools");
        if !root.join("Character Map.lnk").is_file() {
            return; // Optional Windows accessory, absent on some runners.
        }
        let mut apps = Map::new();
        // SAFETY: initialize this test thread for ShellLink and balance the successful call.
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
        menu(&mut apps, &root, 1);
        unsafe { CoUninitialize() };
        let path = &apps["character map"];
        assert!(path.to_ascii_lowercase().ends_with(r"\system32\charmap.exe"));
        assert_eq!(apps["charmap"], *path);
    }

    #[test]
    fn matching_targets_coalesce_and_distinct_targets_stay_ambiguous() {
        let root = PathBuf::from(std::env::var_os("SystemRoot").unwrap());
        let mut apps = Map::new();
        let first = root.join(r"System32\notepad.exe");
        let second = root.join("explorer.exe");
        for file in [&first, &first] {
            add(&mut apps, file, Some("Test".into()));
        }
        assert!(!apps["test"].is_empty());
        add(&mut apps, &second, Some("TEST".into()));
        add(&mut apps, &first, Some("test".into()));
        assert!(apps["test"].is_empty());
    }

    #[test]
    fn extracts_quoted_and_unquoted_browser_commands() {
        let notepad = std::path::PathBuf::from(std::env::var_os("SystemRoot").unwrap()).join(r"System32\notepad.exe");
        let s = notepad.display().to_string();
        assert_eq!(
            extract_exe_from_command(&format!("\"{s}\" --single-argument %1")).as_deref(),
            Some(s.as_str())
        );
        assert_eq!(
            extract_exe_from_command(&format!("{s} %1")).as_deref(),
            Some(s.as_str())
        );
        assert!(extract_exe_from_command(r"\\server\share\app.exe").is_none());
    }
}
