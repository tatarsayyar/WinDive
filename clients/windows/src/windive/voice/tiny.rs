//! Optional local speech. Only the signed WinDive build can select a new package.
use super::*;
use crate::settings;
use std::{fs,io::{BufRead,BufReader,Write},os::windows::process::CommandExt,process::{Child,Command,Stdio}};
use serde_json::Value;
const PIN:&str="7805d17143e97f883cb9bb97e0952622457d7efd595a7ac2204d3c6c887c8822";
const URL:&str="/tatarsayyar/WinDive/releases/download/v5.6.12/TinyASR-ru.zip";
const BAD:&str="TinyASR недоступен. Обновите его в меню «Звук и клавиши».";
const FAILED:&str="Локальное распознавание остановлено. Проверьте последний фрагмент.";
fn dir()->Result<std::path::PathBuf,String>{
    Ok(settings::local()?.join(r"WinDive\Models\TinyASR").join(&PIN[..16]))
}
pub(crate) fn ready()->bool {
    !crate::STORE && settings::audio().tiny_speech && dir().is_ok_and(|p|p.join("tinyasr.exe").is_file())
}
static VERIFIED: std::sync::Mutex<Option<(std::path::PathBuf, [(u64, u128); 3])>> = std::sync::Mutex::new(None);
fn stamp(p: &Path) -> Result<[(u64, u128); 3], String> {
    let mut out = [(0, 0); 3];
    for (slot, (file, len)) in out.iter_mut().zip([
        ("tinyasr.exe", 1266176u64),
        ("en-ru-uk.tzf", 38257705u64),
        ("silero_vad.onnx", 2204103u64),
    ]) {
        let m = fs::metadata(p.join(file)).map_err(|_| BAD)?;
        if m.len() != len { return Err(BAD.into()); }
        let ts = m.modified().ok()
            .and_then(|t| t.duration_since(std::time::UNIX_EPOCH).ok())
            .map_or(0, |d| d.as_nanos());
        *slot = (len, ts);
    }
    Ok(out)
}
fn check(p:&Path)->Result<(),String>{
    let cur = stamp(p)?;
    if VERIFIED.lock().ok().and_then(|g| g.clone()).is_some_and(|(dir, st)| dir == p && st == cur) {
        return Ok(());
    }
    for (file,len,hash) in [
        ("tinyasr.exe",1266176,"92a8e364e58d55ea154a68f529ad3cfcb5ab1e3b77fbd01e728d67935ac8b421"),
        ("en-ru-uk.tzf",38257705,"78ab8bfdf294829dcc804ec9403283bb9ce4e69483ea59812c49ea5934b7ee69"),
        ("silero_vad.onnx",2204103,"f6f4407b41e05e277e7f5cfd9b9ae957b1dfe763c6076a934734c0b448e09b31")
    ]{
        let path=p.join(file);
        if fs::metadata(&path).map_err(|_|BAD)?.len()!=len ||
            settings::sha256(&fs::read(path).map_err(|_|BAD)?)?!=hash{return Err(BAD.into())}
    }
    if let Ok(mut g) = VERIFIED.lock() { *g = Some((p.to_path_buf(), cur)); }
    Ok(())
}
pub(crate) fn install(stop:&AtomicBool,emit:&mut impl FnMut(String))->Result<(),String>{
    if crate::STORE {return Err(BAD.into())}
    let dest=dir()?;
    if check(&dest).is_err(){
        if settings::ui_route()==4 {return Err("Для установки TinyASR разрешите загрузку из сети.".into())}
        emit("TinyASR · загрузка 34,4 МиБ".into());
        refresh(stop)?;
    }
    let mut a=settings::audio();
    a.tiny_speech=true;
    settings::save_audio(&a)?;
    emit("TinyASR готов · локальное распознавание доступно".into());
    Ok(())
}
pub(crate) fn refresh(stop:&AtomicBool)->Result<(),String>{
    if crate::STORE || settings::ui_route()==4{return Err(BAD.into())}
    let data=crate::update::get(URL,36_129_962,stop)?.ok_or(BAD)?;
    unpack(&dir()?,data,stop)
}
fn unpack(dest:&Path,data:Vec<u8>,stop:&AtomicBool)->Result<(),String>{
    if settings::sha256(&data)?!=PIN {return Err(BAD.into())}
    let base=dest.parent().ok_or(BAD)?;
    fs::create_dir_all(base).map_err(|_|BAD)?;
    let stage=base.join(format!(".stage-{}-{}",std::process::id(),std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos()));
    fs::create_dir(&stage).map_err(|_|BAD)?;
    let result=(||{
        let zip=stage.join("pack.zip");
        fs::write(&zip,data).map_err(|_|BAD)?;
        let tar=std::path::PathBuf::from(std::env::var_os("SystemRoot").ok_or(BAD)?).join(r"System32\tar.exe");
        let status=Command::new(tar).creation_flags(0x08000000).arg("-xf").arg(&zip).arg("-C").arg(&stage).status().map_err(|_|BAD)?;
        if !status.success(){return Err(BAD.to_string())}
        fs::remove_file(zip).map_err(|_|BAD)?;
        check(&stage)?;
        if stop.load(Ordering::Acquire){return Err("Остановлено".into())}
        if dest.exists(){
            let old=stage.with_extension("previous");
            fs::rename(dest,&old).map_err(|_|BAD)?;
            if fs::rename(&stage,dest).is_err(){let _=fs::rename(old,dest);return Err(BAD.into())}
        }else{fs::rename(&stage,dest).map_err(|_|BAD)?}
        Ok(())
    })();
    if result.is_err(){let _=fs::remove_dir_all(stage);}
    result
}

