//! Optional, per-user install. The UI thread owns the shell's STA.
use std::{
    env,
    ffi::OsString,
    fs,
    io::ErrorKind,
    os::windows::{ffi::OsStringExt, fs::MetadataExt},
    path::{Path, PathBuf},
};
use windows::{
    Win32::{
        Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, GetLongPathNameW, MoveFileW},
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateGuid, CoCreateInstance, CoTaskMemFree, IPersistFile, STGM_READ},
        UI::Shell::{
            FOLDERID_LocalAppData, FOLDERID_Programs, IShellLinkW, KF_FLAG_CREATE, KF_FLAG_DONT_VERIFY,
            SHGetKnownFolderPath, SLGP_RAWPATH, ShellLink,
        },
    },
    core::{GUID, HSTRING, Interface, w},
};

const LINK: &str = "WinDive Live.lnk";
const EXE: &str = "WinDive.exe";
const LINK_BUSY: &str = "Ярлык WinDive Live в меню «Пуск» занят. Он оставлен без изменений.";
const EXE_BUSY: &str =
    "В папке установки уже есть другая версия или файл. Для обновления откройте установленный WinDive.";
const WRITE_ERR: &str = "Не удалось записать файл. Проверьте доступ к папке установки и меню «Пуск».";

fn folder(id: &GUID, create: bool) -> Result<PathBuf, String> {
    // SAFETY: the shell allocates a NUL-terminated path with CoTaskMemAlloc.
    unsafe {
        let flags = if create { KF_FLAG_CREATE } else { KF_FLAG_DONT_VERIFY };
        let raw = SHGetKnownFolderPath(id, flags, None).map_err(|_| "Не удалось найти папку Windows")?;
        let path = PathBuf::from(OsString::from_wide(raw.as_wide()));
        CoTaskMemFree(Some(raw.0.cast()));
        if !path.is_absolute() {
            return Err("Недоступна папка Windows".into());
        }
        Ok(path)
    }
}

fn directory() -> Result<PathBuf, String> {
    Ok(folder(&FOLDERID_LocalAppData, false)?.join(r"Programs\WinDive"))
}

pub fn target() -> Result<PathBuf, String> {
    Ok(directory()?.join(EXE))
}

pub fn installed_here() -> bool {
    let (Ok(src), Ok(dest)) = (env::current_exe(), target()) else {
        return false;
    };
    matches!((src.canonicalize(), dest.canonicalize()), (Ok(a), Ok(b)) if a == b)
}

pub fn install() -> Result<String, String> {
    let src = env::current_exe().map_err(|_| "Не удалось найти текущий WinDive.exe")?;
    let dir = directory()?;
    let menu = folder(&FOLDERID_Programs, true)?;
    // Do not follow a junction below the known LocalAppData root.
    for path in [dir.parent().unwrap(), &dir] {
        if let Err(e) = fs::create_dir(path) {
            if e.kind() != ErrorKind::AlreadyExists {
                return Err(WRITE_ERR.into());
            }
        }
        let meta = fs::symlink_metadata(path).map_err(|_| WRITE_ERR)?;
        if !meta.is_dir() || meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return Err(EXE_BUSY.into());
        }
    }
    install_to(&src, &dir, &menu)?;
    Ok("Готово. В меню «Пуск» выберите WinDive Live.".into())
}

fn existing(path: &Path, limit: u64, err: &str) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Ok(meta)
            if meta.is_file()
                && meta.len() <= limit
                && meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0 =>
        {
            Ok(true)
        }
        _ => Err(err.into()),
    }
}

// The temporary directory is exclusively created next to the destination.
// MoveFileW fails if another writer acquires the final name after preflight.
fn publish(dest: &Path, prepare: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
    let id = unsafe { CoCreateGuid() }.map_err(|_| WRITE_ERR)?;
    let temp = dest.parent().unwrap().join(format!(".windive-{id:?}"));
    fs::create_dir(&temp).map_err(|_| WRITE_ERR)?;
    let file = temp.join(dest.file_name().unwrap());
    let result = prepare(&file).and_then(|_| {
        // SAFETY: both NUL-terminated paths are live throughout the synchronous call.
        unsafe { MoveFileW(&HSTRING::from(file.as_path()), &HSTRING::from(dest)) }.map_err(|_| WRITE_ERR.into())
    });
    if result.is_err() {
        let _ = fs::remove_file(&file);
    }
    let _ = fs::remove_dir(&temp);
    result
}

