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
                prune_retired(&parent, current);
                return Ok(());
            }
            reuse = same_stream;
            reuse_rnnt = same_head;
        }
    }
    check(stop)?;
    let scratch = Scratch::new(&parent)?;
    let pack = scratch.0.join("gigaam-v4");
    fs::create_dir(&pack).map_err(|_| DISK)?;
    if reuse {
        link_group(current, &pack, &reg.data["files"], stop)?;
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
        if reuse_rnnt {
            link_group(&current.join("dictation"), &pack.join("dictation"),
                &reg.data["profiles"]["dictation"]["files"], stop)?;
            giga::verify_pack(&pack, stop)?;
        } else {
            let mut weights = giga_source::fetch(&reg, true, &scratch.0, stop, emit)?;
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
    prune(&parent, current, &dest);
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

// Never recursively remove an arbitrary directory selected by name. Require
// signed membership, exact known contents, no reparse points, and a retired
// generation older than the retained rollback. Unknown files opt out.
fn known_tree(path: &Path, files: &[(PathBuf, u64)]) -> bool {
    let mut dirs = vec![PathBuf::new()];
    let mut count = 0;
    while let Some(dir) = dirs.pop() {
        let Ok(entries) = fs::read_dir(path.join(&dir)) else {
            return false;
        };
        for entry in entries {
            let Ok(entry) = entry else { return false };
            let name = dir.join(entry.file_name());
            let Ok(meta) = entry.metadata() else { return false };
            if !normal(&entry.path()) {
                return false;
            }
            if meta.is_dir() {
                if !files.iter().any(|(k, _)| k.starts_with(&name) && *k != name) {
                    return false;
                }
                dirs.push(name);
            } else if files.iter().any(|(k, size)| k == &name && meta.len() == *size) {
                count += 1;
            } else {
                return false;
            }
        }
    }
    count == files.len()
}
// Retry cleanup after a successful no-op update too. The previous signed
// generation is retained for rollback, and running packs retain their lease.
fn prune_retired(base: &Path, active: &Path) {
    if active.parent() != Some(base) || !normal(base) { return; }
    let Some((rev, now)) = revision_name(active) else {return};
    for ((r, stamp), old) in managed(base) {
        if r > rev || stamp >= now {continue;}
        let Ok(reg) = super::giga::registry::Registry::installed(&old) else {continue};
        if !reg.legacy && reg.revision() == r && expected(&reg, old.join("dictation").is_dir())
            .is_some_and(|files| known_tree(&old, &files)) {
            prune(base, &old, active);
            break;
        }
    }
}

fn prune(base: &Path, previous: &Path, dest: &Path) {
    use std::os::windows::fs::OpenOptionsExt;
    let (Some((prior, before)), Some((_, now))) = (revision_name(previous), revision_name(dest)) else {
        return;
    };
    if previous.parent() != Some(base) || !normal(base) || before >= now {
        return;
    }
    for ((rev, stamp), path) in managed(base) {
        if stamp >= before || rev > prior {
            continue;
        }
        let Ok(reg) = super::giga::registry::Registry::installed(&path) else {
            continue;
        };
        if reg.legacy || rev != reg.revision() {
            continue;
        }
        let Some(files) = expected(&reg, path.join("dictation").is_dir()) else {
            continue;
        };
        if !known_tree(&path, &files) {
            continue;
        }
        // Active model instances keep a manifest read lease. An exclusive
        // probe fails while any are running. Never touch a busy directory.
        let Ok(lock) = fs::OpenOptions::new()
            .read(true)
            .share_mode(0)
            .open(path.join("manifest.json"))
        else {
            continue;
        };
        // Remove only the known entries. Never recursively delete an old
        // directory. The lock prevents a new session from loading partway.
        let mut dirs = std::collections::BTreeSet::new();
        for (name, _) in &files {
            if name == Path::new("manifest.json") {
                continue;
            }
            for dir in name.ancestors().skip(1).filter(|d| !d.as_os_str().is_empty()) {
                dirs.insert(dir);
            }
            if name.ancestors().skip(1).all(|dir| normal(&path.join(dir))) {
                let _ = fs::remove_file(path.join(name));
            }
        }
        for dir in dirs.into_iter().rev() {
            let _ = fs::remove_dir(path.join(dir));
        }
        drop(lock);
        let _ = fs::remove_file(path.join("manifest.json"));
        let _ = fs::remove_dir(&path);
    }
}
#[test]
fn revision_search_prefers_complete_signed_installation() {
    let root = Scratch::new(&std::env::temp_dir()).unwrap();
    let chosen = root.0.join("gigaam-v4-r1-9");
    let partial = root.0.join("gigaam-v4-r1-10");
    assert!(revision_name(Path::new("gigaam-v4-r1-9.extra")).is_none());
    assert_eq!(revision_name(&chosen), Some((1, 9)));
    assert_eq!(default_pack(&root.0), root.0.join("gigaam-v4"));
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
    assert_eq!(managed(&root.0)[0].1, partial);
    assert_eq!(default_pack(&root.0), root.0.join("gigaam-v4"));
    let files = [
        ("manifest.json".into(), 4),
        ("network/streaming.json".into(), 4),
        ("runtime/onnxruntime/capi/onnxruntime.dll".into(), 4),
    ];
    assert!(known_tree(&chosen, &files));
    fs::write(chosen.join("unrelated"), b"keep").unwrap();
    assert!(!known_tree(&chosen, &files));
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
    if !default_pack(&models).join(dll).is_file() && (changed || !target.join(dll).is_file()) {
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

#[test]
fn reuse_dictation_group_preserves_predecessor_and_checks_cancel() {
    let root = Scratch::new(&std::env::temp_dir()).unwrap();
    let source = root.0.join("source");
    let target = root.0.join("target");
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
