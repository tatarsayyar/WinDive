//! Program Files installation with an optional per-user fallback. The UI thread owns the shell's STA.
pub(crate) mod apps;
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
        Foundation::{CloseHandle, WAIT_OBJECT_0},
        Storage::FileSystem::{FILE_ATTRIBUTE_REPARSE_POINT, GetLongPathNameW, MoveFileW},
        System::{
            Com::{CLSCTX_INPROC_SERVER, CoCreateGuid, CoCreateInstance, CoTaskMemFree, IPersistFile, STGM_READ},
            Threading::{GetExitCodeProcess, WaitForSingleObject},
        },
        UI::Shell::{
            FOLDERID_LocalAppData, FOLDERID_ProgramFilesX64, FOLDERID_Programs, IShellLinkW, KF_FLAG_CREATE,
            KF_FLAG_DONT_VERIFY, SEE_MASK_NOCLOSEPROCESS, SHELLEXECUTEINFOW, SHGetKnownFolderPath, SLGP_RAWPATH,
            ShellExecuteExW, ShellLink,
        },
    },
    core::{GUID, HSTRING, Interface, PCWSTR, w},
};

const LINK: &str = "WinDive Live.lnk";
const EXE: &str = "WinDive.exe";
const LINK_LIMIT: u64 = 1024 * 1024;
const MACHINE_LIMIT: u64 = 32 * 1024 * 1024;
const LINK_BUSY: &str = "Ярлык WinDive Live в меню «Пуск» занят. Он оставлен без изменений.";
const LINK_CREATE_ERR: &str = "Не удалось создать ярлык WinDive Live. Повторите установку.";
const EXE_BUSY: &str =
    "В папке установки уже есть другая версия или файл. Для обновления откройте установленный WinDive.";
const WRITE_ERR: &str = "Не удалось записать файл. Проверьте доступ к папке установки и меню «Пуск».";

fn require(ok: bool, err: &str) -> Result<(), String> {
    ok.then_some(()).ok_or_else(|| err.into())
}

fn folder(id: &GUID, create: bool) -> Result<PathBuf, String> {
    let flags = if create { KF_FLAG_CREATE } else { KF_FLAG_DONT_VERIFY };
    // SAFETY: the shell allocates a NUL-terminated path with CoTaskMemAlloc.
    let path = unsafe {
        let raw = SHGetKnownFolderPath(id, flags, None).map_err(|_| "Не удалось найти папку Windows")?;
        let path = PathBuf::from(OsString::from_wide(raw.as_wide()));
        CoTaskMemFree(Some(raw.0.cast()));
        path
    };
    require(path.is_absolute(), "Недоступна папка Windows")?;
    Ok(path)
}

fn directory() -> Result<PathBuf, String> {
    Ok(folder(&FOLDERID_LocalAppData, false)?.join(r"Programs\WinDive"))
}

pub fn target() -> Result<PathBuf, String> {
    Ok(directory()?.join(EXE))
}

pub fn machine_target() -> Result<PathBuf, String> {
    Ok(folder(&FOLDERID_ProgramFilesX64, false)?.join("WinDive").join(EXE))
}

pub fn machine_here() -> bool {
    let (Ok(src), Ok(dest)) = (env::current_exe(), machine_target()) else {
        return false;
    };
    same_path(&src, &dest)
}

// Elevate only an explicit install or signed update. No path arguments,
// no shell interpreter, and no elevated GUI or persistent privileged process.
pub fn elevate(update: bool) -> Result<(), String> {
    let exe = HSTRING::from(env::current_exe().map_err(|_| WRITE_ERR)?.as_path());
    let mut job = SHELLEXECUTEINFOW {
        cbSize: size_of::<SHELLEXECUTEINFOW>() as u32,
        fMask: SEE_MASK_NOCLOSEPROCESS,
        lpVerb: w!("runas"),
        lpFile: PCWSTR(exe.as_ptr()),
        lpParameters: if update {
            w!("--apply-signed-update")
        } else {
            w!("--copy-program")
        },
        ..Default::default()
    };
    unsafe {
        ShellExecuteExW(&mut job)
            .map_err(|_| "Установка в Program Files не подтверждена. Текущая копия продолжит работу.")?;
        let mut code = 1;
        let done = WaitForSingleObject(job.hProcess, 60_000) == WAIT_OBJECT_0
            && GetExitCodeProcess(job.hProcess, &mut code).is_ok();
        let _ = CloseHandle(job.hProcess);
        require(
            done && code == 0,
            "Не удалось обновить Program Files. Проверьте разрешения и версию установленного файла.",
        )
    }
}

