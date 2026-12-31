//! Read only the masked, unannotated frame. OCR labels never grant UIA authority.
//! Uses persistent `winocr.exe --daemon` (60s idle TTL, Job-bound 0 orphans) with
//! automatic fallback to one-shot `winocr.exe --bgra` and Windows.Media.Ocr.
use std::{
    fs,
    io::{BufRead, BufReader, Read, Write},
    os::windows::{fs::{MetadataExt, OpenOptionsExt}, io::AsRawHandle, process::CommandExt},
    path::{Path, PathBuf},
    process::{Child, ChildStdin, ChildStdout, Command, Stdio},
    sync::{Mutex, atomic::{AtomicBool, Ordering}},
    thread,
    time::{Duration, Instant},
};
use windows::{
    Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine,
    Storage::Streams::DataWriter,
    Win32::{Foundation::{CloseHandle, HANDLE}, System::JobObjects::*},
};

const PIN: &str = "c27d6750527330621481f035fe7f7466da033978ed92564cbcaef4810e3cb980";
const LEGACY_PIN: &str = "905312a7110aa368";
const URL: &str = "/tatarsayyar/WinDive/releases/download/v6.3.0/WinOCR-ru-daemon.zip";
const ZIP_BYTES: usize = 21_176_315;
const BAD: &str = "WinOCR недоступен. Обновите его в меню «Звук и клавиши».";
const WINOCR_PINS: [(u64, &str); 3] = [
    (27_332_608, "9bb2f14624c973b5ba4296866cf3366504815c6f19d49e1bda0ded4803b8a1fa"), // v5.7.1 one-shot
    (27_425_280, "7ead9830f7d0dcc6e61d0926fd72c8b8ef0571a75f4888ffb4deb5897c14180c"), // v6.2.0 --daemon
    (27_425_280, "b3fb57ebbb318cc85d9c9c8c6f8f84e766a35eb81a51765d1eea7c0d1ed2c253"), // v6.3.0 sharp --daemon
];

fn dir() -> Result<PathBuf, String> {
    let base = crate::settings::local()?.join(r"WinDive\Models\WinOCR");
    let modern = base.join(&PIN[..16]);
    if modern.join("winocr.exe").is_file() { return Ok(modern); }
    let legacy = base.join(LEGACY_PIN);
    if legacy.join("winocr.exe").is_file() { return Ok(legacy); }
    Ok(modern)
}

pub(crate) fn ready() -> bool {
    !crate::STORE && crate::settings::audio().win_ocr && dir().is_ok_and(|p| p.join("winocr.exe").is_file())
}

static VERIFIED: Mutex<Option<(PathBuf, [(u64, u128); 4])>> = Mutex::new(None);
fn stamp(p: &Path) -> Result<[(u64, u128); 4], String> {
    let mut out = [(0, 0); 4];
    let wm = fs::metadata(p.join("winocr.exe")).map_err(|_| BAD)?;
    if !WINOCR_PINS.iter().any(|(len, _)| *len == wm.len()) { return Err(BAD.into()); }
    out[0] = (wm.len(), wm.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos()));
    for (slot, (file, len)) in out[1..].iter_mut().zip([("det.onnx", 4_826_518u64), ("rec.onnx", 8_048_799u64), ("dict.txt", 3_631u64)]) {
        let m = fs::metadata(p.join(file)).map_err(|_| BAD)?;
        if m.len() != len { return Err(BAD.into()); }
        let ts = m.modified().ok().and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok()).map_or(0, |d| d.as_nanos());
        *slot = (len, ts);
    }
    Ok(out)
}

