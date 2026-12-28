//! A Google conversation that never turns LLM text into an executable plan.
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
        let audio = fast && crate::settings::audio().google_speech;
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
        if !self.fast
            || engine.local_only
            || settings::ui_route() == 4
            || engine.clear_requested(task)
            || drive::own_command(task)
            || drive::local_delivery(task)
            || drive::guidance_only(task)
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
        };
        if canceled() {
            return Err("Команда отменена".into());
        }
        let start = Instant::now();
        let (tx, rx) = mpsc::sync_channel(1);
        let classifier = Arc::new(AtomicBool::new(false));
        if let Some(slot) = brain::router(cfg) {
            let cancel = classifier.clone();
            let question = task.to_owned();
            let _ = std::thread::Builder::new().name("voice-intent".into()).spawn(move || {
                if let Some(is_action) = brain::stream::classify(&slot, &question, &cancel) {
                    let _ = tx.send(is_action);
                }
            });
        }
        let facts = engine.recent_facts();
        let prompt = serde_json::json!({"voice":task,"history":&facts[facts.len().saturating_sub(4)..]}).to_string();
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
        let result = brain::stream::respond(cfg, &prompt, &stop, |piece| {
            if canceled() || queue.canceled() {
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
            return Err("Прервано".into());
        }
        if desktop || (result.is_ok() && answer.wire.trim() == "ACT") || (answer.wire.is_empty() && result.is_err()) {
            // No text from the remote answer crosses this boundary.
            return self.desktop(engine, cfg, task, emit);
        }
        result?;
        answer.drain(true, &mut speak);
        let reply = answer
            .content()
            .map(str::trim)
            .filter(|s| !s.is_empty())
            .ok_or("Не удалось распознать вид ответа.")?;
        engine.remember_reply(task, cfg, reply);
        let message = if audio {
            reply.to_owned()
        } else {
            format!("Голос Google недоступен · {reply}")
        };
        crate::overlay::answer(crate::scene::window(), &message, None);
        engine.result = Some(format!("{} · {message}", crate::i18n::bi("Answer", "Ответ")));
        Ok(())
    }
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
