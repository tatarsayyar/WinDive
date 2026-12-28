//! A registry can replace compatible weights, not the inference ABI.
//! Both signatures cover the same bytes. RSA pins the delegated Ed25519 key.
use super::{INVALID, R, Value};
use crate::update;
use std::time::{SystemTime, UNIX_EPOCH};
#[cfg(any(test,feature="desktop-lab"))]
use std::{
    io::Read,
    os::windows::fs::OpenOptionsExt,
    path::Path,
    sync::atomic::AtomicBool,
};
#[cfg(any(test,feature="desktop-lab"))]
const BUNDLED: &[u8] = include_bytes!("models.json");
#[cfg(any(test,feature="desktop-lab"))]
const FEED: &str = "/tatarsayyar/WinDive/releases/latest/download/models.json";
const LIMIT: usize = 2 * 1024 * 1024;
// ORT still decodes protobuf lengths internally. Keep all lengths below i32::MAX.
pub(super) const GRAPH_LIMIT: u64 = 2_147_483_647;
fn valid_file(f: &Value, name: &str) -> bool {
    let max = if name.ends_with(".onnx") { GRAPH_LIMIT } else { 1_000_000_000 };
    f["size"].as_u64().is_some_and(|n| n > 0 && n <= max)
        && f["sha256"].as_str().is_some_and(hash)
}

const SIGNATURE: &str = "Подпись реестра GigaAM недействительна.";
#[derive(Clone)]
pub(crate) struct Registry {
    pub data: Value,
    #[cfg(any(test,feature="desktop-lab"))]
    pub envelope: Vec<u8>,
    #[cfg(any(test,feature="desktop-lab"))]
    pub legacy: bool,
}
fn field<'a>(v: &'a Value, name: &str) -> R<&'a str> {
    v[name].as_str().ok_or_else(|| INVALID.into())
}
fn hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
}
fn version(s: &str) -> R<[u32; 3]> {
    let mut parts = s.split('.');
    let mut v = [0; 3];
    for n in &mut v {
        let part = parts.next().ok_or(INVALID)?;
        *n = part.parse().map_err(|_| INVALID)?;
        if n.to_string() != part {
            return Err(INVALID.into());
        }
    }
    if parts.next().is_some() {
        return Err(INVALID.into());
    }
    Ok(v)
}

