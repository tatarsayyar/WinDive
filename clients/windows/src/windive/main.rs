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
mod excel;
mod feedback;
mod live_fast;
mod settings_cmd;
mod giga;
mod giga_source;
#[cfg(feature="desktop-lab")]
mod hints;
mod i18n;
mod install;
#[cfg(feature="desktop-lab")]
mod lab;
mod runtime;
#[cfg(not(feature="desktop-lab"))]
use runtime as lab;
mod media;
mod runtime_tmp;
#[cfg(feature="desktop-lab")]
mod livecheck;
mod navigator;
mod overlay;
mod agent_bridge;
mod panorama;
mod scene;
mod settings;
mod speech_setup;
mod ui;
mod update;
mod voice;

use crate::platform::win;
use settings::{Settings, load, sha256};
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

const VERSION: &str = "5.5.0";
const READY_DICTATE: &str = "Микрофон готов";
const READY_CHOOSE: &str = "Управление или диктовка?";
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
    Fast,
    Dictate,
    Choose,
}

// A completed one-shot action can clear the transient overlay. In an ongoing
// voice session re-arm the listening indicator once, after the answer expires.
// Do the same after the user clicks into an editor, never repaint while idle.
#[derive(Default)]
struct ListeningBadge {
    input: u64,
    restore: Option<Instant>,
}
impl ListeningBadge {
    fn after(&mut self, now: Instant, delay_ms: u64, input: u64) {
        self.input = input;
        self.restore = Some(now + Duration::from_millis(delay_ms));
    }
    fn due(&mut self, now: Instant, input: u64) -> bool {
        if self.input != input { self.after(now, 180, input); }
        if self.restore.is_some_and(|at| now >= at) {
            self.restore = None;
            return true;
        }
        false
    }
}

