//! Read only the masked, unannotated frame. OCR labels never grant UIA authority.
use std::{
    fs, io::{Read, Write}, os::windows::{fs::{MetadataExt, OpenOptionsExt}, process::CommandExt},
    process::{Command, Stdio}, thread, time::{Duration, Instant},
};
use windows::{
    Graphics::Imaging::{BitmapAlphaMode, BitmapPixelFormat, SoftwareBitmap},
    Media::Ocr::OcrEngine, Storage::Streams::DataWriter,
};

pub(crate) struct Line {
    pub text: String,
    pub rect: [i32; 4],
}

struct Scan {
    w: i32, h: i32,
    origin: (i32, i32),
    lines: Vec<Line>,
}

impl Scan {
    fn push(&mut self, text: &str, [x,y,w,h]: [i32;4]) {
        let text = text.trim();
        if self.lines.len() >= 40 || text.is_empty() || crate::drive::private_text(text)
            || x < 0 || y < 0 || w <= 0 || h <= 0 || x > self.w-w || y > self.h-h {
            return;
        }
        let (Some(x), Some(y)) = (self.origin.0.checked_add(x), self.origin.1.checked_add(y)) else { return };
        if x.checked_add(w).is_none() || y.checked_add(h).is_none() { return; }
        let text = text.chars().filter(|c| !c.is_control()).take(120).collect::<String>();
        if text.is_empty() || crate::drive::private_text(&text) { return; }
        self.lines.push(Line { text, rect:[x,y,w,h] });
    }

    fn native(&mut self, bgra: &[u8]) -> windows::core::Result<()> {
        let engine = OcrEngine::TryCreateFromUserProfileLanguages().or_else(|_| {
            OcrEngine::TryCreateFromLanguage(&OcrEngine::AvailableRecognizerLanguages()?.GetAt(0)?)
        })?;
        let bitmap = SoftwareBitmap::CreateWithAlpha(BitmapPixelFormat::Bgra8,
            self.w, self.h, BitmapAlphaMode::Ignore)?;
        let writer = DataWriter::new()?;
        writer.WriteBytes(bgra)?;
        bitmap.CopyFromBuffer(&writer.DetachBuffer()?)?;
        let result = engine.RecognizeAsync(&bitmap)?.join()?;
        let lines = result.Lines()?;
        for i in 0..lines.Size()? {
            let line = lines.GetAt(i)?;
            let words = line.Words()?;
            let (mut l, mut t, mut r, mut b) = (self.w, self.h, 0, 0);
            for j in 0..words.Size()? {
                let rect = words.GetAt(j)?.BoundingRect()?;
                l = l.min(rect.X.floor() as i32);
                t = t.min(rect.Y.floor() as i32);
                r = r.max((rect.X + rect.Width).ceil() as i32);
                b = b.max((rect.Y + rect.Height).ceil() as i32);
            }
            self.push(&line.Text()?.to_string_lossy(), [l,t,r.saturating_sub(l),b.saturating_sub(t)]);
            if self.lines.len() == 40 { break; }
        }
        Ok(())
    }

    fn parse(&mut self, output: &str) {
        for row in output.lines() {
            if let Ok(value) = serde_json::from_str::<serde_json::Value>(row)
                && let Some(text) = value["text"].as_str()
                && let Ok(rect) = serde_json::from_value(value["rect"].clone()) {
                self.push(text, rect);
            }
            if self.lines.len() == 40 { break; }
        }
    }
}

// winocr.exe --bgra WIDTH HEIGHT: tightly packed BGRA on stdin, UTF-8 JSONL on stdout.
fn sidecar(bgra: &[u8], w: u32, h: u32) -> Option<String> {
    if crate::STORE { return None; }
    let deadline = Instant::now() + Duration::from_millis(2400);
    let mut path = crate::settings::local().ok()?;
    // Pin each component without following reparse points or allowing replacement.
    let mut handles = Vec::new();
    for name in ["WinDive", "Models", "WinOCR", "winocr.exe"] {
        path.push(name);
        let file = fs::OpenOptions::new().read(true).share_mode(1)
            .custom_flags(0x02000000 | 0x00200000).open(&path).ok()?;
        let m = file.metadata().ok()?;
        if m.file_attributes() & 0x400 != 0 || m.is_file() != (name == "winocr.exe") { return None; }
        handles.push(file);
    }
    let mut child = Command::new(&path).current_dir(path.parent()?).env_clear().creation_flags(0x08000000)
        .arg("--bgra").arg(w.to_string()).arg(h.to_string())
        .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null()).spawn().ok()?;
    // Neither a blocked stdin nor a full stdout pipe may stall the observer.
    let result = (|| {
        let mut input = child.stdin.take()?;
        let output = child.stdout.take()?;
        let data = bgra.to_vec();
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
        while Instant::now() < deadline && matches!(child.try_wait(), Ok(None)) {
            thread::sleep(Duration::from_millis(2));
        }
    }
    result
}

