use crate::runtime_tmp::Run;
use std::{
    fs,
    path::{Path, PathBuf},
    sync::atomic::{AtomicBool, Ordering},
};
const CANCELLED: &str = "Установка отменена.";
const DISK: &str = "Ошибка проверки файлов.";
fn check(stop: &AtomicBool) -> Result<(), String> {
    if stop.load(Ordering::Acquire) {
        Err(CANCELLED.into())
    } else {
        Ok(())
    }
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
fn expected(reg: &super::Registry, enhanced: bool) -> Option<Vec<(PathBuf, u64)>> {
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
    Installed,
    Current,
    Update,
    Optional,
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
fn complete(path: &Path, reg: &super::Registry, enhanced: bool) -> bool {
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

pub(crate) fn default_pack(base: &Path) -> PathBuf {
    for ((rev, _), path) in managed(base) {
        let Some(reg) = fs::read(path.join("manifest.json")).ok().and_then(|b| super::Registry::parse(&b).ok()) else {
            continue;
        };
        if rev == reg.revision()
            && complete(&path, &reg, path.join("dictation").is_dir())
        {
            return path;
        }
    }
    base.join("gigaam-v4")
}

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
        activate(&next, &dest, |f| verify_file(f, &"0".repeat(64), 16))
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

fn verify_file(path: &Path, digest: &str, max: u64) -> Result<(), String> {
    use std::io::Read;
    let mut bytes = Vec::new();
    fs::File::open(path).map_err(|_| DISK)?.take(max + 1).read_to_end(&mut bytes).map_err(|_| DISK)?;
    if bytes.len() as u64 > max || crate::sha256(&bytes)? != digest { return Err(DISK.into()); }
    Ok(())
}

mod stamp {
use crate::settings;
use std::{
    fs::{self, File}, io::{Read, Write}, os::windows::io::AsRawHandle,
    path::PathBuf,
};
use windows::Win32::{Foundation::HANDLE, Storage::FileSystem::*};

pub(super) struct Receipt {
    path: PathBuf,
    data: String,
}

impl Receipt {
    pub fn matches(&self) -> bool {
        let mut bytes = Vec::new();
        File::open(&self.path).and_then(|f| f.take(4096).read_to_end(&mut bytes)).is_ok()
            && settings::dpapi(&bytes,false).is_ok_and(|d| d==self.data.as_bytes())
    }
    pub fn publish(&self) {
        let Ok(bytes) = settings::dpapi(self.data.as_bytes(),true) else {return};
        let Some(base) = self.path.parent() else {return};
        if fs::create_dir_all(base).is_err() {return;}
        let Ok(run) = crate::runtime_tmp::Run::new() else {return};
        let tmp = run.path().join("verified.tmp");
        let Ok(mut f) = File::create_new(&tmp) else {return};
        let ok = f.write_all(&bytes).is_ok();
        drop(f);
        if !ok || fs::rename(&tmp,&self.path).is_err() {let _=fs::remove_file(tmp);}
    }
}

// Allow the native path loader only if *all* parent directories are
// non-reparse points leased against deletion, and the final handle matches.
pub(super) fn pin_parents(path: &std::path::Path, original:&File) -> Option<Vec<File>> {
    use std::os::windows::fs::{OpenOptionsExt,MetadataExt};
    let mut guards = Vec::new();
    for dir in path.ancestors().skip(1).collect::<Vec<_>>().into_iter().rev() {
        let h = std::fs::OpenOptions::new().read(true).access_mode(0)
            .share_mode(3).custom_flags((FILE_FLAG_BACKUP_SEMANTICS|FILE_FLAG_OPEN_REPARSE_POINT).0)
            .open(dir).ok()?;
        let meta = h.metadata().ok()?;
        if !meta.is_dir() || meta.file_attributes() & 0x400 != 0 {return None;}
        guards.push(h);
    }
    let check = std::fs::OpenOptions::new().read(true).share_mode(1)
        .custom_flags(FILE_FLAG_OPEN_REPARSE_POINT.0).open(path).ok()?;
    // A fresh full hash also works without NTFS journaling. Compare physical
    // identity on the two live handles, never just names, lengths or mtimes.
    let identity = |f: &File| {
        let mut info = BY_HANDLE_FILE_INFORMATION::default();
        unsafe { GetFileInformationByHandle(HANDLE(f.as_raw_handle()), &mut info) }.ok()?;
        let index = ((info.nFileIndexHigh as u64)<<32) | info.nFileIndexLow as u64;
        (index != 0).then_some((info.dwVolumeSerialNumber, index))
    };
    if check.metadata().ok()?.file_attributes() & 0x400 != 0
        || identity(original)? != identity(&check)? {return None;}
    guards.push(check);
    Some(guards)
}

#[test]
fn receipt_is_bound_to_verified_file_and_protected() {
    let path = std::env::temp_dir().join(format!("windive-stamp-{}.test",std::process::id()));
    let mut receipt = Receipt {path:path.clone(), data:"expected".into()};
    assert!(!receipt.matches());
    receipt.publish();
    assert!(receipt.matches());
    receipt.data.push('x');
    assert!(!receipt.matches());
    fs::write(&path, &receipt.data).unwrap();
    assert!(!receipt.matches());
    fs::remove_file(path).unwrap();
}

#[test]
fn parent_pinning_rejects_a_different_handle() {
    let path = std::env::current_exe().unwrap().canonicalize().unwrap();
    let temp = std::env::temp_dir().join(format!("windive-identity-{}.test",std::process::id()));
    let other = File::create_new(&temp).unwrap();
    assert!(pin_parents(&path, &other).is_none());
    drop(other);
    fs::remove_file(temp).unwrap();
}
}

fn tail_frames(samples: usize, quiet_ms: u32, has_state: bool) -> usize {
    if samples == 0 && !has_state {
        return 0;
    }
    samples.div_ceil(160) + 20usize.saturating_sub((quiet_ms / 10) as usize)
}
#[test]
fn finish_boundary_reuses_silence_from_gate() {
    assert_eq!(tail_frames(0, 0, false), 0);
    assert_eq!(tail_frames(0, 0, true), 20);
    assert_eq!(tail_frames(0, 120, true), 8);
    assert_eq!(tail_frames(0, 240, true), 0);
    assert_eq!(tail_frames(1, 240, true), 1);
    assert_eq!(tail_frames(160, 180, true), 3);
    assert_eq!(tail_frames(161, 240, true), 2);
}
#[test]
fn last_hop_and_partial_frame_survive() {
    for n in [1, 159, 160, 161, 320, 2559, 2560, 2719, 10239] {
        assert_eq!(tail_frames(n, 0, false) - 20, (n - 1) / 160 + 1);
        assert!((tail_frames(n, 0, false) + 1) * 160 >= n + 3200 + 160);
    }
}