fn check(p: &Path) -> Result<(), String> {
    let cur = stamp(p)?;
    if VERIFIED.lock().ok().and_then(|g| g.clone()).is_some_and(|(dir, st)| dir == p && st == cur) {
        return Ok(());
    }
    let wpath = p.join("winocr.exe");
    let wlen = fs::metadata(&wpath).map_err(|_| BAD)?.len();
    let whash = crate::settings::sha256(&fs::read(wpath).map_err(|_| BAD)?)?;
    if !WINOCR_PINS.iter().any(|(l, h)| *l == wlen && *h == whash) { return Err(BAD.into()); }
    for (file, len, hash) in [
        ("det.onnx", 4_826_518, "a431985659dc921974177a95adcfbb90fd9e51989a5e04d70d0b75f597b6e61d"),
        ("rec.onnx", 8_048_799, "5371ee1ddaa7983cc62d0818d99e982b6804638c85e4f960d59a574094e172e5"),
        ("dict.txt", 3_631, "54d92ec6d2873654d1def513c7a95951402eac2f3b90f5c9c382640bb3f6bbb5"),
    ] {
        let path = p.join(file);
        if fs::metadata(&path).map_err(|_| BAD)?.len() != len || crate::settings::sha256(&fs::read(path).map_err(|_| BAD)?)? != hash {
            return Err(BAD.into());
        }
    }
    if let Ok(mut g) = VERIFIED.lock() { *g = Some((p.to_path_buf(), cur)); }
    Ok(())
}

pub(crate) fn install(stop: &AtomicBool, emit: &mut impl FnMut(String)) -> Result<(), String> {
    if crate::STORE { return Err(BAD.into()); }
    let dest = dir()?;
    if check(&dest).is_err() {
        if crate::settings::ui_route() == 4 { return Err("Для установки WinOCR разрешите загрузку из сети.".into()); }
        emit("WinOCR · загрузка 20,2 МиБ".into());
        refresh(stop)?;
    }
    let mut a = crate::settings::audio();
    a.win_ocr = true;
    crate::settings::save_audio(&a)?;
    emit("WinOCR готов · кириллический OCR активен".into());
    Ok(())
}

pub(crate) fn refresh(stop: &AtomicBool) -> Result<(), String> {
    if crate::STORE || crate::settings::ui_route() == 4 { return Err(BAD.into()); }
    let data = crate::update::get(URL, ZIP_BYTES, stop)?.ok_or(BAD)?;
    let dest = crate::settings::local()?.join(r"WinDive\Models\WinOCR").join(&PIN[..16]);
    unpack(&dest, data, stop)
}

fn unpack(dest: &Path, data: Vec<u8>, stop: &AtomicBool) -> Result<(), String> {
    if crate::settings::sha256(&data)? != PIN { return Err(BAD.into()); }
    let base = dest.parent().ok_or(BAD)?;
    fs::create_dir_all(base).map_err(|_| BAD)?;
    let stage = base.join(format!(".stage-{}-{}", std::process::id(), std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()));
    fs::create_dir(&stage).map_err(|_| BAD)?;
    let result = (|| {
        let zip = stage.join("pack.zip");
        fs::write(&zip, data).map_err(|_| BAD)?;
        let tar = PathBuf::from(std::env::var_os("SystemRoot").ok_or(BAD)?).join(r"System32\tar.exe");
        let status = Command::new(tar).creation_flags(0x08000000).arg("-xf").arg(&zip).arg("-C").arg(&stage).status().map_err(|_| BAD)?;
        if !status.success() { return Err(BAD.to_string()); }
        fs::remove_file(zip).map_err(|_| BAD)?;
        check(&stage)?;
        if stop.load(Ordering::Acquire) { return Err("Остановлено".into()); }
        if dest.exists() {
            let old = stage.with_extension("previous");
            fs::rename(dest, &old).map_err(|_| BAD)?;
            if fs::rename(&stage, dest).is_err() { let _ = fs::rename(old, dest); return Err(BAD.into()); }
        } else {
            fs::rename(&stage, dest).map_err(|_| BAD)?;
        }
        Ok(())
    })();
    if result.is_err() { let _ = fs::remove_dir_all(stage); }
    result
}

// --- Persistent winocr --daemon (60s idle TTL, Job-bound 0 orphans) ---
struct Daemon {
    child: Child,
    stdin: Option<ChildStdin>,
    stdout: BufReader<ChildStdout>,
    last_used: Instant,
    job: usize, // HANDLE stored as usize for Send
}
impl Drop for Daemon {
    fn drop(&mut self) {
        if let Some(mut stdin) = self.stdin.take() {
            let _ = stdin.write_all(&[0u8; 12]);
            let _ = stdin.flush();
        }
        let until = Instant::now() + Duration::from_millis(120);
        while Instant::now() < until && matches!(self.child.try_wait(), Ok(None)) {
            thread::sleep(Duration::from_millis(5));
        }
        let _ = self.child.kill();
        let _ = self.child.wait();
        if self.job != 0 {
            unsafe { let _ = CloseHandle(HANDLE(self.job as *mut _)); }
        }
    }
}

