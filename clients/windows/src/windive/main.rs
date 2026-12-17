#![windows_subsystem = "windows"]

mod addressed;
mod apps;
mod brain;
mod drive;
mod giga;
mod giga_source;
mod install;
mod lab;
mod livecheck;
mod settings;
mod speech_setup;
mod subscription;
mod ui;
mod update;
mod voice;

use freefall_windows::win;
use settings::{Settings, load, save, sha256};
use std::{
    path::Path,
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering::SeqCst},
        mpsc,
    },
    time::{Duration, Instant},
};
use windows::Win32::{
    System::Com::CoUninitialize,
    UI::WindowsAndMessaging::{MB_ICONERROR, MessageBoxW},
};
use windows::core::{PCWSTR, w};

const VERSION: &str = "1.0.8";
struct Apartment;
impl Apartment {
    fn new() -> Result<Self, String> {
        win::init()?;
        Ok(Self)
    }
}
impl Drop for Apartment {
    fn drop(&mut self) {
        unsafe { CoUninitialize() }
    }
}

// One-session local diagnostics. No audio, transcriptions, window names or credentials.
// Opt in with an empty live-health.once file. Never truncate a prior report.
static HEALTH: std::sync::Mutex<Option<std::fs::File>> = std::sync::Mutex::new(None);
struct HealthRun;
impl HealthRun {
    fn begin() -> Self {
        if let Some(root) = std::env::var_os("LOCALAPPDATA")
            .map(std::path::PathBuf::from)
            .filter(|p| p.is_absolute())
        {
            let dir = root.join("WinDive");
            let flag = dir.join("live-health.once");
            if std::fs::symlink_metadata(&flag).is_ok_and(|m| m.is_file() && m.len() == 0)
                && let Ok(mut slot) = HEALTH.lock()
                && slot.is_none()
                && let Ok(file) = std::fs::File::create_new(dir.join("live-health.log"))
                && std::fs::remove_file(flag).is_ok()
            {
                *slot = Some(file);
            }
        }
        Self
    }
}
impl Drop for HealthRun {
    fn drop(&mut self) {
        if let Ok(mut slot) = HEALTH.lock() {
            slot.take();
        }
    }
}
fn health(args: std::fmt::Arguments<'_>) {
    use std::io::Write;
    if let Ok(mut slot) = HEALTH.lock()
        && let Some(f) = slot.as_mut()
    {
        let time = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap_or_default()
            .as_millis();
        let _ = writeln!(f, "{time} {args}");
    }
}
fn live(mut engine: drive::Drive, cfg: &Settings, parallel_type: bool, emit: &mut impl FnMut(String)) -> Result<(), String> {
    let _health = HealthRun::begin();
    health(format_args!("starting local_only={} shared={parallel_type}", engine.local_only));
    let stop = engine.stop.clone();
    let generation = engine.generation.clone();
    let sequence = engine.sequence.clone();
    let began = Instant::now();
    let mut dispatched = 0_usize;
    let mut resumes = 0_usize;
    let mut paused = false;
    let mut heard_pcm = false;
    let mut times = std::collections::VecDeque::<u128>::new();
    let mut errors = 0usize;
    let mut confirmed = 0usize;
    let mut pending: Option<(String, Instant, u64, isize)> = None;
    let (tx, rx) = mpsc::channel();
    enum Event {
        Ready,
        Paused,
        Text(u64, u64, u64, String, Instant, Option<voice::Origin>),
        Exit(Result<(), String>),
    }
    std::thread::scope(|scope| {
        let flag = stop.clone();
        scope.spawn(move || {
            let result = voice::timed_with_type(Path::new(&cfg.speech), &flag, parallel_type, |text, end, origin| {
                if text.trim().is_empty() {
                    let _ = tx.send(if text.is_empty() {
                        Event::Ready
                    } else {
                        generation.fetch_add(1, SeqCst);
                        win::monitor::interrupt_typing();
                        Event::Paused
                    });
                    return;
                }
                let Some(text) = addressed::command(&text, parallel_type) else {
                    health(format_args!("ignored_unaddressed"));
                    return;
                };
                let control = text.trim().trim_end_matches(['.', '!', '?']).to_lowercase();
                if matches!(control.as_str(), "стоп" | "остановись" | "стоп виндайв") {
                    health(format_args!("voice_stop ms={}", end.elapsed().as_millis()));
                    flag.store(true, SeqCst);
                    win::monitor::interrupt_typing();
                    return;
                }
                if matches!(control.as_str(), "отмена" | "отмени") {
                    generation.fetch_add(1, SeqCst);
                    win::monitor::interrupt_typing();
                }
                let id = sequence.fetch_add(1, SeqCst) + 1;
                let _ = tx.send(Event::Text(
                    generation.load(SeqCst),
                    id,
                    win::monitor::user_input_count(),
                    text,
                    end,
                    origin,
                ));
            });
            let _ = tx.send(Event::Exit(result));
        });
        emit("Live · загружаю модель речи…".into());
        let outcome = loop {
            if engine.check(false).is_err() || stop.load(SeqCst) {
                break Ok(());
            }
            match rx.recv_timeout(Duration::from_millis(30)) {
                Ok(Event::Ready) => {
                    if paused && heard_pcm {
                        resumes += 1;
                    }
                    heard_pcm = true;
                    paused = false;
                    health(format_args!("ready"));
                    println!("live ready t={}", began.elapsed().as_millis());
                    emit(
                        if parallel_type {
                            "С Type · обращение «Компьютер» · слушаю"
                        } else if engine.local_only {
                            "Live без облака · слушаю"
                        } else {
                            "Live · слушаю"
                        }
                        .into(),
                    )
                }
                Ok(Event::Paused) => {
                    paused = true;
                    if pending.take().is_some() {
                        errors += 1;
                    }
                    health(format_args!("paused"));
                    println!("live paused t={}", began.elapsed().as_millis());
                    emit("Пауза · жду микрофон или подключение RDP".into())
                }
                Ok(Event::Text(n, id, physical, mut task, start, origin)) => {
                    if n != engine.generation.load(SeqCst) {
                        errors += 1;
                        pending = None;
                        health(format_args!("stale"));
                        println!("live skipped stale");
                        continue;
                    }
                    if parallel_type && !origin.as_ref().is_some_and(voice::Origin::valid) {
                        errors += 1;
                        pending = None;
                        health(format_args!("skipped changed_origin"));
                        emit("Окно или ввод изменились. Повторите команду в нужном окне.".into());
                        continue;
                    }
                    if physical != win::monitor::user_input_count() {
                        errors += 1;
                        pending = None;
                        health(format_args!("input_changed"));
                        println!("live skipped input");
                        emit("Вы изменили ввод. Повторите команду в нужном окне.".into());
                        continue;
                    }
                    engine.origin = origin;
                    engine.current = id;
                    engine.epoch = n;
                    if matches!(
                        task.trim().trim_end_matches(['.', '!', '?']).to_lowercase().as_str(),
                        "отмена" | "отмени"
                    ) {
                        pending = None;
                        emit("Отменено · слушаю".into());
                        continue;
                    }
                    // Retain only an incomplete prefix, never across handoff or focus change.
                    let focus = unsafe { windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow() }.0 as isize;
                    if let Some((prefix, at, input, window)) = pending.take() {
                        if input == physical
                            && focus == window
                            && at.elapsed() < Duration::from_millis(2200)
                            && drive::continuation(&prefix, &task)
                        {
                            task = format!("{prefix} {task}");
                        } else {
                            errors += 1;
                        }
                    }
                    if drive::partial(&task) {
                        health(format_args!("partial"));
                        pending = Some((
                            task.trim_end_matches(['.', ',', '!', '?', ':']).to_string(),
                            Instant::now(),
                            physical,
                            focus,
                        ));
                        emit("Слушаю продолжение команды…".into());
                        continue;
                    }
                    let heard = start.elapsed().as_millis();
                    let route = if drive::note_request(&task).is_some() {
                        "note".into()
                    } else {
                        drive::local(&task)
                            .and_then(|plan| plan.first().and_then(|v| v["action"].as_str().map(str::to_string)))
                            .unwrap_or_else(|| "context".into())
                    };
                    emit(format!("Слышу · {task}"));
                    match engine.execute_task(cfg, &task, emit) {
                        Ok(()) => {
                            let ms = start.elapsed().as_millis();
                            health(format_args!("sent route={route} ms={ms} confirmed={}", engine.verified_note));
                            dispatched += 1;
                            if engine.verified_note {
                                confirmed += 1
                            }
                            if times.len() >= 5 {
                                times.pop_front();
                            }
                            times.push_back(ms);
                            println!(
                                "live dispatched {route} heard_ms={heard} sent_ms={ms} edit_confirmed={}",
                                engine.verified_note
                            );
                            emit(if engine.verified_note {
                                format!("Блокнот подтвердил ввод за {ms} мс · слушаю")
                            } else {
                                format!("{ms} мс до отправки · слушаю")
                            });
                        }
                        Err(e) => {
                            errors += 1;
                            let class = if e.contains("курсор") || e.contains("Блокнот") {
                                "editor"
                            } else if e.contains("окно") || e.contains("focus") {
                                "focus"
                            } else if e.contains("modifier") || e.contains("Shift") {
                                "modifier"
                            } else if e.contains("прервано") {
                                "cancel"
                            } else {
                                "other"
                            };
                            health(format_args!("rejected route={route} class={class} heard_ms={heard}"));
                            println!("live interrupted {route} reason={class} heard_ms={heard}");
                            emit(format!("«{}» · {e}", task.chars().take(48).collect::<String>()))
                        }
                    }
                }
                Ok(Event::Exit(result)) => break result,
                Err(mpsc::RecvTimeoutError::Disconnected) => break Err("Голосовой поток прерван".into()),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                    if pending
                        .as_ref()
                        .is_some_and(|(_, at, _, _)| at.elapsed() >= Duration::from_millis(2200))
                    {
                        pending = None;
                        errors += 1;
                        health(format_args!("incomplete"));
                        emit("Фраза не закончена. Повторите команду целиком.".into());
                    }
                }
            }
        };
        stop.store(true, SeqCst);
        if outcome.is_ok() {
            if pending.is_some() {
                errors += 1
            }
            health(format_args!(
                "stopped sent={dispatched} errors={errors} resumes={resumes}"
            ));
            let timing = if times.is_empty() {
                String::new()
            } else {
                format!(
                    " · {} мс",
                    times.into_iter().map(|v| v.to_string()).collect::<Vec<_>>().join(" / ")
                )
            };
            emit(format!(
                "Live остановлен · действий {dispatched} · ввод {confirmed} · сбоев {errors} · возвратов {resumes}{timing}"
            ))
        }
        outcome
    })
}
pub fn work(
    cfg: Settings,
    task: String,
    stop: Arc<AtomicBool>,
    local_only: bool,
    mut emit: impl FnMut(String),
) -> Result<(), String> {
    let _com = Apartment::new()?;
    if task == "Проверить речь в Блокноте и Калькуляторе" {
        return livecheck::fixtures(cfg, stop, &mut emit);
    }
    if task == "::update" {
        return update::check(&stop, &mut emit);
    }
    if task == "::probe" {
        return lab::probe(&cfg, &stop, &mut emit);
    }
    if task == "::login" {
        emit("Проверяю вход через Codex…".into());
        emit(subscription::status().or_else(|_| subscription::login())?);
        return Ok(());
    }
    if stop.load(SeqCst) {
        return Ok(());
    }
    let mut engine = drive::Drive::new(stop.clone())?;
    let parallel_type = task == "::live-type";
    if task.trim().is_empty() || parallel_type {
        engine.local_only = local_only || parallel_type;
        live(engine, &cfg, parallel_type, &mut emit)
    } else {
        let start = Instant::now();
        engine.execute_task(&cfg, &task, &mut emit)?;
        if engine.verified_note {
            emit(format!("Блокнот подтвердил ввод за {} мс", start.elapsed().as_millis()));
        }
        Ok(())
    }
}
fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if !args.is_empty() {
        let result = if args.len() == 1 && args[0] == "--install" {
            // Same checked per-user install as the button. ShellLink needs STA.
            use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
            unsafe { OleInitialize(None) }.map_err(|e| e.to_string()).and_then(|_| {
                let result = install::install();
                unsafe {
                    OleUninitialize();
                }
                result.map(|message| println!("{message}"))
            })
        } else {
            lab::cli(&args)
        };
        if let Err(e) = result {
            eprintln!("{e}");
            std::process::exit(1)
        }
        return;
    }
    if let Err(e) = ui::run() {
        let msg: Vec<u16> = e.encode_utf16().chain([0]).collect();
        unsafe {
            let _ = MessageBoxW(None, PCWSTR(msg.as_ptr()), w!("WinDive"), MB_ICONERROR);
        }
    }
}
