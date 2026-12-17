//! Read-only adapter for one installed ASR graph. No Type executable, JS,
//! microphone, recordings, preferences or network access is needed here.
use super::{Api, Fft320, Obj, P, Session, null_mut, verified, verified_file};
use std::{
    ffi::OsString,
    fs,
    os::windows::{ffi::OsStringExt, fs::MetadataExt},
    path::{Path, PathBuf},
};
use windows::Win32::{
    Storage::FileSystem::FILE_ATTRIBUTE_REPARSE_POINT,
    System::Com::CoTaskMemFree,
    UI::Shell::{FOLDERID_LocalAppData, KF_FLAG_DONT_VERIFY, SHGetKnownFolderPath},
};

const ROOT: &str = r"Programs\Type\resources";
const MODEL: &str = r"gigatype-model\asr\model";
const DLL: &str = r"app.asar.unpacked\node_modules\onnxruntime-node\bin\napi-v6\win32\x64\onnxruntime.dll";
const BAD: &str = "Локальная модель GigaAM v4 не найдена или изменилась. Выберите совместимый пакет речи.";
const BLANK: usize = 1024;
const CLASSES: usize = BLANK + 1;

// Type ASR asr.gigaam_v4.v1.0 and its Windows x64 ORT 1.23.2. A different
// graph can change input types, token semantics or external tensor paths.
type Asset = (&'static str, u64, &'static str);
#[rustfmt::skip]
const CONFIG: Asset = ("config.yaml", 2826, "1e0e9d499436e70e9766fa711c595eed13e1b6ff61a123ab121b6d48e5a6d122");
#[rustfmt::skip]
const GRAPH: Asset = ("model.onnx", 2_629_089, "4050c48fdb3def51c1224c596d341e2ffe17f8272b5bfe95e02fcf5f2fe8b1f0");
#[rustfmt::skip]
const WEIGHTS: Asset = ("model.weights", 246_003_972, "9d2865e83ed56462cfd5cfee75406bead4a613566ae65a1191d4fba26f17f221");
#[rustfmt::skip]
const VOCAB: Asset = ("vocab.txt", 5118, "19c3be3dfcbb18176b7aaad4fcbb29130aafbe1e8ea3a7292a048706fe781261");
#[rustfmt::skip]
const RUNTIME: Asset = (DLL, 23_595_552, "63168d83986667a1d3b3af081dffe4afc3f3ffbc6235e5862c4bae51b411adaf");

// Resolve only fixed relative paths below the current user's Windows known
// folder, rejecting junctions, links and other redirected components.
fn fixed(base: &Path, relative: &str) -> Option<PathBuf> {
    let mut full = base.to_owned();
    for part in Path::new(relative) {
        full.push(part);
        if fs::symlink_metadata(&full).ok()?.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return None;
        }
    }
    Some(full)
}

fn locations() -> Option<(PathBuf, PathBuf)> {
    // SAFETY: the shell allocates this NUL-terminated string for the caller.
    let local = unsafe {
        let p = SHGetKnownFolderPath(&FOLDERID_LocalAppData, KF_FLAG_DONT_VERIFY, None).ok()?;
        let path = PathBuf::from(OsString::from_wide(p.as_wide()));
        CoTaskMemFree(Some(p.0.cast()));
        path
    };
    if !local.is_absolute() {
        return None;
    }
    let root = fixed(&local, ROOT)?;
    let model = fixed(&root, MODEL)?;
    let dll = fixed(&root, DLL)?;
    for (name, size, _) in [CONFIG, GRAPH, WEIGHTS, VOCAB, RUNTIME] {
        let path = if name == DLL { dll.clone() } else { model.join(name) };
        let m = fs::symlink_metadata(path).ok()?;
        if !m.is_file() || m.len() != size || m.file_attributes() & FILE_ATTRIBUTE_REPARSE_POINT.0 != 0 {
            return None;
        }
    }
    Some((model, dll))
}

