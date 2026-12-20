//! Native GigaEdge TTS, tts.oss.1.0.0 (MIT). Pinned CPU VITS graph.
//! Russian command feedback only. No shell, Python, cloud, or SAPI required.
use super::*;
use std::{collections::HashMap, fs::File, path::PathBuf};

pub const RATE: u32 = 24000;
pub const ENABLE: &str = "Голосовые ответы включены";
const ALPHABET: &str = "_ ~*.,;:?!-()\"абвгдеёжзийклмнопрстуфхцчшщъыьэюяАЯОЁУЮЫИЭЕ^";
const FILES: &str = include_str!("edge.json");
const ERROR: &str = "Не удалось подготовить голос GigaEdge TTS";
const BAD: &str = "Некорректные данные GigaEdge TTS";
const STRESS: &str = "голосовЫе отвЕты включенЫ озвУчка провЕрка готОво вЫполнено отвЕт открЫть открЫто нА экрАне окнА окнО какОе вИжу вИдно нОмер нОмеру номерОв номерА скажИте нажмИ вЫбрано Из другУю дЕйствие отпрАвлено отпрАвлен подтвержденО подтверждЁн подтвержденА подтверждЁнный перехОд смЕна провЕрьте нажАтие изменИлось актИвное смЕнилось положЕние элемЕнта пОле ужЕ фОкусе флАжок переключЁн нажАта кнОпка кнОпки состоЯнии состоЯние ввОд комАнда отпрАвлена крУпнее сЕтка приблИзь клЕтку подскАзки скрЫты клИк провЕрь интерфЕйс итОг удалОсь вЫполнить пЕред повтОром завершенО результАт перетАскивание исчезлА изменИлся нЕт подтверждЕния перемещенО вЫбрана тЕкст вЫключена другОй монитОр экрАн экрАна автоматИчески автоматИческий нАйден покАжите покАжи сЕтку зАново фОкус счЁтчик показАние калькулЯтора другОе увеличЕние вЫбор приложЕние вЫключен включЁн запУщено диктОвка нажАт возвращЁн двА пЯть нУжном элемЕнт";
const LOW: [&str; 20] = [
    "нОль",
    "одИн",
    "двА",
    "трИ",
    "четЫре",
    "пЯть",
    "шЕсть",
    "сЕмь",
    "вОсемь",
    "дЕвять",
    "дЕсять",
    "одИннадцать",
    "двенАдцать",
    "тринАдцать",
    "четЫрнадцать",
    "пятнАдцать",
    "шестнАдцать",
    "семнАдцать",
    "восемнАдцать",
    "девятнАдцать",
];
const TENS: [&str; 10] = [
    "",
    "",
    "двАдцать",
    "трИдцать",
    "сОрок",
    "пятьдесЯт",
    "шестьдесЯт",
    "сЕмьдесят",
    "вОсемьдесят",
    "девянОсто",
];

fn number(n: &str) -> String {
    match n.parse::<usize>() {
        Ok(v @ 0..=19) => LOW[v].into(),
        Ok(v @ 20..=99) if v % 10 == 0 => TENS[v / 10].into(),
        Ok(v @ 20..=99) => format!("{} {}", TENS[v / 10], LOW[v % 10]),
        Ok(100) => "стО".into(),
        _ => n
            .chars()
            .filter_map(|c| c.to_digit(10))
            .map(|d| LOW[d as usize])
            .collect::<Vec<_>>()
            .join(" "),
    }
}
fn normalize(text: &str) -> R<String> {
    let mut result = String::new();
    let mut word = String::new();
    let flush = |out: &mut String, w: &mut String| {
        if w.is_empty() {
            return;
        }
        if !out.is_empty() {
            out.push(' ');
        }
        if w.as_bytes()[0].is_ascii_digit() {
            out.push_str(&number(w));
        } else if let Some(marked) = STRESS.split_whitespace().find(|s| s.to_lowercase() == *w) {
            out.push_str(marked);
        } else {
            out.push_str(w)
        }
        w.clear();
    };
    for c in text.chars().take(180).flat_map(char::to_lowercase).chain([' ']) {
        if c.is_ascii_digit() || ('а'..='я').contains(&c) || c == 'ё' {
            if !word.is_empty() && word.as_bytes()[0].is_ascii_digit() != c.is_ascii_digit() {
                flush(&mut result, &mut word);
            }
            word.push(c)
        } else {
            flush(&mut result, &mut word);
            if matches!(c, '.' | ',' | '!' | '?' | ';' | ':') && result.ends_with(char::is_alphabetic) {
                result.push(c)
            }
        }
    }
    if !result.ends_with(['.', '?', '!']) {
        result.push('.')
    }
    if !result.chars().any(char::is_alphabetic) || result.chars().count() > 260 {
        return Err(BAD.into());
    }
    Ok(result)
}