static DAEMON: Mutex<Option<Daemon>> = Mutex::new(None);
static DAEMON_UNSUPPORTED: AtomicBool = AtomicBool::new(false);

pub(crate) fn shutdown() {
    if let Ok(mut slot) = DAEMON.lock() {
        slot.take();
    }
}

fn bind_job(child: &Child) -> usize {
    unsafe {
        let Ok(job) = CreateJobObjectW(None, None) else { return 0 };
        let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
        info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
        if SetInformationJobObject(job, JobObjectExtendedLimitInformation, (&info as *const JOBOBJECT_EXTENDED_LIMIT_INFORMATION).cast(), size_of_val(&info) as u32).is_err()
            || AssignProcessToJobObject(job, HANDLE(child.as_raw_handle())).is_err()
        {
            let _ = CloseHandle(job);
            return 0;
        }
        job.0 as usize
    }
}

fn pinned_exe() -> Option<(PathBuf, Vec<fs::File>)> {
    let base = crate::settings::local().ok()?;
    for sub in [&PIN[..16], LEGACY_PIN] {
        let mut path = base.clone();
        let mut handles = Vec::new();
        let mut ok = true;
        for name in ["WinDive", "Models", "WinOCR", sub, "winocr.exe"] {
            path.push(name);
            let Ok(file) = fs::OpenOptions::new().read(true).share_mode(1)
                .custom_flags(0x02000000 | 0x00200000).open(&path) else { ok = false; break };
            let Ok(m) = file.metadata() else { ok = false; break };
            if m.file_attributes() & 0x400 != 0 || m.is_file() != (name == "winocr.exe") { ok = false; break; }
            handles.push(file);
        }
        if ok && path.parent().is_some_and(|p| check(p).is_ok()) {
            return Some((path, handles));
        }
    }
    None
}

fn sidecar_daemon(data: &[u8], w: u32, h: u32) -> Option<String> {
    if DAEMON_UNSUPPORTED.load(Ordering::Acquire) { return None; }
    let (path, _pins) = pinned_exe()?;
    let mut guard = DAEMON.lock().ok()?;
    if let Some(d) = guard.as_mut()
        && (d.last_used.elapsed() >= Duration::from_secs(55) || !matches!(d.child.try_wait(), Ok(None)))
    {
        guard.take();
    }
    if guard.is_none() {
        let mut child = Command::new(&path).current_dir(path.parent()?).env_clear().creation_flags(0x08000000)
            .arg("--daemon").stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
        let job = bind_job(&child);
        let stdin = child.stdin.take()?;
        let mut stdout = BufReader::new(child.stdout.take()?);
        let mut ready_line = String::new();
        if stdout.read_line(&mut ready_line).is_err() || ready_line.trim() != "READY" {
            let _ = child.kill();
            let _ = child.wait();
            if job != 0 { unsafe { let _ = CloseHandle(HANDLE(job as *mut _)); } }
            DAEMON_UNSUPPORTED.store(true, Ordering::Release);
            return None;
        }
        *guard = Some(Daemon { child, stdin: Some(stdin), stdout, last_used: Instant::now(), job });
    }
    let d = guard.as_mut()?;
    let mut hdr = [0u8; 12];
    hdr[4..8].copy_from_slice(&w.to_le_bytes());
    hdr[8..12].copy_from_slice(&h.to_le_bytes());
    let io_ok = d.stdin.as_mut().is_some_and(|s| s.write_all(&hdr).is_ok() && s.write_all(data).is_ok() && s.flush().is_ok());
    if !io_ok {
        guard.take();
        return None;
    }
    let mut line = String::new();
    match d.stdout.read_line(&mut line) {
        Ok(1..) if line.len() <= 65536 => {
            d.last_used = Instant::now();
            Some(line)
        }
        _ => {
            guard.take();
            None
        }
    }
}