/// UI discovery reads only metadata and the pinned 2.8 KB configuration.
pub(crate) fn installed() -> Option<PathBuf> {
    let (model, _) = locations()?;
    verified(&model.join(CONFIG.0), CONFIG.2, CONFIG.1).ok()?;
    Some(model)
}

pub(crate) struct LocalAsr {
    // Keep the environment alive until after ORT releases the session.
    session: Session,
    env: Obj,
    fft: Fft320,
    mel: Vec<Vec<(usize, f32)>>,
    vocab: Vec<String>,
    tail: Vec<i16>,
    frames: Vec<[f32; 64]>,
    text: String,
}

fn filters() -> Vec<Vec<(usize, f32)>> {
    // HTK mel points, interpolated as triangles in Hz. At 16 kHz with
    // n_fft=320 the 161 nonnegative FFT bins are exactly 50 Hz apart.
    let edges: [f64; 66] = std::array::from_fn(|i| 700.0 * ((1.0_f64 + 8000.0 / 700.0).powf(i as f64 / 65.0) - 1.0));
    edges
        .windows(3)
        .map(|p| {
            (0..=160)
                .filter_map(|bin| {
                    let hz = bin as f64 * 50.0;
                    let w = ((hz - p[0]) / (p[1] - p[0])).min((p[2] - hz) / (p[2] - p[1]));
                    (w > 0.0).then_some((bin, w as f32))
                })
                .collect()
        })
        .collect()
}

fn tokens(scores: &[f32], vocab: &[String]) -> Result<String, String> {
    if !scores.len().is_multiple_of(CLASSES) || vocab.len() != CLASSES {
        return Err(BAD.into());
    }
    let mut text = String::new();
    // The transducer's Loop already decoded the sequence. Its last OneHot
    // maps padding to <blk>. Never apply CTC repeat collapse here.
    for row in scores.chunks_exact(CLASSES) {
        let id = row.iter().position(|&v| v == 1.0).ok_or(BAD)?;
        if id != BLANK && id != 0 {
            text.push_str(&vocab[id]);
        }
    }
    Ok(text)
}

impl LocalAsr {
    pub(crate) fn open(pack: &Path) -> Result<Self, String> {
        let (model, dll) = locations().ok_or(BAD)?;
        // Never resolve or load files using an arbitrary settings path.
        if pack != model && !model.canonicalize().is_ok_and(|p| p == pack) {
            return Err(BAD.into());
        }
        let (session, env, vocab) = {
            // Read locks cover validation and ORT creation (including loading
            // external tensors). No extra locks survive opening the session.
            let _cfg = verified_file(&model.join(CONFIG.0), CONFIG.2, CONFIG.1).map_err(|_| BAD)?;
            let (_, bytes) = verified(&model.join(VOCAB.0), VOCAB.2, VOCAB.1).map_err(|_| BAD)?;
            let vocab: Vec<String> = std::str::from_utf8(&bytes)
                .map_err(|_| BAD)?
                .lines()
                .map(str::to_owned)
                .collect();
            if vocab.len() != CLASSES || vocab[0] != "<unk>" || vocab[BLANK] != "<blk>" {
                return Err(BAD.into());
            }
            let _graph = verified_file(&model.join(GRAPH.0), GRAPH.2, GRAPH.1).map_err(|_| BAD)?;
            let _weights = verified_file(&model.join(WEIGHTS.0), WEIGHTS.2, WEIGHTS.1).map_err(|_| BAD)?;
            let _dll = verified_file(&dll, RUNTIME.2, RUNTIME.1).map_err(|_| BAD)?;
            let a = Api::load(&dll)?;
            let mut p = null_mut();
            ort!(a, 3, (i32, *const i8, *mut P), 3, c"WinDive".as_ptr(), &mut p);
            let env = Obj(p, a.clone(), 92);
            ort!(a, 6, (P), env.0);
            ort!(a, 10, (*mut P), &mut p);
            let opts = Obj(p, a.clone(), 100);
            ort!(a, 24, (P, i32), opts.0, 2);
            ort!(a, 25, (P, i32), opts.0, 1);
            ort!(
                a,
                130,
                (P, *const i8, *const i8),
                opts.0,
                c"session.intra_op.allow_spinning".as_ptr(),
                c"0".as_ptr()
            );
            let session = Session::from_path(&env, &opts, &model.join(GRAPH.0))?;
            if session.inputs.len() != 2
                || session.outputs.len() != 1
                || session.inputs[0].as_bytes() != b"audio_signal"
                || session.inputs[1].as_bytes() != b"length"
                || session.outputs[0].as_bytes() != b"logits"
            {
                return Err(BAD.into());
            }
            (session, env, vocab)
        };
        let window: [f32; 320] =
            std::array::from_fn(|i| (0.5 - 0.5 * (std::f64::consts::TAU * i as f64 / 320.0).cos()) as f32);
        Ok(Self {
            session,
            env,
            vocab,
            fft: Fft320::new(&window)?,
            mel: filters(),
            tail: Vec::with_capacity(640),
            frames: Vec::new(),
            text: String::new(),
        })
    }