const STANDBY_TTL: Duration = Duration::from_secs(60);

struct Standby {
    child: Option<Child>,
    dir: std::path::PathBuf,
    word: String,
    born: Instant,
}
impl Drop for Standby {
    fn drop(&mut self) {
        if let Some(mut c) = self.child.take() {
            let _ = c.kill();
            let _ = c.wait();
        }
    }
}
static STANDBY: std::sync::Mutex<Option<Standby>> = std::sync::Mutex::new(None);
static STANDBY_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
static SHUTTING_DOWN: AtomicBool = AtomicBool::new(false);

fn spawn_raw(path: &Path, word: &str) -> Result<Child, String> {
    Command::new(path.join("tinyasr.exe")).current_dir(path).env_clear()
        .env("TINYASR_CONTEXT", word)
        .creation_flags(0x08000000).stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null())
        .spawn().map_err(|_| BAD.into())
}

fn take_standby(path: &Path, word: &str) -> Option<Child> {
    let mut slot = STANDBY.lock().ok()?;
    let mut s = slot.take()?;
    if s.dir == path && s.word == word && s.born.elapsed() < STANDBY_TTL
        && s.child.as_mut().is_some_and(|c| matches!(c.try_wait(), Ok(None)))
    {
        return s.child.take();
    }
    None
}

pub(crate) fn shutdown() {
    SHUTTING_DOWN.store(true, Ordering::Release);
    STANDBY_SEQ.fetch_add(1, Ordering::AcqRel);
    if let Ok(mut slot) = STANDBY.lock() {
        slot.take();
    }
}