fn sidecar_oneshot(data: Vec<u8>, w: u32, h: u32) -> Option<String> {
    let deadline = Instant::now() + Duration::from_millis(4000);
    let (path, _pins) = pinned_exe()?;
    let mut child = Command::new(&path).current_dir(path.parent()?).env_clear().creation_flags(0x08000000)
        .arg("--bgra").arg(w.to_string()).arg(h.to_string())
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    let result = (|| {
        let mut input = child.stdin.take()?;
        let output = child.stdout.take()?;
        let writer = thread::Builder::new().spawn(move || input.write_all(&data)).ok()?;
        let reader = thread::Builder::new().spawn(move || {
            let mut s = String::new();
            output.take(65537).read_to_string(&mut s).ok()?;
            (s.len() <= 65536).then_some(s)
        }).ok()?;
        while Instant::now() < deadline {
            if let Some(status) = child.try_wait().ok()? {
                if !status.success() { return None; }
                if writer.is_finished() && reader.is_finished() {
                    writer.join().ok()?.ok()?;
                    return reader.join().ok()?;
                }
            }
            thread::sleep(Duration::from_millis(5));
        }
        None
    })();
    if result.is_none() {
        let _ = child.kill();
        while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) { thread::sleep(Duration::from_millis(2)); }
    }
    result
}

pub(crate) struct Line {
    pub text: String,
    pub rect: [i32; 4],
}

struct Scan { w: i32, h: i32, origin: (i32, i32), lines: Vec<Line> }
impl Scan {
    fn push(&mut self, text: &str, [x, y, w, h]: [i32; 4]) {
        let text = text.trim();
        if self.lines.len() >= 80 || text.is_empty() || crate::drive::private_text(text)
            || x < 0 || y < 0 || w <= 0 || h <= 0 || x > self.w - w || y > self.h - h { return; }
        let (Some(x), Some(y)) = (self.origin.0.checked_add(x), self.origin.1.checked_add(y)) else { return };
        if x.checked_add(w).is_none() || y.checked_add(h).is_none() { return; }
        let text = text.chars().filter(|c| !c.is_control()).take(120).collect::<String>();
        if text.is_empty() || crate::drive::private_text(&text) { return; }
        self.lines.push(Line { text, rect: [x, y, w, h] });
    }
    fn native(&mut self, bgra: &[u8]) -> windows::core::Result<()> {
        let engine = OcrEngine::TryCreateFromUserProfileLanguages()
            .or_else(|_| OcrEngine::TryCreateFromLanguage(&OcrEngine::AvailableRecognizerLanguages()?.GetAt(0)?))?;
        let bitmap = SoftwareBitmap::CreateWithAlpha(BitmapPixelFormat::Bgra8, self.w, self.h, BitmapAlphaMode::Ignore)?;
        let writer = DataWriter::new()?;
        writer.WriteBytes(bgra)?;
        bitmap.CopyFromBuffer(&writer.DetachBuffer()?)?;
        let lines = engine.RecognizeAsync(&bitmap)?.join()?.Lines()?;
        for i in 0..lines.Size()? {
            let line = lines.GetAt(i)?;
            let words = line.Words()?;
            let (mut l, mut t, mut r, mut b) = (self.w, self.h, 0, 0);
            for j in 0..words.Size()? {
                let rect = words.GetAt(j)?.BoundingRect()?;
                l = l.min(rect.X.floor() as i32); t = t.min(rect.Y.floor() as i32);
                r = r.max((rect.X + rect.Width).ceil() as i32); b = b.max((rect.Y + rect.Height).ceil() as i32);
            }
            self.push(&line.Text()?.to_string_lossy(), [l, t, r.saturating_sub(l), b.saturating_sub(t)]);
            if self.lines.len() == 80 { break; }
        }
        Ok(())
    }
    fn push_value(&mut self, value: &serde_json::Value, sx: f64, sy: f64) {
        if let Some(text) = value["text"].as_str()
            && let Ok([rx, ry, rw, rh]) = serde_json::from_value::<[i32; 4]>(value["rect"].clone())
        {
            let rect = if sx == 1.0 && sy == 1.0 { [rx, ry, rw, rh] } else {
                let x = (f64::from(rx) * sx).floor() as i32;
                let y = (f64::from(ry) * sy).floor() as i32;
                let w = (f64::from(rw) * sx).ceil().max(1.0) as i32;
                let h = (f64::from(rh) * sy).ceil().max(1.0) as i32;
                [x.clamp(0, self.w - 1), y.clamp(0, self.h - 1), w.min(self.w - x.clamp(0, self.w - 1)), h.min(self.h - y.clamp(0, self.h - 1))]
            };
            self.push(text, rect);
        }
    }
    fn parse_scaled(&mut self, output: &str, sw: u32, sh: u32) {
        let sx = if sw > 0 && sw as i32 != self.w { f64::from(self.w) / f64::from(sw) } else { 1.0 };
        let sy = if sh > 0 && sh as i32 != self.h { f64::from(self.h) / f64::from(sh) } else { 1.0 };
        let trimmed = output.trim();
        if trimmed.starts_with('[') && let Ok(serde_json::Value::Array(items)) = serde_json::from_str::<serde_json::Value>(trimmed) {
            for item in &items {
                self.push_value(item, sx, sy);
                if self.lines.len() == 80 { break; }
            }
            return;
        }
        for row in output.lines() {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(row) { self.push_value(&value, sx, sy); }
            if self.lines.len() == 80 { break; }
        }
    }
    #[cfg(test)]
    fn parse(&mut self, output: &str) { self.parse_scaled(output, self.w as u32, self.h as u32); }
}

