//! Install offline speech assets without executing checkpoint metadata or loading new models.
use super::{Json, Pins, relative, wide_path};
use crate::{CANCEL, R, brain, config, root};
use std::{
    ffi::{OsString, c_void},
    fs::{self, File, OpenOptions},
    io::{self, BufWriter, Read, Write},
    ops::Range,
    os::windows::{
        ffi::OsStringExt,
        fs::{MetadataExt, OpenOptionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
    sync::atomic::Ordering::Relaxed,
    time::{SystemTime, UNIX_EPOCH},
};
use windows::{
    Win32::{
        Storage::FileSystem::{MOVEFILE_WRITE_THROUGH, MoveFileExW},
        System::{SystemInformation::GetSystemDirectoryW, Threading::CREATE_NO_WINDOW},
    },
    core::PCWSTR,
};

const SBER: &str = "https://cdn.chatwm.opensmodel.sberdevices.ru";
const EDGE: &str = "https://huggingface.co/ai-sage/GigaEdge-Models/resolve";
const WHEEL: &str = "https://files.pythonhosted.org/packages/4a/93/aba75358133b3a941d736816dd392f687e7eab77215a6e429879080b76b6/onnxruntime-1.23.2-cp313-cp313-win_amd64.whl";
const WHEEL_SIZE: usize = 13_470_276;
// PyPI release digest. Each installed entry also has a signed registry pin.
const WHEEL_SHA: &str = "1f9cc0a55349c584f083c1c076e611a7c35d5b867d5d6e6d6c823bf821978088";
const TTS: &str = "gigaedge-tts";
const REPARSE: u32 = 0x400;
const OPEN_REPARSE: u32 = 0x0020_0000;

struct Profile {
    dir: &'static str,
    checkpoint: &'static str,
    layout: &'static [u8],
    layout_size: usize,
    layout_sha: &'static str,
    files: &'static [&'static str],
}
// Layout order is part of the binary format, not the registry's JSON key order.
const CTC: Profile = Profile {
    dir: "network",
    checkpoint: "/GigaAM/v4_ctc.ckpt",
    layout: include_bytes!("giga/stream.layout"),
    layout_size: 1_075_552,
    layout_sha: "9e1c676006e77fd26ad0efb55bc69153474016de1c0101e17df56117147b3b50",
    files: &[
        "v4_ctc_160ms_raw_ctc.onnx",
        "v4_ctc_160ms_stream_frontend.onnx",
        "v4_ctc_160ms_stream_step.onnx",
        "window.npy",
        "mel.npy",
        "streaming.json",
        "raw.json",
    ],
};
const RNNT: Profile = Profile {
    dir: "dictation",
    checkpoint: "/GigaAM/v4_rnnt.ckpt",
    layout: include_bytes!("giga/rnnt.layout"),
    layout_size: 1_085_805,
    layout_sha: "f90717c65b90aacc7e98d25c57c0cd51e6d4215c01187d57b7da3893930b8c41",
    files: &[
        "v4_rnnt_160ms_e2e_decoder.onnx",
        "v4_rnnt_160ms_e2e_joint.onnx",
        "v4_rnnt_160ms_stream_frontend.onnx",
        "v4_rnnt_160ms_stream_step.onnx",
        "window.npy",
        "mel.npy",
        "streaming.json",
        "raw.json",
    ],
};

fn check() -> R {
    if CANCEL.load(Relaxed) {
        Err("Cancelled".into())
    } else {
        Ok(())
    }
}
fn number(v: &Json) -> R<usize> {
    Ok(usize::try_from(v.as_u64().ok_or("Missing speech size or offset")?)?)
}
fn size(pin: &Json) -> R<usize> {
    number(&pin["size"])
}
fn digest(bytes: &[u8], n: usize, sha: &str) -> R {
    if bytes.len() != n || config::sha(bytes)? != sha {
        return Err("Speech asset size or SHA-256 mismatch".into());
    }
    Ok(())
}
fn get(url: &str, pin: &Json) -> R<Vec<u8>> {
    check()?;
    let (n, sha) = (size(pin)?, pin["sha256"].as_str().ok_or("Missing asset hash")?);
    let bytes = brain::get(url, n)?;
    digest(&bytes, n, sha)?;
    check()?;
    Ok(bytes)
}

// Cabinet's Compression API is not projected by the enabled windows crate features.
#[link(name = "cabinet")]
unsafe extern "system" {
    fn CreateDecompressor(algorithm: u32, alloc: *const c_void, handle: *mut *mut c_void) -> i32;
    fn Decompress(
        handle: *mut c_void,
        input: *const u8,
        input_len: usize,
        output: *mut u8,
        capacity: usize,
        written: *mut usize,
    ) -> i32;
    fn CloseDecompressor(handle: *mut c_void) -> i32;
}
struct Xpress(*mut c_void);
impl Drop for Xpress {
    fn drop(&mut self) {
        unsafe { CloseDecompressor(self.0) };
    }
}
fn unpack(p: &Profile) -> R<Vec<u8>> {
    digest(p.layout, p.layout.len(), p.layout_sha)?;
    let mut raw = std::ptr::null_mut();
    if unsafe { CreateDecompressor(4, std::ptr::null(), &mut raw) } == 0 {
        return Err(io::Error::last_os_error().into());
    }
    let handle = Xpress(raw);
    let mut out = vec![0; p.layout_size];
    let mut len = 0;
    if unsafe {
        Decompress(
            handle.0,
            p.layout.as_ptr(),
            p.layout.len(),
            out.as_mut_ptr(),
            out.len(),
            &mut len,
        )
    } == 0
    {
        return Err(io::Error::last_os_error().into());
    }
    if len != out.len() {
        return Err("Invalid XPRESS_HUFF layout size".into());
    }
    Ok(out)
}

struct Table<'a>(&'a [u8]);
impl<'a> Table<'a> {
    fn take(&mut self, n: usize) -> R<&'a [u8]> {
        let (data, rest) = self.0.split_at_checked(n).ok_or("Truncated speech layout")?;
        self.0 = rest;
        Ok(data)
    }
    fn word(&mut self) -> R<usize> {
        Ok(u32::from_le_bytes(self.take(4)?.try_into().unwrap()) as usize)
    }
    fn literal(&mut self) -> R<&'a [u8]> {
        let n = self.word()?;
        self.take(n)
    }
}