fn warm_standby() {
    if cfg!(test) || SHUTTING_DOWN.load(Ordering::Acquire) || !ready() || std::env::args_os().nth(1).is_some() { return; }
    let Ok(path) = dir() else { return };
    if check(&path).is_err() { return; }
    let word = settings::audio().control_word_display().to_owned();
    let seq = STANDBY_SEQ.fetch_add(1, Ordering::AcqRel) + 1;
    let _ = thread::Builder::new().name("TinyASR-Warm".into()).spawn(move || {
        let Ok(mut child) = spawn_raw(&path, &word) else { return };
        // Prime VAD immediately on the standby process while idle.
        if let Some(stdin) = child.stdin.as_mut() {
            let _ = stdin.write_all(&[0; 16000]);
        }
        let born = Instant::now();
        if let Ok(mut slot) = STANDBY.lock() {
            if SHUTTING_DOWN.load(Ordering::Acquire) || STANDBY_SEQ.load(Ordering::Acquire) != seq {
                let _ = child.kill();
                let _ = child.wait();
                return;
            }
            *slot = Some(Standby { child: Some(child), dir: path, word, born });
        } else {
            let _ = child.kill();
            let _ = child.wait();
            return;
        }
        // Reap unused standby after STANDBY_TTL so idle RAM returns to 0 MiB.
        thread::sleep(STANDBY_TTL);
        if STANDBY_SEQ.load(Ordering::Acquire) == seq
            && let Ok(mut slot) = STANDBY.lock()
            && slot.as_ref().is_some_and(|s| s.born == born)
        {
            slot.take();
        }
    });
}

pub(super) struct Local {
    child:Child,
    input:Option<mpsc::SyncSender<Vec<u8>>>,
    output:mpsc::Receiver<Value>,
}
impl Drop for Local {
    fn drop(&mut self){
        self.input.take();
        let _=self.child.kill();
        let _=self.child.wait();
        warm_standby();
    }
}
impl Local {
    pub(super) fn start()->Result<Self,String>{
        if SHUTTING_DOWN.load(Ordering::Acquire) { return Err(FAILED.into()); }
        let path=dir()?;
        check(&path)?;
        let word = settings::audio().control_word_display().to_owned();
        let (child, primed) = if let Some(warm) = take_standby(&path, &word) {
            (warm, true)
        } else {
            (spawn_raw(&path, &word)?, false)
        };
        let (tx,rx)=mpsc::sync_channel::<Vec<u8>>(100);
        let (out,output)=mpsc::sync_channel(64);
        let mut local=Self{child,input:Some(tx),output};
        let mut writer=local.child.stdin.take().ok_or(BAD)?;
        let reader=local.child.stdout.take().ok_or(BAD)?;
        thread::Builder::new().name("PCM".into()).spawn(move||{
            for data in rx {if writer.write_all(&data).is_err(){break}}
        }).map_err(|_|BAD)?;
        thread::Builder::new().name("ASR".into()).spawn(move||{
            for line in BufReader::new(reader).lines(){
                let Ok(line)=line else{break};
                let Ok(msg)=serde_json::from_str::<Value>(&line) else{break};
                if out.send(msg).is_err(){break}
            }
        }).map_err(|_|BAD)?;
        // Prime the VAD before speech at sample zero when cold-started.
        if !primed {
            local.send(&[0;16000])?;
        }
        Ok(local)
    }
    pub(super) fn send(&mut self,bytes:&[u8])->Result<(),String>{
        self.input.as_ref().ok_or(FAILED)?.try_send(bytes.to_vec()).map_err(|_|FAILED.into())
    }
    pub(super) fn finish(&mut self){
        // Flush 400ms of trailing silence before closing stdin so TinyASR's
        // internal endpoint VAD commits short clipped words (e.g. 1-word dictation).
        if let Some(tx) = self.input.take() {
            let _ = tx.try_send(vec![0u8; 12800]);
        }
    }
    pub(super) fn poll(&mut self)->Result<Option<Value>,String>{
        match self.output.try_recv(){
            Ok(v)=>Ok(Some(v)),
            Err(mpsc::TryRecvError::Empty)=>Ok(None),
            // The reader can close before process exit. Never stall the Google poll loop.
            Err(_) if self.input.is_none() => match self.child.try_wait() {
                Ok(Some(status)) if status.success() => Ok(Some(Value::Null)),
                Ok(None) => Ok(None),
                _ => Err(FAILED.into()),
            },
            Err(_)=>Err(FAILED.into()),
        }
    }
}
#[cfg(feature="desktop-lab")]
pub(crate) fn install_lab(zip:&Path)->Result<(),String>{
    unpack(&dir()?,fs::read(zip).map_err(|_|BAD)?,&AtomicBool::new(false))
}
