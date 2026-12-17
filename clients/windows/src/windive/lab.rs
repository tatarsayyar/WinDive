//! Offline checks plus explicit, isolated desktop and live microphone acceptance runs.
use super::{Apartment, Settings, brain, drive, load, settings, sha256, update, voice};
use freefall_client_core::{backend::Input, plan::PlannedEvent as E, privacy::TargetBinding, protocol::Mode};
use freefall_windows::{frame::Bgra, win::jpeg::Jpeg};
use serde_json::{Value, json};
use std::{ffi::OsString, path::Path, time::Instant};

fn fixture() -> Result<Vec<u8>, String> {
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
    let answer = if cfg.codex {
        super::subscription::ask(
            "Прочитай четыре цифры на картинке. Верни только эти цифры без пояснений.",
            Some(&fixture()?),
            stop,
        )?
    } else {
        brain::probe(&cfg.endpoint, &cfg.key, &cfg.model, &fixture()?)?
    };
    if answer.trim() != "3168" {
        return Err("Модель неправильно прочитала тестовые цифры".into());
    }
    emit(format!("Модель прочитала 3168 за {} мс", now.elapsed().as_millis()));
    Ok(())
}
#[derive(Default)]
struct Recorder {
    events: Vec<E>,
    apps: std::cell::RefCell<Vec<String>>,
}
impl Input for Recorder {
    fn name(&self) -> &'static str {
        "isolated"
    }
    fn post(&mut self, e: &[E], m: Mode, _: Option<TargetBinding>) -> Result<&'static str, String> {
        if m != Mode::Drive {
            return Err("mode".into());
        }
        let _ = freefall_windows::keys::records(e, [0, 0, 1920, 1080])?;
        self.events.extend_from_slice(e);
        Ok("isolated")
    }
    fn open_app(&self, name: &str) -> Result<String, String> {
        self.apps.borrow_mut().push(name.to_owned());
        Ok("isolated".into())
    }
}
fn replay(task: &str) -> Result<Value, String> {
    let mut rec = Recorder::default();
    let steps = drive::local(task)
        .or_else(|| drive::arithmetic(task))
        .ok_or("Нет локальной команды")?;
    for a in &steps {
        drive::dispatch(&mut rec, a, [0., 0., 1920., 1080.])?
    }
    Ok(json!({"actions":steps,"input_events":rec.events.len(),"apps":rec.apps.into_inner()}))
}
fn self_test() -> Result<(), String> {
    for (task, value) in [
        ("Выдели всё", "ctrl+a"),
        ("Напечатай слово проверка", "проверка"),
        ("Переключись на калькулятор", "калькулятор"),
        ("Умножь шесть на семь", "escape"),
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
}
#[test]
fn spoken_variants() {
    assert_eq!(
        replay("переключись на колкулятор").unwrap()["apps"][0],
        "Switch to калькулятор"
    );
    assert_eq!(
        replay("напечатать слово проверка").unwrap()["actions"][0]["value"],
        "проверка"
    );
    assert!(replay("Открой Блокнот и напечатай проверка").is_err());
}

#[test]
#[ignore = "opt-in live desktop WGC capture + cloud vision Computer Use planner check"]
fn e2e_capture_and_computer_use_plan() {
    use freefall_client_core::{backend::Capture, privacy::CapturePlan};
    use freefall_windows::win::capture::WinCapture;
    use std::sync::atomic::AtomicBool;

    let _com = Apartment::new().unwrap();
    super::apps::init();
    let cfg = load();
    let t0 = Instant::now();
    let frame = {
        let mut cap = WinCapture::new(None).expect("WinCapture::new");
        cap.refresh();
        let bounds = cap.display_bounds(1).expect("display 1 bounds");
        let f = cap
            .grab(
                1,
                &CapturePlan {
                    region: bounds,
                    keep: None,
                    windows: None,
                },
            )
            .expect("WGC grab");
        println!(
            "wgc_grab_ms={} size={}x{} jpeg_kb={}",
            t0.elapsed().as_millis(),
            f.width,
            f.height,
            f.jpeg.len() / 1024
        );
        f
    }; // WinCapture dropped immediately here
    let t1 = Instant::now();
    let stop = AtomicBool::new(false);
    let steps = brain::plan_steps(
        &cfg,
        "Не выполняй никаких действий. Просто посмотри на снимок экрана и верни action done с коротким описанием экрана по-русски.",
        "",
        &frame.jpeg,
        &stop,
    )
    .expect("brain::plan_steps");
    println!(
        "plan_ms={} steps={}",
        t1.elapsed().as_millis(),
        serde_json::to_string(&steps).unwrap()
    );
    assert!(!steps.is_empty());
    assert_eq!(steps[0]["action"], "done");
}
pub fn cli(args: &[OsString]) -> Result<(), String> {
    let _com = Apartment::new()?;
    match (args[0].to_str(), &args[1..]) {
        (Some("--version"), []) => println!("WinDive {}", super::VERSION),
        (Some("--tray-status"), []) => println!("{}", super::ui::tray_status()),
        (Some("--self-test"), []) => self_test()?,
        (Some("--use-type-gigaam"), []) => {
            voice::prepare_local(&false.into(), |s| println!("{s}"))?;
            println!("GigaAM из Type OK");
        }
        (Some("--install-gigaam"), []) => {
            super::speech_setup::prepare(Path::new(&load().speech), &false.into(), &mut |s| println!("{s}"))?;
            println!("GigaAM v4 OK");
        }
        (Some("--check-gigaam"), []) => {
            let current = load();
            let path = Path::new(&current.speech);
            if super::giga::local_asr::installed().as_deref() == Some(path) {
                let _ = super::giga::local_asr::LocalAsr::open(path)?;
                println!("GigaAM из Type · SHA-256 OK");
            } else {
                if !super::speech_setup::selected(path) {
                    return Err("GigaAM v4 не выбран.".into());
                }
                super::giga::verify_pack(path, &false.into())?;
                println!("GigaAM v4 · SHA-256 OK");
            }
        }
        (Some("--check-desktop" | "--check-type-desktop"), []) => {
            let addressed = args[0] == "--check-type-desktop";
            super::livecheck::desktop(load(), &mut |s| println!("{s}"), addressed)?;
        }
        (Some("--live-check"), []) => super::livecheck::run(false)?,
        (Some("--live-check-type"), []) => super::livecheck::run(true)?,
        (Some("--probe"), []) => probe(&load(), &false.into(), &mut |s| println!("{s}"))?,
        (Some("--probe-codex"), []) => {
            let mut cfg = load();
            cfg.codex = true;
            cfg.key.clear();
            probe(&cfg, &false.into(), &mut |s| println!("{s}"))?;
        }
        (Some("--profiles"), []) => {
            for (name, url) in settings::providers() {
                if matches!(url.as_str(), settings::ROUTER | "https://api.openai.com/v1") {
                    let profile = settings::for_endpoint(&url);
                    println!(
                        "{} · загружен {}",
                        name,
                        !profile.key.is_empty() && profile.endpoint == url
                    );
                }
            }
        }
        (Some("--verify-update"), [feed, exe]) => {
            let (version, hash) = update::authenticate(&std::fs::read(feed).map_err(|_| "Нет манифеста")?)?;
            if sha256(&std::fs::read(exe).map_err(|_| "Нет EXE")?)? != hash {
                return Err("SHA-256".into());
            }
            println!("Signature OK {version}");
        }
        (Some("--check-wav" | "--check-type-wav"), [pack, paths @ ..]) if !paths.is_empty() => {
            let shared = args[0] == "--check-type-wav";
            voice::replay_mode(
                Path::new(pack),
                paths,
                &std::sync::atomic::AtomicBool::new(false),
                shared,
                |file, text, end, _| {
                    let Some(command) = super::addressed::command(text, shared) else {
                        println!("{}", json!({"sample":file+1,"ignored":true}));
                        return Ok(());
                    };
                    let plan = if shared && matches!(command.trim_end_matches(['.', '!', '?']).to_lowercase().as_str(), "стоп" | "остановись" | "стоп виндайв") {
                        json!({"stop":true})
                    } else {
                        replay(&command)?
                    };
                    println!(
                        "{}",
                        json!({"sample":file+1,"command":command,"plan":plan,"planned_ms":end.elapsed().as_millis()})
                    );
                    Ok(())
                },
            )?;
        }
        (Some("--time-wav"), [pack, paths @ ..]) if !paths.is_empty() => voice::benchmark(Path::new(pack), paths)?,
        (Some("--test-wav"), [pack, paths @ ..]) if !paths.is_empty() => {
            for path in paths {
                let t = Instant::now();
                let text = voice::transcribe(Path::new(pack), Path::new(path))?;
                let ms = t.elapsed().as_millis();
                let plan = replay(&drive::spoken(&text)).ok();
                println!("{}", json!({"text":text,"replay":plan,"offline_decode_ms":ms}));
            }
        }
        _ => return Err("WinDive --version | --self-test | --probe | --test-wav PACK WAV...".into()),
    }
    Ok(())
}