pub(crate) fn scan_blind(bgra: &[u8], w: u32, h: u32, origin: (i32,i32), uia_nodes: usize) -> Vec<Line> {
    if uia_nodes > 4 || bgra.is_empty() || w.checked_mul(h).and_then(|n| n.checked_mul(4))
        .map(|n| n as usize) != Some(bgra.len()) {
        return Vec::new();
    }
    let mut scan = Scan { w:w as i32, h:h as i32, origin, lines: Vec::new() };
    if let Some(output) = sidecar(bgra,w,h) { scan.parse(&output); }
    if scan.lines.is_empty() && scan.native(bgra).is_err() { return Vec::new(); }
    scan.lines
}

pub(crate) fn frame(p: &crate::platform::frame::Bgra, [x,y,w,h]: [f64;4], nodes: usize) -> Vec<Line> {
    let origin = (x.round() as i32, y.round() as i32);
    let mut lines = scan_blind(&p.data, p.width, p.height, origin, nodes);
    if w != f64::from(p.width) || h != f64::from(p.height) {
        let sx = w / f64::from(p.width);
        let sy = h / f64::from(p.height);
        for line in &mut lines {
            let [l,t,rw,rh] = line.rect;
            line.rect = [(x + f64::from(l-origin.0)*sx).round() as i32,
                (y + f64::from(t-origin.1)*sy).round() as i32,
                (f64::from(rw)*sx).round() as i32, (f64::from(rh)*sy).round() as i32];
        }
    }
    lines
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn skips_when_uia_is_populated() {
        assert!(scan_blind(&[255; 32*32*4], 32, 32, (0,0), 5).is_empty());
        assert!(scan_blind(&[], 0, 0, (0,0), 0).is_empty());
        assert!(scan_blind(&[0;4], u32::MAX, 2, (0,0), 4).is_empty());
    }

    #[test]
    fn redacts_private_text_and_applies_desktop_origin() {
        let mut scan = Scan { w:300, h:120, origin:(-1920,50), lines:vec![] };
        scan.parse(r#"{"text":"sk-test-key","rect":[1,2,5,6]}
{"text":"Пароль пользователя","rect":[1,2,5,6]}
{"text":"bad","rect":[290,0,25,6]}
{"text":"Сохранить","rect":[20,12,80,30]}"#);
        assert_eq!(scan.lines.len(), 1);
        assert_eq!(scan.lines[0].text, "Сохранить");
        assert_eq!(scan.lines[0].rect, [-1900,62,80,30]);
        let long = "Я".repeat(125);
        scan.push(&format!("{long} sk-hidden"), [1,2,3,4]);
        assert_eq!(scan.lines.len(), 1);
        for _ in 0..45 { scan.push(&long, [1,2,3,4]); }
        assert_eq!(scan.lines.len(), 40);
        assert_eq!(scan.lines[39].text.chars().count(), 120);
    }

    #[test]
    fn windows_ocr_reads_rendered_latin_bitmap() {
        let _apt = crate::Apartment::new().unwrap();
        // HELLO, 5x7 glyphs scaled in memory, independent of fonts and desktop DPI.
        let mut bgra = vec![255; 280*96*4];
        let l = [16,16,16,16,16,16,31];
        let glyphs = [[17,17,17,31,17,17,17], [31,16,16,30,16,16,31], l, l, [14,17,17,17,17,17,14]];
        for (i, rows) in glyphs.iter().enumerate() {
            for y in 0..56 {
                for x in 0..40 {
                    if rows[y/8] & (16 >> (x/8)) != 0 {
                        let at = ((20+y)*280+24+i*48+x)*4;
                        bgra[at..at+3].fill(0);
                    }
                }
            }
        }
        let mut scan = Scan { w:280, h:96, origin:(0,0), lines:vec![] };
        let languages = OcrEngine::AvailableRecognizerLanguages().unwrap();
        if languages.Size().unwrap() == 0 {
            assert!(scan.native(&bgra).is_err());
            return;
        }
        scan.native(&bgra).unwrap();
        if let Ok(engine) = OcrEngine::TryCreateFromUserProfileLanguages()
            && engine.RecognizerLanguage().unwrap().LanguageTag().unwrap().to_string_lossy().starts_with("en") {
            assert!(scan.lines.iter().any(|line| line.text.replace(' ', "").eq_ignore_ascii_case("hello")));
        }
    }
}
