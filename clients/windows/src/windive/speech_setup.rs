//! GigaAM v4 installation into the current user's local profile. No user
//! files are overwritten. The worker never opens the microphone.
use crate::runtime_tmp::Run;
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
// Run has already validated the profile directory. Create exactly one
// child and reject a junction or symlink in place of the model store.
fn model_dir(local: &Path) -> Result<PathBuf, String> {
    let root = local.join("WinDive");
    if !normal(&root) { return Err(DISK.into()); }
    let parent = root.join("Models");
    match fs::create_dir(&parent) {
        Err(e) if e.kind() != std::io::ErrorKind::AlreadyExists => return Err(DISK.into()),
        _ => {}
    }
    if !normal(&parent) || !parent.is_dir() { return Err(DISK.into()); }
    Ok(parent)
}

// Never replace any file in the running pack. The staged directory becomes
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
// Only reuse entire, verified groups. An unchanged RNN-T encoder is
// independent of a changed streaming checkpoint and vice versa.
fn link_group(current: &Path, pack: &Path, files: &serde_json::Value, stop: &AtomicBool) -> Result<(), String> {
    for k in files.as_object().ok_or(DISK)?.keys() {
        check(stop)?;
        let out = pack.join(k);
        let src = current.join(k);
        fs::create_dir_all(out.parent().ok_or(DISK)?).map_err(|_| DISK)?;
        if !normal(&src) { return Err(DISK.into()); }
        // A different volume or a filesystem without hard links falls
        // back to copy. Each destination is verified again before use.
        if fs::hard_link(&src, &out).is_err() {
            fs::copy(&src, &out).map_err(|_| DISK)?;
        }
    }
    Ok(())
}

pub(crate) fn runtime_ready() -> bool {
    std::env::var_os("SystemRoot").is_some_and(|p| {
        let sys = Path::new(&p).join("System32");
        ["vcruntime140.dll", "msvcp140.dll"].iter().all(|name| sys.join(name).is_file())
    })
}

fn install_at(local: &Path, current: &Path, stop: &AtomicBool, emit: &mut impl FnMut(String)) -> Result<(), String> {
    use super::{giga, giga_source, settings};
    check(stop)?;
    if !runtime_ready() {
        return Err(crate::i18n::bi("Install Microsoft Visual C++ x64 before GigaAM.", "Для GigaAM установите Microsoft Visual C++ x64.").into());
    }
    let scratch = Run::new()?;
    let parent = model_dir(local)?;
    emit("Проверяю подписи реестра GigaAM…".into());
    let reg = giga::registry::Registry::for_install(stop)?;
    check(stop)?;
    let existing = selected(current);
    let imported = (!existing).then(||portable(&parent)).flatten().map(|p|p.join("asr/dictation"))
        .filter(|p| normal(p) && reg.data["profiles"]["dictation"]["files"].as_object().is_some_and(|files|
            files.keys().all(|k|normal(&p.join(k)) && reg.file(&format!("dictation/{k}")).is_ok_and(|(hash, size)|
                check(stop).is_ok() && giga::verified_file(&p.join(k),hash,size).is_ok()))));
    let enhanced = (existing || imported.is_some()) && reg.data["profiles"]["dictation"]["head"] == "e2e_rnnt";
    let mut reuse = false;
    let mut reuse_rnnt = false;
    if existing {
        let old = giga::registry::Registry::installed(current)?;
        if old.revision() > reg.revision() {
            return Err("Доступен только устаревший реестр. Текущая модель сохранена.".into());
        }
        if old.revision() == reg.revision() && old.envelope != reg.envelope {
            return Err("Конфликт версии реестра.".into());
        }
        let same_stream = old.data["files"] == reg.data["files"] && current.join("network/e2e.f32").is_file();
        let same_head = enhanced && current.join("dictation").is_dir()
            && old.data["profiles"]["dictation"]["files"] == reg.data["profiles"]["dictation"]["files"];
        if (same_stream || same_head) && giga::verify_pack(current, stop).is_ok() {
            if !old.legacy && old.revision() == reg.revision() && (!enhanced || same_head) {
                settings::save_speech(current)?;
                return Ok(());
            }
            reuse = same_stream;
            reuse_rnnt = same_head;
        }
    }
    check(stop)?;
    let pack = scratch.path().join("gigaam-v4");
    fs::create_dir(&pack).map_err(|_| DISK)?;
    if reuse {
        link_group(current, &pack, &reg.data["files"], stop)?;
        fs::write(pack.join("manifest.json"), &reg.envelope).map_err(|_| DISK)?;
        giga::verify_pack(&pack, stop)?;
    } else {
        let mut weights = giga_source::fetch(&reg, false, scratch.path(), stop, emit)?;
        fs::rename(scratch.path().join("runtime"), pack.join("runtime")).map_err(|_| DISK)?;
        giga::assemble(&reg, &mut weights, &pack, stop, emit)?;
    }
    check(stop)?;
    smoke(&pack, false)?;
    if enhanced {
        emit("Подготовка GigaAM v4 RNN-T для диктовки…".into());
        if reuse_rnnt || imported.is_some() {
            link_group(&imported.unwrap_or_else(||current.join("dictation")), &pack.join("dictation"),
                &reg.data["profiles"]["dictation"]["files"], stop)?;
            giga::verify_pack(&pack, stop)?;
        } else {
            let mut weights = giga_source::fetch(&reg, true, scratch.path(), stop, emit)?;
            giga::enhance(&reg, &mut weights, &pack, stop, emit)?;
        }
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
    })?;
    Ok(())
}

