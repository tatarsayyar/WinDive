//! A single authenticated desktop connection stays open between conversations.
//! Voice is captured and played in the local brain. Keep the same client event
//! loop for actual input, including its confirmation, takeover and stop paths.
use super::*;
use crate::protocol::ev;

#[cfg(test)]
mod tests;

/// A provider response must not inject a second GUI status line.
pub(super) fn one_line(s: &str) -> String {
    s.split_whitespace()
        .collect::<Vec<_>>()
        .join(" ")
        .chars()
        .take(600)
        .collect()
}

pub(super) fn run<T: Transport>(
    c: &mut Client<T>,
    mut initial: Option<&str>,
    mut elapsed: impl FnMut() -> Duration,
    mut output: impl FnMut(String),
) -> Result<(), String> {
    c.start_live()?;
    output("live: Подключаюсь…".into());
    let mut ready = false;
    let mut reconnect_at = None;
    let mut replying = false;
    let mut speaking = false;
    let mut steps = 0_u64;
    let mut last_frame = elapsed();
    let mut fast_until = Duration::ZERO;
    let mut feedback_due: Option<Duration> = None;
    let mut feedback_until = Duration::ZERO;
    loop {
        c.poll_user()?;
        if c.stopped() {
            // The Escape nack sent by poll_user also closes Live in the brain.
            return Ok(());
        }
        if reconnect_at.is_some_and(|when| elapsed() >= when) {
            reconnect_at = None;
            c.start_live()?;
        }
        let poll = Duration::from_millis(20);
        let timeout = feedback_due.map_or(poll, |due| {
            due.saturating_sub(elapsed()).clamp(Duration::from_millis(1), poll)
        });
        let (event, data) = c.pump_details(timeout)?;
        if c.stopped() {
            return Ok(());
        }
        match event {
            Some(BrainEvent::Other(kind)) if kind == "live.level" => {
                if let Some(v) = data["v"].as_u64() {
                    output(format!("live.level: {}", v.min(100)));
                }
            }
            Some(BrainEvent::Other(kind)) if kind == ev::LIVE_STATE => {
                if data["on"] != true {
                    if ready && data["error"] == "live session closed" {
                        c.interrupt_live()?;
                        ready = false;
                        feedback_due = None;
                        replying = false;
                        speaking = false;
                        reconnect_at = Some(elapsed().saturating_add(Duration::from_secs(1)));
                        output("live: Восстанавливаю связь…".into());
                        continue;
                    }
                    if let Some(error) = data["error"].as_str().filter(|s| !s.is_empty()) {
                        return Err(one_line(error));
                    }
                    if !ready {
                        return Err("Провайдер не запустил Live.".into());
                    }
                    output("live: Остановлено".into());
                    return Ok(());
                }
                output("live: Слушаю".into());
                if !ready {
                    ready = true;
                    // The provider handshake might have taken several seconds.
                    if !c.capture_once()? {
                        return Err("Экран недоступен.".into());
                    }
                    last_frame = elapsed();
                    if let Some(text) = initial.take() {
                        c.send_text(text)?;
                        output("live: Разбираю команду…".into());
                    }
                }
            }
            Some(BrainEvent::Other(kind)) if kind == ev::LIVE_TRANSCRIPT => {
                let user = data["role"] == "user";
                if data["final"] == true {
                    let text = one_line(data["text"].as_str().unwrap_or_default());
                    if !text.is_empty() {
                        output(format!("{}: {text}", if user { "Вы" } else { "WinDive" }));
                    }
                    if !user && !speaking {
                        replying = false;
                        output("live: Слушаю".into());
                    }
                } else if !user && !speaking && !replying {
                    replying = true;
                    output("live: Отвечаю".into());
                }
            }
            Some(BrainEvent::Other(kind)) if kind == ev::LIVE_ACTIVITY => {
                if data["interrupted"] == true {
                    replying = false;
                    c.interrupt_live()?;
                    if !speaking {
                        output("live: Прервано".into());
                    }
                } else if data["who"] == "user" {
                    speaking = data["active"] == true;
                    if speaking {
                        replying = false;
                        c.interrupt_live()?;
                        fast_until = elapsed().saturating_add(Duration::from_secs(3));
                        output("live: Слышу голос".into());
                    } else {
                        // End of speech only. The provider may still be
                        // transcribing or deciding whether to act at all.
                        output("live: Разбираю команду…".into());
                    }
                } else if data["who"] == "agent" && !speaking && data["active"] == false {
                    // Silent turns have no final assistant transcript.
                    replying = false;
                    output("live: Слушаю".into());
                }
            }
            Some(BrainEvent::Error(e)) if ready && e.code == "instant" => {
                output(format!("Действие: отклонено · {}", one_line(&e.message)));
            }
            Some(BrainEvent::Error(e)) => return Err(format!("{}: {}", one_line(&e.code), one_line(&e.message))),
            Some(BrainEvent::Commands(batch)) => {
                // Report verbs only. Never copy model-entered text into the log.
                for cmd in batch.cmds {
                    let verb = match cmd.line.split_whitespace().next().unwrap_or("") {
                        "click" | "double" | "right" => "Щелчок",
                        "move" => "Движение мыши",
                        "drag" => "Перетаскивание",
                        "scroll" => "Прокрутка",
                        "type" => "Ввод текста",
                        "press" | "hotkey" | "key" => "Клавиатура",
                        "open" => "Запуск приложения",
                        "wait" => "Ожидание",
                        _ => "Команда",
                    };
                    output(format!("Действие: {verb}"));
                }
            }
            // Task completion ends one delegation, never the voice session.
            _ => {}
        }
        for phrase in c.said.drain(..) {
            output(format!("say: {}", one_line(&phrase)));
        }
        c.log.clear();
        c.labels.clear();
        let now = elapsed();
        // Drain results every tick; the focus reporter keeps the last ID.
        if !c.results.is_empty() {
            for result in &c.results {
                if !result.ok {
                    output(format!(
                        "Действие: отклонено · {}",
                        one_line(result.error.as_deref().unwrap_or(""))
                    ));
                }
            }
            steps += c.results.len() as u64;
            output(format!("steps: {steps}"));
            fast_until = now.saturating_add(Duration::from_secs(2));
            c.discard_pre_input_frames();
            // Give the compositor a tick. Adjacent keys share a capture
            // without continually pushing back the first observation.
            let due = now.saturating_add(Duration::from_millis(16));
            feedback_due = Some(feedback_due.map_or(due, |pending| pending.min(due)));
            feedback_until = now.saturating_add(Duration::from_millis(260));
            c.results.clear();
        }
        let cadence = if now < fast_until { 180 } else { 500 };
        let capture_due = feedback_due.map_or_else(
            || now.saturating_sub(last_frame) >= Duration::from_millis(cadence),
            |due| now >= due,
        );
        if ready && capture_due {
            if !c.capture_once()? {
                return Err("Экран недоступен.".into());
            }
            last_frame = elapsed();
            // A slow repaint can miss the first grab. Bound the burst and
            // leave idle screen sampling and the provider's FPS unchanged.
            let retry = last_frame.saturating_add(Duration::from_millis(55));
            feedback_due = (retry <= feedback_until).then_some(retry);
        }
    }
}
