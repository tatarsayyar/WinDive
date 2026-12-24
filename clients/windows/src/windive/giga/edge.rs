//! Official GigaEdge SDK v1 TTS, linked statically. ONNX Runtime and language
//! data are authenticated before entering the SDK. This path is fully offline.
use super::*;
use std::{collections::BTreeMap, fs::File, path::PathBuf, sync::OnceLock};

pub const RATE: u32 = 24000;
pub const ENABLE: &str = "Голосовые ответы включены";
const ERROR: &str = "Не удалось подготовить официальный голос GigaEdge";
const BAD: &str = "Некорректные данные GigaEdge TTS";
const RUNTIME: &str = "runtime/onnxruntime/capi/onnxruntime.dll";

unsafe extern "C" {
    fn wd_edge_voice_new(root:*const u16, names:*const u8, length:usize, api:*const P, env:P) -> P;
    fn wd_edge_voice_free(voice:P);
    fn wd_edge_voice_speak(voice:P, text:*const u8, length:usize, speaker:i32,
        emit:unsafe extern "C" fn(P,*const i16,usize)->i32, ctx:P)->i32;
}
pub struct Edge {
    engine: P,
    _env: Obj,
    _files: Vec<File>,
}

impl Drop for Edge {
    fn drop(&mut self) {
        // SAFETY: this worker owns the SDK instance. ORT and file pins are
        // released only after all native sessions have been destroyed.
        unsafe {wd_edge_voice_free(self.engine);}
    }
}

fn models() -> R<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from)
        .filter(|d| d.is_absolute()).map(|d|d.join("WinDive").join("Models"))
        .ok_or_else(|| ERROR.to_owned())
}

fn runtime(base: &Path) -> PathBuf {
    let local = base.join("gigaedge-tts").join(RUNTIME);
    if local.is_file(){return local;}
    let installed=crate::speech_setup::default_pack(base).join(RUNTIME);
    if installed.is_file(){return installed;}
    crate::speech_setup::portable(base).map(|p|p.join("asr").join(RUNTIME)).unwrap_or(installed)
}

pub(crate) fn assets() -> R<BTreeMap<String,(u64,String)>> {
    static LIST: OnceLock<R<BTreeMap<String,(u64,String)>>> = OnceLock::new();
    LIST.get_or_init(|| {
        let registry=super::registry::Registry::bundled()?;
        let profile=&registry.data["gigaedge"]["tts"];
        if profile["abi"]!="tts.oss.1.0.0" {return Err(BAD.into());}
        let files=profile["files"].as_object().ok_or(BAD)?;
        if !(20..=90).contains(&files.len()) {return Err(BAD.into());}
        files.iter().map(|(name,file)|{
            let size=file["size"].as_u64().filter(|n| (1..=250_000_000).contains(n)).ok_or(BAD)?;
            let hash=file["sha256"].as_str().filter(|s|s.len()==64 && s.bytes().all(|c|c.is_ascii_hexdigit())).ok_or(BAD)?;
            if name != "LICENSE.txt" && (!name.starts_with("model/") || name.len()>120
               || name.split('/').any(|part|part.is_empty() || part=="." || part=="..")
               || !name.bytes().all(|c|c.is_ascii_alphanumeric() || b"._-/".contains(&c))){
                 return Err(BAD.into());
            }
            Ok((name.clone(),(size,hash.to_owned())))
        }).collect()
    }).clone()
}

pub fn present() -> bool {
    let Ok(base)=models() else {return false;};
    let pack=crate::speech_setup::edge_dir(&base);
    runtime(&base).is_file() && assets().is_ok_and(|files|files.into_iter()
        .all(|(name,(size,_))|pack.join(name).metadata().is_ok_and(|f|f.len()==size)))
}

impl Edge {
    pub fn new() -> R<Self> {
        let base=models()?;
        let root=crate::speech_setup::edge_dir(&base);
        let mut files=Vec::new();
        let mut parents=Vec::new();
        let mut names=String::new();
        for (name,(size,hash)) in assets()? {
            let path=root.join(&name);
            let file=verified_file(&path,&hash,size)
                .map_err(|_| "Обновите пакет GigaEdge в настройках речи.".to_owned())?;
            parents.extend(stamp::pin_parents(&path,&file).ok_or(BAD)?);
            files.push(file);
            if let Some(path)=name.strip_prefix("model/") {
                names.push_str(path);
                names.push('\n');
            }
        }
        let dll=runtime(&base);
        let manifest:Value=serde_json::from_slice(include_bytes!("manifest.json")).map_err(|_|BAD)?;
        let lock=verified_file(&dll,manifest[RUNTIME].as_str().ok_or(BAD)?,100_000_000)
            .map_err(|_|"Проверьте установку GigaEdge TTS и ONNX Runtime.")?;
        let api=Api::load(&dll,&lock)?;
        let mut env=null_mut();
        ort!(api,3,(i32,*const i8,*mut P),3,c"WinDive.GigaEdge".as_ptr(),&mut env);
        let env=Obj(env,api,92);
        let path:Vec<_>=root.join("model").as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: all file paths have been validated and pinned. The native
        // call copies the allowlist and borrows the ORT environment for Edge.
        let engine = unsafe {wd_edge_voice_new(path.as_ptr(),names.as_ptr(),names.len(),env.1.table,env.0)};
        if engine.is_null() {return Err(ERROR.into());}
        files.extend(parents);
        files.push(lock);
        Ok(Self{engine,_env:env,_files:files})
    }

    pub(crate) fn stream_with_speaker<F:FnMut(&[i16])->R<()>>(&self,text:&str,speaker:i32,mut emit:F) -> R<()> {
        if !matches!(speaker,0|1) || text.is_empty() || text.len()>3800 {return Err(BAD.into());}
        let mut result=(None::<String>,&mut emit);
        unsafe extern "C" fn output<F:FnMut(&[i16])->R<()>>(ctx:P,pcm:*const i16,count:usize)->i32 {
            // SAFETY: the native engine owns the slice until this synchronous
            // callback returns, and does not retain the callback or its context.
            let (error,emit)=unsafe {&mut *ctx.cast::<(Option<String>,&mut F)>()};
            if pcm.is_null() || count>100_000 {return 1;}
            let samples=unsafe {std::slice::from_raw_parts(pcm,count)};
            match std::panic::catch_unwind(std::panic::AssertUnwindSafe(||emit(samples))){
                Ok(Ok(()))=>0,
                Ok(Err(e))=>{*error=Some(e);1},
                Err(_)=>{*error=Some(BAD.into());1},
            }
        }
        // SAFETY: Edge owns its engine. Each call completes synchronously.
        let status=unsafe {wd_edge_voice_speak(self.engine,text.as_ptr(),text.len(),speaker,
            output::<F>,(&mut result as *mut (Option<String>,&mut F)).cast())};
        match result.0 {
            Some(e)=>Err(e),
            None if status==0=>Ok(()),
            None=>Err(BAD.into()),
        }
    }

    #[cfg(test)]
    pub fn render(&self,text:&str) -> R<Vec<i16>> {
        self.render_with_voice(text, crate::settings::audio().tts_voice)
    }

    pub(crate) fn render_with_voice(&self, text: &str, voice: crate::settings::TtsVoice) -> R<Vec<i16>> {
        let mut pcm = Vec::new();
        self.stream_with_speaker(text, voice.speaker(), |chunk| {
            pcm.extend_from_slice(chunk);
            Ok(())
        })?;
        Ok(pcm)
    }
}
