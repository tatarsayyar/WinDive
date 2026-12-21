//! A GigaAM conversation that never turns LLM text into an executable plan.
//! Only the original utterance may enter the ordinary desktop executor.
use crate::{
    Settings, brain,
    drive::{self, Drive},
    feedback, settings,
};
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::Instant,
};

pub(crate) struct Session {
    fast: bool,
    audio: bool,
}
impl Drop for Session {
    fn drop(&mut self) {
        if self.fast {
            feedback::quiet();
            feedback::fast_session(false);
        }
    }
}

// Keep credentials at their configured origin; select only a text model on that origin.
fn fast_config(cfg: &Settings) -> Settings {
    let mut fast = cfg.clone();
    if fast.provider == settings::Provider::Api {
        fast.model = match fast.endpoint.trim_end_matches('/') {
            settings::GO => settings::GO_MODELS[0],
            settings::ROUTER => settings::DEFAULT_MODEL,
            settings::OPENROUTER => "deepseek/deepseek-chat",
            settings::DEEPSEEK => "deepseek-chat",
            _ => return fast,
        }.into();
    }
    fast
}

#[derive(Default)]
struct Answer {
    wire: String,
    sent: usize,
}
impl Answer {
    fn content(&self) -> Option<&str> {
        let (first, text) = self.wire.trim_start().split_once('\n')?;
        (first.trim() == "SAY").then_some(text)
    }
    fn drain(&mut self, finish: bool, mut speak: impl FnMut(&str)) {
        while let Some(text) = self.content() {
            let pending = &text[self.sent..];
            if pending.is_empty() {
                break;
            }
            let punctuation = pending
                .char_indices()
                .find(|(i, c)| {
                    matches!(*c, '.' | '!' | '?' | '\n')
                        && !pending[*i + c.len_utf8()..].starts_with(|c: char| c.is_ascii_digit())
                })
                .map(|(i, c)| i + c.len_utf8());
            let bound = pending
                .char_indices()
                .nth(if self.sent == 0 { 104 } else { 170 })
                .map(|(n, _)| pending[..n].rfind(' ').filter(|i| *i > 0).unwrap_or(n));
            let n = match (punctuation, bound) {
                (Some(p), Some(b)) => p.min(b),
                (Some(n), _) | (_, Some(n)) => n,
                _ if finish => pending.len(),
                _ => break,
            };
            if !pending[..n].trim().is_empty() {
                speak(pending[..n].trim());
            }
            self.sent += n;
        }
    }
}

impl Session {
    pub(crate) fn new(fast: bool) -> Self {
        let audio = fast && crate::giga::edge::present();
        if fast {
            feedback::fast_session(true);
            if audio {
                let _ = feedback::warm();
            }
        }
        Self { fast, audio }
    }

    fn desktop(
        &self,
        engine: &mut Drive,
        cfg: &Settings,
        task: &str,
        emit: &mut impl FnMut(String),
    ) -> Result<(), String> {
        engine.execute_task(cfg, task, emit)?;
        // When voice replies are enabled the normal navigator already speaks.
        // Never read an entered document, a secret or arbitrary UI data aloud.
        if self.audio && !settings::audio().spoken && !engine.stop.load(Ordering::Acquire)
            && !drive::own_command(task) {
            let answer = engine
                .result
                .as_deref()
                .and_then(|t| t.strip_prefix("Ответ · "))
                .filter(|s| {
                    s.chars().count() <= 160
                        && !drive::private_text(s)
                        && !s.chars().any(|c| c.is_ascii_alphabetic())
                        && (cfg.key.is_empty() || !s.contains(&cfg.key))
                });
            let phrase = answer.unwrap_or(if engine.verified_note {
                "Ввод подтверждён."
            } else {
                "Команда обработана."
            });
            let _ = feedback::Sentences::new().push(phrase);
        }
        Ok(())
    }

