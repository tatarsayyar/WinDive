//! A registry can replace compatible weights, not the inference ABI.
//! Both signatures cover the same bytes. RSA pins the delegated Ed25519 key.
use super::{INVALID, R, Value};
use crate::update;
use std::{io::Read, path::Path, sync::atomic::AtomicBool};
const BUNDLED: &[u8] = include_bytes!("models.json");
const FEED: &str = "/tatarsayyar/WinDive/releases/latest/download/models.json";
const LIMIT: usize = 2 * 1024 * 1024;
const SIGNATURE: &str = "Подпись реестра GigaAM недействительна.";
pub(crate) struct Registry {
    pub data: Value,
    pub envelope: Vec<u8>,
    pub legacy: bool,
}
fn field<'a>(v: &'a Value, name: &str) -> R<&'a str> {
    v[name].as_str().ok_or_else(|| INVALID.into())
}
fn hash(s: &str) -> bool {
    s.len() == 64 && s.bytes().all(|b| b.is_ascii_hexdigit())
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
        let data: Value = serde_json::from_slice(&payload).map_err(|_| INVALID)?;
        let r = Self {
            data,
            envelope: bytes.to_vec(),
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
    fn validate(&self) -> R<()> {
        let d = &self.data;
        let p = &d["profiles"];
        if d["schema"] != 1
            || self.revision() == 0
            || !matches!(self.context(), 160 | 320 | 640)
            || p["stream"]["head"] != "raw_ctc"
            || p["dictation"]["context_ms"] != p["stream"]["context_ms"]
            || !matches!(p["dictation"]["head"].as_str(), Some("e2e" | "raw_ctc" | "e2e_rnnt"))
        {
            return Err(INVALID.into());
        }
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
        for g in self.graphs()? {
            if !g.ends_with(".onnx")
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
        for f in files.values() {
            if !matches!(f["size"].as_u64(), Some(1..=1_000_000_000)) || !hash(field(f, "sha256")?) {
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
            for k in self
                .rnnt()?
                .into_iter()
                .chain(["mel.npy", "window.npy", "raw.json", "streaming.json"])
            {
                let f = &alt["files"][k];
                if !matches!(f["size"].as_u64(), Some(1..=1_000_000_000)) || !hash(field(f, "sha256")?) {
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
        let name = |i: usize| graphs[i].as_str().ok_or_else(|| INVALID.to_string());
        let names = [name(0)?, name(1)?, name(2)?, name(3)?];
        for g in names {
            if !g.ends_with(".onnx")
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
    pub fn for_install(stop: &AtomicBool) -> R<Self> {
        let base = Self::parse(BUNDLED)?;
        match update::get(FEED, LIMIT, stop) {
            Ok(Some(bytes)) => {
                let remote = Self::parse(&bytes)?;
                if remote.revision() < base.revision() {
                    return Err(INVALID.into());
                }
                Ok(remote)
            }
            _ if stop.load(std::sync::atomic::Ordering::Acquire) => Err("Установка отменена.".into()),
            _ => Ok(base),
        }
    }
    pub fn installed(path: &Path) -> R<Self> {
        let mut buf = Vec::new();
        std::fs::File::open(path.join("manifest.json"))
            .map_err(|_| INVALID)?
            .take((LIMIT + 1) as u64)
            .read_to_end(&mut buf)
            .map_err(|_| INVALID)?;
        let mut base = Self::parse(BUNDLED)?;
        let digest = crate::sha256(&buf)?;
        if base.data["legacy"]
            .as_array()
            .ok_or(INVALID)?
            .iter()
            .any(|s| s == &digest)
        {
            base.legacy = true;
            return Ok(base);
        }
        let signed = Self::parse(&buf)?;
        if signed.revision() < base.revision() {
            return Err(INVALID.into());
        }
        Ok(signed)
    }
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