struct Transfer {
    input: Range<usize>,
    bytes: usize,
    width: usize,
    scale: f32,
    op: usize,
}
impl Transfer {
    fn read(t: &mut Table<'_>, input_size: usize) -> R<Self> {
        let (op, at, count, width, bits) = (t.word()?, t.word()?, t.word()?, t.word()?, t.word()?);
        let scale = f32::from_bits(bits as u32);
        if count == 0 {
            return Err("Empty tensor transfer".into());
        }
        let half = || count.checked_mul(2);
        let floats = || count.checked_mul(4);
        let source = match op {
            0 if width == 0 && bits == 0 => Some(count),
            1 if width == 0 && scale.is_finite() => half(),
            2 if width > 0 && count % width == 0 && scale.is_finite() => half(),
            3 if (1..=5).contains(&width) && count % width == 0 && bits == 0 => (count / width - 1)
                .checked_mul(10)
                .and_then(|n| n.checked_add(width * 2)),
            4 if count == 1 && width == 0 && bits == 0 => Some(2),
            5 if width > 0 && count % width == 0 && scale == 1.0 => floats(),
            _ => return Err("Invalid speech tensor transfer".into()),
        };
        let end = source
            .and_then(|n| at.checked_add(n))
            .filter(|&n| n <= input_size)
            .ok_or("Speech transfer exceeds checkpoint")?;
        let bytes = if op == 0 {
            count
        } else {
            floats().ok_or("Oversized speech tensor")?
        };
        Ok(Self {
            input: at..end,
            bytes,
            width,
            scale,
            op,
        })
    }