    pub(crate) fn run(
        &mut self,
        engine: &mut Drive,
        cfg: &Settings,
        task: &str,
        emit: &mut impl FnMut(String),
    ) -> Result<(), String> {
        feedback::quiet();
        // A reset can race the Drive's refresh; start only from a stable generation.
        let memory_generation = loop {
            if engine.stop.load(Ordering::Acquire) { return Err("Команда отменена".into()); }
            let generation = crate::memory::generation();
            engine.refresh_memory();
            if engine.session_memory.generation != generation {
                engine.session_memory = crate::memory::Memory::default();
            }
            if engine.session_memory.generation == generation && crate::memory::generation() == generation {
                break generation;
            }
        };
        if !self.fast
            || engine.local_only
            || settings::ui_route() == 4
            || engine.clear_requested(task)
            || crate::settings_cmd::parse(task).is_some()
            || drive::own_command(task)
            || drive::local(task).is_some()
            || drive::private_text(task)
            || drive::sensitive(task)
            || brain::veto_task(task)
            || (!cfg.key.is_empty() && task.contains(&cfg.key))
            || !settings::registry::VoiceAdapter::Cascade.enabled()
        {
            return self.desktop(engine, cfg, task, emit);
        }
        engine.sent_text = false;
        engine.verified_note = false;
        engine.result = None;
        let stop = engine.stop.clone();
        let generation = engine.generation.clone();
        let sequence = engine.sequence.clone();
        let epoch = engine.epoch;
        let current = engine.current;
        let canceled = || {
            stop.load(Ordering::Acquire)
                || generation.load(Ordering::Acquire) != epoch
                || sequence.load(Ordering::Acquire) != current
                || crate::memory::generation() != memory_generation
        };
        if canceled() {
            return Err("Команда отменена".into());
        }
        let start = Instant::now();
        let (tx, rx) = mpsc::sync_channel(1);
        // WinHTTP polls this token even while no response chunks are arriving.
        let classifier = Arc::new(AtomicBool::new(false));
        let watcher = classifier.clone();
        let watch_stop = stop.clone();
        let watch_generation = generation.clone();
        let watch_sequence = sequence.clone();
        std::thread::Builder::new().name("voice-cancel".into()).spawn(move || {
            while !watcher.load(Ordering::Acquire) {
                if watch_stop.load(Ordering::Acquire)
                    || watch_generation.load(Ordering::Acquire) != epoch
                    || watch_sequence.load(Ordering::Acquire) != current
                    || crate::memory::generation() != memory_generation {
                    watcher.store(true, Ordering::Release);
                    feedback::quiet();
                    break;
                }
                std::thread::sleep(std::time::Duration::from_millis(10));
            }
        }).map_err(|_| "Unable to start cancellation monitor.")?;
        if let Some(slot) = brain::router(cfg) {
            let cancel = classifier.clone();
            let question = task.to_owned();
            let _ = std::thread::Builder::new().name("voice-intent".into()).spawn(move || {
                if let Some(is_action) = brain::stream::classify(&slot, &question, &cancel) {
                    let _ = tx.send(is_action);
                }
            });
        }
        let facts = engine.session_memory.live_snapshot(&cfg.key);
        if canceled() {
            classifier.store(true, Ordering::Release);
            return Err("Прервано".into());
        }
        let prompt = serde_json::json!({"voice":task,"history":facts}).to_string();
        let mut answer = Answer::default();
        let queue = feedback::Sentences::new();
        let mut audio = self.audio;
        let mut first = true;
        let mut speak = |part: &str| {
            if audio && queue.push(part).is_err() {
                audio = false;
            }
        };
        let mut desktop = false;
        let fast_cfg = fast_config(cfg);
        let result = brain::stream::respond(&fast_cfg, &prompt, &classifier, |piece| {
            if canceled() || classifier.load(Ordering::Acquire) || queue.canceled() {
                return Err("Прервано".into());
            }
            if first {
                let first_ms = start.elapsed().as_millis();
                crate::health(format_args!("fast_first_ms={first_ms}"));
                #[cfg(feature="desktop-lab")]
                if crate::lab::MEASURE.get().is_some() {println!("fast_first_ms={first_ms}");}
                first = false;
            }
            answer.wire.push_str(piece);
            // An advisory decision may accelerate an ACT answer but never
            // authorize a gesture or override a conversational sentence.
            if answer.wire.trim() == "ACT" && rx.try_recv() == Ok(true) {
                desktop = true;
                return Err("desktop".into());
            }
            if (!cfg.key.is_empty() && answer.wire.contains(&cfg.key)) || drive::private_text(&answer.wire) {
                return Err("Конфиденциальный ответ скрыт".into());
            }
            answer.drain(false, &mut speak);
            Ok(())
        });
        let total = start.elapsed().as_millis();
        crate::health(format_args!("llm_total_ms={total}"));
        #[cfg(feature="desktop-lab")]
        if crate::lab::MEASURE.get().is_some() {println!("llm_total_ms={total}");}
        classifier.store(true, Ordering::Release);
        if canceled() || queue.canceled() {
            feedback::quiet();
            return Err("Прервано".into());
        }
        if desktop || (result.is_ok() && answer.wire.trim() == "ACT") || (answer.wire.is_empty() && result.is_err()) {
            // No text from the remote answer crosses this boundary.
            return self.desktop(engine, cfg, task, emit);
        }
        if let Err(e) = result { feedback::quiet(); return Err(e); }
        answer.drain(true, &mut speak);
        let reply = answer
            .content()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("Не удалось распознать вид ответа.")?;
        if canceled() || queue.canceled() { feedback::quiet(); return Err("Canceled".into()); }
        engine.session_memory.remember_live(task, &cfg.key, reply);
        if canceled() || queue.canceled() { feedback::quiet(); return Err("Canceled".into()); }
        let message = if audio {
            reply.to_owned()
        } else {
            format!("Голос GigaEdge недоступен · {reply}")
        };
        crate::overlay::answer(crate::scene::window(), &message, None);
        engine.result = Some(format!("{} · {message}", crate::i18n::bi("Answer", "Ответ")));
        Ok(())
    }
}
#[test]
fn fast_models_stay_on_the_selected_origin() {
    let mut cfg = Settings { endpoint: String::new(), model: "custom".into(), key: "fixture".into(),
        speech: String::new(), provider: settings::Provider::Api, opencode_model: String::new(),
        light: true, lang: None, ui_lang: None };
    for (endpoint, model) in [(settings::GO, settings::GO_MODELS[0]),
        (settings::ROUTER, settings::DEFAULT_MODEL),
        (settings::OPENROUTER, "deepseek/deepseek-chat"),
        (settings::DEEPSEEK, "deepseek-chat")] {
        cfg.endpoint = endpoint.into();
        let chosen = fast_config(&cfg);
        assert_eq!(chosen.endpoint, endpoint);
        assert_eq!(chosen.key, "fixture");
        assert_eq!(chosen.model, model);
        assert_eq!(cfg.model, "custom");
    }
    cfg.endpoint = "https://example.invalid".into();
    assert_eq!(fast_config(&cfg).model, "custom");
}