const OCR_MAX_SIDE: u32 = 1600;

fn downscale_bgra(src: &[u8], w: u32, h: u32, max_side: u32) -> Option<(Vec<u8>, u32, u32)> {
    let long = w.max(h);
    if w == 0 || h == 0 || long <= max_side { return None; }
    let nw = ((f64::from(w) * (f64::from(max_side) / f64::from(long))).round() as u32).max(1);
    let bgra = crate::platform::frame::Bgra { width: w, height: h, data: src.to_vec() };
    let small = crate::platform::frame::downscale_ref(&bgra, nw);
    Some((small.data, small.width, small.height))
}

pub(crate) fn scan_blind(bgra: &[u8], w: u32, h: u32, origin: (i32, i32), uia_nodes: usize) -> Vec<Line> {
    if uia_nodes > 4 || bgra.is_empty() || w.checked_mul(h).and_then(|n| n.checked_mul(4)).map(|n| n as usize) != Some(bgra.len()) {
        return Vec::new();
    }
    let mut scan = Scan { w: w as i32, h: h as i32, origin, lines: Vec::new() };
    if ready() {
        let (buf, sw, sh) = downscale_bgra(bgra, w, h, OCR_MAX_SIDE).unwrap_or_else(|| (bgra.to_vec(), w, h));
        if let Some(output) = sidecar_daemon(&buf, sw, sh).or_else(|| sidecar_oneshot(buf, sw, sh)) {
            scan.parse_scaled(&output, sw, sh);
            return scan.lines;
        }
    }
    if scan.native(bgra).is_err() { return Vec::new(); }
    scan.lines
}

pub(crate) fn scan_crop(p: &crate::platform::frame::Bgra, [x, y, w, h]: [f64; 4], crop_px: [usize; 4]) -> Vec<Line> {
    let Some(mut crop) = crate::panorama::crop_bgra(p, crop_px) else { return Vec::new() };
    let (sx, sy) = (w / f64::from(p.width.max(1)), h / f64::from(p.height.max(1)));
    let bounds = [x + crop_px[0] as f64 * sx, y + crop_px[1] as f64 * sy, crop.width as f64 * sx, crop.height as f64 * sy];
    if crop.width < 180 || crop.height < 120 { crop = crate::panorama::upscale_2x(&crop); }
    frame(&crop, bounds, 0)
}

