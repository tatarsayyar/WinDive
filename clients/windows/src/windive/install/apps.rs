//! Windows "Installed apps". Never infer a deletion target from registry data.
use super::*;
use std::os::windows::{ffi::OsStrExt, fs::OpenOptionsExt, io::AsRawHandle};
use windows::{
    Win32::{
        Foundation::{ERROR_FILE_NOT_FOUND, ERROR_SUCCESS, HANDLE},
        Storage::FileSystem::{
            FILE_DISPOSITION_FLAG_DELETE, FILE_DISPOSITION_FLAG_POSIX_SEMANTICS, FILE_DISPOSITION_INFO_EX,
            FileDispositionInfoEx, MOVEFILE_DELAY_UNTIL_REBOOT, MoveFileExW, SetFileInformationByHandle,
        },
        System::Registry::*,
        UI::{Shell::IsUserAnAdmin, WindowsAndMessaging::*},
    },
    core::PCWSTR,
};

const ENTRY: &str = r"SOFTWARE\Microsoft\Windows\CurrentVersion\Uninstall\WinDive.Live";
const CANNOT: &str = "Не удалось обновить запись WinDive в списке приложений Windows.";
const REMOVE: &str = "Закройте WinDive и повторите удаление из списка приложений Windows.";
struct Key(HKEY);
impl Drop for Key {
    fn drop(&mut self) {
        unsafe {
            let _ = RegCloseKey(self.0);
        }
    }
}
fn path_ok(exe: &Path) -> bool {
    exe.parent()
        .and_then(|d| fs::symlink_metadata(d).ok())
        .is_some_and(|m| m.is_dir() && m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0)
        && existing(exe, 48 * 1024 * 1024, EXE_BUSY) == Ok(true)
}
fn value(root: HKEY, name: &str, field: &str) -> Option<String> {
    let mut buf = [0u16; 2048];
    let mut bytes = size_of_val(&buf) as u32;
    let code = unsafe {
        RegGetValueW(
            root,
            &HSTRING::from(name),
            &HSTRING::from(field),
            RRF_RT_REG_SZ,
            None,
            Some(buf.as_mut_ptr().cast()),
            Some(&mut bytes),
        )
    };
    if code != ERROR_SUCCESS {
        return None;
    }
    Some(String::from_utf16_lossy(&buf[..buf.iter().position(|c| *c == 0)?]))
}
fn uninstall_command(exe: &Path) -> String {
    format!("\"{}\" --uninstall", exe.display())
}
fn matches(root: HKEY, key: &str, exe: &Path) -> bool {
    value(root, key, "UninstallString").is_some_and(|cmd| cmd.eq_ignore_ascii_case(&uninstall_command(exe)))
}
fn register(root: HKEY, name: &str, exe: &Path, version: &str) -> Result<(), String> {
    if !path_ok(exe) {
        return Err(EXE_BUSY.into());
    }
    let dir = exe.parent().ok_or(CANNOT)?;
    let size = fs::metadata(exe).map_err(|_| CANNOT)?.len().div_ceil(1024) as u32;
    let mut raw = HKEY::default();
    // SAFETY: 64-bit process, fixed product subkey. Values are copied synchronously.
    unsafe {
        RegCreateKeyExW(
            root,
            &HSTRING::from(name),
            None,
            PCWSTR::null(),
            REG_OPTION_NON_VOLATILE,
            KEY_SET_VALUE,
            None,
            &mut raw,
            None,
        )
        .ok()
        .map_err(|_| CANNOT)?;
        let key = Key(raw);
        let set = |n: &str, ty, bytes: &[u8]| {
            RegSetValueExW(key.0, &HSTRING::from(n), None, ty, Some(bytes))
                .ok()
                .map_err(|_| CANNOT)
        };
        for (n, v) in [
            ("UninstallString", uninstall_command(exe)),
            ("DisplayIcon", format!("\"{}\",0", exe.display())),
            ("InstallLocation", dir.to_string_lossy().into_owned()),
            ("Publisher", "WinDive contributors".into()),
            ("URLInfoAbout", "https://github.com/tatarsayyar/WinDive".into()),
            ("DisplayVersion", version.into()),
            ("DisplayName", "WinDive".into()),
        ] {
            let data: Vec<u8> = std::ffi::OsStr::new(&v)
                .encode_wide()
                .chain([0])
                .flat_map(u16::to_le_bytes)
                .collect();
            set(n, REG_SZ, &data)?;
        }
        for (n, v) in [("EstimatedSize", size), ("NoModify", 1), ("NoRepair", 1)] {
            set(n, REG_DWORD, &v.to_le_bytes())?;
        }
    }
    Ok(())
}
fn forget(root: HKEY, key: &str, exe: &Path) -> Result<(), String> {
    if matches(root, key, exe) {
        let code = unsafe { RegDeleteKeyW(root, &HSTRING::from(key)) };
        if code != ERROR_SUCCESS && code != ERROR_FILE_NOT_FOUND {
            return Err(CANNOT.into());
        }
    }
    Ok(())
}
pub(crate) fn machine(exe: &Path, version: &str) -> Result<(), String> {
    register(HKEY_LOCAL_MACHINE, ENTRY, exe, version)
}
pub(super) fn user(exe: &Path) -> Result<(), String> {
    register(HKEY_CURRENT_USER, ENTRY, exe, crate::VERSION)
}
// Migrate older portable installs on first GUI launch without an elevation prompt.
pub(crate) fn refresh() -> Result<(), String> {
    if !installed_here() {
        return Ok(());
    }
    let exe = if machine_here() { machine_target()? } else { target()? };
    let system = machine_here() && (unsafe { IsUserAnAdmin().as_bool() } || matches(HKEY_LOCAL_MACHINE, ENTRY, &exe));
    let root = if system { HKEY_LOCAL_MACHINE } else { HKEY_CURRENT_USER };
    if !matches(root, ENTRY, &exe) || value(root, ENTRY, "DisplayVersion").as_deref() != Some(crate::VERSION) {
        register(root, ENTRY, &exe, crate::VERSION)?;
    }
    if system {
        forget(HKEY_CURRENT_USER, ENTRY, &exe)?;
    }
    Ok(())
}