    pub(crate) fn reset(&mut self) {
        self.tail.clear();
        self.frames.clear();
        self.text.clear();
    }

    pub(crate) fn accept(&mut self, audio: &[i16]) -> Result<(), String> {
        self.tail.extend_from_slice(audio);
        let mut offset = 0;
        while offset + 320 <= self.tail.len() {
            let mut power = [0f32; 161];
            self.fft.power(&self.tail[offset..offset + 320], &mut power);
            let frame = std::array::from_fn(|i| {
                let energy: f32 = self.mel[i].iter().map(|&(k, w)| power[k] * w).sum();
                energy.max(1e-9).ln()
            });
            self.frames.push(frame);
            offset += 160;
            // Limit full-context attention to the configured 20 s segment.
            // Short commands go straight to decode when the utterance ends.
            if self.frames.len() == 1999 {
                self.decode()?;
            }
        }
        self.tail.drain(..offset);
        Ok(())
    }

    fn decode(&mut self) -> Result<(), String> {
        let n = self.frames.len();
        if n == 0 {
            return Ok(());
        }
        let mut signal = vec![0f32; n * 64];
        for (t, frame) in self.frames.iter().enumerate() {
            for (band, &v) in frame.iter().enumerate() {
                signal[band * n + t] = v;
            }
        }
        let a = &self.env.1;
        let inputs = [
            Obj::tensor(a, &[1, 64, n as i64], &signal)?,
            Obj::tensor(a, &[1], &[n as i64])?,
        ];
        let out = self.session.run(&inputs)?;
        let piece = tokens(out.first().ok_or(BAD)?.read::<f32>()?, &self.vocab)?;
        if !self.text.is_empty() && !piece.starts_with(' ') && !piece.is_empty() {
            self.text.push(' ');
        }
        self.text.push_str(&piece);
        self.frames.clear();
        Ok(())
    }

    pub(crate) fn finish(&mut self) -> Result<String, String> {
        let result = self.decode().map(|_| self.text.trim().to_owned());
        self.reset();
        result
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn one_hot_preserves_repetitions_and_spaces() {
        let mut vocab = vec![String::new(); CLASSES];
        vocab[1] = "к".into();
        vocab[2] = " да".into();
        vocab[880] = " ".into();
        let ids = [1, 1, BLANK, 2, 880, 1];
        let mut scores = vec![0.0; CLASSES * ids.len()];
        for (t, id) in ids.into_iter().enumerate() {
            scores[t * CLASSES + id] = 1.0;
        }
        assert_eq!(tokens(&scores, &vocab).unwrap(), "кк да к");
        assert!(tokens(&scores[1..], &vocab).is_err());
    }
}
