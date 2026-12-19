#![windows_subsystem = "windows"]

mod addressed;
mod apps;
mod brain;
mod commands;
mod diagnostic;
mod dictation;
mod drive;
mod duplex;
mod excel;
mod feedback;
mod giga;
mod giga_source;
mod hints;
mod i18n;
mod install;
mod lab;
mod livecheck;
mod navigator;
mod overlay;
mod panorama;
mod scene;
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

const VERSION: &str = "1.0.15";
const READY_DICTATE: &str = "Диктовка · выберите поле ввода и говорите · слушаю";
const READY_TYPE: &str = "С Type · обращение «Компьютер» · слушаю";
const READY_LOCAL: &str = "Управление голосом · слушаю";
const READY_AI: &str = "Команды с ИИ · слушаю";
const LOADING: &str = "Загружаю распознавание речи…";
const STOPPED: &str = "Голосовой сеанс завершён";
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
#[derive(Clone, Copy, PartialEq)]
enum Listening {
    Commands,
    Dictate,
    WithType,
}

fn live(
    mut engine: drive::Drive,
    cfg: &Settings,
    mode: Listening,
    emit: &mut impl FnMut(String),
    trial: Option<lab::Trial<'_>>,
) -> Result<(), String> {
    let _health = HealthRun::begin();
    let parallel_type = mode == Listening::WithType;
    let dictate = mode == Listening::Dictate;
    if !dictate && let Err(e) = feedback::prepare(&engine.stop) {
        emit(format!("Озвучка недоступна · {e}"));
    }
    health(format_args!(
        "starting local_only={} shared={parallel_type}",
        engine.local_only
    ));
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
    let mut inputs = 0usize;
    dictation::reset();
    let commands_offline = engine.local_only;
    // Keep the wake word mandatory after a suspended field. Otherwise a
    // dictated sentence could turn into a command upon a focus change.
    let addressed_only = Arc::new(AtomicBool::new(parallel_type || dictate));
    let mut pending: Option<(String, Instant, u64, isize)> = None;
    let mut duplex = duplex::Session::default();
    let typing = duplex.typing.clone();
    let (tx, rx) = mpsc::channel();
    enum Event {
        Ready,
        Paused,
        Text(
            u64,
            u64,
            u64,
            duplex::Speech,
            Instant,
            Option<voice::Origin>,
            dictation::Action,
        ),
        Exit(Result<(), String>),
    }
    std::thread::scope(|scope| {
        let flag = stop.clone();
        let wake_required = addressed_only.clone();
        scope.spawn(move || {
            let process = |text: String, end: Instant, origin: Option<voice::Origin>| {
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
                // Count ordinary speech too, so later commands can never discard it.
                let take = if parallel_type {
                    dictation::action(end)
                } else {
                    dictation::Action::Direct
                };
                let addressed = addressed::addressed(&text).is_some();
                let speech = if dictate {
                    duplex::dictated(&text)
                } else {
                    duplex::recognize(&text, wake_required.load(SeqCst), typing.load(SeqCst), take)
                };
                let Some(text) = speech else {
                    if trial.is_some() {
                        println!("ignored_unaddressed recording={}", dictation::watching())
                    }
                    health(format_args!("ignored_unaddressed"));
                    return;
                };
                let control = match &text {
                    duplex::Speech::Command(cmd) => cmd.trim().trim_end_matches(['.', '!', '?']).to_lowercase(),
                    duplex::Speech::Literal(_) => String::new(),
                };
                if matches!(control.as_str(), "стоп" | "остановись" | "стоп виндайв") {
                    if trial.is_some() {
                        println!("voice_stop_ms={}", end.elapsed().as_millis())
                    }
                    health(format_args!("voice_stop ms={}", end.elapsed().as_millis()));
                    flag.store(true, SeqCst);
                    win::monitor::interrupt_typing();
                    return;
                }
                if matches!(control.as_str(), "отмена" | "отмени") {
                    generation.fetch_add(1, SeqCst);
                    typing.store(false, SeqCst);
                    win::monitor::interrupt_typing();
                } else if feedback::reject_echo(end, addressed && matches!(&text, duplex::Speech::Command(_)))
                    && !matches!(commands::parse(&control), Some(commands::Intent::Voice(false)))
                {
                    if trial.is_some() {
                        println!("ignored_voice_feedback");
                    }
                    health(format_args!("ignored_voice_feedback"));
                    return;
                }
                let id = sequence.fetch_add(1, SeqCst) + 1;
                let _ = tx.send(Event::Text(
                    generation.load(SeqCst),
                    id,
                    win::monitor::user_input_count(),
                    text,
                    end,
                    origin,
                    take,
                ));
            };
            let result = match trial {
                Some(t) if !t.paths.is_empty() => voice::trial_audio(Path::new(&cfg.speech), t.paths, &flag, process),
                _ => voice::timed_with_wake(
                    Path::new(&cfg.speech),
                    &flag,
                    parallel_type,
                    wake_required.clone(),
                    dictate,
                    process,
                ),
            };
            let _ = tx.send(Event::Exit(result));
        });
        emit(LOADING.into());
        let outcome = loop {
            if let Some(t) = trial {
                if began.elapsed() > Duration::from_secs(115) {
                    break Err("Истекло время проверки".into());
                }
                if !t.valid() {
                    break Err(format!(
                        "Проверка остановлена через {} мс · {}",
                        began.elapsed().as_millis(),
                        t.reason()
                    ));
                }
            }
            if engine.check(false).is_err() || stop.load(SeqCst) {
                break Ok(());
            }
            if let Some(status) = duplex.update() {
                health(format_args!("dictation_suspended"));
                emit(status.into());
            }
            match rx.recv_timeout(Duration::from_millis(30)) {
                Ok(Event::Ready) => {
                    if paused && heard_pcm {
                        resumes += 1;
                    }
                    heard_pcm = true;
                    paused = false;
                    #[cfg(feature = "desktop-lab")]
                    lab::signal("ready");
                    health(format_args!("ready"));
                    overlay::show(scene::window(), crate::i18n::hint(crate::i18n::Key::Listening), None);
                    println!("live ready t={}", began.elapsed().as_millis());
                    emit(
                        if dictate {
                            READY_DICTATE
                        } else if parallel_type {
                            READY_TYPE
                        } else if engine.local_only {
                            READY_LOCAL
                        } else {
                            READY_AI
                        }
                        .into(),
                    )
                }
                Ok(Event::Paused) => {
                    overlay::hide();
                    engine.nav.cancel();
                    duplex.suspend();
                    paused = true;
                    if pending.take().is_some() {
                        errors += 1;
                    }
                    health(format_args!("paused"));
                    #[cfg(feature = "desktop-lab")]
                    lab::signal("paused");
                    println!("live paused t={}", began.elapsed().as_millis());
                    emit("Пауза · жду микрофон или подключение RDP".into())
                }
                Ok(Event::Text(n, id, physical, speech, start, origin, take)) => {
                    if n != engine.generation.load(SeqCst) {
                        errors += 1;
                        pending = None;
                        health(format_args!("stale"));
                        println!("live skipped stale");
                        continue;
                    }
                    let (mut task, literal) = match speech {
                        duplex::Speech::Command(command) => (command, false),
                        duplex::Speech::Literal(text) => (text, true),
                    };
                    // Cancellation itself increments the physical input counter.
                    if !literal
                        && matches!(
                            task.trim().trim_end_matches(['.', '!', '?']).to_lowercase().as_str(),
                            "отмена" | "отмени"
                        )
                    {
                        pending = None;
                        engine.nav.cancel();
                        duplex.cancel();
                        engine.local_only = commands_offline;
                        addressed_only.store(parallel_type || dictate, SeqCst);
                        emit("Отменено · слушаю".into());
                        continue;
                    }
                    if (parallel_type || dictate || origin.is_some())
                        && !origin.as_ref().is_some_and(voice::Origin::valid)
                    {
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
                    if literal {
                        pending = None;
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
                    if !literal && drive::partial(&task) {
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
                    if heard >= 1000 && !literal {
                        errors += 1;
                        if trial.is_some() {
                            println!("live skipped late_ms={heard}");
                        }
                        health(format_args!("stale command_ms={heard}"));
                        emit("Команда устарела. Повторите в нужном окне.".into());
                        continue;
                    }
                    let intent = if literal { None } else { commands::parse(&task) };
                    if trial.is_some_and(|t| !t.permit(intent.as_ref(), literal)) {
                        errors += 1;
                        println!("skipped outside exercise");
                        continue;
                    }
                    if let Some(commands::Intent::Dictate(on)) = intent.as_ref() {
                        engine.local_only = commands_offline || *on;
                        addressed_only.store(parallel_type || *on, SeqCst);
                        let status = duplex.set(*on, take, engine.origin.as_ref());
                        #[cfg(feature = "desktop-lab")]
                        lab::signal(if !*on {
                            "stop"
                        } else if duplex.typing.load(SeqCst) {
                            "first"
                        } else {
                            "focus"
                        });
                        health(format_args!(
                            "dictation_requested enabled={on} armed={}",
                            duplex.typing.load(SeqCst)
                        ));
                        if trial.is_some() {
                            println!(
                                "dictate={on} armed={} result_ms={}",
                                duplex.typing.load(SeqCst),
                                start.elapsed().as_millis()
                            )
                        }
                        emit(status.into());
                        continue;
                    }
                    let route = if literal {
                        "literal".into()
                    } else if intent.is_some() || excel::parse(&task).is_some() {
                        "element".into()
                    } else if drive::note_request(&task).is_some() {
                        "note".into()
                    } else {
                        drive::local(&task)
                            .and_then(|plan| plan.first().and_then(|v| v["action"].as_str().map(str::to_string)))
                            .unwrap_or_else(|| "context".into())
                    };
                    let passive = duplex::passive(intent.as_ref());
                    if take != dictation::Action::Direct && !passive {
                        let local = route != "context"
                            || (drive::Drive::active_calculator() && drive::arithmetic(&task.to_lowercase()).is_some());
                        // No Escape during continuous mode, including a suspended binding.
                        if literal || duplex.active() || !local || !engine.finish_type_command(take) {
                            health(format_args!("type_preserved"));
                            emit("Команда пропущена. Завершите диктовку Type и повторите.".into());
                            continue;
                        }
                    }
                    let previous = trial.filter(|t| literal && !t.paths.is_empty()).and_then(|t| t.title());
                    let outcome = if literal {
                        if dictate {
                            duplex.dictate(&mut engine, &task, start, began)
                        } else {
                            duplex.insert(&mut engine, &task, start)
                        }
                    } else {
                        if !passive {
                            duplex.boundary()
                        }
                        emit(format!("Слышу · {task}"));
                        engine.execute_task(cfg, &task, emit)
                    };
                    match outcome {
                        Ok(()) => {
                            if engine.sent_text {
                                engine.nav.remember_edit(engine.verified_note);
                            }
                            let ms = start.elapsed().as_millis();
                            if let Some(t) = trial {
                                t.report(start, intent.as_ref(), &engine, previous.as_deref())
                            }
                            health(format_args!(
                                "sent route={route} ms={ms} confirmed={}",
                                engine.verified_note
                            ));
                            dispatched += 1;
                            inputs += usize::from(engine.sent_text);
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
                            if !literal && engine.result.is_none() {
                                engine.nav.respond(if engine.verified_note {
                                    "Ввод подтверждён"
                                } else {
                                    "Команда отправлена"
                                });
                            }
                            if let Some(audio) = feedback::started_since(start) {
                                match audio {
                                    Ok(latency) => health(format_args!("audio_ms={}", latency.as_millis())),
                                    Err(_) => health(format_args!("audio_failed")),
                                }
                            }
                            emit(if let Some(result) = engine.result.take() {
                                format!("{result} · {ms} мс")
                            } else if engine.verified_note {
                                format!("Поле подтвердило ввод за {ms} мс · слушаю")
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
                            if literal {
                                emit(e)
                            } else {
                                engine.nav.respond("Не удалось выполнить");
                                emit(format!("«{}» · {e}", task.chars().take(48).collect::<String>()))
                            }
                        }
                    }
                }
                Ok(Event::Exit(Err(e))) if stop.load(SeqCst) && e == "Остановлено" => break Ok(()),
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
        overlay::hide();
        duplex.cancel();
        engine.nav.cancel();
        if outcome.is_ok() {
            if pending.is_some() {
                errors += 1
            }
            health(format_args!(
                "stopped sent={dispatched} errors={errors} resumes={resumes} inputs={inputs} confirmed={confirmed}"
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
                "{STOPPED} · действий {dispatched} · вводов {inputs} · подтверждено {confirmed} · сбоев {errors} · возвратов {resumes}{timing}"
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
        return Err(i18n::bi("Session canceled.", "Сеанс отменён.").into());
    }
    let mut engine = drive::Drive::new(stop.clone())?;
    if task == "::conversation" {
        voice::check_input(&stop)?;
        return engine.conversation(&cfg, None, &mut emit);
    }
    let mode = match task.trim() {
        "" => Some(Listening::Commands),
        "::live-type" => Some(Listening::WithType),
        "::dictate" => Some(Listening::Dictate),
        _ => None,
    };
    if let Some(mode) = mode {
        emit(i18n::bi("Checking the microphone…", "Проверяю микрофон…").into());
        voice::check_input(&stop)?;
        engine.local_only = local_only || mode != Listening::Commands;
        engine.nav.start();
        let outcome = live(engine, &cfg, mode, &mut emit, None);
        hints::hide();
        feedback::quiet();
        outcome
    } else {
        let start = Instant::now();
        emit(i18n::bi("Running command…", "Выполняю команду…").into());
        engine.execute_task(&cfg, &task, &mut emit)?;
        if engine.verified_note {
            emit(format!("Поле подтвердило ввод за {} мс", start.elapsed().as_millis()));
        } else if engine.result.is_none() {
            emit(if engine.sent_text {
                i18n::bi("Text sent. Check the destination field.", "Текст отправлен. Проверьте поле ввода.").into()
            } else {
                format!("{} · {} {}", i18n::bi("Done", "Готово"), start.elapsed().as_millis(), i18n::bi("ms", "мс"))
            });
        }
        Ok(())
    }
}
fn main() {
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if !args.is_empty() {
        let result = if args.len() == 1 && args[0] == "--copy-program" {
            install::copy_program()
        } else if args.len() == 1 && args[0] == "--apply-signed-update" {
            update::apply_machine()
        } else if args.len() == 1 && (args[0] == "--install" || args[0] == "--install-user") {
            // ShellLink needs STA. The shortcut belongs to the initiating user.
            use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
            unsafe { OleInitialize(None) }.map_err(|e| e.to_string()).and_then(|_| {
                let result = if args[0] == "--install" {
                    install::install_machine()
                } else {
                    install::install()
                };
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
