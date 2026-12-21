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
mod giga;
mod giga_source;
mod hints;
mod i18n;
mod install;
mod lab;
mod media;
mod runtime_tmp;
mod discovery;
mod livecheck;
mod navigator;
mod overlay;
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

const VERSION: &str = "2.0.6";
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
enum Listening<'a> {
    Commands,
    Dictate,
    Interactive(&'a VoiceChoice),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum VoiceMode { Dictate, Commands, Conversation }

impl VoiceMode {
    fn switches_worker(self) -> bool { matches!(self, Self::Commands | Self::Conversation) }
}

// Dictation stays in the local worker. Its selection must not consume the
// one handoff that starts control or Live after this worker releases the mic.
#[derive(Default, PartialEq)]
struct VoiceChoice {
    dictate: std::sync::OnceLock<()>,
    handoff: std::sync::OnceLock<VoiceMode>,
}
impl VoiceChoice {
    fn new(choose: bool) -> Self {
        let choice = Self::default();
        if !choose { choice.select(VoiceMode::Dictate); }
        choice
    }
    fn get(&self) -> Option<&VoiceMode> {
        self.handoff.get().or_else(|| self.dictate.get().map(|_| &VoiceMode::Dictate))
    }
    fn select(&self, mode: VoiceMode) {
        if mode.switches_worker() { let _ = self.handoff.set(mode); }
        else { let _ = self.dictate.set(()); }
    }
}

// Ctrl+Win never assumes dictation. Only the dedicated Dictate button
// accepts free text immediately. A refused choice stays entirely local.
#[derive(Debug, PartialEq)]
enum VoiceRoute {
    Select(VoiceMode),
    Repeat,
    Text,
}

fn route_voice(choosing: bool, text: &str) -> VoiceRoute {
    match (choosing, first_mode(text)) {
        (true, Some(mode)) => VoiceRoute::Select(mode),
        (true, None) => VoiceRoute::Repeat,
        (false, Some(mode)) => VoiceRoute::Select(mode),
        // A mode and a command may arrive in the same segment. Do not type
        // the instruction or execute the tail under an unintended mode.
        (false, None) if text.split_once(['.', '!', '?', '…', '—'])
            .is_some_and(|(head, rest)| first_mode(head).is_some() && !rest.trim().is_empty()) => VoiceRoute::Repeat,
        (false, _) => VoiceRoute::Text,
    }
}

fn first_mode(text: &str) -> Option<VoiceMode> {
    if text.len() > 160 || text.chars().any(char::is_control) { return None; }
    match addressed::control_words(text).as_str() {
        "диктовка" | "включи диктовку" | "режим диктовки" | "dictation" => Some(VoiceMode::Dictate),
        "управление" | "управление голосом" | "голосовое управление" | "режим управления"
            | "включи управление" | "voice control" => Some(VoiceMode::Commands),
        "живой разговор" | "режим лайв" | "лайв" | "live" => Some(VoiceMode::Conversation),
        name => match addressed::mode_label(&name.replace(' ', "")) {
            Some("диктовка") => Some(VoiceMode::Dictate),
            Some("управление") => Some(VoiceMode::Commands),
            Some("живой разговор") => Some(VoiceMode::Conversation),
            _ => None,
        },
    }
}

#[test]
fn noise_and_merged_labels_cannot_arm_dictation() {
    assert_eq!(route_voice(false, "Диктовка."), VoiceRoute::Select(VoiceMode::Dictate));
    assert_eq!(route_voice(false, "Upravlenie"), VoiceRoute::Select(VoiceMode::Commands));
    assert_eq!(route_voice(true, "Живо и разговор."), VoiceRoute::Select(VoiceMode::Conversation));
    assert_eq!(route_voice(false, "Управление. Выдели всё."), VoiceRoute::Repeat);
    for sample in ["", "Ага.", "Диктовка управления", "Диктовка. Управление!", "Управление, диктовка",
                   "Живой разговор, диктовка", "Диктовка, живой разговор", "Управление проектом"] {
        assert_eq!(route_voice(true, sample), VoiceRoute::Repeat);
    }
    for sample in ["«Управление».", "Управление!", "Компьютер, управление", "Управление   голосом"] {
        assert_eq!(route_voice(true, sample), VoiceRoute::Select(VoiceMode::Commands));
        assert_eq!(route_voice(false, sample), VoiceRoute::Select(VoiceMode::Commands));
    }
    assert_eq!(route_voice(false, "Управление проектом"), VoiceRoute::Text);
    assert_eq!(route_voice(false, "Живой разговор"), VoiceRoute::Select(VoiceMode::Conversation));
}

#[test]
fn direct_and_shortcut_dictation_hand_off_once_without_inserting_the_mode() {
    for choose in [false, true] {
        let c = VoiceChoice::new(choose);
        assert_eq!(c.get().is_none(), choose);
        if choose { c.select(VoiceMode::Dictate); }
        assert_eq!(c.get(), Some(&VoiceMode::Dictate));
        let VoiceRoute::Select(mode) = route_voice(false, "Виндайв, управление!") else { panic!() };
        c.select(mode);
        c.select(VoiceMode::Conversation);
        assert_eq!(c.get(), Some(&VoiceMode::Commands));
        assert_eq!(route_voice(false, "Сегодня обсуждаем управление."), VoiceRoute::Text);
    }
}

#[test]
fn only_complete_mode_names_select_a_mode() {
    assert!(!VoiceMode::Dictate.switches_worker());
    assert!(VoiceMode::Commands.switches_worker());
    assert!(VoiceMode::Conversation.switches_worker());
    assert_eq!(first_mode(" Диктовка. "), Some(VoiceMode::Dictate));
    assert_eq!(first_mode("Управление!"), Some(VoiceMode::Commands));
    assert_eq!(first_mode("Живой разговор"), Some(VoiceMode::Conversation));
    for text in ["Управление проектом", "Это диктовка", "Live music", "Открой окно"] {
        assert_eq!(first_mode(text), None);
    }
}

#[test]
#[ignore = "requires installed GigaEdge and GigaAM RNN-T"]
fn synthesized_voice_modes() {
    let speaker = giga::edge::Edge::new().unwrap();
    let pack = lab::speech_pack(&load()).unwrap();
    let mut decoder = giga::Giga::profile(&pack, true).unwrap();
    for (utterance, expected) in [("Диктовка.", VoiceMode::Dictate), ("Управление.", VoiceMode::Commands),
                                  ("Живой разговор.", VoiceMode::Conversation)] {
        let pcm = speaker.render(utterance).unwrap();
        for block in pcm.chunks(480) {
            decoder.accept(&voice::resample(block)).unwrap();
        }
        let heard = decoder.finish().unwrap();
        let Some(duplex::Speech::Literal(heard)) = duplex::dictated(&heard) else {
            panic!("unexpected voice event for {expected:?}");
        };
        // Only this fixture's synthesized, fixed utterance can appear here.
        assert_eq!(route_voice(true, &heard), VoiceRoute::Select(expected), "mode: {expected:?}, synthetic: {heard:?}");
    }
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
    mode: Listening<'_>,
    emit: &mut impl FnMut(String),
    trial: Option<lab::Trial<'_>>,
) -> Result<(), String> {
    let _health = HealthRun::begin();
    let dictate = mode != Listening::Commands;
    let mut choosing = matches!(mode, Listening::Interactive(c) if c.get().is_none());
    if !dictate && trial.is_none() && engine.nav.restore_speech() && giga::edge::present() {
        // The speaker owns its own queue. Never delay opening the microphone for TTS.
        let _ = feedback::warm();
    }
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
    let mut times = std::collections::VecDeque::<u128>::new();
    let mut errors = 0usize;
    let mut confirmed = 0usize;
    let mut inputs = 0usize;
    dictation::reset();
    let commands_offline = engine.local_only;
    let mut partial=voice::PARTIAL.load(SeqCst);
    if !dictate && !commands_offline && trial.is_none() && cfg.provider==settings::Provider::Api {
        engine.preview=drive::agent::prefetch::Cache::for_settings(cfg);
    }
    // Keep the wake word mandatory after a suspended field. Otherwise a
    // dictated sentence could turn into a command upon a focus change.
    let addressed_only = Arc::new(AtomicBool::new(dictate));
    let mut pending: Option<(String, Instant, u64, isize)> = None;
    let mut duplex = duplex::Session::default();
    let typing = duplex.typing.clone();
    let (tx, rx) = mpsc::channel();
    enum Event {
        Ready,
        Paused,
        FinishDictation,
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
                let finish_dictation = dictate && addressed::mode_stop(&text);
                let addressed = addressed::addressed(&text).is_some();
                let before_stop = if dictate && !finish_dictation { addressed::before_stop(&text) } else { None };
                let speech = if let Some(body) = before_stop {
                    Some(duplex::Speech::Literal(body.to_owned()))
                } else if dictate {
                    duplex::dictated(&text)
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
                        if drive::partial(cmd) || !pause.finish(cmd) {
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
                if before_stop.is_some() {
                    finished.store(true, SeqCst);
                    let _ = tx.send(Event::FinishDictation);
                }
            };
            let result = match trial {
                Some(t) if !t.paths.is_empty() => voice::trial_audio(Path::new(&cfg.speech), t.paths, &flag, dictate, process),
                _ => voice::timed_with_wake(
                    Path::new(&cfg.speech),
                    &flag,
                    wake_required.clone(),
                    dictate,
                    process,
                ),
            };
            let _ = tx.send(Event::Exit(result));
        });
        emit(LOADING.into());
        // A short pause can split "стоп" and the mode into two ASR events.
        // Delay only this isolated word. Keep its original focus, time and
        // delivery lease, and replay unrelated events in their original order.
        let mut prefix: Option<(Instant, Event)> = None;
        let mut queued = None;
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
            if heard_pcm && !paused && trial.is_none() && !ui::coach::active()
                && badge.due(Instant::now(), win::monitor::user_input_count()) {
                overlay::show(scene::window(), i18n::hint(i18n::Key::Listening), None);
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
            let incoming = queued.take().map_or_else(|| rx.recv_timeout(Duration::from_millis(30)), Ok);
            let incoming = if let Some((at, first)) = prefix.take() {
                match incoming {
                    Ok(Event::Text(_, _, _, duplex::Speech::Literal(ref tail), _, _))
                        if at.elapsed() <= Duration::from_millis(1500) && addressed::completes_stop(tail) => {
                            spoken_finish.store(true, SeqCst);
                            Ok(Event::FinishDictation)
                        }
                    Err(mpsc::RecvTimeoutError::Timeout) if at.elapsed() < Duration::from_millis(1500)
                        && !voice::finishing(at) => {
                            prefix = Some((at, first));
                            continue;
                        }
                    Ok(Event::Paused) => Ok(Event::Paused),
                    Ok(Event::FinishDictation) => Ok(Event::FinishDictation),
                    Ok(next) => { queued = Some(next); Ok(first) }
                    Err(mpsc::RecvTimeoutError::Timeout) => Ok(first),
                    Err(e) => Err(e),
                }
            } else if dictate && !choosing && trial.is_none() && !ui::coach::active()
                && matches!(&incoming, Ok(Event::Text(_, _, _, duplex::Speech::Literal(word), _, _))
                    if addressed::stop_prefix(word))
            {
                prefix = Some((Instant::now(), incoming.unwrap()));
                continue;
            } else { incoming };
            match incoming {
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
                    overlay::show(scene::window(), crate::i18n::hint(crate::i18n::Key::Listening), None);
                    // Leave the readiness instruction in the top bubble until its
                    // normal expiry. An actual command replaces it immediately.
                    badge.after(Instant::now(), 9500, win::monitor::user_input_count());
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
                Ok(Event::Paused) => {
                    overlay::hide();
                    if trial.is_none() {
                        overlay::answer(scene::window(), i18n::bi("Microphone paused. Waiting for audio.",
                            "Пауза. Жду восстановления микрофона."), None);
                    }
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
                Ok(Event::Text(n, id, physical, speech, start, mut origin)) => {
                    // Release on every return/continue, including stale or rejected text.
                    let _delivery = origin.as_mut().and_then(|o| o.delivery.take());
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
                    if ui::coach::active() && (!literal || !ui::coach::accept(&task)) {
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
                        pending = None;
                        engine.nav.cancel();
                        duplex.cancel();
                        engine.local_only = commands_offline;
                        addressed_only.store(dictate, SeqCst);
                        emit("Отменено · слушаю".into());
                        continue;
                    }
                    let invalid_origin = (dictate || origin.is_some()) && !origin.as_ref().is_some_and(voice::Origin::valid);
                    let changed_input = physical != voice::speech_input(dictate);
                    if invalid_origin || changed_input {
                        errors += 1;
                        pending = None;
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
                    if let Listening::Interactive(choice) = mode {
                        match route_voice(choosing, &task) {
                            VoiceRoute::Select(selected) if selected.switches_worker() => {
                                if !voice::finishing(start) && !stop.load(SeqCst) {
                                    choice.select(selected);
                                }
                                break Ok(());
                            }
                            VoiceRoute::Select(_) => {
                                if !choosing { continue; }
                                choosing = false;
                                // Failed attempts to choose a mode are not lost dictation.
                                errors = 0;
                                missed_dictation = false;
                                choice.select(VoiceMode::Dictate);
                                diagnostic::step("dictate", "mode_dictation");
                                let hint = i18n::bi("Dictation · say “Stop dictation” to finish", "Диктовка · для завершения скажите «Стоп диктовка»");
                                overlay::coach(scene::window(), hint);
                                emit(hint.into());
                                continue;
                            }
                            VoiceRoute::Repeat => {
                                if !choosing {
                                    let hint = i18n::bi("Say just the mode, then pause.", "Скажите только название режима и сделайте паузу.");
                                    overlay::coach(scene::window(), hint);
                                    emit(hint.into());
                                }
                                // Keep the same instructions visible. No redisplay, no
                                // clipboard fallback and no action on a partial match.
                                diagnostic::step("dictate", "select_mode");
                                continue;
                            }
                            VoiceRoute::Text => {}
                        }
                    }
                    if dictate && literal && !ui::coach::active() {
                        overlay::hide();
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
                    // Focus, input and generation validate this utterance. Slow recognition
                    // alone must not silently discard a valid command.
                    let intent = if literal { None } else { commands::parse(&task) };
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
                    } else if drive::directed_draft(&task) {
                        "draft".into()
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
                        engine.execute_task(cfg, &task, emit)
                    };
                    match outcome {
                        Ok(()) => {
                            if dictate && duplex.clipboard.active() {
                                if ui::coach::active() { break Err("coach_no_field".into()); }
                                let caption = i18n::bi("Clipboard · stop to copy", "Диктовка в буфер · остановите для копирования");
                                overlay::show(scene::window(), caption, None);
                                emit(caption.into());
                                continue;
                            }
                            if trial.is_none() {
                                badge.after(Instant::now(), engine.result.as_deref().map_or(4600, |s|overlay::answer_ms(s)+100),
                                    win::monitor::user_input_count());
                            }
                            if engine.sent_text {
                                if ui::coach::active() { ui::coach::inserted(); }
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
                                emit(if dictate { message.into() } else { e })
                            } else {
                                if trial.is_none() && !engine.redirected {
                                    overlay::answer(scene::window(),
                                        i18n::bi("Action failed. Still listening.", "Команда не выполнена. Слушаю дальше."), None);
                                    badge.after(Instant::now(), 9500, win::monitor::user_input_count());
                                }
                                let hint=if e.contains("HTTP 429"){"Лимит запросов. Повторите позже"}
                                    else if e.contains("не подтвержд") || e.contains("Проверьте документ"){"Проверьте документ. Повтор остановлен"}
                                    else if e.contains("Сменилось") || e.contains("изменил"){"Проверьте активное окно"}
                                    else if e.contains("заблокирован"){"Действие заблокировано"}
                                    else {"Не получилось. Слушаю дальше"};
                                if !engine.redirected { engine.nav.respond(hint); }
                                emit(e)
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
                        let prompt=i18n::bi("Incomplete command. Say the whole command again.",
                            "Фраза не закончена. Повторите команду целиком.");
                        if trial.is_none() {
                            overlay::answer(scene::window(), prompt, None);
                            badge.after(Instant::now(), 9500, win::monitor::user_input_count());
                        }
                        emit(prompt.into());
                    }
                }
            }
        };
        let released = engine.release_for_lab();
        diagnostic::released(engine.held_count());
        health(format_args!("held={}", engine.held_count()));
        let finished_by_toggle = dictate && !stop.load(SeqCst) && outcome.is_ok() && trial.is_none();
        stop.store(true, SeqCst);
        overlay::hide();
        let copied = !ui::coach::active() && (finished_by_toggle || dictate && spoken_finish.load(SeqCst))
            && outcome.is_ok() && duplex.clipboard.active();
        let published=if copied {duplex.clipboard.publish()}else{Ok(())};
        duplex.cancel();
        engine.nav.cancel();
        released?;
        published?;
        if matches!(mode, Listening::Interactive(choice) if choice.get().is_some_and(|v| v.switches_worker())) {
            return outcome;
        }
        if outcome.is_ok() {
            if pending.is_some() {
                errors += 1
            }
            health(format_args!(
                "stopped sent={dispatched} errors={errors} resumes={resumes} inputs={inputs} confirmed={confirmed}"
            ));
            if choosing {
                diagnostic::step("dictate", "selection_closed");
                emit(i18n::bi("Mode selection closed.", "Выбор режима закрыт.").into());
                return Ok(());
            }
            if finished_by_toggle || copied || dictate && spoken_finish.load(SeqCst) {
                let (code, message) = dictation_result(heard_pcm, copied, missed_dictation || errors != 0, inputs, confirmed);
                diagnostic::step("dictate", code);
                overlay::answer(scene::window(), message, None);
                emit(message.into());
                return Ok(());
            }
            if dictate {
                diagnostic::step("dictate", "canceled");
            }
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
pub fn work(cfg: Settings, task: String, stop: Arc<AtomicBool>, local_only: bool,
            emit: impl FnMut(String)) -> Result<(), String> {
    work_with_choice(cfg, task, stop, local_only, emit, None)
}

fn work_with_choice(
    cfg: Settings,
    task: String,
    stop: Arc<AtomicBool>,
    local_only: bool,
    mut emit: impl FnMut(String),
    choice: Option<&VoiceChoice>,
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
        emit(i18n::bi("Analyzing media…","Анализирую медиа…").into());
        let src=std::path::Path::new(path.trim().trim_matches('"'));
        emit(media::index(src,action,None,&stop)?);
        return Ok(())
    }
    let mut engine = drive::Drive::new(stop.clone())?;
    if task == "::conversation" {
        return engine.conversation(&cfg, None, &mut emit);
    }
    let mode = match task.trim() {
        "" => Some(Listening::Commands),
        "::dictate" => Some(choice.map_or(Listening::Dictate, Listening::Interactive)),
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
        engine.local_only = local_only;
        let result = engine.gui_task(&cfg, &task, &mut emit);
        let released = engine.release_for_lab();
        diagnostic::released(engine.held_count());
        released?;
        result?;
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
const STORE: bool = cfg!(feature = "microsoft-store");

fn main() {
    runtime_tmp::sweep();
    let args: Vec<_> = std::env::args_os().skip(1).collect();
    if !args.is_empty() {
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