fn install_to(src: &Path, dir: &Path, menu: &Path) -> Result<(), String> {
    let exe = dir.join(EXE);
    let link = menu.join(LINK);
    let has_link = existing(&link, 1024 * 1024, LINK_BUSY)?;
    if has_link && !matches!(shortcut(&link, &exe, false), Ok(true)) {
        return Err(LINK_BUSY.into());
    }
    let image = fs::read(src).map_err(|_| "Не удалось прочитать текущую программу")?;
    let hash = super::sha256(&image)?;
    let verify = |path: &Path| -> Result<(), String> {
        if super::sha256(&fs::read(path).map_err(|_| EXE_BUSY)?)? != hash {
            return Err(EXE_BUSY.into());
        }
        Ok(())
    };
    if !existing(&exe, image.len() as u64, EXE_BUSY)? {
        publish(&exe, |file| {
            fs::write(file, &image).map_err(|_| WRITE_ERR)?;
            verify(file)
        })?;
    }
    verify(&exe)?;
    if !has_link {
        publish(&link, |file| match shortcut(file, &exe, true) {
            Ok(true) => Ok(()),
            _ => Err("Не удалось создать ярлык WinDive Live. Повторите установку.".into()),
        })?;
    }
    Ok(())
}

fn field(buf: &[u16]) -> PathBuf {
    PathBuf::from(OsString::from_wide(
        &buf[..buf.iter().position(|n| *n == 0).unwrap_or(buf.len())],
    ))
}

// ShellLink may expand just the short components of a path (e.g. ADMINI~1).
// Only query our own expected path. A foreign link could point at a remote share.
fn same_path(actual: &Path, expected: &Path) -> bool {
    if actual.as_os_str().eq_ignore_ascii_case(expected.as_os_str()) {
        return true;
    }
    let mut long = [0u16; 2048];
    // SAFETY: both the NUL-terminated input and output buffer live for this call.
    let n = unsafe { GetLongPathNameW(&HSTRING::from(expected), Some(&mut long)) } as usize;
    n > 0
        && n < long.len()
        && actual
            .as_os_str()
            .eq_ignore_ascii_case(&OsString::from_wide(&long[..n]))
}

// Read back the serialized shortcut with a fresh COM object. Never resolve or run it.
fn shortcut(path: &Path, exe: &Path, create: bool) -> windows::core::Result<bool> {
    let name = HSTRING::from(path);
    let dir = exe.parent().unwrap();
    // SAFETY: STA initialization is balanced by the caller. COM objects never leave this thread.
    unsafe {
        if create {
            let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
            link.SetPath(&HSTRING::from(exe))?;
            link.SetWorkingDirectory(&HSTRING::from(dir))?;
            link.SetDescription(w!("WinDive Live · Голосовое управление компьютером"))?;
            link.cast::<IPersistFile>()?.Save(&name, true)?;
        }
        let link: IShellLinkW = CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER)?;
        link.cast::<IPersistFile>()?.Load(&name, STGM_READ)?;
        let mut buf = [0u16; 2048];
        link.GetPath(&mut buf, std::ptr::null_mut(), SLGP_RAWPATH.0 as u32)?;
        if !same_path(&field(&buf), exe) {
            return Ok(false);
        }
        buf.fill(0);
        link.GetWorkingDirectory(&mut buf)?;
        if !same_path(&field(&buf), dir) {
            return Ok(false);
        }
        buf.fill(0);
        link.GetArguments(&mut buf)?;
        Ok(buf[0] == 0)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use windows::Win32::System::Com::{COINIT_APARTMENTTHREADED, CoInitializeEx, CoUninitialize};

    #[test]
    fn install_unicode_shortcut_and_refuse_conflicts() {
        struct Scope(PathBuf);
        impl Drop for Scope {
            fn drop(&mut self) {
                for name in ["скачано.exe", EXE, LINK] {
                    let _ = fs::remove_file(self.0.join(name));
                }
                let _ = fs::remove_dir(&self.0);
                unsafe { CoUninitialize() };
            }
        }
        let dir = env::temp_dir().join(format!("WinDive проверка {:?}", unsafe {
            CoCreateGuid().unwrap()
        }));
        fs::create_dir(&dir).unwrap();
        unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().unwrap() };
        let _scope = Scope(dir.clone());
        let src = dir.join("скачано.exe");
        let exe = dir.join(EXE);
        let link = dir.join(LINK);
        fs::write(&src, b"MZ portable").unwrap();
        install_to(&src, &dir, &dir).unwrap();
        assert!(shortcut(&link, &exe, false).unwrap());
        let original = fs::read(&link).unwrap();
        install_to(&src, &dir, &dir).unwrap();
        install_to(&exe, &dir, &dir).unwrap();
        assert_eq!(fs::read(&link).unwrap(), original);
        fs::write(&exe, b"foreign").unwrap();
        assert!(install_to(&src, &dir, &dir).is_err());
        assert_eq!(fs::read(&exe).unwrap(), b"foreign");
        fs::remove_file(&exe).unwrap();
        fs::write(&link, b"foreign").unwrap();
        assert!(install_to(&src, &dir, &dir).is_err());
        assert_eq!(fs::read(&link).unwrap(), b"foreign");
        assert!(!exe.exists());
        assert_eq!(fs::read_dir(&dir).unwrap().count(), 2);
    }
}