#[test]
fn conversation_memory_keeps_complete_safe_pairs_only() {
    let mut memory = crate::memory::Memory::default();
    memory.remember_live("Привет", "fixture-key", "Здравствуйте");
    let value = &memory.snapshot()[0];
    assert_eq!(value["user"], "Привет");
    assert_eq!(value["result"], "Здравствуйте");
    for text in ["пароль: пример", "fixture-key", "https://example.org/?token=abc", "первая\nвторая"] {
        memory.remember_live(text, "fixture-key", "ответ");
        memory.remember_live("вопрос", "fixture-key", text);
    }
    memory.remember_live(&"а".repeat(300), "", "ответ");
    assert_eq!(memory.snapshot().len(), 1);
}

#[test]
fn never_speak_executable_or_truncated_directives() {
    let mut a = Answer::default();
    let mut items = Vec::new();
    for s in ["SA", "Y\nПервое. Вто", "рое! После"] {
        a.wire.push_str(s);
        a.drain(false, |s| items.push(s.to_owned()));
    }
    assert_eq!(items, ["Первое.", "Второе!"]);
    a.drain(true, |s| items.push(s.to_owned()));
    assert_eq!(items[2], "После");
    for s in ["ACT", "ACT\nclick.", "SAYING\nWords.", "ACTIVITY"] {
        let mut a = Answer {
            wire: s.into(),
            sent: 0,
        };
        a.drain(true, |_| panic!("spoken action"));
    }
}