pub(crate) fn frame(p: &crate::platform::frame::Bgra, [x, y, w, h]: [f64; 4], nodes: usize) -> Vec<Line> {
    let origin = (x.round() as i32, y.round() as i32);
    let mut lines = scan_blind(&p.data, p.width, p.height, origin, nodes);
    if w != f64::from(p.width) || h != f64::from(p.height) {
        let (sx, sy) = (w / f64::from(p.width), h / f64::from(p.height));
        for line in &mut lines {
            let [l, t, rw, rh] = line.rect;
            line.rect = [(x + f64::from(l - origin.0) * sx).round() as i32, (y + f64::from(t - origin.1) * sy).round() as i32, (f64::from(rw) * sx).round() as i32, (f64::from(rh) * sy).round() as i32];
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_when_uia_is_populated() {
        assert!(scan_blind(&[255; 32 * 32 * 4], 32, 32, (0, 0), 5).is_empty());
        assert!(scan_blind(&[], 0, 0, (0, 0), 0).is_empty());
        assert!(scan_blind(&[0; 4], u32::MAX, 2, (0, 0), 4).is_empty());
    }

    #[test]
    fn redacts_private_text_and_parses_daemon_array_and_jsonl() {
        let mut scan = Scan { w: 300, h: 120, origin: (-1920, 50), lines: vec![] };
        scan.parse(r#"[{"text":"sk-test-key","rect":[1,2,5,6]},{"text":"Сохранить","rect":[20,12,80,30]}]"#);
        assert_eq!(scan.lines.len(), 1);
        assert_eq!(scan.lines[0].text, "Сохранить");
        assert_eq!(scan.lines[0].rect, [-1900, 62, 80, 30]);
        shutdown(); // idempotent with no daemon running
    }

    #[test]
    fn downscale_bgra_caps_longest_side_and_scales_rects_back() {
        assert!(downscale_bgra(&[0; 1280 * 720 * 4], 1280, 720, 1280).is_none());
        let (scaled, sw, sh) = downscale_bgra(&vec![42u8; 1920 * 1080 * 4], 1920, 1080, 1280).unwrap();
        assert_eq!((sw, sh, scaled.len()), (1280, 720, 1280 * 720 * 4));
        let mut scan = Scan { w: 1920, h: 1080, origin: (100, 50), lines: vec![] };
        scan.parse_scaled(r#"{"text":"Файл","rect":[100,200,80,20]}"#, sw, sh);
        assert_eq!(scan.lines.len(), 1);
        assert_eq!(scan.lines[0].rect, [250, 350, 120, 30]);
    }

    #[test]
    fn rejects_unpinned_winocr_pack() {
        let dir = std::env::temp_dir().join(format!("windive-ocr-test-{}", std::process::id()));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        assert!(check(&dir).is_err());
        assert!(unpack(&dir, b"corrupt-zip".to_vec(), &AtomicBool::new(false)).is_err());
        let _ = fs::remove_dir_all(&dir);
    }

    #[test]
    fn windows_ocr_reads_rendered_latin_bitmap() {
        let _apt = crate::Apartment::new().unwrap();
        let mut bgra = vec![255; 280 * 96 * 4];
        let l = [16, 16, 16, 16, 16, 16, 31];
        for (i, rows) in [[17, 17, 17, 31, 17, 17, 17], [31, 16, 16, 30, 16, 16, 31], l, l, [14, 17, 17, 17, 17, 17, 14]].iter().enumerate() {
            for y in 0..56 {
                for x in 0..40 {
                    if rows[y / 8] & (16 >> (x / 8)) != 0 {
                        let at = ((20 + y) * 280 + 24 + i * 48 + x) * 4;
                        bgra[at..at + 3].fill(0);
                    }
                }
            }
        }
        let mut scan = Scan { w: 280, h: 96, origin: (0, 0), lines: vec![] };
        if OcrEngine::AvailableRecognizerLanguages().unwrap().Size().unwrap() == 0 {
            assert!(scan.native(&bgra).is_err());
            return;
        }
        scan.native(&bgra).unwrap();
        if let Ok(engine) = OcrEngine::TryCreateFromUserProfileLanguages()
            && engine.RecognizerLanguage().unwrap().LanguageTag().unwrap().to_string_lossy().starts_with("en")
        {
            assert!(scan.lines.iter().any(|line| line.text.replace(' ', "").eq_ignore_ascii_case("hello")));
        }
    }
}