pub fn copy_program() -> Result<(), String> {
    let path = machine_target()?;
    install_dir(path.parent().ok_or(WRITE_ERR)?)?;
    let data = current_image()?;
    let verify = |file: &Path, err: &str| require(fs::read(file).map_err(|_| err)? == data, err);
    if existing(&path, MACHINE_LIMIT, EXE_BUSY)? {
        verify(&path, EXE_BUSY)?;
    } else {
        publish_image(&path, &data, |file| verify(file, WRITE_ERR))?;
    }
    apps::machine(&path, super::VERSION)
}

pub fn install_machine() -> Result<String, String> {
    let dest = machine_target()?;
    let link = folder(&FOLDERID_Programs, true)?.join(LINK);
    let old = existing(&link, LINK_LIMIT, LINK_BUSY)?;
    let points_to = |p: &Path| shortcut_ok(&link, p, false);
    let ready = old && points_to(&dest);
    require(!old || ready || points_to(&target()?), LINK_BUSY)?;
    let hash = super::sha256(&current_image()?)?;
    if !existing(&dest, MACHINE_LIMIT, EXE_BUSY)? {
        elevate(false)?;
    }
    verify_hash(&dest, &hash, WRITE_ERR)?;
    let prepare = |file: &Path| require(shortcut_ok(file, &dest, true), LINK_BUSY);
    match (ready, old) {
        (true, _) => {}
        (false, false) => publish(&link, prepare)?,
        (false, true) => stage(&link, |file| {
            prepare(file)?;
            // Only replace a per-user shortcut that still passes validation.
            require(points_to(&target()?), LINK_BUSY)?;
            fs::rename(file, &link).map_err(|_| LINK_BUSY.into())
        })?,
    }
    if machine_here() {
        apps::refresh()?;
    }
    Ok("WinDive установлен в Program Files. Откройте «WinDive Live» из меню «Пуск».".into())
}

pub fn installed_here() -> bool {
    machine_here()
        || match (env::current_exe(), target()) {
            (Ok(src), Ok(dest)) => matches!((src.canonicalize(), dest.canonicalize()), (Ok(a), Ok(b)) if a == b),
            _ => false,
        }
}

pub fn install() -> Result<String, String> {
    let src = env::current_exe().map_err(|_| "Не удалось найти текущий WinDive.exe")?;
    let dir = directory()?;
    let menu = folder(&FOLDERID_Programs, true)?;
    // Do not follow a junction below the known LocalAppData root.
    install_dir(dir.parent().unwrap())?;
    install_dir(&dir)?;
    install_to(&src, &dir, &menu)?;
    apps::user(&dir.join(EXE))?;
    Ok("Готово. В меню «Пуск» выберите WinDive Live.".into())
}

fn plain(meta: &fs::Metadata) -> bool {
    meta.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 == 0
}

fn install_dir(path: &Path) -> Result<(), String> {
    if let Err(e) = fs::create_dir(path)
        && e.kind() != ErrorKind::AlreadyExists
    {
        return Err(WRITE_ERR.into());
    }
    let meta = fs::symlink_metadata(path).map_err(|_| WRITE_ERR)?;
    require(meta.is_dir() && plain(&meta), EXE_BUSY)
}

fn existing(path: &Path, limit: u64, err: &str) -> Result<bool, String> {
    match fs::symlink_metadata(path) {
        Err(e) if e.kind() == ErrorKind::NotFound => Ok(false),
        Ok(meta) if meta.is_file() && meta.len() <= limit && plain(&meta) => Ok(true),
        _ => Err(err.into()),
    }
}

fn current_image() -> Result<Vec<u8>, String> {
    fs::read(env::current_exe().map_err(|_| WRITE_ERR)?).map_err(|_| WRITE_ERR.into())
}

fn verify_hash(path: &Path, hash: &str, read_err: &str) -> Result<(), String> {
    require(super::sha256(&fs::read(path).map_err(|_| read_err)?)? == hash, EXE_BUSY)
}

