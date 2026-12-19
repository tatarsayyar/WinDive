//! GigaAM v4 installation into the current user's local profile. No user
//! files are overwritten. The worker never opens the microphone.
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
    time::{SystemTime, UNIX_EPOCH},
};
use windows::Win32::Storage::FileSystem::MoveFileW;
const CANCELLED: &str = "Установка отменена.";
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

// Never replace any file in the running pack. A sibling directory becomes
// active only after both heads have actually decoded a block and the DPAPI
// selector has atomically replaced the old one.
fn smoke(pack: &Path, dictation: bool) -> Result<(), String> {
    let mut model = super::giga::Giga::profile(pack, dictation)?;
    model.accept(&[0; 3200])?;
    model.finish().map(|_| ())
}
fn activate(staged: &Path, dest: &Path, select: impl FnOnce(&Path) -> Result<(), String>) -> Result<(), String> {
    fs::rename(staged, dest).map_err(|_| DISK)?;
    if let Err(e) = select(dest) {
        let _ = fs::rename(dest, staged);
        return Err(e);
    }
    Ok(())
}
fn install_at(local: &Path, current: &Path, stop: &AtomicBool, emit: &mut impl FnMut(String)) -> Result<(), String> {
    use super::{giga, giga_source, settings};
    check(stop)?;
    let parent = local.join("WinDive/Models");
    fs::create_dir_all(&parent).map_err(|_| DISK)?;
    emit("Проверяю подписи реестра GigaAM…".into());
    let reg = giga::registry::Registry::for_install(stop)?;
    check(stop)?;
    let existing = selected(current);
    let enhanced = existing && reg.data["profiles"]["dictation"]["head"] == "e2e_rnnt";
    let mut reuse = false;
    if existing {
        let old = giga::registry::Registry::installed(current)?;
        if old.revision() > reg.revision() {
            return Err("Доступен только устаревший реестр. Текущая модель сохранена.".into());
        }
        if old.revision() == reg.revision() && old.envelope != reg.envelope {
            return Err("Конфликт версии реестра.".into());
        }
        if old.revision() == reg.revision() && giga::verify_pack(current, stop).is_ok() {
            if !enhanced || current.join("dictation").is_dir() {
                return settings::save_speech(current);
            }
            reuse = current.join("network/e2e.f32").is_file();
        }
    }
    check(stop)?;
    let scratch = Scratch::new(&parent)?;
    let pack = scratch.0.join("gigaam-v4");
    fs::create_dir(&pack).map_err(|_| DISK)?;
    if reuse {
        for k in reg.data["files"].as_object().ok_or(DISK)?.keys() {
            check(stop)?;
            let out = pack.join(k);
            fs::create_dir_all(out.parent().ok_or(DISK)?).map_err(|_| DISK)?;
            fs::copy(current.join(k), out).map_err(|_| DISK)?;
        }
        fs::write(pack.join("manifest.json"), &reg.envelope).map_err(|_| DISK)?;
        giga::verify_pack(&pack, stop)?;
    } else {
        let mut weights = giga_source::fetch(&reg, false, &scratch.0, stop, emit)?;
        fs::rename(scratch.0.join("runtime"), pack.join("runtime")).map_err(|_| DISK)?;
        giga::assemble(&reg, &mut weights, &pack, stop, emit)?;
    }
    check(stop)?;
    smoke(&pack, false)?;
    if enhanced {
        emit("Подготовка GigaAM v4 RNN-T для диктовки…".into());
        let mut weights = giga_source::fetch(&reg, true, &scratch.0, stop, emit)?;
        giga::enhance(&reg, &mut weights, &pack, stop, emit)?;
        smoke(&pack, true)?;
    }
    check(stop)?;
    let stamp = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| DISK)?
        .as_nanos();
    let dest = parent.join(format!("gigaam-v4-r{}-{stamp}", reg.revision()));
    activate(&pack, &dest, |path| {
        check(stop)?;
        settings::save_speech(path)
    })
}
#[test]
fn failed_activation_restores_previous_pack() {
    let root = Scratch::new(&std::env::temp_dir()).unwrap();
    let old = root.0.join("old");
    let next = root.0.join("next");
    let dest = root.0.join("release");
    fs::write(&old, b"active").unwrap();
    fs::write(&next, b"broken").unwrap();
    assert!(
        activate(&next, &dest, |f| super::giga::verified_file(f, &"0".repeat(64), 16)
            .map(drop))
        .is_err()
    );
    assert!(next.exists() && !dest.exists());
    assert_eq!(fs::read(&old).unwrap(), b"active");
}
pub fn selected(path: &Path) -> bool {
    path.is_absolute()
        && path.join("network/streaming.json").is_file()
        && path.join("manifest.json").is_file()
        && path.join("runtime/onnxruntime/capi/onnxruntime.dll").is_file()
}