fn revision_name(dir: &Path) -> Option<(u64, u128)> {
    let (rev, ts) = dir
        .file_name()?
        .to_str()?
        .strip_prefix("gigaam-v4-r")?
        .split_once('-')?;
    if !rev.bytes().chain(ts.bytes()).all(|b| b.is_ascii_digit()) {
        return None;
    }
    Some((rev.parse().ok()?, ts.parse().ok()?))
}
fn normal(path: &Path) -> bool {
    use std::os::windows::fs::MetadataExt;
    path.symlink_metadata().is_ok_and(|m| m.file_attributes() & 0x400 == 0)
}
// 5.1 portable stored RNNT and Edge as one signed generation. Never
// mutate this directory or treat the legacy ASR as a complete stream pack.
pub(crate) fn portable(base:&Path)->Option<PathBuf>{
    if !normal(base){return None;}
    fs::read_dir(base).ok()?.flatten().map(|e|e.path()).filter(|p|{
        p.file_name().and_then(|s|s.to_str()).and_then(|s|s.strip_prefix("voice-v5-"))
            .is_some_and(|s|s.len()==20 && s.bytes().all(|b|b.is_ascii_digit()))
            && normal(p) && normal(&p.join("asr")) && normal(&p.join("gigaedge-tts"))
    }).max()
}
pub(crate) fn edge_dir(base:&Path)->PathBuf{
    let standard=base.join("gigaedge-tts");
    if standard.exists(){return standard;}
    portable(base).map(|p|p.join("gigaedge-tts")).unwrap_or(standard)
}
fn managed(base: &Path) -> Vec<((u64, u128), PathBuf)> {
    let mut dirs: Vec<_> = fs::read_dir(base)
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| {
            let path = e.path();
            let key = revision_name(&path)?;
            (normal(&path) && selected(&path)).then_some((key, path))
        })
        .collect();
    dirs.sort_unstable_by_key(|(k, _)| std::cmp::Reverse(*k));
    dirs
}
fn expected(reg: &super::giga::registry::Registry, enhanced: bool) -> Option<Vec<(PathBuf, u64)>> {
    let mut files = vec![(PathBuf::from("manifest.json"), reg.envelope.len() as u64)];
    for (name, value) in reg.data["files"].as_object()? {
        files.push((name.into(), value["size"].as_u64()?));
    }
    if enhanced {
        for (name, value) in reg.data["profiles"]["dictation"]["files"].as_object()? {
            files.push((PathBuf::from("dictation").join(name), value["size"].as_u64()?));
        }
    }
    Some(files)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum ModelState {
    Missing,
    Choose,
    Installed,
    Current,
    Update,
    Optional,
    Repair,
    Invalid,
}

fn version_state(local: u64, bundled: u64, online: Option<u64>, optional: bool) -> ModelState {
    if local < bundled.max(online.unwrap_or_default()) {
        ModelState::Update
    } else if optional {
        ModelState::Optional
    } else if online == Some(local) {
        ModelState::Current
    } else {
        ModelState::Installed
    }
}

// Fast path for UI: check the signed revision and package layout. This
// does not replace the loader's file verification and never loads ONNX.
pub(crate) fn pack_state(path: &Path, online: Option<u64>) -> ModelState {
    use super::giga::registry::Registry;
    let (Ok(local), Ok(base)) = (Registry::installed(path), Registry::bundled()) else {
        return ModelState::Invalid;
    };
    if local.legacy {
        return ModelState::Update;
    }
    let enhanced = path.join("dictation").is_dir();
    if !complete(path, &local, enhanced) {
        return ModelState::Repair;
    }
    version_state(
        local.revision(),
        base.revision(),
        online,
        !enhanced && local.data["profiles"]["dictation"]["head"] == "e2e_rnnt",
    )
}

fn complete(path: &Path, reg: &super::giga::registry::Registry, enhanced: bool) -> bool {
    expected(reg, enhanced).is_some_and(|files| {
        files.into_iter().all(|(k, size)| path.join(k).metadata().is_ok_and(|m| m.len() == size))
    })
}

#[test]
fn only_a_newer_registry_is_an_update() {
    use ModelState::*;
    assert_eq!(version_state(2, 2, Some(2), false), Current);
    assert_eq!(version_state(2, 2, None, false), Installed);
    assert_eq!(version_state(3, 2, Some(2), false), Installed);
    assert_eq!(version_state(2, 2, Some(2), true), Optional);
    assert_eq!(version_state(2, 2, Some(3), true), Update);
    assert_eq!(version_state(1, 2, None, false), Update);
}

// A missing selector can recover the latest complete signed pack. This is
// discovery only. Loading still hashes each actual DLL and graph.
pub(crate) fn default_pack(base: &Path) -> PathBuf {
    for ((rev, _), path) in managed(base) {
        let Ok(reg) = super::giga::registry::Registry::installed(&path) else {
            continue;
        };
        if !reg.legacy
            && rev == reg.revision()
            && complete(&path, &reg, path.join("dictation").is_dir())
        {
            return path;
        }
    }
    base.join("gigaam-v4")
}

// Installed generations, including rollback copies, are persistent data.
// Runtime cleanup is confined to the staging Run even on cancellation.
#[test]
fn revision_search_prefers_complete_signed_installation() {
    let root = Run::new().unwrap();
    let chosen = root.path().join("gigaam-v4-r1-9");
    let partial = root.path().join("gigaam-v4-r1-10");
    assert!(revision_name(Path::new("gigaam-v4-r1-9.extra")).is_none());
    assert_eq!(revision_name(&chosen), Some((1, 9)));
    assert_eq!(default_pack(root.path()), root.path().join("gigaam-v4"));
    for folder in [&chosen, &partial] {
        fs::create_dir_all(folder.join("network")).unwrap();
        fs::create_dir_all(folder.join("runtime/onnxruntime/capi")).unwrap();
        for name in [
            "manifest.json",
            "network/streaming.json",
            "runtime/onnxruntime/capi/onnxruntime.dll",
        ] {
            fs::write(folder.join(name), b"test").unwrap();
        }
    }
    assert_eq!(managed(root.path())[0].1, partial);
    assert_eq!(default_pack(root.path()), root.path().join("gigaam-v4"));
}
#[test]
fn cancellation_drops_staging_only() {
    let installed = Run::new().unwrap();
    let model = installed.path().join("manifest.json");
    fs::write(&model, b"installed").unwrap();
    let staged;
    {
        let scratch = Run::new().unwrap();
        staged = scratch.path().join("gigaam-v4");
        fs::create_dir(&staged).unwrap();
        fs::write(staged.join("manifest.json"), b"partial").unwrap();
        assert_eq!(check(&true.into()).unwrap_err(), CANCELLED);
    }
    assert!(!staged.exists());
    assert_eq!(fs::read(model).unwrap(), b"installed");
}
#[test]
fn failed_activation_restores_previous_pack() {
    let root = Run::new().unwrap();
    let old = root.path().join("old");
    let next = root.path().join("next");
    let dest = root.path().join("release");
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
    let local = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .ok_or(DISK)?;
    let scratch = Run::new()?;
    let models = model_dir(&local)?;
    let target = models.join("gigaedge-tts");
    let next = scratch.path().join("gigaedge-tts");
    fs::create_dir(&next).map_err(|_| DISK)?;
    let mut list = edge::assets()?;
    let registry = super::giga::registry::Registry::bundled()?;
    for name in ["config.yaml","eou.onnx"] {
        let key=format!("model/{name}");
        let file = &registry.data["gigaedge"]["eou"]["files"][&key];
        let size=file["size"].as_u64().filter(|n|(1..=4_000_000).contains(n)).ok_or(DISK)?;
        let hash=file["sha256"].as_str()
            .filter(|s|s.len()==64 && s.bytes().all(|b|b.is_ascii_hexdigit())).ok_or(DISK)?;
        list.insert(format!("eou/{key}"),(size,hash.into()));
    }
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
    if !default_pack(&models).join(dll).is_file() && (changed || !target.join(dll).is_file()) {
        giga_source::runtime(scratch.path(), stop, emit)?;
        fs::rename(scratch.path().join("runtime"), next.join("runtime")).map_err(|_| DISK)?;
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

#[test]
fn reuse_dictation_group_preserves_predecessor_and_checks_cancel() {
    let root = Run::new().unwrap();
    let source = root.path().join("source");
    let target = root.path().join("target");
    fs::create_dir(&source).unwrap();
    fs::write(source.join("decoder.onnx"),b"graph").unwrap();
    let files = serde_json::json!({"decoder.onnx":{}});
    assert!(link_group(&source,&target,&files,&true.into()).is_err());
    assert!(!target.exists());
    link_group(&source,&target,&files,&false.into()).unwrap();
    assert_eq!(fs::read(target.join("decoder.onnx")).unwrap(), b"graph");
    fs::remove_file(target.join("decoder.onnx")).unwrap();
    assert_eq!(fs::read(source.join("decoder.onnx")).unwrap(), b"graph");
}
