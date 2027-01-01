#![windows_subsystem = "windows"]

mod addressed;
mod apps;
mod brain;
mod commands;
mod diagnostic;
mod dictation;
mod clipboard;
mod drive;
mod platform;
mod duplex;
mod feedback;
mod fusion;
mod settings_cmd;
mod i18n;
mod install;
mod runtime;
use runtime as lab;
mod runtime_tmp;
#[cfg(feature="desktop-lab")]
mod livecheck;
mod navigator;
mod ocr;
mod overlay;
mod agent_bridge;
mod memory;
mod panorama;
mod scene;
mod settings;
mod ui;
mod update;
mod voice;

use crate::platform::win;
use settings::{Settings, load, sha256};
use std::{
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

const VERSION: &str = "6.5.0";
const READY_DICTATE: &str = "Микрофон готов";
const READY_LIVE: &str = "Живой разговор · говорите";
const READY_LOCAL: &str = "Слушаю · только локальные команды. ИИ не настроен.";
const READY_AI: &str = "Слушаю · локальные команды и ИИ";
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
        crate::duplex::clear_focus_cache();
        drive::agent::clear_device();
        panorama::clear_jpeg();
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
}

fn dictation_result(ready: bool, copied: bool, missed: bool, inputs: usize, confirmed: usize)
    -> (&'static str, &'static str)
{
    use i18n::bi;
    if !ready {
        ("not_ready", bi("Wait for the microphone before speaking.", "Дождитесь подсказки «Говорите» перед диктовкой."))
    } else if missed {
        ("interrupted", bi("Dictation interrupted. Check the text.", "Ввод прерван. Проверьте текст в поле."))
    } else if copied {
        ("copied", bi("Copied · paste with Ctrl+V", "В буфере · вставьте Ctrl+V"))
    } else if inputs == 0 {
        ("no_speech", bi("No speech recognized. Check your microphone.", "Речь не распознана. Проверьте микрофон."))
    } else if confirmed != inputs {
        ("unconfirmed", bi("Check the field. Input was not repeated.", "Поле не подтвердило ввод. Проверьте текст."))
    } else {
        ("verified", bi("Text entered", "Текст введён"))
    }
}

#[test]
fn dictation_requires_proof_for_every_phrase() {
    assert_eq!(dictation_result(true, false, false, 1, 0).0, "unconfirmed");
    assert_eq!(dictation_result(true, false, false, 2, 1).0, "unconfirmed");
    assert_eq!(dictation_result(true, false, false, 1, 1).0, "verified");
    assert_eq!(dictation_result(true, false, true, 1, 1).0, "interrupted");
    assert_eq!(dictation_result(true, true, false, 0, 0).0, "copied");
    assert_eq!(dictation_result(true, false, false, 0, 0).0, "no_speech");
    assert_eq!(dictation_result(false, false, false, 0, 0).0, "not_ready");
}

fn dictation_hint(reason: &str) -> (&'static str, &'static str) {
    use i18n::bi;
    match reason {
        "Отпустите горячие клавиши и повторите фразу." =>
            ("modifiers_held", bi("Release the shortcut keys.", "Отпустите клавиши сочетания.")),
        duplex::FIELD_UNAVAILABLE =>
            ("field_unavailable", bi("Couldn't verify the editor. No text was sent.",
                "Редактор не подтвердил доступ. Текст не вводился.")),
        duplex::LEASE_CHANGED =>
            ("audio_changed", bi("Audio interrupted. Repeat the last phrase.",
                "Захват звука прервался. Повторите последнюю фразу.")),
        "input: Windows interrupted typing" | "Ввод прерван. Проверьте поле." =>
            ("send_interrupted", bi("Typing stopped. Check the end of the text before continuing.",
                "Ввод остановлен. Проверьте конец текста перед продолжением.")),
        _ => ("input_changed", bi("Input interrupted. Check the last phrase.",
            "Ввод прерван. Проверьте последнюю фразу.")),
    }
}

#[test]
fn interrupted_input_does_not_ask_to_retype_or_reselect() {
    assert_eq!(dictation_hint("input: Windows interrupted typing").0, "send_interrupted");
    assert_eq!(dictation_hint(duplex::LEASE_CHANGED).0, "audio_changed");
    assert_eq!(dictation_hint(duplex::FIELD_UNAVAILABLE).0, "field_unavailable");
}