// These optional constraints live inside the doubly signed payload.
// key_id is SHA-256 of the raw Ed25519 public key. not_after is Unix UTC seconds.
fn policy(d: &Value, signer: &[u8], now: u64) -> R<()> {
    if d.get("key_id").is_some() && !field(d, "key_id")?.eq_ignore_ascii_case(&crate::sha256(signer)?) {
        return Err(SIGNATURE.into());
    }
    if let Some(expiry) = d.get("not_after") {
        if now >= expiry.as_u64().ok_or(INVALID)? {
            return Err("Срок действия реестра GigaAM истёк.".into());
        }
    }
    if d.get("min_app_version").is_some()
        && version(field(d, "min_app_version")?)? > version(crate::VERSION.split('-').next().ok_or(INVALID)?)?
    {
        return Err("Для этой речевой модели обновите WinDive.".into());
    }
    Ok(())
}
fn normalize_hashes(v: &mut Value) {
    if let Some(map) = v.as_object_mut() {
        for (k, v) in map {
            if k == "sha256" {
                if let Value::String(s) = v {
                    s.make_ascii_lowercase();
                }
            } else {
                normalize_hashes(v);
            }
        }
    }
}
impl Registry {
    pub fn parse(bytes: &[u8]) -> R<Self> {
        if bytes.len() > LIMIT {
            return Err(INVALID.into());
        }
        let v: Value = serde_json::from_slice(bytes).map_err(|_| INVALID)?;
        let key = field(&v, "signer")?;
        let body = field(&v, "payload")?;
        update::verify(
            format!("WinDive-Models-v1~{key}~{body}").as_bytes(),
            field(&v, "authorization")?,
        )
        .map_err(|_| SIGNATURE)?;
        let decode = |s: &str| data_encoding::BASE64.decode(s.as_bytes()).map_err(|_| SIGNATURE);
        let pk = ed25519_dalek::VerifyingKey::try_from(decode(key)?.as_slice()).map_err(|_| SIGNATURE)?;
        let signature = ed25519_dalek::Signature::from_slice(&decode(field(&v, "ed25519")?)?).map_err(|_| SIGNATURE)?;
        let payload = decode(body)?;
        pk.verify_strict(&payload, &signature).map_err(|_| SIGNATURE)?;
        let mut data: Value = serde_json::from_slice(&payload).map_err(|_| INVALID)?;
        let now = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_err(|_| INVALID)?
            .as_secs();
        policy(&data, pk.as_bytes(), now)?;
        normalize_hashes(&mut data);
        let r = Self {
            data,
            #[cfg(any(test,feature="desktop-lab"))]
            envelope: bytes.to_vec(),
            #[cfg(any(test,feature="desktop-lab"))]
            legacy: false,
        };
        r.validate()?;
        Ok(r)
    }
    pub fn revision(&self) -> u64 {
        self.data["revision"].as_u64().unwrap_or_default()
    }
    pub fn graphs(&self) -> R<[&str; 3]> {
        let g = &self.data["graphs"];
        let name = |i: usize| g[i].as_str().ok_or_else(|| INVALID.to_string());
        Ok([name(0)?, name(1)?, name(2)?])
    }
    pub fn context(&self) -> usize {
        self.data["profiles"]["stream"]["context_ms"].as_u64().unwrap_or(0) as usize
    }
    pub fn profile_context(&self, rnnt: bool) -> usize {
        if rnnt {
            self.data["profiles"]["dictation"]["context_ms"].as_u64().unwrap_or(0) as usize
        } else {
            self.context()
        }
    }
    // Only the historical, exact v1 checkpoint may omit its extraction recipe.
    // Both the extracted head and the source checkpoint have a signed digest.
    pub fn e2e_ranges(&self) -> R<[(u64, usize); 2]> {
        let src = &self.data["source"];
        let Some(recipe) = src.get("e2e_ranges") else {
            if self.data["schema"] == 1
                && src["sha256"] == "ba841f31bfbaaadb0bf6501549e6875d5881b77285ba68e1479b381e74d32ba3"
                && src["size"] == 472398109u64
            {
                return Ok([(471924736, 448512), (472373376, 584)]);
            }
            return Err(INVALID.into());
        };
        if recipe.as_array().is_none_or(|a| a.len() != 2) {return Err(INVALID.into());}
        let source_size = src["size"].as_u64().ok_or(INVALID)?;
        let mut entries = [(0, 448512usize), (0, 584usize)];
        let mut prior = 0;
        for (item, (offset, length)) in recipe.as_array().ok_or(INVALID)?.iter().zip(&mut entries) {
            *offset = item[0].as_u64().ok_or(INVALID)?;
            if item.as_array().is_none_or(|a|a.len()!=2) || item[1].as_u64()!=Some(*length as u64)
                || *offset < prior || *offset % 4 != 0 {return Err(INVALID.into());}
            prior = offset.checked_add(*length as u64).filter(|end| *end <= source_size).ok_or(INVALID)?;
        }
        Ok(entries)
    }
    fn validate(&self) -> R<()> {
        let d = &self.data;
        let p = &d["profiles"];
        if !matches!(d["schema"].as_u64(), Some(1 | 2))
            || self.revision() == 0
            || !matches!(self.context(), 160 | 320 | 640)
            || p["stream"]["head"] != "raw_ctc"
            || !matches!(self.profile_context(true), 160 | 320 | 640)
            || (p["dictation"]["head"] != "e2e_rnnt" && self.profile_context(true) != self.context())
            || !matches!(p["dictation"]["head"].as_str(), Some("e2e" | "raw_ctc" | "e2e_rnnt"))
        {
            return Err(INVALID.into());
        }
        if d["graphs"].as_array().ok_or(INVALID)?.len() != 3
            || (p["dictation"]["head"] != "e2e_rnnt" && p["dictation"].get("files").is_some())
        {
            return Err(INVALID.into());
        }
        self.e2e_ranges()?;
        if self.file("network/e2e.f32")?.1 != 449096 {return Err(INVALID.into());}
        let mut names = vec![
            "network/mel.npy",
            "network/raw.json",
            "network/window.npy",
            "network/streaming.json",
            "network/e2e.f32",
            "GigaAM-LICENSE",
            "runtime/onnxruntime/LICENSE",
            "runtime/onnxruntime/Privacy.md",
            "runtime/onnxruntime/ThirdPartyNotices.txt",
            "runtime/onnxruntime/capi/onnxruntime.dll",
            "runtime/onnxruntime/capi/onnxruntime_providers_shared.dll",
        ];
        let graphs = self.graphs()?.map(|s| format!("network/{s}"));
        let stream = self.graphs()?;
        for (i, g) in stream.iter().copied().enumerate() {
            if stream[..i].iter().any(|s|s.eq_ignore_ascii_case(g))
                || !g.ends_with(".onnx")
                || g.len() > 100
                || !g
                    .trim_end_matches(".onnx")
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return Err(INVALID.into());
            }
        }
        names.extend(graphs.iter().map(String::as_str));
        let files = d["files"].as_object().ok_or(INVALID)?;
        if files.len() != names.len() || !files.keys().all(|k| names.contains(&k.as_str())) {
            return Err(INVALID.into());
        }
        for (name, f) in files {
            if !valid_file(f, name) {
                return Err(INVALID.into());
            }
        }
        if p["dictation"]["head"] == "e2e_rnnt" {
            let alt = &p["dictation"];
            let src = &alt["source"];
            let path = field(src, "path")?;
            if !path.starts_with("/GigaAM/")
                || path.contains("..")
                || !path.bytes().all(|b| b.is_ascii_alphanumeric() || b"/-._".contains(&b))
                || !matches!(src["size"].as_u64(), Some(1..=1_000_000_000))
                || !hash(field(src, "sha256")?)
            {
                return Err(INVALID.into());
            }
            // Four graphs plus exactly four metadata files, no unsigned extras.
            if alt["files"].as_object().ok_or(INVALID)?.len() != 8 {
                return Err(INVALID.into());
            }
            for k in self
                .rnnt()?
                .into_iter()
                .chain(["mel.npy", "window.npy", "raw.json", "streaming.json"])
            {
                let f = &alt["files"][k];
                if !valid_file(f, k) {
                    return Err(INVALID.into());
                }
            }
        }
        let src = &d["source"];
        let path = field(src, "path")?;
        if !path.starts_with("/GigaAM/")
            || path.contains("..")
            || !path.bytes().all(|b| b.is_ascii_alphanumeric() || b"/-._".contains(&b))
            || !matches!(src["size"].as_u64(), Some(1..=1_000_000_000))
            || !hash(field(src, "sha256")?)
        {
            return Err(INVALID.into());
        }
        Ok(())
    }
    pub fn rnnt(&self) -> R<[&str; 4]> {
        let d = &self.data["profiles"]["dictation"];
        let graphs = &d["graphs"];
        if graphs.as_array().ok_or(INVALID)?.len() != 4 {
            return Err(INVALID.into());
        }
        let name = |i: usize| graphs[i].as_str().ok_or_else(|| INVALID.to_string());
        let names = [name(0)?, name(1)?, name(2)?, name(3)?];
        for (i, g) in names.iter().copied().enumerate() {
            if names[..i].iter().any(|s| s.eq_ignore_ascii_case(g))
                || !g.ends_with(".onnx")
                || g.len() > 100
                || !g
                    .trim_end_matches(".onnx")
                    .bytes()
                    .all(|b| b.is_ascii_alphanumeric() || b == b'_')
            {
                return Err(INVALID.into());
            }
        }
        Ok(names)
    }
    pub fn file(&self, name: &str) -> R<(&str, u64)> {
        let f = match name.strip_prefix("dictation/") {
            Some(file) => &self.data["profiles"]["dictation"]["files"][file],
            None => &self.data["files"][name],
        };
        Ok((field(f, "sha256")?, f["size"].as_u64().ok_or(INVALID)?))
    }
    #[cfg(any(test,feature="desktop-lab"))]
    pub(crate) fn bundled() -> R<Self> {
        static CACHE: std::sync::OnceLock<R<Registry>> = std::sync::OnceLock::new();
        CACHE.get_or_init(|| Self::parse(BUNDLED)).clone()
    }
    // The installer's offline fallback is safe to install, but is not proof
    // that the local package is the latest one published.
    #[cfg(any(test,feature="desktop-lab"))]
    pub(crate) fn online(stop: &AtomicBool) -> R<Option<Self>> {
        let base = Self::bundled()?;
        match update::get(FEED, LIMIT, stop) {
            Ok(Some(bytes)) => {
                let remote = Self::parse(&bytes)?;
                if remote.revision() < base.revision()
                    || remote.revision() == base.revision() && remote.envelope != base.envelope
                {
                    return Err(INVALID.into());
                }
                Ok(Some(remote))
            }
            _ if stop.load(std::sync::atomic::Ordering::Acquire) => Err("Установка отменена.".into()),
            _ => Ok(None),
        }
    }
    #[cfg(any(test,feature="desktop-lab"))]
    pub fn for_install(stop: &AtomicBool) -> R<Self> {
        Self::online(stop)?.map_or_else(Self::bundled, Ok)
    }
    #[cfg(any(test,feature="desktop-lab"))]
    pub fn installed(path: &Path) -> R<Self> {
        let manifest = path.join("manifest.json");
        let meta_key = std::fs::metadata(&manifest)
            .ok()
            .and_then(|m| Some((manifest.clone(), m.len(), m.modified().ok()?)));
        static INSTALLED_CACHE: std::sync::Mutex<Option<((std::path::PathBuf, u64, SystemTime), Registry)>> =
            std::sync::Mutex::new(None);
        if let Some(ref key) = meta_key
            && let Ok(g) = INSTALLED_CACHE.lock()
            && let Some((cached_key, reg)) = g.as_ref()
            && cached_key == key
        {
            return Ok(reg.clone());
        }
        let mut buf = Vec::new();
        std::fs::OpenOptions::new()
            .read(true)
            .share_mode(1)
            .open(&manifest)
            .map_err(|_| INVALID)?
            .take((LIMIT + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|_| INVALID)?;
        let mut base = Self::bundled()?;
        let store = |reg: &Registry| {
            if let Some(ref key) = meta_key
                && let Ok(mut g) = INSTALLED_CACHE.lock()
            {
                *g = Some((key.clone(), reg.clone()));
            }
        };
        if buf == BUNDLED {
            store(&base);
            return Ok(base);
        }
        let digest = crate::sha256(&buf)?;
        if base.data["legacy"]
            .as_array()
            .ok_or(INVALID)?
            .iter()
            .any(|s| s.as_str().is_some_and(|v| v.eq_ignore_ascii_case(&digest)))
        {
            base.legacy = true;
            store(&base);
            return Ok(base);
        }
        let signed = Self::parse(&buf)?;
        // Only installed copies can be retained across a registry bump.
        // The remote install path still enforces the revision floor.
        if signed.revision() < base.revision()
            && !base.data["compatible"].as_array().is_some_and(|pins|
                pins.iter().any(|pin| pin.as_str().is_some_and(|h|h.eq_ignore_ascii_case(&digest))))
        {
            return Err(INVALID.into());
        }
        store(&signed);
        Ok(signed)
    }
}
#[test]
fn signed_policy_and_closed_dictation_set() {
    use serde_json::json;
    let signer = [7; 32];
    let mut limits = json!({"key_id":crate::sha256(&signer).unwrap(),"min_app_version":"1.0.0","not_after":20});
    assert!(policy(&limits, &signer, 19).is_ok());
    assert!(policy(&limits, &[6; 32], 19).is_err());
    assert!(policy(&limits, &signer, 20).is_err());
    limits["min_app_version"] = json!("2000.1.1");
    assert!(policy(&limits, &signer, 1).is_err());
    let mut r = Registry::parse(BUNDLED).unwrap();
    let h = r.file("dictation/mel.npy").unwrap().0.to_owned();
    r.data["profiles"]["dictation"]["files"]["mel.npy"]["sha256"] = json!(h.to_uppercase());
    normalize_hashes(&mut r.data);
    assert_eq!(r.file("dictation/mel.npy").unwrap().0, h);
    assert!(r.validate().is_ok());
    r.data["profiles"]["dictation"]["files"]["extra"] = json!({});
    assert!(r.validate().is_err());
}