fn remove_image(exe: &Path, machine: bool) -> Result<bool, String> {
    if !path_ok(exe) {
        return Err(EXE_BUSY.into());
    }
    // Delete only this executable by handle, even while this process has it mapped.
    let file = fs::File::options()
        .access_mode(0x10000)
        .share_mode(1 | 4)
        .open(exe)
        .map_err(|_| REMOVE)?;
    let flags = FILE_DISPOSITION_INFO_EX {
        Flags: windows::Win32::Storage::FileSystem::FILE_DISPOSITION_INFO_EX_FLAGS(
            FILE_DISPOSITION_FLAG_DELETE.0 | FILE_DISPOSITION_FLAG_POSIX_SEMANTICS.0,
        ),
    };
    if unsafe {
        SetFileInformationByHandle(
            HANDLE(file.as_raw_handle()),
            FileDispositionInfoEx,
            (&raw const flags).cast(),
            size_of_val(&flags) as u32,
        )
    }
    .is_ok()
    {
        return Ok(false);
    }
    drop(file);
    if !machine {
        // A non-admin cannot enqueue a reboot operation. Retire a still
        // mapped per-user binary into a leased scratch directory. Its guard
        // retries cleanup and the normal orphan sweep handles a surviving lock.
        let temp = crate::runtime_tmp::Run::new()?;
        let retired = temp.path().join("WinDive.removed");
        unsafe { MoveFileW(&HSTRING::from(exe), &HSTRING::from(retired.as_path())) }.map_err(|_| REMOVE)?;
        return Ok(false);
    }
    // Older Windows filesystems may not support POSIX unlink. Never schedule
    // deletion of the original install path (it could be reinstalled before reboot).
    let id = unsafe { CoCreateGuid() }.map_err(|_| REMOVE)?;
    let retired = exe.with_file_name(format!("WinDive-{id:?}.removed"));
    unsafe { MoveFileW(&HSTRING::from(exe), &HSTRING::from(retired.as_path())) }.map_err(|_| REMOVE)?;
    if unsafe {
        MoveFileExW(
            &HSTRING::from(retired.as_path()),
            PCWSTR::null(),
            MOVEFILE_DELAY_UNTIL_REBOOT,
        )
    }
    .is_err()
    {
        let _ = unsafe { MoveFileW(&HSTRING::from(retired.as_path()), &HSTRING::from(exe)) };
        return Err(REMOVE.into());
    }
    Ok(true)
}
fn message(s: &str, flags: MESSAGEBOX_STYLE) -> MESSAGEBOX_RESULT {
    unsafe { MessageBoxW(None, &HSTRING::from(s), w!("WinDive"), flags | MB_SETFOREGROUND) }
}
pub(crate) fn uninstall() -> Result<(), String> {
    if !installed_here() {
        return Err(EXE_BUSY.into());
    }
    let machine = machine_here();
    let exe = if machine { machine_target()? } else { target()? };
    if !path_ok(&exe) {
        return Err(EXE_BUSY.into());
    }
    if machine && !unsafe { IsUserAnAdmin().as_bool() } {
        use windows::Win32::UI::Shell::ShellExecuteW;
        let h = unsafe {
            ShellExecuteW(
                None,
                w!("runas"),
                &HSTRING::from(exe.as_path()),
                w!("--uninstall"),
                PCWSTR::null(),
                SW_SHOWNORMAL,
            )
        };
        if h.0 as usize <= 32 {
            return Err(REMOVE.into());
        }
        return Ok(());
    }
    let ru = crate::i18n::detect_system() == crate::i18n::Lang::Ru;
    let ask = if ru {
        "Удалить WinDive и ярлык в меню «Пуск»? Настройки, модели речи и документы останутся на компьютере."
    } else {
        "Uninstall WinDive and its Start shortcut? Settings, speech packs and documents will be kept."
    };
    if message(ask, MB_YESNO | MB_ICONQUESTION | MB_DEFBUTTON2) != IDYES {
        return Ok(());
    }
    if let Ok(hwnd) = unsafe { FindWindowW(w!("WinDiveLiveRust.Tray"), PCWSTR::null()) } {
        let pid = freefall_windows::win::probe::pid_of(hwnd);
        if freefall_windows::win::probe::image_path(pid).is_some_and(|p| same_path(Path::new(&p), &exe)) {
            let _ = unsafe {
                PostMessageW(
                    Some(hwnd),
                    super::super::ui::REMOVE_IDLE,
                    Default::default(),
                    Default::default(),
                )
            };
            for _ in 0..30 {
                if !unsafe { IsWindow(Some(hwnd)).as_bool() } {
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(50));
            }
            if unsafe { IsWindow(Some(hwnd)).as_bool() } {
                return Err(REMOVE.into());
            }
        }
    }
    let link = folder(&FOLDERID_Programs, false)?.join(LINK);
    let own = existing(&link, 1024 * 1024, LINK_BUSY) == Ok(true) && matches!(shortcut(&link, &exe, false), Ok(true));
    let reboot = remove_image(&exe, machine)?;
    if machine {
        forget(HKEY_LOCAL_MACHINE, ENTRY, &exe)?
    }
    forget(HKEY_CURRENT_USER, ENTRY, &exe)?;
    if own {
        fs::remove_file(link).map_err(|_| LINK_BUSY)?;
    }
    if let Some(dir) = exe.parent() {
        let _ = fs::remove_dir(dir);
    }
    let done = match (ru, reboot) {
        (true, true) => "WinDive удалён. Windows уберёт оставшийся файл при перезагрузке.",
        (false, true) => "WinDive removed. Windows will finish cleanup on restart.",
        (true, false) => "WinDive удалён.",
        (false, false) => "WinDive has been uninstalled.",
    };
    message(done, MB_OK | MB_ICONINFORMATION);
    Ok(())
}