fn live(
    mut engine: drive::Drive,
    cfg: &Settings,
    mode: Listening,
    emit: &mut impl FnMut(String),
) -> Result<(), String> {
    let _health = HealthRun::begin();
    let mut dictate = mode == Listening::Dictate;
    let hotkey = Arc::new(AtomicBool::new(dictate));
    health(format_args!(
        "starting local_only={} dictation={dictate}",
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
    let mut missed_dictation = false;
    let spoken_finish = AtomicBool::new(false);
    let mut errors = 0usize;
    let mut confirmed = 0usize;
    let mut inputs = 0usize;
    dictation::reset();
    let commands_offline = engine.local_only;
    engine.local_only |= dictate;
    // Keep the wake word mandatory after a suspended field. Otherwise a
    // dictated sentence could turn into a command upon a focus change.
    let addressed_only = Arc::new(AtomicBool::new(dictate));
    let mut duplex = duplex::Session::default();
    let typing = duplex.typing.clone();
    let (tx, rx) = mpsc::channel();
    enum Event {
        Ready,
        Paused,
        FinishDictation,
        Undo,
        Mode(bool, Instant),
        Text(
            u64,
            u64,
            u64,
            duplex::Speech,
            Instant,
            Option<voice::Origin>,
        ),
        Exit(Result<(), String>),
    }
    std::thread::scope(|scope| {
        let finished = &spoken_finish;
        let flag = stop.clone();
        let wake_required = addressed_only.clone();
        scope.spawn(move || {
            let mut correction: Option<drive::steer::VoicePause> = None;
            let mut last_undo: Option<Instant> = None;
            let capture_mode = hotkey.clone();
            let process = |text: String, end: Instant, origin: Option<voice::Origin>, literal:bool| {
                if finished.load(SeqCst) { return; }
                if text.trim().is_empty() {
                    correction = None;
                    let _ = tx.send(if text.is_empty() {
                        Event::Ready
                    } else {
                        generation.fetch_add(1, SeqCst);
                        win::monitor::interrupt_typing();
                        Event::Paused
                    });
                    return;
                }
                use addressed::Control;
                let started = Instant::now();
                let mut dictate = hotkey.load(SeqCst);
                if literal {
                    // Once a segment is prose, no suffix can become a command.
                    if dictate && origin.is_some() && !feedback::reject_echo(end,false,&text) {
                        let id=sequence.fetch_add(1,SeqCst)+1;
                        let _=tx.send(Event::Text(generation.load(SeqCst),id,voice::speech_input(true),duplex::Speech::Literal(text),end,origin));
                    }
                    return;
                }
                let tail = addressed::inline(&text);
                let command = if tail.is_some() { Some(Control::Command) } else { addressed::control(&text) };
                if let Some(next) = command.filter(|v| *v != Control::Stop) {
                    if feedback::reject_echo(end, false, &text) { return; }
                    if next == Control::Undo {
                        // Debounce dual-engine (TinyASR + Google Live) duplicate Undo for the same utterance.
                        if last_undo.is_none_or(|at| at.elapsed() > Duration::from_millis(1800)) {
                            last_undo = Some(Instant::now());
                            let _ = tx.send(Event::Undo);
                        }
                        return;
                    }
                    if next == Control::Pause {
                        feedback::earcon(feedback::Earcon::Done);
                        finished.store(true, SeqCst);
                        if dictate { let _ = tx.send(Event::FinishDictation); }
                        else { flag.store(true, SeqCst); win::monitor::interrupt_typing(); }
                        return;
                    }
                    if next == Control::Live {
                        ui::switch_voice(next);
                        finished.store(true, SeqCst);
                        if dictate { let _ = tx.send(Event::FinishDictation); }
                        else { flag.store(true, SeqCst); win::monitor::interrupt_typing(); }
                        return;
                    }
                    let target = if next == Control::ToggleCommand { !dictate }
                        else if next == Control::Agent { false }
                        else { next == Control::Dictate };
                    if target != dictate || wake_required.load(SeqCst) != target {
                        feedback::earcon(if target { feedback::Earcon::Start } else { feedback::Earcon::Command });
                        correction = None;
                        if !dictate {generation.fetch_add(1, SeqCst);}
                        typing.store(false, SeqCst);
                        dictate = target;
                        hotkey.store(target, SeqCst);
                        wake_required.store(target, SeqCst);
                        ui::voice_mode(target);
                        let _ = tx.send(Event::Mode(target, started));
                    }
                    if tail.is_none() { return; }
                }
                let text = tail.unwrap_or(&text);
                let finish_dictation = dictate && command == Some(Control::Stop);
                let addressed_body = addressed::addressed(&text);
                let addressed = addressed_body.is_some();
                let speech = if command == Some(Control::Stop) {
                    Some(duplex::Speech::Command("стоп".into()))
                } else if dictate {
                    Some(match addressed_body.filter(|body| settings_cmd::parse(body).is_some()) {
                        Some(body) => duplex::Speech::Command(body.to_string()),
                        None => duplex::Speech::Literal(text.to_owned()),
                    })
                } else {
                    duplex::recognize(&text, wake_required.load(SeqCst), typing.load(SeqCst))
                };
                let Some(mut text) = speech else {
                    health(format_args!("ignored_unaddressed"));
                    return;
                };
                // A correction can itself be a stop or cancellation. Handle
                // those locally even if the old task has just finished.
                if !dictate && let duplex::Speech::Command(cmd) = &mut text
                    && let Some(goal) = drive::steer::explicit(cmd)
                    && matches!(goal.trim_end_matches(['.', '!', '?']).to_lowercase().as_str(),
                        "стоп" | "остановись" | "стоп виндайв" | "отмена" | "отмени")
                {
                    *cmd = goal.to_owned();
                }
                let control = match &text {
                    duplex::Speech::Command(cmd) => cmd.trim().trim_end_matches(['.', '!', '?']).to_lowercase(),
                    duplex::Speech::Literal(_) => String::new(),
                };
                if matches!(control.as_str(), "стоп" | "остановись" | "стоп виндайв") {
                    health(format_args!("voice_stop ms={}", end.elapsed().as_millis()));
                    finished.store(true, SeqCst);
                    if finish_dictation {
                        // Finish after any already queued text, just like the square
                        // button. Never type the stop phrase or accept another line.
                        let _ = tx.send(Event::FinishDictation);
                        return;
                    }
                    flag.store(true, SeqCst);
                    win::monitor::interrupt_typing();
                    return;
                }
                if matches!(control.as_str(), "отмена" | "отмени") {
                    correction = None;
                    generation.fetch_add(1, SeqCst);
                    typing.store(false, SeqCst);
                    win::monitor::interrupt_typing();
                } else if feedback::reject_echo(end, addressed && matches!(&text, duplex::Speech::Command(_)),
                    match &text {duplex::Speech::Command(s) | duplex::Speech::Literal(s) => s})
                    && !matches!(commands::parse(&control), Some(commands::Intent::Voice(false)))
                {
                    health(format_args!("ignored_voice_feedback"));
                    return;
                }
                if !dictate && let duplex::Speech::Command(cmd) = &mut text {
                    let pending = correction.take().filter(|p| !p.expired());
                    if drive::steer::prefix(cmd) {
                        if !wake_required.load(SeqCst) {
                            correction = origin.and_then(drive::steer::VoicePause::begin);
                        }
                        health(format_args!("steer_waiting={}", correction.is_some()));
                        return;
                    }
                    if let Some(goal) = drive::steer::correction(cmd) && !drive::steer::idle() {
                        if !origin.is_some_and(|o| drive::steer::voice(goal, o)) {
                            health(format_args!("steer_rejected reason=unavailable"));
                        }
                        return;
                    }
                    if let Some(goal) = drive::steer::explicit(cmd) {
                        if origin.is_none() || !drive::steer::allowed(goal) { return; }
                        *cmd = drive::spoken(goal);
                    }
                    if let Some(pause) = pending
                        && !wake_required.load(SeqCst)
                        && !matches!(commands::parse(cmd), Some(commands::Intent::Dictate(_)))
                    {
                        if !pause.finish(cmd) {
                            health(format_args!("steer_rejected reason=continuation"));
                        }
                        return;
                    }
                }
                let id = sequence.fetch_add(1, SeqCst) + 1;
                let _ = tx.send(Event::Text(
                    generation.load(SeqCst),
                    id,
                    voice::speech_input(dictate),
                    text,
                    end,
                    origin,
                ));
            };
            let result = voice::timed_with_wake(
                &flag,
                wake_required.clone(),
                capture_mode,
                process,
            );
            let _ = tx.send(Event::Exit(result));
        });
        emit(LOADING.into());
        // A short pause can split "стоп" and the mode into two ASR events.
        let outcome = loop {
            if engine.check(false).is_err() || stop.load(SeqCst) {
                break Ok(());
            }
            if let Some(hint) = duplex.update() && !dictate {
                health(format_args!("dictation_suspended"));
                overlay::answer(scene::window(), hint, None);
                emit(hint.into());
            }
            let incoming = rx.recv_timeout(Duration::from_millis(30));
            match incoming {
                Ok(Event::Mode(target, started)) => {
                    dictate = target;
                    missed_dictation = false;
                    duplex.cancel();
                    dictation::reset();
                    engine.origin = None;
                    engine.local_only = commands_offline || dictate;
                    if dictate { engine.nav.stop_watcher(); } else { engine.nav.start(); }
                    emit(if dictate { READY_DICTATE } else if commands_offline { READY_LOCAL } else { READY_AI }.into());
                    health(format_args!("dictation={dictate} switch_us={}", started.elapsed().as_micros()));
                    #[cfg(feature="desktop-lab")]
                    println!("dictation={dictate} switch_us={}", started.elapsed().as_micros());
                }
                Ok(Event::FinishDictation) => break Ok(()),
                Ok(Event::Ready) => {
                    if paused && heard_pcm {
                        resumes += 1;
                    }
                    heard_pcm = true;
                    if dictate { duplex.arm(); }
                    paused = false;
                    health(format_args!("ready"));
                    println!("live ready t={}", began.elapsed().as_millis());
                    emit(
                        if dictate {
                            READY_DICTATE
                        } else if engine.local_only {
                            READY_LOCAL
                        } else {
                            READY_AI
                        }
                        .into(),
                    )
                }
                Ok(Event::Undo) => {
                    match duplex.undo_last(&mut engine) {
                        Ok(n) => {
                            feedback::earcon(feedback::Earcon::Undo);
                            health(format_args!("voice_undo chars={n}"));
                            overlay::answer(scene::window(), i18n::bi("Last phrase undone.", "Последняя фраза отменена."), None);
                            emit("Фраза отменена".into());
                        }
                        Err(e) => {
                            feedback::earcon(feedback::Earcon::Error);
                            overlay::answer(scene::window(), &e, None);
                            emit(e);
                        }
                    }
                }
                Ok(Event::Paused) => {
                    overlay::hide();
                    overlay::answer(scene::window(), i18n::bi("Microphone paused. Waiting for audio.",
                        "Пауза. Жду восстановления микрофона."), None);
                    engine.nav.cancel();
                    duplex.suspend();
                    paused = true;
                    health(format_args!("paused"));
                    println!("live paused t={}", began.elapsed().as_millis());
                    emit("Пауза · жду микрофон".into())
                }
                Ok(Event::Text(n, id, physical, speech, start, mut origin)) => {
                    heard_pcm = true;
                    // Release on every return/continue, including stale or rejected text.
                    let _delivery = origin.as_mut().and_then(|o| o.delivery.take());
                    if n != engine.generation.load(SeqCst) {
                        errors += 1;
                        health(format_args!("stale"));
                        println!("live skipped stale");
                        continue;
                    }
                    let (task, literal) = match speech {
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
                        engine.nav.cancel();
                        duplex.cancel();
                        engine.local_only = commands_offline || dictate;
                        addressed_only.store(dictate, SeqCst);
                        emit("Отменено · слушаю".into());
                        continue;
                    }
                    let invalid_origin = literal && (dictate || origin.is_some()) && !origin.as_ref().is_some_and(voice::Origin::valid);
                    let changed_input = literal && physical != voice::speech_input(dictate);
                    let recoverable = dictate && literal && origin.as_ref().is_some_and(|o| o.hotkey);
                    if (invalid_origin || changed_input) && !recoverable {
                        errors += 1;
                        missed_dictation |= dictate;
                        health(format_args!("skipped changed_origin input={changed_input} origin={invalid_origin}"));
                        let hint = i18n::bi("Input changed during speech. Repeat just that phrase.",
                            "Ввод изменился во время речи. Повторите только эту фразу.");
                        overlay::answer(scene::window(), hint, None);
                        emit(hint.into());
                        continue;
                    }
                    // For explicit voice commands (!literal), refresh stale origin (e.g. right after
                    // switching to Control Mode or releasing Ctrl+Win / minimizing WinDive) so the
                    // VERY FIRST command always executes instead of being silently dropped.
                    if !literal && !origin.as_ref().is_some_and(voice::Origin::valid) {
                        origin = None;
                    }
                    if dictate && literal {
                        overlay::hide();
                    }
                    engine.origin = origin;
                    engine.current = id;
                    engine.epoch = n;
                    let heard = start.elapsed().as_millis();
                    let intent = if literal { None } else { commands::parse(&task) };
                    if let Some(commands::Intent::Dictate(on)) = intent.as_ref() {
                        engine.local_only = commands_offline || *on;
                        addressed_only.store(*on, SeqCst);
                        let status = duplex.set(*on, engine.origin.as_ref());
                        health(format_args!(
                            "dictation_requested enabled={on} armed={}",
                            duplex.typing.load(SeqCst)
                        ));
                        emit(status.into());
                        continue;
                    }
                    let route = if literal {
                        "literal".into()
                    } else if intent.is_some() {
                        "element".into()
                    } else {
                        drive::local(&task)
                            .and_then(|plan| plan.first().and_then(|v| v["action"].as_str().map(str::to_string)))
                            .unwrap_or_else(|| "context".into())
                    };
                    let outcome = if literal {
                        if dictate {
                            duplex.dictate(&mut engine, &task, start, began)
                        } else {
                            duplex.insert(&mut engine, &task, start)
                        }
                    } else {
                        duplex.boundary();
                        emit(i18n::bi("Running command…", "Выполняю команду…").into());
                        engine.execute_task(cfg, &task, emit)
                    };
                    match outcome {
                        Ok(()) => {
                            if dictate && !engine.sent_text && duplex.clipboard.active() {
                                let caption = i18n::bi(
                                    "Field unavailable. Copying on stop.",
                                    "Нет поля ввода. При остановке текст попадёт в буфер.",
                                );
                                overlay::show(scene::window(), caption, None);
                                emit(caption.into());
                                continue;
                            }
                            if engine.sent_text {
                                engine.nav.remember_edit(engine.verified_note);
                            }
                            let ms = start.elapsed().as_millis();
                            health(format_args!(
                                "sent route={route} ms={ms} confirmed={}",
                                engine.verified_note
                            ));
                            dispatched += 1;
                            inputs += usize::from(engine.sent_text);
                            if engine.verified_note {
                                confirmed += 1
                            }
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
                            emit(engine.result.take().unwrap_or_else(|| {
                                if engine.verified_note {
                                    i18n::bi("Text entered · listening", "Текст введён · слушаю")
                                } else {
                                    i18n::bi("Listening for the next command", "Слушаю следующую команду")
                                }.into()
                            }));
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
                                missed_dictation |= dictate;
                                let (tag, message) = dictation_hint(&e);
                                if dictate {
                                    diagnostic::record("dictate", tag);
                                    diagnostic::step("dictate", tag);
                                }
                                overlay::answer(scene::window(), if dictate { message } else {
                                    i18n::bi("Select an editable field and enable dictation again.",
                                        "Выберите поле и включите диктовку заново.")
                                }, None);
                                emit(if dictate { message.into() } else { ui::readable_error(&e).into() })
                            } else {
                                let hint = ui::command_error(&e);
                                if !engine.redirected {
                                    overlay::answer(scene::window(), &hint, None);
                                    engine.nav.respond(&hint);
                                }
                                emit(ui::readable_error(&e).into())
                            }
                        }
                    }
                }
                Ok(Event::Exit(Err(e))) if stop.load(SeqCst) && e == "Остановлено" => break Ok(()),
                Ok(Event::Exit(result)) => break result,
                Err(mpsc::RecvTimeoutError::Disconnected) => break Err("Голосовой поток прерван".into()),
                Err(mpsc::RecvTimeoutError::Timeout) => {
                }
            }
        };
        let released = engine.release_for_lab();
        diagnostic::released(engine.held_count());
        health(format_args!("held={}", engine.held_count()));
        let finished_by_toggle = dictate && !stop.load(SeqCst) && outcome.is_ok();
        let canceled_by_esc = win::monitor::escape_count() >= 2;
        stop.store(true, SeqCst);
        overlay::hide();
        // Publish stashed dictation to clipboard on toggle, spoken Stop, or UI Stop button;
        // only explicit Esc×2 cancellation discards stashed dictation.
        let copied = dictate && outcome.is_ok() && !canceled_by_esc && duplex.clipboard.active();
        let published = if !copied { Ok(()) }
            else if duplex::clipboard_safe() { duplex.clipboard.publish() }
            else { Err(duplex::FIELD_UNAVAILABLE.to_owned()) };
        duplex.cancel();
        engine.nav.cancel();
        released?;
        published?;
        if outcome.is_ok() {
            health(format_args!(
                "stopped sent={dispatched} errors={errors} resumes={resumes} inputs={inputs} confirmed={confirmed}"
            ));
            if finished_by_toggle || copied || dictate && spoken_finish.load(SeqCst) {
                let (code, message) = if spoken_finish.load(SeqCst) && inputs == 0 && !copied && !missed_dictation && errors == 0 {
                    ("stopped", i18n::bi("Dictation stopped.", "Диктовка остановлена."))
                } else { dictation_result(heard_pcm, copied, missed_dictation || errors != 0, inputs, confirmed) };
                diagnostic::step("dictate", code);
                overlay::answer(scene::window(), message, None);
                emit(message.into());
                return Ok(());
            }
            if dictate {
                diagnostic::step("dictate", "canceled");
            }
            println!("live stopped sent={dispatched} errors={errors} resumes={resumes} inputs={inputs} confirmed={confirmed}");
            emit(format!(
                "{STOPPED} · действий {dispatched} · вводов {inputs} · подтверждено {confirmed} · сбоев {errors}"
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
    let _health = HealthRun::begin();
    if task == "::update" {
        return update::check(&stop, &mut emit);
    }
    if task == "::probe" {
        return lab::probe(&cfg, &stop, &mut emit);
    }
    if stop.load(SeqCst) {
        return Err(i18n::bi("Session canceled.", "Сеанс отменён.").into());
    }
    let mut engine = drive::Drive::new(stop.clone())?;
    if task == "::conversation" {
        return engine.conversation(&cfg, None, &mut emit);
    }
    let mode = match task.trim() {
        "" => Some(Listening::Commands),
        "::dictate" => Some(Listening::Dictate),
        _ => None,
    };
    if let Some(mode) = mode {
        engine.local_only = local_only;
        engine.nav.restore_speech();
        if mode != Listening::Dictate {
            engine.nav.start();
        }
        let outcome = live(engine, &cfg, mode, &mut emit);
        feedback::quiet();
        outcome
    } else {
        let start = Instant::now();
        emit(i18n::bi("Running command…", "Выполняю команду…").into());
        engine.local_only = local_only;
        let result = engine.gui_task(&cfg, &task, &mut emit);
        let released = engine.release_for_lab();
        diagnostic::released(engine.held_count());
        released?;
        result?;
        println!("task_done ms={} held={}", start.elapsed().as_millis(), engine.held_count());
        if engine.verified_note {
            emit(format!("Текст введён · {} мс", start.elapsed().as_millis()));
        } else if engine.result.is_none() {
            emit(if engine.sent_text {
                i18n::bi("Text sent. Check the destination field.", "Текст отправлен. Проверьте поле ввода.").into()
            } else {
                format!("{} · {} мс", i18n::bi("Done", "Готово"), start.elapsed().as_millis())
            });
        }
        Ok(())
    }
}
const STORE: bool = cfg!(feature = "microsoft-store");

fn main() {
    struct CloseMemory;
    impl Drop for CloseMemory {
        fn drop(&mut self) {
            ocr::shutdown();
            memory::close();
        }
    }
    let _memory = CloseMemory;
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if args.len()==1 && args[0]=="--mcp" { return agent_bridge::serve(); }
    if !args.is_empty() {
        runtime_tmp::sweep();
        if args.len() == 1 && args[0] == "--distribution" {
            println!("{}", if STORE { "microsoft-store" } else { "portable" });
            return;
        }
        if STORE && ["--install", "--install-user", "--copy-program", "--apply-signed-update", "--uninstall"]
            .iter().any(|arg| args[0] == *arg)
        {
            eprintln!("Microsoft Store manages WinDive installation and updates.");
            std::process::exit(2);
        }
        if args.len() == 1 && args[0] == "--uninstall" {
            use windows::Win32::System::Ole::{OleInitialize, OleUninitialize};
            let status = unsafe { OleInitialize(None) }.map_err(|e| e.to_string()).and_then(|_| {
                let r = install::apps::uninstall();
                unsafe { OleUninitialize() };
                r
            });
            if let Err(e) = status {
                let msg: Vec<u16> = e.encode_utf16().chain([0]).collect();
                unsafe { let _ = MessageBoxW(None, PCWSTR(msg.as_ptr()), w!("WinDive"), MB_ICONERROR); }
                std::process::exit(1);
            }
            return;
        }
        let result = if args.len() == 1 && (args[0] == "--memory-export" || args[0] == "--memory-clear") {
            memory::maintenance(args[0] == "--memory-clear")
        } else if args.len() == 1 && args[0] == "--copy-program" {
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