pub fn prepare(path: &Path, stop: &AtomicBool, emit: &mut impl FnMut(String)) -> Result<(), String> {
    check(stop)?;
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or(DISK)?;
    install_at(&local, path, stop, emit)
}

pub fn voice(stop: &AtomicBool, emit: &mut impl FnMut(String)) -> Result<(), String> {
    use super::{
        giga::{edge, verified_file},
        giga_source,
    };
    let models = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or(DISK)?
        .join("WinDive/Models");
    fs::create_dir_all(&models).map_err(|_| DISK)?;
    let target = models.join("gigaedge-tts");
    let scratch = Scratch::new(&models)?;
    let next = scratch.0.join("gigaedge-tts");
    fs::create_dir(&next).map_err(|_| DISK)?;
    let list = edge::assets()?;
    let count = list.len();
    let mut changed = false;
    for (i, (name, (size, hash))) in list.into_iter().enumerate() {
        check(stop)?;
        let current = target.join(&name);
        let output = next.join(&name);
        if let Ok(_lock) = verified_file(&current, &hash, size) {
            fs::create_dir_all(output.parent().ok_or(DISK)?).map_err(|_| DISK)?;
            if fs::hard_link(&current, &output).is_err() {
                fs::copy(&current, &output).map_err(|_| DISK)?;
            }
        } else {
            changed = true;
            giga_source::voice_file(&next, &name, size, &hash, stop, &mut |s| {
                emit(format!("Файл {} из {count} · {s}", i + 1))
            })?;
        }
    }
    let dll = "runtime/onnxruntime/capi/onnxruntime.dll";
    if !models.join("gigaam-v4").join(dll).is_file() && (changed || !target.join(dll).is_file()) {
        giga_source::runtime(&scratch.0, stop, emit)?;
        fs::rename(scratch.0.join("runtime"), next.join("runtime")).map_err(|_| DISK)?;
        changed = true;
    }
    check(stop)?;
    if changed {
        publish_model(&next, &target)?;
    }
    emit("Проверяю голос GigaEdge TTS…".to_owned());
    super::feedback::prepare(stop)
}
fn publish_model(next: &Path, target: &Path) -> Result<(), String> {
    let old = target.with_extension(format!(
        "previous-{}",
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| DISK)?
            .as_nanos()
    ));
    let move_new =
        |a: &Path, b: &Path| unsafe { MoveFileW(&windows::core::HSTRING::from(a), &windows::core::HSTRING::from(b)) };
    let backup = target.try_exists().map_err(|_| DISK)?;
    if backup {
        use std::os::windows::fs::MetadataExt;
        let m = target.symlink_metadata().map_err(|_| DISK)?;
        if !m.is_dir() || m.file_attributes() & 0x400 != 0 {
            return Err(DISK.into());
        }
        move_new(target, &old).map_err(|_| DISK)?;
    }
    if move_new(next, target).is_err() {
        if backup {
            let _ = move_new(&old, target);
        }
        return Err(DISK.into());
    }
    Ok(())
}