#[test]
fn registry_checks_both_signatures_and_rejects_tampering() {
    let r = Registry::parse(BUNDLED).unwrap();
    r.file("network/e2e.f32").unwrap();
    for k in ["ed25519", "authorization", "payload", "signer"] {
        let mut value: Value = serde_json::from_slice(BUNDLED).unwrap();
        let mut b = field(&value, k).unwrap().as_bytes().to_vec();
        b[0] = if b[0] == b'A' { b'B' } else { b'A' };
        value[k] = String::from_utf8(b).unwrap().into();
        assert!(Registry::parse(&serde_json::to_vec(&value).unwrap()).is_err());
    }
}

#[test]
fn v2_ranges_contexts_and_bounded_graphs() {
    use serde_json::json;
    let mut r = Registry::parse(BUNDLED).unwrap();
    r.data["schema"] = json!(2);
    r.data["profiles"]["dictation"]["context_ms"] = json!(320);
    r.data["source"]["e2e_ranges"] = json!([[471924736,448512],[472373376,584]]);
    assert!(r.validate().is_ok());
    assert_eq!(r.profile_context(false), 160);
    assert_eq!(r.profile_context(true), 320);
    let graph = format!("network/{}",r.graphs().unwrap()[2]);
    r.data["files"][&graph]["size"] = json!(1_500_000_000u64);
    assert!(r.validate().is_ok());
    r.data["files"][&graph]["size"] = json!(GRAPH_LIMIT + 1);
    assert!(r.validate().is_err());
    for recipe in [Value::Null, json!([[0,448512],[4,584]]), json!([[0,448512],[u64::MAX-3,584]]),
                   json!([[0,448512],[472398100,584]]), json!([[0,448512],[472373376,585]])] {
        r.data["source"]["e2e_ranges"] = recipe;
        assert!(r.e2e_ranges().is_err());
    }
}
