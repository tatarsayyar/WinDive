use super::{Settings, brain, drive, settings};
#[cfg(any(test, not(feature = "desktop-lab")))]
use super::Apartment;
#[cfg(not(feature = "desktop-lab"))]
use super::{load, sha256, update};
use crate::platform::{backend::Input, plan::PlannedEvent as E};
use crate::platform::{frame::Bgra, win::jpeg::Jpeg};
use serde_json::{Value, json};
use std::time::Instant;
#[cfg(not(feature = "desktop-lab"))]
use std::ffi::OsString;

pub(crate) fn fixture() -> Result<Vec<u8>, String> {
    let mut img = Bgra::black(512, 164);
    img.data.fill(255);
    let digits = [
        [30, 1, 1, 14, 1, 1, 30],
        [4, 12, 4, 4, 4, 4, 14],
        [14, 16, 16, 30, 17, 17, 14],
        [14, 17, 17, 14, 17, 17, 14],
    ];
    for (i, glyph) in digits.iter().enumerate() {
        for (y, row) in glyph.iter().enumerate() {
            for x in 0..5 {
                if row & (16 >> x) == 0 {
                    continue;
                }
                for dy in 0..14 {
                    for dx in 0..14 {
                        let at = 4 * ((33 + y * 14 + dy) * 512 + 70 + i * 100 + x * 14 + dx);
                        img.data[at..at + 3].fill(0);
                    }
                }
            }
        }
    }
    Jpeg::new()?.encode(&img)
}
pub fn probe(
    cfg: &Settings,
    stop: &std::sync::atomic::AtomicBool,
    emit: &mut impl FnMut(String),
) -> Result<(), String> {
    settings::validate(cfg)?;
    let now = Instant::now();
    emit("Отправляю тестовую картинку с четырьмя цифрами. Снимок экрана не нужен.".into());
    if cfg.provider != settings::Provider::Api || stop.load(std::sync::atomic::Ordering::Acquire) {
        return Err("Проверка API отменена".into());
    }
    let answer = brain::probe(&cfg.endpoint, &cfg.key, &cfg.model, &fixture()?)?;
    if answer.trim() != "3168" {
        return Err("Модель неправильно прочитала тестовые цифры".into());
    }
    emit(format!(
        "Модель верно распознала «3168» на тестовой картинке за {} мс",
        now.elapsed().as_millis()
    ));
    Ok(())
}
#[derive(Default)]
struct Recorder {
    events: Vec<E>,
    apps: std::cell::RefCell<Vec<String>>,
}
impl Input for Recorder {
    fn post(&mut self, e:&[E])->Result<(),String>{
        let _ = crate::platform::keys::records(e, [0, 0, 1920, 1080])?;
        self.events.extend_from_slice(e);
        Ok(())
    }
    fn open_app(&self, name: &str) -> Result<String, String> {
        self.apps.borrow_mut().push(name.to_owned());
        Ok("isolated".into())
    }
}
pub(crate) fn replay(task: &str) -> Result<Value, String> {
    if let Some(i) = super::commands::parse(task) {
        return Ok(json!({"local_ui":format!("{i:?}")}));
    }
    let mut rec = Recorder::default();
    let steps = drive::local(task)
        .ok_or("Нет локальной команды")?;
    for a in &steps {
        drive::dispatch(&mut rec, a, [0., 0., 1920., 1080.])?
    }
    Ok(json!({"actions":steps,"input_events":rec.events.len(),"apps":rec.apps.into_inner()}))
}
pub(crate) fn self_test() -> Result<(), String> {
    for (task, value) in [
        ("Выдели всё", "ctrl+a"),
        ("Ctrl+F","ctrl+f"),
        ("Ctrl+C","ctrl+c"),
        ("Ctrl+Z","ctrl+z"),
        ("Вставить", "ctrl+v"),
    ] {
        if replay(task)?["actions"][0]["value"] != value {
            return Err("Действие не совпало".into());
        }
    }
    let mut rec = Recorder::default();
    for a in ["move", "click", "double_click", "right_click"] {
        drive::dispatch(&mut rec, &json!({"action":a,"x":500,"y":500}), [0., 0., 1920., 1080.])?;
    }
    if rec.events.len() != 12 || !fixture()?.starts_with(&[255, 216]) {
        return Err("Сбой проверки".into());
    }
    println!("WinDive {} | 9 actions | JPEG | isolated | OK", super::VERSION);
    Ok(())
}
#[test]
fn packaged_self_test() {
    let _com = Apartment::new().unwrap();
    self_test().unwrap();
    for (task, key) in [
        ("Громче", "volumeup"),
        ("Поиск на странице", "ctrl+f"),
    ] {
        assert_eq!(drive::local(task).unwrap()[0]["value"], key);
    }
    assert!(drive::local("Открой сайт example.org и закрой вкладку").is_none());
}
#[cfg(not(feature = "desktop-lab"))]
pub(crate) static LIVE_WAV: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
#[cfg(not(feature = "desktop-lab"))]
pub(crate) static ROUTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
#[cfg(not(feature = "desktop-lab"))]
pub(crate) static MEASURE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

// Only the explicitly requested hybrid measurement may use stored backup profiles.
#[cfg(not(feature = "desktop-lab"))]
pub(super) static HYBRID: std::sync::OnceLock<(Settings, Settings)> = std::sync::OnceLock::new();


#[cfg(not(feature = "desktop-lab"))]
pub(super) type Trial<'a> = &'a std::convert::Infallible;
#[cfg(not(feature = "desktop-lab"))]
pub(crate) const fn baseline()->bool { false }
#[cfg(not(feature = "desktop-lab"))]
pub(crate) const fn bound_pid()->Option<u32>{None}

#[cfg(not(feature = "desktop-lab"))]
pub fn cli(args: &[OsString]) -> Result<(), String> {
    let _com = Apartment::new()?;
    if args.len()==1 && args[0]=="--listen-system" {return crate::media::listen(&crate::AtomicBool::new(false)).map(|s|println!("{s}"));}
    if args[0].to_str().is_some_and(|s|s.starts_with("--media-")){return crate::media::cli(args);}
    match (args[0].to_str(), &args[1..]) {
        (Some("--version"), []) => println!("WinDive {}", super::VERSION),
        (Some("--verify-models"),[path])=>{
            super::giga::registry::Registry::parse(&std::fs::read(path).map_err(|_|"models.json")?)?;
            println!("models.json Ed25519 + RSA OK");
        }
        (Some("--verify-update"), [feed, exe]) => {
            let (version, hash) = update::authenticate(&std::fs::read(feed).map_err(|_| "Нет манифеста")?)?;
            if sha256(&std::fs::read(exe).map_err(|_| "Нет EXE")?)? != hash {
                return Err("SHA-256".into());
            }
            println!("Signature OK {version}");
        }

        (Some("--self-test"),[])=>self_test()?,
        (Some("--task"),[task])=>{
            let task=task.to_str().filter(|s|!s.trim().is_empty()).ok_or("Empty task")?;
            let cfg=load();
            if !cfg.key.is_empty() && task.contains(&cfg.key){return Err("Protected input".into())}
            crate::work(cfg,task.to_owned(),Default::default(),false,|status|println!("{status}"))?;
        }
        _=>return Err("WinDive --version | --task | --self-test | --verify-update | --verify-models".into()),
    }
    Ok(())
}