#[test]
fn listening_badge_resumes_once_after_command_or_focus_change() {
    let mut badge = ListeningBadge::default();
    let t = Instant::now();
    badge.after(t, 1500, 7);
    assert!(!badge.due(t, 7));
    assert!(badge.due(t + Duration::from_millis(1501), 7));
    assert!(!badge.due(t + Duration::from_secs(2), 7));
    assert!(!badge.due(t + Duration::from_secs(3), 8));
    assert!(badge.due(t + Duration::from_secs(4), 8));
    assert!(!badge.due(t + Duration::from_secs(5), 8));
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
    trial: Option<lab::Trial<'_>>,
) -> Result<(), String> {
    let _health = HealthRun::begin();
    let mut dictate = mode == Listening::Dictate;
    let hotkey = Arc::new(AtomicBool::new(dictate));
    let choose = mode == Listening::Choose;
    let fast = mode == Listening::Fast;
    let mut fast_session = live_fast::Session::new(fast);
    if !dictate && trial.is_some() && let Err(e) = feedback::prepare(&engine.stop) {
        emit(format!("Озвучка недоступна · {e}"));
    }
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
    let mut badge = ListeningBadge::default();
    let mut missed_dictation = false;
    let spoken_finish = AtomicBool::new(false);
    let mut errors = 0usize;
    let mut confirmed = 0usize;
    let mut inputs = 0usize;
    dictation::reset();
    let commands_offline = engine.local_only;
    engine.local_only |= dictate;
    let mut partial=voice::PARTIAL.load(SeqCst);
    if !dictate && !commands_offline && trial.is_none() && cfg.provider==settings::Provider::Api {
        engine.preview=drive::agent::prefetch::Cache::for_settings(cfg);
    }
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
            let capture_mode = hotkey.clone();
            let process = |text: String, end: Instant, origin: Option<voice::Origin>| {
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
                let tail = (!choose && !fast).then(|| addressed::inline(&text)).flatten();
                let command = if tail.is_some() { Some(Control::Command) } else { addressed::control(&text) };
                if choose {
                    if feedback::reject_echo(end, false, &text) { return; }
                    match command {
                        Some(Control::Dictate) => {
                            overlay::hide();
                            if settings::audio().spoken { let _ = feedback::say("Диктовка"); }
                            if trial.is_none() { ui::switch_voice(Control::Dictate); }
                            finished.store(true, SeqCst);
                            flag.store(true, SeqCst);
                            return;
                        }
                        Some(Control::Command | Control::ToggleCommand) => {
                            overlay::hide();
                            if settings::audio().spoken { let _ = feedback::say("Управление"); }
                            if trial.is_none() { ui::switch_voice(Control::Command); }
                            finished.store(true, SeqCst);
                            flag.store(true, SeqCst);
                            return;
                        }
                        Some(Control::Stop) => {
                            overlay::hide();
                            finished.store(true, SeqCst);
                            flag.store(true, SeqCst);
                            return;
                        }
                        _ => {
                            let hint = i18n::bi("Say «Control» or «Dictation»", "Скажите «Управление» или «Диктовка»");
                            overlay::show(scene::window(), hint, None);
                            return;
                        }
                    }
                }
                if let Some(next) = command.filter(|v| *v != Control::Stop) {
                    if feedback::reject_echo(end, false, &text) { return; }
                    if fast || next == Control::Live {
                        if fast && next == Control::Live { return; }
                        if trial.is_none() { ui::switch_voice(if next == Control::ToggleCommand { Control::Command } else { next }); }
                        finished.store(true, SeqCst);
                        if dictate { let _ = tx.send(Event::FinishDictation); }
                        else { flag.store(true, SeqCst); win::monitor::interrupt_typing(); }
                        return;
                    }
                    let target = if next == Control::ToggleCommand { !dictate } else { next == Control::Dictate };
                    if target != dictate || wake_required.load(SeqCst) != target {
                        correction = None;
                        generation.fetch_add(1, SeqCst);
                        typing.store(false, SeqCst);
                        dictate = target;
                        hotkey.store(target, SeqCst);
                        wake_required.store(target, SeqCst);
                        if trial.is_none() { ui::voice_mode(target); }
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
                    if trial.is_some() {
                        println!("ignored_unaddressed")
                    }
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
                    if trial.is_some() {
                        println!("voice_stop_ms={}", end.elapsed().as_millis())
                    }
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
                    if trial.is_some() {
                        println!("ignored_voice_feedback");
                    }
                    health(format_args!("ignored_voice_feedback"));
                    return;
                }
                if !dictate && trial.is_none() && let duplex::Speech::Command(cmd) = &mut text {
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
            let result = match trial {
                #[cfg(feature="desktop-lab")]
                Some(t) if !t.paths.is_empty() => voice::trial_audio(Path::new(&cfg.speech), t.paths, &flag, dictate, process),
                _ => voice::timed_with_wake(
                    Path::new(&cfg.speech),
                    &flag,
                    wake_required.clone(),
                    capture_mode,
                    process,
                ),
            };
            let _ = tx.send(Event::Exit(result));
        });
        emit(LOADING.into());
        // A short pause can split "стоп" and the mode into two ASR events.
        let outcome = loop {
            #[cfg(feature="desktop-lab")]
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
            if heard_pcm && !paused && trial.is_none() && !ui::coaching()
                && badge.due(Instant::now(), win::monitor::user_input_count()) {
                let idle_hint = if choose {
                    i18n::bi("Control or dictation?", "Управление или диктовка?")
                } else {
                    i18n::hint(i18n::Key::Listening)
                };
                overlay::show(scene::window(), idle_hint, None);
            }
            let pulse=voice::PARTIAL.load(SeqCst);
            if pulse!=partial {
                partial=pulse;
                if !engine.local_only && let Some(cache)=&engine.preview {cache.request(&engine);}
            }
            if let Some(hint) = duplex.update() && !dictate {
                health(format_args!("dictation_suspended"));
                if trial.is_none() {
                    overlay::answer(scene::window(), hint, None);
                    badge.after(Instant::now(), 9500, win::monitor::user_input_count());
                }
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
                    let hint = if dictate {
                        i18n::bi("Dictation · Control OFF", "Диктовка · Управление ВЫКЛ")
                    } else {
                        i18n::bi("Control ON · listening for commands", "Управление ВКЛ · слушаю команды")
                    };
                    if trial.is_none() { overlay::show(scene::window(), hint, None); }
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
                    paused = false;
                    #[cfg(feature = "desktop-lab")]
                    lab::signal("ready");
                    health(format_args!("ready"));
                    if choose {
                        let prompt = i18n::bi("Control or dictation?", "Управление или диктовка?");
                        overlay::show(scene::window(), prompt, None);
                        engine.nav.respond(prompt);
                    } else {
                        overlay::show(scene::window(), crate::i18n::hint(crate::i18n::Key::Listening), None);
                    }
                    // Leave the readiness instruction in the top bubble until its
                    // normal expiry. An actual command replaces it immediately.
                    badge.after(Instant::now(), 9500, win::monitor::user_input_count());
                    println!("live ready t={}", began.elapsed().as_millis());
                    emit(
                        if choose {
                            READY_CHOOSE
                        } else if dictate {
                            READY_DICTATE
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
                    if trial.is_none() {
                        overlay::answer(scene::window(), i18n::bi("Microphone paused. Waiting for audio.",
                            "Пауза. Жду восстановления микрофона."), None);
                    }
                    engine.nav.cancel();
                    duplex.suspend();
                    paused = true;
                    health(format_args!("paused"));
                    #[cfg(feature = "desktop-lab")]
                    lab::signal("paused");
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
                    #[cfg(feature="desktop-lab")]
                    if ui::coaching() && (!literal || !ui::coach::accept(&task)) {
                        ui::coach::retry();
                        continue;
                    }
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
                    let mut invalid_origin = (dictate || origin.is_some()) && !origin.as_ref().is_some_and(voice::Origin::valid);
                    let mut changed_input = physical != voice::speech_input(dictate);
                    // During hotkey dictation, minor clicks/scrolls or transient focus loss
                    // (toast/popup/desktop/WinDive) must not break typing: refresh to the new
                    // editable window OR let Smart Caret-Lock restore focus back to the caret.
                    if (invalid_origin || changed_input)
                        && dictate && literal && !ui::coaching() && trial.is_none()
                        && (origin.as_mut().is_some_and(voice::Origin::refresh_for_dictation)
                            || duplex.restore_caret(&mut origin))
                    {
                        invalid_origin = false;
                        changed_input = false;
                    }
                    // Also handle harmless clicks/typing when origin is still None or momentarily
                    // behind an Electron/Chromium UIA tick: never drop into clipboard if a real
                    // non-password app window is focused right now.
                    if (invalid_origin || changed_input) && dictate && literal && !ui::coaching() && trial.is_none() {
                        let hwnd = scene::window();
                        if !duplex::is_desktop_or_shell(hwnd)
                            && platform::win::probe::owner_of(platform::win::probe::hwnd(hwnd)).0 != std::process::id()
                        {
                            let _ = origin.as_mut().is_some_and(voice::Origin::refresh_for_dictation);
                            invalid_origin = false;
                            changed_input = false;
                        }
                    }
                    if invalid_origin || changed_input {
                        if dictate && literal && !ui::coaching() && trial.is_none()
                            && duplex::clipboard_safe()
                            && duplex.clipboard.append(&task).is_ok()
                        {
                            duplex.suspend();
                            health(format_args!("dictation_clipboard_fallback input={changed_input} origin={invalid_origin}"));
                            let caption = i18n::bi(
                                "Return cursor to a field · text in clipboard (Ctrl+V)",
                                "Верните курсор в поле · текст в буфере (Ctrl+V)",
                            );
                            overlay::answer(scene::window(), caption, None);
                            badge.after(Instant::now(), 9500, win::monitor::user_input_count());
                            emit(caption.into());
                            continue;
                        }
                        errors += 1;
                        missed_dictation |= dictate;
                        health(format_args!("skipped changed_origin input={changed_input} origin={invalid_origin}"));
                        let hint = if dictate {
                            i18n::bi("Input changed during speech. Repeat just that phrase.",
                                "Ввод изменился во время речи. Повторите только эту фразу.")
                        } else {
                            i18n::bi("Input changed. Repeat the command in the target window.",
                                "Окно или ввод изменились. Повторите команду в нужном окне.")
                        };
                        if trial.is_none() {
                            overlay::answer(scene::window(), hint, None);
                            badge.after(Instant::now(), 9500, win::monitor::user_input_count());
                        }
                        emit(hint.into());
                        continue;
                    }
                    if dictate && literal && !ui::coaching() {
                        overlay::hide();
                    }
                    engine.origin = origin;
                    engine.current = id;
                    engine.epoch = n;
                    let heard = start.elapsed().as_millis();
                    // Focus, input and generation validate this utterance. Slow recognition
                    // alone must not silently discard a valid command.
                    let intent = if literal { None } else { commands::parse(&task) };
                    #[cfg(feature="desktop-lab")]
                    if trial.is_some_and(|t| !t.permit(intent.as_ref(), literal)) {
                        errors += 1;
                        println!("skipped outside exercise");
                        continue;
                    }
                    if let Some(commands::Intent::Dictate(on)) = intent.as_ref() {
                        engine.local_only = commands_offline || *on;
                        addressed_only.store(*on, SeqCst);
                        let status = duplex.set(*on, engine.origin.as_ref());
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
                    } else {
                        drive::local(&task)
                            .and_then(|plan| plan.first().and_then(|v| v["action"].as_str().map(str::to_string)))
                            .unwrap_or_else(|| "context".into())
                    };
                    let passive = duplex::passive(intent.as_ref());
                    #[cfg(feature="desktop-lab")]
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
                        emit(i18n::bi("Running command…", "Выполняю команду…").into());
                        if fast { fast_session.run(&mut engine, cfg, &task, emit) }
                        else { engine.execute_task(cfg, &task, emit) }
                    };
                    match outcome {
                        Ok(()) => {
                            if dictate && !engine.sent_text && duplex.clipboard.active() {
                                if ui::coaching() { break Err("coach_no_field".into()); }
                                let caption = i18n::bi(
                                    "Return cursor to a field · text in clipboard (Ctrl+V)",
                                    "Верните курсор в поле · текст в буфере (Ctrl+V)",
                                );
                                overlay::show(scene::window(), caption, None);
                                emit(caption.into());
                                continue;
                            }
                            if trial.is_none() {
                                badge.after(Instant::now(), engine.result.as_deref().map_or(4600, |s|overlay::answer_ms(s)+100),
                                    win::monitor::user_input_count());
                            }
                            if engine.sent_text {
                                #[cfg(feature="desktop-lab")]
                                if ui::coaching() { ui::coach::inserted(); }
                                engine.nav.remember_edit(engine.verified_note);
                            }
                            let ms = start.elapsed().as_millis();
                            #[cfg(feature="desktop-lab")]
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
                                    Ok(latency) => health(format_args!("tts_start_ms={}", latency.as_millis())),
                                    Err(_) => health(format_args!("audio_failed")),
                                }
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
                                if trial.is_none() {
                                    overlay::answer(scene::window(), if dictate { message } else {
                                        i18n::bi("Select an editable field and enable dictation again.",
                                            "Выберите поле и включите диктовку заново.")
                                    }, None);
                                    badge.after(Instant::now(), 9500, win::monitor::user_input_count());
                                }
                                emit(if dictate { message.into() } else { ui::readable_error(&e).into() })
                            } else {
                                let hint = ui::command_error(&e);
                                if trial.is_none() && !engine.redirected {
                                    overlay::answer(scene::window(),
                                        &hint, None);
                                    badge.after(Instant::now(), 9500, win::monitor::user_input_count());
                                }
                                if !engine.redirected { engine.nav.respond(&hint); }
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
        let finished_by_toggle = dictate && !stop.load(SeqCst) && outcome.is_ok() && trial.is_none();
        stop.store(true, SeqCst);
        overlay::hide();
        let copied = !ui::coaching() && (finished_by_toggle || dictate && spoken_finish.load(SeqCst))
            && outcome.is_ok() && duplex.clipboard.active();
        let published=if copied {duplex.clipboard.publish()}else{Ok(())};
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
    #[cfg(feature="desktop-lab")]
    if task == "Проверить речь в Блокноте и Калькуляторе" {
        return livecheck::fixtures(cfg, stop, &mut emit);
    }
    if task == "::update" {
        return update::check(&stop, &mut emit);
    }
    if task == "::probe" {
        return lab::probe(&cfg, &stop, &mut emit);
    }
    if stop.load(SeqCst) {
        return Err(i18n::bi("Session canceled.", "Сеанс отменён.").into());
    }
    if task.trim()=="/listen-system" {emit(media::listen(&stop)?);return Ok(())}
    if let Some((op,path))=task.trim().split_once(' ')
        && matches!(op,"/index"|"/trim"|"/transcribe"|"/media-ai"|"/edl"|"/extract") {
        let action=match op{
            "/edl"=>"--media-edl","/extract"=>"--media-extract","/index"=>"--media-index","/trim"=>"--media-trim","/transcribe"=>"--media-transcribe",
            _ if local_only => return Err("Для облачного монтажа нужен сетевой режим.".into()),
            _=>"--media-ai"
        };
        // Media has no input executor but needs the same global cancellation hook.
        let _monitor = platform::win::monitor::Monitor::start(stop.clone())?;
        diagnostic::released(0);
        emit(i18n::bi("Analyzing media…","Анализирую медиа…").into());
        let src=std::path::Path::new(path.trim().trim_matches('"'));
        let outcome = media::index(src,action,None,&stop);
        println!("media held=0 esc={}", platform::win::monitor::escape_count());
        emit(outcome?);
        return Ok(())
    }
    let mut engine = drive::Drive::new(stop.clone())?;
    if task == "::conversation" {
        return engine.conversation(&cfg, None, &mut emit);
    }
    let mode = match task.trim() {
        "" => Some(Listening::Commands),
        "::fast-live" => Some(Listening::Fast),
        "::dictate" => Some(Listening::Dictate),
        "::choose" => Some(Listening::Choose),
        _ => None,
    };
    if let Some(mode) = mode {
        emit(i18n::bi("Checking the microphone…", "Проверяю микрофон…").into());
        voice::check_input(&stop)?;
        engine.local_only = local_only;
        engine.nav.restore_speech();
        engine.nav.start();
        let outcome = live(engine, &cfg, mode, &mut emit, None);
        #[cfg(feature="desktop-lab")]
        hints::hide();
        if mode != Listening::Choose {
            feedback::quiet();
        }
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
