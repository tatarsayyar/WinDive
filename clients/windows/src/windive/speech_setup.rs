//! GigaAM v4 installation into the current user's local profile. No user
//! files are overwritten. The worker never opens the microphone.
use std::{
    fs,
    os::windows::ffi::OsStrExt,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use windows::{Win32::Storage::FileSystem::MoveFileW, core::PCWSTR};
const CANCELLED: &str = "Установка GigaAM отменена.";
const DISK: &str = "Не удалось установить GigaAM. Проверьте доступ к папке и свободное место (2 ГБ).";
fn check(stop: &AtomicBool) -> Result<(), String> {
    if stop.load(Ordering::Acquire) {
        Err(CANCELLED.into())
    } else {
        Ok(())
    }
}
struct Scratch(PathBuf);
impl Scratch {
    fn new(parent: &Path) -> Result<Self, String> {
        let stamp = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| DISK)?
            .as_nanos();
        let path = parent.join(format!(".giga-{}-{stamp}", std::process::id()));
        fs::create_dir(&path).map_err(|_| DISK)?;
        Ok(Self(path))
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        // Only a directory we created exclusively, never the installed package.
        let _ = fs::remove_dir_all(&self.0);
    }
}

fn install_at(local: &Path, stop: &AtomicBool, emit: &mut impl FnMut(String)) -> Result<PathBuf, String> {
    check(stop)?;
    let parent = local.join("WinDive").join("Models");
    let target = parent.join("gigaam-v4");
    if target.try_exists().map_err(|_| DISK)? {
        emit("Проверяю установленный GigaAM v4…".into());
        super::giga::verify_pack(&target, stop).map_err(|e| format!("Папка GigaAM уже существует. {e}"))?;
        return Ok(target);
    }
    fs::create_dir_all(&parent).map_err(|_| DISK)?;
    let scratch = Scratch::new(&parent)?;
    let pack = scratch.0.join("gigaam-v4");
    fs::create_dir(&pack).map_err(|_| DISK)?;
    let mut weights = super::giga_source::fetch(&scratch.0, stop, emit)?;
    check(stop)?;
    fs::rename(scratch.0.join("runtime"), pack.join("runtime")).map_err(|_| DISK)?;
    emit("Подготовка потоковой модели GigaAM v4…".into());
    super::giga::assemble(&mut weights, &pack, stop, emit)?;
    drop(weights);
    check(stop)?;
    let wide = |p: &Path| p.as_os_str().encode_wide().chain([0]).collect::<Vec<_>>();
    let from = wide(&pack);
    let to = wide(&target);
    // SAFETY: both paths are NUL-terminated. MoveFileW refuses to replace a
    // destination created by another process while we were downloading.
    unsafe { MoveFileW(PCWSTR(from.as_ptr()), PCWSTR(to.as_ptr())) }.map_err(|_| DISK)?;
    Ok(target)
}
pub fn selected(path: &Path) -> bool {
    path.is_absolute()
        && path.join("network/streaming.json").is_file()
        && path.join("manifest.json").is_file()
        && path.join("runtime/onnxruntime/capi/onnxruntime.dll").is_file()
}

pub fn prepare(path: &Path, stop: &AtomicBool, emit: &mut impl FnMut(String)) -> Result<(), String> {
    check(stop)?;
    let pack = if selected(path) {
        emit("Проверяю выбранную папку GigaAM…".into());
        super::giga::verify_pack(path, stop)?;
        path.to_owned()
    } else {
        install(stop, emit)?
    };
    check(stop)?;
    super::settings::save_speech(&pack)
}

fn install(stop: &AtomicBool, emit: &mut impl FnMut(String)) -> Result<PathBuf, String> {
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or("Нет папки локального профиля Windows.")?;
    install_at(&local, stop, emit)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cancellation_and_existing_files_are_respected() {
        let root = Scratch::new(&std::env::temp_dir()).unwrap();
        let target = root.0.join(r"WinDive\Models\gigaam-v4");
        let stop = AtomicBool::new(true);
        assert_eq!(install_at(&root.0, &stop, &mut |_| {}).unwrap_err(), CANCELLED);
        assert!(!target.exists());
        fs::create_dir_all(&target).unwrap();
        fs::write(target.join("keep.txt"), b"unchanged").unwrap();
        stop.store(false, Ordering::Release);
        assert!(install_at(&root.0, &stop, &mut |_| {}).is_err());
        assert_eq!(fs::read(target.join("keep.txt")).unwrap(), b"unchanged");
    }

    #[test]
    #[ignore = "Downloads the upstream GigaAM checkpoint and ONNX runtime into an isolated temporary profile"]
    fn install_from_official_sources() {
        let profile = Scratch::new(&std::env::temp_dir()).unwrap();
        let stop = AtomicBool::new(false);
        let pack = install_at(&profile.0, &stop, &mut |s| println!("{s}")).unwrap();
        assert_eq!(pack, profile.0.join(r"WinDive\Models\gigaam-v4"));
        super::super::giga::verify_pack(&pack, &stop).unwrap();
        // Exercise native DLL loading and all three graphs as shipped.
        if let Some(wav) = std::env::var_os("WINDIVE_TEST_WAV") {
            let heard = super::super::voice::transcribe(&pack, Path::new(&wav)).unwrap();
            assert_eq!(heard.trim(), "умножь шесть на семь");
        } else {
            drop(super::super::giga::Giga::new(&pack).unwrap());
        }
        assert_eq!(install_at(&profile.0, &stop, &mut |_| {}).unwrap(), pack);
        assert_eq!(
            fs::read_dir(profile.0.join("WinDive").join("Models")).unwrap().count(),
            1
        );
    }
}