// The temporary directory is exclusively created next to the destination.
fn stage(dest: &Path, action: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
    let id = unsafe { CoCreateGuid() }.map_err(|_| WRITE_ERR)?;
    let temp = dest.parent().unwrap().join(format!(".windive-{id:?}"));
    fs::create_dir(&temp).map_err(|_| WRITE_ERR)?;
    let file = temp.join(dest.file_name().unwrap());
    let result = action(&file);
    if result.is_err() {
        let _ = fs::remove_file(&file);
    }
    let _ = fs::remove_dir(&temp);
    result
}

fn publish(dest: &Path, prepare: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
    stage(dest, |file| {
        prepare(file)?;
        // MoveFileW does not replace a file that appeared after preflight.
        // SAFETY: both NUL-terminated paths live throughout the synchronous call.
        unsafe { MoveFileW(&HSTRING::from(file), &HSTRING::from(dest)) }.map_err(|_| WRITE_ERR.into())
    })
}

fn publish_image(dest: &Path, data: &[u8], verify: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
    publish(dest, |file| {
        fs::write(file, data).map_err(|_| WRITE_ERR)?;
        verify(file)
    })
}

fn install_to(src: &Path, dir: &Path, menu: &Path) -> Result<(), String> {
    let exe = dir.join(EXE);
    let link = menu.join(LINK);
    let has_link = existing(&link, LINK_LIMIT, LINK_BUSY)?;
    require(!has_link || shortcut_ok(&link, &exe, false), LINK_BUSY)?;
    let image = fs::read(src).map_err(|_| "Не удалось прочитать текущую программу")?;
    let hash = super::sha256(&image)?;
    let verify = |path: &Path| verify_hash(path, &hash, EXE_BUSY);
    if !existing(&exe, image.len() as u64, EXE_BUSY)? {
        publish_image(&exe, &image, verify)?;
    }
    verify(&exe)?;
    if has_link {
        return Ok(());
    }
    publish(&link, |file| require(shortcut_ok(file, &exe, true), LINK_CREATE_ERR))
}

fn field(buf: &[u16]) -> PathBuf {
    let end = buf.iter().position(|&n| n == 0).unwrap_or(buf.len());
    OsString::from_wide(&buf[..end]).into()
}

// ShellLink may expand just the short components of a path (e.g. ADMINI~1).
// Only query our own expected path. A foreign link could point at a remote share.
fn same_path(actual: &Path, expected: &Path) -> bool {
    let actual = actual.as_os_str();
    if actual.eq_ignore_ascii_case(expected.as_os_str()) {
        return true;
    }
    let mut long = [0u16; 2048];
    // SAFETY: both the NUL-terminated input and output buffer live for this call.
    let n = unsafe { GetLongPathNameW(&HSTRING::from(expected), Some(&mut long)) } as usize;
    n > 0 && n < long.len() && actual.eq_ignore_ascii_case(OsString::from_wide(&long[..n]))
}

fn shortcut_ok(path: &Path, exe: &Path, create: bool) -> bool {
    matches!(shortcut(path, exe, create), Ok(true))
}

// Read back the serialized shortcut with a fresh COM object. Never resolve or run it.
fn shortcut(path: &Path, exe: &Path, create: bool) -> windows::core::Result<bool> {
    let name = HSTRING::from(path);
    let dir = exe.parent().unwrap();
    // SAFETY: STA initialization is balanced by the caller. COM objects never leave this thread.
    unsafe {
        let new_link =
            || -> windows::core::Result<IShellLinkW> { CoCreateInstance(&ShellLink, None, CLSCTX_INPROC_SERVER) };
        if create {
            let link = new_link()?;
            link.SetPath(&HSTRING::from(exe))?;
            link.SetWorkingDirectory(&HSTRING::from(dir))?;
            link.SetDescription(w!("WinDive Live · Голосовое управление компьютером"))?;
            link.cast::<IPersistFile>()?.Save(&name, true)?;
        }
        let link = new_link()?;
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

#[test]
fn publish_preserves_a_competing_file_and_cleans_staging() {
    let fixture = Path::new(env!("CARGO_MANIFEST_DIR")).join("install-fixture");
    stage(&fixture, |dest| {
        let result = publish_image(dest, b"staged", |_| {
            fs::write(dest, b"winner").map_err(|e| e.to_string())
        });
        let winner = fs::read(dest);
        fs::remove_file(dest).map_err(|_| WRITE_ERR)?;
        assert_eq!(result, Err(WRITE_ERR.into()));
        assert_eq!(fs::read_dir(dest.parent().unwrap()).unwrap().count(), 0);
        assert_eq!(winner.unwrap(), b"winner");
        Ok(())
    })
    .unwrap();
}