    fn write(&self, source: &[u8], scratch: &mut Vec<u8>, out: &mut impl Write) -> R {
        let input = source.get(self.input.clone()).ok_or("Truncated checkpoint")?;
        if self.op == 0 {
            return Ok(out.write_all(input)?);
        }
        scratch.clear();
        match self.op {
            1 => {
                for x in input.chunks_exact(2) {
                    scratch.extend_from_slice(&(half(x) * self.scale).to_le_bytes());
                }
            }
            2 | 5 => {
                let stride = if self.op == 2 { 2 } else { 4 };
                let rows = self.bytes / 4 / self.width;
                scratch.resize(self.bytes, 0);
                // Transpose in column tiles to avoid a full strided read per column.
                for start in (0..self.width).step_by(16) {
                    for (r, row) in input.chunks_exact(self.width * stride).enumerate() {
                        for col in start..(start + 16).min(self.width) {
                            let x = &row[col * stride..][..stride];
                            let dst = &mut scratch[(col * rows + r) * 4..][..4];
                            if stride == 2 {
                                dst.copy_from_slice(&(half(x) * self.scale).to_le_bytes());
                            } else {
                                dst.copy_from_slice(x);
                            }
                        }
                    }
                }
            }
            3 => {
                for row in input.chunks(10) {
                    for x in row[..self.width * 2].chunks_exact(2) {
                        scratch.extend_from_slice(&half(x).to_le_bytes());
                    }
                }
            }
            4 => {
                let x = half(input);
                scratch.extend_from_slice(&(x * x).to_le_bytes());
            }
            _ => unreachable!("validated transfer"),
        }
        Ok(out.write_all(scratch)?)
    }
}

fn half(bytes: &[u8]) -> f32 {
    let h = u32::from(u16::from_le_bytes(bytes.try_into().unwrap()));
    let sign = (h & 0x8000) << 16;
    let (exp, frac) = ((h >> 10) & 31, h & 1023);
    if exp == 0 {
        let mag = (frac as f32) * (1.0 / 16_777_216.0);
        f32::from_bits(mag.to_bits() | sign)
    } else {
        f32::from_bits(sign | ((if exp == 31 { 255 } else { exp + 112 }) << 23) | (frac << 13))
    }
}