#[test]
fn disposable_registration_updates_and_preserves_neighbors() {
    let temp = crate::runtime_tmp::Run::new().unwrap();
    let exe = temp.path().join(EXE);
    let keep = temp.path().join("keep.txt");
    fs::copy(env::current_exe().unwrap(), &exe).unwrap();
    fs::write(&keep, b"private").unwrap();
    let key = format!(r"Software\WinDive-Test-{:?}", unsafe { CoCreateGuid() }.unwrap());
    let root = HKEY_CURRENT_USER;
    register(root, &key, &exe, "2.0.1").unwrap();
    register(root, &key, &exe, crate::VERSION).unwrap();
    assert_eq!(value(root, &key, "DisplayVersion").unwrap(), crate::VERSION);
    assert_eq!(value(root, &key, "DisplayName").unwrap(), "WinDive");
    assert!(matches(root, &key, &exe));
    forget(root, &key, &keep).unwrap();
    assert!(matches(root, &key, &exe));
    forget(root, &key, &exe).unwrap();
    assert!(!matches(root, &key, &exe));
    // Map our disposable image, just like the running uninstaller. Loading
    // an EXE this way maps its image section without invoking its entry point.
    let image = unsafe { windows::Win32::System::LibraryLoader::LoadLibraryW(&HSTRING::from(exe.as_path())) }.unwrap();
    let unlinked = remove_image(&exe, false);
    unsafe { windows::Win32::Foundation::FreeLibrary(image).unwrap() };
    assert!(!unlinked.unwrap());
    assert!(!exe.exists());
    assert_eq!(fs::read(keep).unwrap(), b"private");
}