pub struct Edge {
    bert: Session,
    pause: Session,
    q: Session,
    full: Session,
    length: Session,
    flow: Session,
    decoder: Session,
    vocab: HashMap<String, i64>,
    _env: Obj,
    _locks: Vec<File>,
}
fn models() -> R<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|d| d.is_absolute())
        .map(|d| d.join("WinDive").join("Models"))
        .ok_or_else(|| ERROR.to_owned())
}
pub(crate) fn assets() -> R<std::collections::BTreeMap<String, (u64, String)>> {
    serde_json::from_str(FILES).map_err(|_| BAD.to_owned())
}
const RUNTIME: &str = "runtime/onnxruntime/capi/onnxruntime.dll";
fn runtime(base: &Path) -> PathBuf {
    let local = base.join("gigaedge-tts").join(RUNTIME);
    if local.is_file() {
        local
    } else {
        crate::speech_setup::default_pack(base).join(RUNTIME)
    }
}
pub fn present() -> bool {
    let Ok(base) = models() else { return false };
    runtime(&base).is_file()
        && assets().is_ok_and(|items| {
            items.into_iter().all(|(name, (size, _))| {
                base.join("gigaedge-tts")
                    .join(name)
                    .metadata()
                    .is_ok_and(|m| m.len() == size)
            })
        })
}
impl Edge {
    pub fn new() -> R<Self> {
        let base = models()?;
        let root = base.join("gigaedge-tts");
        let pack = root.join("model/models");
        let mut locks = Vec::new();
        // Pin every signed file, including external ONNX .data and the
        // vocabulary, until the last path-based graph load has returned.
        let mut parents = Vec::new();
        for (file, (size, hash)) in assets()? {
            let path = root.join(&file);
            let lock = verified_file(&path, &hash, size)
                .map_err(|_| format!("Проверьте файлы GigaEdge TTS · {file}"))?;
            parents.extend(stamp::pin_parents(&path, &lock).ok_or(BAD)?);
            locks.push(lock);
        }
        let path = runtime(&base);
        let idx: Value = serde_json::from_slice(include_bytes!("manifest.json")).map_err(|_| BAD)?;
        let _lock = verified_file(&path, idx[RUNTIME].as_str().ok_or(BAD)?, 100_000_000)
            .map_err(|_| "Проверьте установку GigaEdge TTS и ONNX Runtime.")?;
        let a = Api::load(&path, &_lock)?;
        let mut p = null_mut();
        ort!(a, 3, (i32, *const i8, *mut P), 3, c"WinDive".as_ptr(), &mut p);
        let env = Obj(p, a.clone(), 92);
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
        let load =
            |name: &str| Session::from_path(&env, &opts, &pack.join(name)).map_err(|_| format!("{ERROR} · {name}"));
        let vocab = std::fs::read_to_string(pack.join("bert_vocab.txt"))
            .map_err(|_| BAD)?
            .lines()
            .filter(|s| !s.is_empty())
            .enumerate()
            .map(|(i, t)| (t.to_owned(), i as i64))
            .collect();
        Ok(Self {
            bert: load("bert.onnx")?,
            pause: load("pause_predictor.onnx")?,
            q: load("text_qf0.onnx")?,
            full: load("full_text.onnx")?,
            length: load("length_regulator.onnx")?,
            flow: load("flow.onnx")?,
            decoder: load("decoder.onnx")?,
            vocab,
            _env: env,
            _locks: locks,
        })
    }
    fn tokens(&self, text: &[char]) -> R<(Vec<i64>, Vec<usize>)> {
        let mut idx = vec![0; text.len()];
        let mut ids = vec![];
        let mut i = 0;
        while i < text.len() {
            if text[i] == ' ' {
                i += 1;
                continue;
            }
            let start = i;
            let mut end = i + 1;
            if text[i].is_alphabetic() {
                while end < text.len() && text[end].is_alphabetic() {
                    end += 1;
                }
            }
            while i < end {
                let next = (i + 1..=end)
                    .rev()
                    .find_map(|b| {
                        let mut s = if i == start { String::new() } else { String::from("##") };
                        s.extend(&text[i..b]);
                        self.vocab.get(&s).map(|id| (b, *id))
                    })
                    .or_else(|| self.vocab.get("[UNK]").map(|id| (end, *id)))
                    .ok_or(BAD)?;
                idx[i..next.0].fill(ids.len());
                ids.push(next.1);
                i = next.0;
            }
        }
        Ok((ids, idx))
    }