fn transfers<'a>(t: &mut Table<'a>, input: usize, output: usize) -> R<(Vec<(&'a [u8], Transfer)>, &'a [u8])> {
    let count = t.word()?;
    if count > t.0.len() / 24 {
        return Err("Invalid speech transfer count".into());
    }
    let mut left = output;
    let mut rows = Vec::with_capacity(count);
    for _ in 0..count {
        let literal = t.literal()?;
        let transfer = Transfer::read(t, input)?;
        left = left
            .checked_sub(literal.len())
            .and_then(|n| n.checked_sub(transfer.bytes))
            .ok_or("Speech layout exceeds signed output size")?;
        rows.push((literal, transfer));
    }
    let tail = t.literal()?;
    if tail.len() != left {
        return Err("Speech layout differs from signed output size".into());
    }
    Ok((rows, tail))
}

fn mkdir(pins: &mut Pins, path: &Path) -> R {
    if !path.try_exists()? {
        mkdir(pins, path.parent().ok_or("Missing speech directory root")?)?;
        match fs::create_dir(path) {
            Err(e) if e.kind() != io::ErrorKind::AlreadyExists => return Err(e.into()),
            _ => (),
        }
    }
    pins.directory(path)
}
fn create(pins: &mut Pins, base: &Path, name: &str) -> R<File> {
    if !relative(name) {
        return Err("Invalid installer path".into());
    }
    let path = base.join(name);
    mkdir(pins, path.parent().ok_or("Missing installer directory")?)?;
    Ok(OpenOptions::new()
        .write(true)
        .create_new(true)
        .share_mode(0)
        .custom_flags(OPEN_REPARSE)
        .open(path)?)
}
fn put(pins: &mut Pins, base: &Path, name: &str, bytes: &[u8]) -> R {
    let mut f = create(pins, base, name)?;
    f.write_all(bytes)?;
    Ok(f.sync_all()?)
}
fn require_files(base: &Path, pins: &Json, optional: Option<&str>) -> R {
    let mut held = Pins::default();
    for (name, pin) in pins.as_object().ok_or("Missing signed speech files")? {
        check()?;
        if optional == Some(name)
            && fs::symlink_metadata(base.join(name)).is_err_and(|e| e.kind() == io::ErrorKind::NotFound)
        {
            continue;
        }
        held.file(base, name, pin)?;
    }
    Ok(())
}

fn materialize(held: &mut Pins, base: &Path, p: &Profile, source: &Json, files: &Json) -> R {
    if source["path"] != p.checkpoint {
        return Err("Unexpected GigaAM checkpoint path".into());
    }
    let layout = unpack(p)?;
    let mut table = Table(&layout);
    let checkpoint = get(&format!("{SBER}{}", p.checkpoint), source)?;
    let mut scratch = Vec::new();
    for file in p.files {
        let name = format!("{}/{file}", p.dir);
        let pin = &files[if p.dir == "network" { &name } else { *file }];
        let (rows, tail) = transfers(&mut table, checkpoint.len(), size(pin)?)?;
        let mut out = BufWriter::with_capacity(64 * 1024, create(held, base, &name)?);
        for (literal, transfer) in rows {
            check()?;
            out.write_all(literal)?;
            transfer.write(&checkpoint, &mut scratch, &mut out)?;
        }
        out.write_all(tail)?;
        out.flush()?;
        out.get_ref().sync_all()?;
        drop(out);
        held.file(base, &name, pin)?;
    }
    if !table.0.is_empty() {
        return Err("Trailing speech layout data".into());
    }
    if p.dir == "network" {
        let mut e2e = Vec::new();
        for pair in source["e2e_ranges"].as_array().ok_or("Missing CTC head ranges")? {
            let at = number(&pair[0])?;
            let n = number(&pair[1])?;
            let end = at.checked_add(n).ok_or("Invalid CTC head range")?;
            e2e.extend_from_slice(checkpoint.get(at..end).ok_or("Invalid CTC head range")?);
        }
        let name = "network/e2e.f32";
        put(held, base, name, &e2e)?;
        held.file(base, name, &files[name])?;
    }
    Ok(())
}

fn system_dir() -> R<PathBuf> {
    let mut sys = [0; 32768];
    let n = unsafe { GetSystemDirectoryW(Some(&mut sys)) } as usize;
    if n == 0 || n >= sys.len() {
        return Err("Cannot locate system tar.exe".into());
    }
    Ok(PathBuf::from(OsString::from_wide(&sys[..n])))
}
fn wheel_member(system: &Path, wheel: &Path, member: &str, n: usize) -> R<Vec<u8>> {
    if !relative(member) {
        return Err("Invalid runtime member".into());
    }
    // Only the verified wheel reaches system bsdtar. Read named members to
    // stdout, never extract paths, attributes or links from the archive.
    let mut tar = Command::new(system.join("tar.exe"))
        .current_dir(system)
        .env_clear()
        .creation_flags(CREATE_NO_WINDOW.0)
        .arg("-xOf")
        .arg(wheel)
        .arg("--")
        .arg(member)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()?;
    let mut bytes = Vec::new();
    let read = tar.stdout.take().unwrap().take(n as u64 + 1).read_to_end(&mut bytes);
    if read.is_err() || bytes.len() > n {
        let _ = tar.kill();
    }
    let status = tar.wait()?;
    read?;
    if !status.success() || bytes.len() != n {
        return Err("Invalid ONNX Runtime wheel member".into());
    }
    Ok(bytes)
}
fn runtime(held: &mut Pins, stage: &Path, base: &Path, files: &Json) -> R {
    let archive = "runtime.whl";
    let pin = serde_json::json!({"size": WHEEL_SIZE, "sha256": WHEEL_SHA});
    put(held, stage, archive, &get(WHEEL, &pin)?)?;
    let (wheel, _) = held.file(stage, archive, &pin)?;
    let system = system_dir()?;
    for (name, pin) in files.as_object().ok_or("Missing signed runtime files")? {
        let Some(member) = name.strip_prefix("runtime/") else {
            continue;
        };
        check()?;
        let n = size(pin)?;
        let bytes = wheel_member(&system, &wheel, member, n)?;
        put(held, base, name, &bytes)?;
        held.file(base, name, pin)?;
    }
    Ok(())
}

fn asr(stage: &Path, registry: &Json) -> R {
    let base = stage.join("asr");
    let mut held = Pins::default();
    mkdir(&mut held, &base)?;
    let files = &registry["files"];
    let dictation = &registry["profiles"]["dictation"];
    materialize(&mut held, &base, &CTC, &registry["source"], files)?;
    materialize(&mut held, &base, &RNNT, &dictation["source"], &dictation["files"])?;
    runtime(&mut held, stage, &base, files)?;
    put(
        &mut held,
        &base,
        "GigaAM-LICENSE",
        include_bytes!("giga/GigaAM-LICENSE"),
    )?;
    held.file(&base, "GigaAM-LICENSE", &files["GigaAM-LICENSE"])?;
    put(&mut held, &base, "manifest.json", include_bytes!("giga/models.json"))
}
fn verify_asr(base: &Path, registry: &Json) -> R {
    require_files(base, &registry["files"], Some("network/e2e.f32"))?;
    require_files(
        &base.join("dictation"),
        &registry["profiles"]["dictation"]["files"],
        None,
    )
}
fn edge(stage: &Path, registry: &Json) -> R {
    let rev = registry["checkpoint"]
        .as_str()
        .filter(|s| s.len() == 40 && s.bytes().all(|b| b.is_ascii_hexdigit()))
        .ok_or("Missing pinned GigaEdge revision")?;
    let base = stage.join(TTS);
    let mut held = Pins::default();
    for section in ["tts", "eou"] {
        let files = registry[section]["files"]
            .as_object()
            .ok_or("Missing signed GigaEdge files")?;
        for (name, pin) in files {
            if !relative(name) {
                return Err("Invalid GigaEdge asset path".into());
            }
            let remote = if name == "LICENSE.txt" && section == "tts" {
                name.clone()
            } else {
                format!("{section}/{name}")
            };
            let local = if section == "tts" { name } else { &remote };
            put(&mut held, &base, local, &get(&format!("{EDGE}/{rev}/{remote}"), pin)?)?;
        }
    }
    verify_edge(&base, registry)
}
fn verify_edge(base: &Path, registry: &Json) -> R {
    require_files(base, &registry["tts"]["files"], None)?;
    require_files(&base.join("eou"), &registry["eou"]["files"], None)
}

struct Stage(PathBuf);
impl Drop for Stage {
    fn drop(&mut self) {
        let _ = fs::remove_dir_all(&self.0);
    }
}
fn move_dir(from: &Path, to: &Path) -> R {
    Ok(unsafe {
        MoveFileExW(
            PCWSTR(wide_path(from).as_ptr()),
            PCWSTR(wide_path(to).as_ptr()),
            MOVEFILE_WRITE_THROUGH,
        )?
    })
}
fn publish(stage: &Path, models: &Path, asr_name: Option<&str>, install_edge: bool, id: &str) -> R {
    let (staged_edge, edge) = (stage.join(TTS), models.join(TTS));
    let backup = models.join(format!("{TTS}.previous-{id}"));
    // Windows cannot replace a nonempty directory by rename. Keep the old
    // generation as a backup and restore it if publication fails.
    let mut had_edge = false;
    if install_edge {
        match fs::symlink_metadata(&edge) {
            Ok(m) if m.is_dir() && m.file_attributes() & REPARSE == 0 => {
                move_dir(&edge, &backup)?;
                had_edge = true;
            }
            Ok(_) => return Err("Unsafe GigaEdge destination".into()),
            Err(e) if e.kind() == io::ErrorKind::NotFound => (),
            Err(e) => return Err(e.into()),
        }
        if let Err(e) = move_dir(&staged_edge, &edge) {
            if had_edge {
                move_dir(&backup, &edge)?;
            }
            return Err(e);
        }
    }
    // ASR is made discoverable last. Never overwrite an existing ASR pack.
    if let Some(name) = asr_name
        && let Err(e) = move_dir(&stage.join("asr"), &models.join(name))
    {
        if install_edge {
            move_dir(&edge, &staged_edge)?;
            if had_edge {
                move_dir(&backup, &edge)?;
            }
        }
        return Err(e);
    }
    Ok(())
}

pub fn download() -> R {
    check()?;
    let (registry, _) = config::registries()?;
    let models = std::path::absolute(root().join("Models"))?;
    let mut anchor = Pins::default();
    mkdir(&mut anchor, &models)?;
    // Serialize GUI and CLI installs. Sharing is denied until this handle closes.
    let lock = OpenOptions::new()
        .write(true)
        .create(true)
        .truncate(false)
        .share_mode(0)
        .custom_flags(OPEN_REPARSE)
        .open(models.join(".speech-install.lock"))?;
    let meta = lock.metadata()?;
    if !meta.is_file() || meta.file_attributes() & REPARSE != 0 {
        return Err("Unsafe speech install lock".into());
    }
    let needs_asr = !crate::pack().is_ok_and(|p| verify_asr(&p, &registry).is_ok());
    let needs_edge = verify_edge(&models.join(TTS), &registry["gigaedge"]).is_err();
    check()?;
    if !needs_asr && !needs_edge {
        return Ok(());
    }

    let nanos = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
    let id = format!("{nanos}-{}", std::process::id());
    let path = models.join(format!(".speech-stage-{id}"));
    fs::create_dir(&path)?;
    let stage = Stage(path);
    let mut held = Pins::default();
    held.directory(&stage.0)?;
    if needs_asr {
        asr(&stage.0, &registry)?;
    }
    if needs_edge {
        edge(&stage.0, &registry["gigaedge"])?;
    }
    check()?;
    let revision = registry["revision"]
        .as_u64()
        .ok_or("Missing speech registry revision")?;
    let name = format!("gigaam-v4-r{revision}-{id}");
    publish(&stage.0, &models, needs_asr.then_some(&name), needs_edge, &id)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn embedded_layouts_match_signed_file_sizes() -> R {
        let (m, _) = config::registries()?;
        let d = &m["profiles"]["dictation"];
        for (p, source, files) in [(&CTC, &m["source"], &m["files"]), (&RNNT, &d["source"], &d["files"])] {
            assert_eq!(source["path"], p.checkpoint);
            let layout = unpack(p)?;
            let mut t = Table(&layout);
            for file in p.files {
                let key = if p.dir == "network" {
                    format!("network/{file}")
                } else {
                    file.to_string()
                };
                transfers(&mut t, size(source)?, size(&files[key])?)?;
            }
            assert!(t.0.is_empty());
        }
        let mut bad = CTC;
        bad.layout_sha = RNNT.layout_sha;
        assert!(unpack(&bad).is_err());
        Ok(())
    }

    fn run(words: [u32; 5], source: &[u8]) -> R<Vec<u8>> {
        let bytes: Vec<_> = words.into_iter().flat_map(u32::to_le_bytes).collect();
        let mut out = Vec::new();
        Transfer::read(&mut Table(&bytes), source.len())?.write(source, &mut Vec::new(), &mut out)?;
        Ok(out)
    }

    #[test]
    fn tensor_ops_and_bounds() -> R {
        let f16s = [0x3c00_u16, 0x4000, 0x4200, 0x4400, 0x4500, 0x4600, 0x4700, 0x4800];
        let src: Vec<_> = f16s.into_iter().flat_map(u16::to_le_bytes).collect();
        let f32s = |s: &[f32]| s.iter().flat_map(|v| v.to_le_bytes()).collect::<Vec<_>>();
        assert_eq!(run([0, 1, 3, 0, 0], &src)?, src[1..4]);
        assert_eq!(run([1, 0, 3, 0, 0.5_f32.to_bits()], &src)?, f32s(&[0.5, 1.0, 1.5]));
        assert_eq!(
            run([2, 0, 6, 3, 1.0_f32.to_bits()], &src)?,
            f32s(&[1., 4., 2., 5., 3., 6.])
        );
        assert_eq!(run([3, 0, 6, 3, 0], &src)?, f32s(&[1., 2., 3., 6., 7., 8.]));
        assert_eq!(run([3, 6, 1, 1, 0], &src)?, f32s(&[4.]));
        assert_eq!(run([4, 0, 1, 0, 0], &[0xf6, 0x01])?, [0x00, 0x19, 0x76, 0x30]);
        assert_eq!(
            run([5, 0, 6, 2, 1.0_f32.to_bits()], &f32s(&[1., 2., 3., 4., 5., 6.]))?,
            f32s(&[1., 3., 5., 2., 4., 6.])
        );
        assert_eq!(half(&1_u16.to_le_bytes()).to_bits(), 0x33800000);
        assert_eq!(half(&0x8000_u16.to_le_bytes()).to_bits(), (-0.0_f32).to_bits());
        assert_eq!(half(&0x7c00_u16.to_le_bytes()), f32::INFINITY);
        for words in [
            [6, 0, 1, 0, 0],
            [2, 0, 3, 2, 0],
            [3, 0, 6, 4, 0],
            [3, 2, 6, 3, 0],
            [0, u32::MAX, 1, 0, 0],
        ] {
            assert!(run(words, &src).is_err());
        }
        assert!(transfers(&mut Table(&[0; 7]), 0, 0).is_err());
        assert!(transfers(&mut Table(&[0; 8]), 0, 1).is_err());
        Ok(())
    }

    fn temp(tag: &str) -> R<Stage> {
        let now = SystemTime::now().duration_since(UNIX_EPOCH)?.as_nanos();
        let dir = std::env::temp_dir().join(format!("windive-{tag}-{}-{now}", std::process::id()));
        fs::create_dir(&dir)?;
        Ok(Stage(dir))
    }

    #[test]
    fn wheel_reads_named_deflated_member_only() -> R {
        let stage = temp("wheel test")?;
        let wheel = stage.0.join("test-wheel.whl");
        let bytes = data_encoding::HEXLOWER.decode(
            concat!(
                "504b030414000000080000002100c24124350500000003000000130000006f6e6e7872756e74696d",
                "652f4c4943454e53454b4c4a0600504b0102140014000000080000002100c2412435050000000300",
                "00001300000000000000000000008001000000006f6e6e7872756e74696d652f4c4943454e534550",
                "4b0506000000000100010041000000360000000000"
            )
            .as_bytes(),
        )?;
        fs::write(&wheel, bytes)?;
        let mut held = Pins::default();
        let fd = fs::read(&wheel)?;
        let pin = serde_json::json!({"size": fd.len(), "sha256": config::sha(&fd)?});
        held.file(&stage.0, "test-wheel.whl", &pin)?;
        let sys = system_dir()?;
        assert_eq!(wheel_member(&sys, &wheel, "onnxruntime/LICENSE", 3)?, b"abc");
        assert!(wheel_member(&sys, &wheel, "onnxruntime/LICENSE", 2).is_err());
        assert!(wheel_member(&sys, &wheel, "onnxruntime/LICENSE", 4).is_err());
        assert!(wheel_member(&sys, &wheel, "../LICENSE", 3).is_err());
        assert!(wheel_member(&sys, &wheel, "onnxruntime/MISSING", 0).is_err());
        Ok(())
    }

    #[test]
    fn signed_file_check_rejects_tampering_but_allows_absent_optional_head() -> R {
        let stage = temp("pins")?;
        let pin = serde_json::json!({"size": 3, "sha256": config::sha(b"abc")?});
        let files = serde_json::json!({"required": pin, "optional": pin});
        fs::write(stage.0.join("required"), b"abc")?;
        require_files(&stage.0, &files, Some("optional"))?;
        assert!(require_files(&stage.0, &files, None).is_err());
        fs::write(stage.0.join("optional"), b"abd")?;
        assert!(require_files(&stage.0, &files, Some("optional")).is_err());
        Ok(())
    }

    #[test]
    fn publish_does_not_clobber_and_restores_old_edge_on_failure() -> R {
        let models = temp("models")?;
        let stage = models.0.join(".speech-stage-test");
        let old_edge = models.0.join(TTS);
        let new_edge = stage.join(TTS);
        let name = "gigaam-v4-test";
        for path in [&old_edge, &new_edge, &stage.join("asr"), &models.0.join(name)] {
            fs::create_dir_all(path)?;
        }
        let mut anchor = Pins::default();
        anchor.directory(&stage)?;
        fs::write(old_edge.join("old"), b"old")?;
        fs::write(new_edge.join("new"), b"new")?;
        assert!(publish(&stage, &models.0, Some(name), true, "test").is_err());
        assert!(old_edge.join("old").is_file());
        assert!(new_edge.join("new").is_file());
        assert!(stage.join("asr").is_dir());
        fs::remove_dir(models.0.join(name))?;
        publish(&stage, &models.0, Some(name), true, "test")?;
        assert!(old_edge.join("new").is_file());
        assert!(models.0.join(name).is_dir());
        assert!(!stage.join("asr").exists());
        Ok(())
    }
}