    // The first 19 usable 256-sample frames can play while the next ones are inferred.
    pub fn stream(&self, text: &str, mut emit: impl FnMut(&[i16]) -> R<()>) -> R<()> {
        let text = normalize(text)?;
        let chars: Vec<_> = text.chars().collect();
        let plain: Vec<_> = text.to_lowercase().chars().collect();
        let (ids, ix) = self.tokens(&plain)?;
        let a = &self._env.1;
        let ints = |shape: &[i64], v: &[i64]| Obj::tensor(a, shape, v);
        let mono = |x: i64| ints(&[1], &[x]);
        let num = |v: f32| Obj::tensor(a, &[1], &[v]);
        let ts = [1, ids.len() as i64];
        let bm = ints(&ts, &vec![1; ids.len()])?;
        let embeddings = self.bert.run_refs(&[&ints(&ts, &ids)?, &bm])?;
        let bert = embeddings.first().ok_or(BAD)?;
        let pause = self.pause.run_refs(&[bert])?;
        let score = pause.first().ok_or(BAD)?.read::<f32>()?;
        if score.len() != 2 * ids.len() {
            return Err(BAD.into());
        }
        let mut symbols = vec![0];
        let mut positions = Vec::new();
        for (k, &c) in chars.iter().enumerate() {
            symbols.extend([ALPHABET.chars().position(|t| t == c).ok_or(BAD)? as i64, 0]);
            positions.push(c.is_alphabetic().then_some(ix[k]));
            let j = ix[k] * 2;
            if c.is_alphabetic() && chars.get(k + 1) == Some(&' ') && score[j + 1] - score[j] > 0.8473 {
                symbols.extend([ALPHABET.chars().count() as i64 - 1, 0]);
                positions.push(None);
            }
        }
        let n = symbols.len();
        let dims = [1, n as i64];
        let tm = ints(&dims, &vec![1; n])?;
        let speaker = mono(0)?;
        let q = self.q.run_refs(&[&ints(&dims, &symbols)?, &tm, bert, &bm, &speaker])?;
        let log = q.get(1).ok_or(BAD)?.read::<f32>()?;
        if log.len() != ids.len() * 30 {
            return Err(BAD.into());
        }
        let mut labels = vec![5_i64; n * 5];
        for (k, pos) in positions.into_iter().enumerate() {
            let Some(t) = pos else { continue };
            for feature in 0..5 {
                let mut best = 0;
                for j in 1..5 {
                    if log[t * 30 + 5 * j + feature] > log[t * 30 + best * 5 + feature] {
                        best = j
                    }
                }
                let value = if feature == 0 { 2 } else { best as i64 };
                labels[(k * 2 + 1) * 5 + feature] = value;
                labels[(k * 2 + 2) * 5 + feature] = value;
            }
        }
        let pred = self.full.run_refs(&[
            &q[0],
            &tm,
            &ints(&[1, n as i64, 5], &labels)?,
            bert,
            &bm,
            &speaker,
            &Obj::tensor(a, &dims, &vec![1f32; n])?,
            &num(0.4)?,
        ])?;
        let frames = *pred.get(3).ok_or(BAD)?.read::<i64>()?.first().ok_or(BAD)?;
        if !(1..=1300).contains(&frames) {
            return Err(BAD.into());
        }
        let len = frames as usize;
        let dur = pred[2].read::<f32>()?.iter().sum::<f32>().round() as usize;
        let length = self.length.run_refs(&[
            &pred[0],
            &pred[1],
            &pred[2],
            &ints(&[1, 1, frames, n as i64], &vec![1; len * n])?,
            &num(0.2)?,
        ])?;
        let z = length.first().ok_or(BAD)?.read::<f32>()?;
        let mask = length.get(1).ok_or(BAD)?.read::<i64>()?;
        if z.len() != 192 * len || mask.len() != len || dur == 0 {
            return Err(BAD.into());
        }
        let mut flow = Obj::tensor::<f32>(a, &[4, 4, 1, 192, 2], &[])?;
        let mut dec = Obj::tensor::<f32>(a, &[1, 13800], &[])?;
        const BLOCK: usize = 32;
        const STEP: usize = 19;
        const OVERLAP: usize = BLOCK - STEP;
        let mut x = vec![0f32; 192 * BLOCK];
        let total = len.min(dur);
        let mut audible = false;
        for offset in (0..total).step_by(STEP) {
            let take = if offset == 0 { BLOCK } else { STEP };
            let begin = offset + BLOCK - take;
            let window = take + 23;
            if begin < len {
                let mut f = vec![0f32; 192 * window];
                let mut y = vec![0; window];
                let size = window.min(len - begin);
                for c in 0..192 {
                    f[c * window..c * window + size].copy_from_slice(&z[c * len + begin..c * len + begin + size])
                }
                y[..size].copy_from_slice(&mask[begin..begin + size]);
                let mut part = self.flow.run_refs(&[
                    &Obj::tensor(a, &[1, 192, window as i64], &f)?,
                    &ints(&[1, 1, window as i64], &y)?,
                    &flow,
                    &mono(window as i64)?,
                    &mono(23)?,
                    &speaker,
                ])?;
                if part.len() != 2 {
                    return Err(BAD.into());
                }
                flow = part.pop().ok_or(BAD)?;
                let out = part[0].read::<f32>()?;
                if out.len() != 192 * window {
                    return Err(BAD.into());
                }
                for c in 0..192 {
                    x[(c + 1) * BLOCK - take..(c + 1) * BLOCK].copy_from_slice(&out[c * window..c * window + take]);
                }
            }
            let mut part = self.decoder.run_refs(&[
                &Obj::tensor(a, &[1, 192, 32], &x)?,
                &dec,
                &mono(32)?,
                &mono(13)?,
                &speaker,
            ])?;
            if part.len() != 2 {
                return Err(BAD.into());
            }
            dec = part.pop().ok_or(BAD)?;
            let samples = part[0].read::<f32>()?;
            if samples.len() % BLOCK != 0 || samples.is_empty() {
                return Err(BAD.into());
            }
            let pcm: Vec<i16> = samples[..(total - offset).min(STEP) * (samples.len() / BLOCK)]
                .iter()
                .map(|v| (v.clamp(-0.95, 0.95) * 32400.0) as i16)
                .collect();
            let mut skip = 0;
            if !audible {
                if let Some(i) = pcm.iter().position(|v| v.unsigned_abs() > 90) {
                    skip = i.saturating_sub(480);
                    audible = true
                }
            }
            if audible {
                emit(&pcm[skip..])?
            }
            for row in x.chunks_exact_mut(BLOCK) {
                row.copy_within(STEP.., 0);
                row[OVERLAP..].fill(0.0);
            }
        }
        if audible { Ok(()) } else { Err(BAD.into()) }
    }
    pub fn render(&self, text: &str) -> R<Vec<i16>> {
        let mut pcm = Vec::new();
        self.stream(text, |data| {
            pcm.extend_from_slice(data);
            Ok(())
        })?;
        Ok(pcm)
    }
}
