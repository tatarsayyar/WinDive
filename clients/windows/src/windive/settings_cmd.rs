//! Local, complete-utterance settings commands. Free text stays in the editor.
use crate::{
    i18n::{self, Lang, bi},
    settings::{self, TtsVoice},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Conversation {
    Fast,
    Gemini,
    OpenAi,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Shortcut {
    CtrlWin,
    CtrlAltD,
    Off,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Provider {
    Go,
    Google,
    OpenAi,
    Router,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Page {
    Home,
    Settings,
    Setup,
    Help,
    Show,
    Minimize,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Operation {
    CheckUpdate,
    Save,
    Probe,
    SpeechFolder,
    VoiceFolder,
    DownloadSpeech,
    DownloadVoice,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum Action {
    Voice(TtsVoice),
    NextVoice,
    Preview,
    VoiceStatus,
    Status,
    Spoken(bool),
    Quiet(bool),
    Offline(bool),
    Theme(Option<bool>),
    Conversation(Conversation),
    Shortcut(Shortcut),
    Languages(Option<Lang>, bool),
    Provider(Provider),
    Model(String),
    Microphone(String),
    MicrophoneDevice(String),
    MicrophoneStatus,
    Page(Page),
    Operation(Operation),
    ResetMemory,
    RememberRule(String),
}

fn language(word: &str) -> Option<Option<Lang>> {
    let alternatives = [
        ["английский", "английском"],
        ["русский", "русском"],
        ["китайский", "китайском"],
        ["хинди", "хинди"],
        ["испанский", "испанском"],
        ["португальский", "португальском"],
        ["французский", "французском"],
        ["немецкий", "немецком"],
        ["японский", "японском"],
        ["корейский", "корейском"],
    ];
    if matches!(word, "авто" | "auto") {
        return Some(None);
    }
    i18n::ALL
        .iter()
        .copied()
        .zip(alternatives)
        .find(|(lang, ru)| {
            ru.contains(&word)
                || lang.name().to_lowercase() == word
                || lang.english().to_lowercase() == word
                || lang.code().eq_ignore_ascii_case(word)
        })
        .map(|(lang, _)| Some(lang))
}

pub(crate) fn parse(raw: &str) -> Option<Action> {
    use Action::*;
    if raw.len() > 256 || raw.chars().any(char::is_control) {
        // An invalid explicit rule must be rejected locally, not handed to AI.
        let body = crate::addressed::addressed(raw).unwrap_or(raw).trim();
        let mut words = body.split_whitespace();
        return (words.next().is_some_and(|w| w.to_lowercase() == "запомни")
            && words.next().is_some_and(|w| w.to_lowercase() == "правило"))
        .then(|| RememberRule(String::new()));
    }
    let raw = crate::addressed::addressed(raw)
        .unwrap_or(raw)
        .trim()
        .trim_end_matches(['.', '!', '?', '…']);
    let lower = raw.to_lowercase().replace('ё', "е");
    let text = lower.split_whitespace().collect::<Vec<_>>().join(" ");
    let action = match text.as_str() {
        "сбросить память" | "сбрось память" | "reset memory" => ResetMemory,
        "женский голос"
        | "включи женский голос"
        | "поставь женский голос"
        | "поставь голос один"
        | "поставь голос 1"
        | "female voice"
        | "use female voice" => Voice(TtsVoice::Female),
        "мужской голос"
        | "включи мужской голос"
        | "поставь мужской голос"
        | "поставь голос два"
        | "поставь голос 2"
        | "male voice"
        | "use male voice" => Voice(TtsVoice::Male),
        "следующий голос" | "next voice" => NextVoice,
        "проверь голос" | "прослушай голос" | "preview voice" => Preview,
        "какой голос выбран" | "which voice is selected" => VoiceStatus,
        "какие сейчас настройки" | "current settings" => Status,
        "включи озвучку" | "отвечай голосом" | "enable spoken replies" => Spoken(true),
        "выключи озвучку" | "без звука" | "disable spoken replies" => Spoken(false),
        "тихий режим" | "включи тихий режим" | "убери рамки" | "quiet mode" => {
            Quiet(true)
        }
        "покажи подсказки на экране" | "show on-screen hints" => Quiet(false),
        "только офлайн" | "только offline" | "выключи ии" | "offline only" | "disable ai" => {
            Offline(true)
        }
        "разреши ии" | "включи ии" | "enable ai" => Offline(false),
        "темная тема" | "ночная тема" | "dark theme" => Theme(Some(false)),
        "светлая тема" | "light theme" => Theme(Some(true)),
        "переключи тему" | "toggle theme" => Theme(None),
        "быстрый каскад" | "fast cascade" => Conversation(self::Conversation::Fast),
        "разговор через gemini" | "разговор через джемини" | "use gemini for live" => {
            Conversation(self::Conversation::Gemini)
        }
        "разговор через openai" | "разговор через опен аи" | "use openai for live" => {
            Conversation(self::Conversation::OpenAi)
        }
        "клавиша контрол вин" | "клавиша ctrl+win" | "shortcut ctrl+win" => {
            Shortcut(self::Shortcut::CtrlWin)
        }
        "клавиша контрол альт ди" | "клавиша ctrl+alt+d" | "shortcut ctrl+alt+d" => {
            Shortcut(self::Shortcut::CtrlAltD)
        }
        "выключи горячую клавишу" | "disable hotkey" => Shortcut(self::Shortcut::Off),
        "открой opencode go" | "open opencode go" | "открой опенкод го" => {
            Provider(self::Provider::Go)
        }
        "открой google" | "open google" | "открой гугл" => Provider(self::Provider::Google),
        "открой openai" | "open openai" => Provider(self::Provider::OpenAi),
        "открой routerai" | "open routerai" => Provider(self::Provider::Router),
        "какой микрофон выбран" | "which microphone is selected" => MicrophoneStatus,
        "открой настройки" | "открой настройки виндайв" | "open settings" | "open windive settings" => {
            Page(self::Page::Settings)
        }
        "открой главную" | "open home" => Page(self::Page::Home),
        "открой установку" | "open setup" => Page(self::Page::Setup),
        "открой справку" | "open help" => Page(self::Page::Help),
        "покажи себя" | "show yourself" => Page(self::Page::Show),
        "сверни себя" | "minimize yourself" => Page(self::Page::Minimize),
        "проверь обновления" | "check for updates" => Operation(self::Operation::CheckUpdate),
        "сохрани настройки" | "save settings" => Operation(self::Operation::Save),
        "проверь модель" | "test model" => Operation(self::Operation::Probe),
        "открой папку моделей речи" | "open speech models folder" => {
            Operation(self::Operation::SpeechFolder)
        }
        "открой папку моделей голоса" | "open voice models folder" => {
            Operation(self::Operation::VoiceFolder)
        }
        "скачай модель речи" | "download speech model" => Operation(self::Operation::DownloadSpeech),
        "скачай модель голоса" | "download voice model" => Operation(self::Operation::DownloadVoice),
        _ => {
            if text == "запомни правило" || text.starts_with("запомни правило ") {
                let value = raw.split_whitespace().skip(2).collect::<Vec<_>>().join(" ");
                return Some(RememberRule(value));
            }
            for (prefix, both) in [
                ("язык ", true),
                ("language ", true),
                ("отвечай на ", false),
                ("reply in ", false),
            ] {
                if let Some(value) = text.strip_prefix(prefix) {
                    return language(value).map(|l| Languages(l, both));
                }
            }
            for (ru, en, build) in [
                ("выбери модель ", "select model ", Model as fn(String) -> Action),
                ("выбери микрофон ", "select microphone ", Microphone),
            ] {
                if text.starts_with(ru) || text.starts_with(en) {
                    // Preserve a selected model's case and punctuation. Never
                    // forward invalid arguments to the planner or echo them.
                    let value = raw.trim_start_matches(|c: char| !c.is_whitespace()).trim_start();
                    let value = value.trim_start_matches(|c: char| !c.is_whitespace()).trim();
                    return Some(build(value.to_owned()));
                }
            }
            return None;
        }
    };
    Some(action)
}

pub(crate) fn voice_label(voice: TtsVoice) -> &'static str {
    match voice {
        TtsVoice::Female => bi("Female · GigaEdge", "Женский · GigaEdge"),
        TtsVoice::Male => bi("Male · GigaEdge", "Мужской · GigaEdge"),
    }
}
fn voice_phrase(voice: TtsVoice) -> &'static str {
    match voice {
        TtsVoice::Female => "Выбран женский голос.",
        TtsVoice::Male => "Выбран мужской голос.",
    }
}

/// Actions that don't require the UI thread. Mouse and voice use the same
/// persistence and confirmation paths.
pub(crate) fn preference(action: &Action) -> Option<Result<String, String>> {
    use Action::*;
    if matches!(action, ResetMemory) {
        return Some(
            crate::memory::reset()
                .and_then(|()| confirm(bi("Memory reset.", "Память сброшена."), settings::audio().spoken)),
        );
    }
    if let RememberRule(rule) = action {
        return Some(
            crate::memory::remember_law(rule)
                .and_then(|()| confirm(bi("Rule saved.", "Правило сохранено."), settings::audio().spoken)),
        );
    }
    let mut prefs = settings::audio();
    let mut save = false;
    let mut preview = None;
    let message = match action {
        Voice(_) | NextVoice => {
            prefs.tts_voice = match action {
                Voice(voice) => *voice,
                _ => prefs.tts_voice.next(),
            };
            save = true;
            preview = Some(voice_phrase(prefs.tts_voice));
            voice_label(prefs.tts_voice).to_owned()
        }
        Preview => {
            preview = Some("Здравствуйте! Как я могу вам помочь?");
            voice_label(prefs.tts_voice).to_owned()
        }
        VoiceStatus => {
            preview = Some(voice_phrase(prefs.tts_voice));
            voice_label(prefs.tts_voice).to_owned()
        }
        Status => {
            let mode = if settings::ui_route() == 4 {
                bi("Offline", "Офлайн")
            } else {
                bi("AI enabled", "ИИ разрешён")
            };
            let hints = if prefs.hints {
                bi("On-screen hints on", "Подсказки на экране включены")
            } else {
                bi("Quiet mode", "Тихий режим")
            };
            let spoken = if prefs.spoken {
                bi("Spoken replies on", "Голосовые ответы включены")
            } else {
                bi("Spoken replies off", "Голосовые ответы выключены")
            };
            let summary = format!("{mode}. {hints}. {spoken}. {}.", voice_label(prefs.tts_voice));
            return Some(confirm(&summary, true));
        }
        Spoken(value) => {
            prefs.spoken = *value;
            save = true;
            if !value {
                crate::feedback::quiet();
            }
            if *value && !crate::giga::edge::present() {
                bi(
                    "Spoken replies on. Install GigaEdge to hear them.",
                    "Голосовые ответы включены. Для озвучки установите GigaEdge.",
                )
            } else if *value {
                bi("Spoken replies on.", "Голосовые ответы включены.")
            } else {
                bi("Spoken replies off.", "Голосовые ответы выключены.")
            }
            .into()
        }
        Quiet(quiet) => {
            prefs.hints = !quiet;
            save = true;
            if *quiet {
                bi("Quiet mode on.", "Тихий режим включён.")
            } else {
                bi("On-screen hints on.", "Подсказки на экране включены.")
            }
            .into()
        }
        Conversation(route) => {
            prefs.fast_live = *route == self::Conversation::Fast;
            if !prefs.fast_live
                && let Err(e) = settings::routes::set_live_provider(*route == self::Conversation::Gemini)
            {
                return Some(Err(e));
            }
            save = true;
            match route {
                self::Conversation::Fast => bi("Fast cascade selected.", "Выбран быстрый каскад."),
                self::Conversation::Gemini => bi("Gemini conversation selected.", "Выбран разговор через Gemini."),
                self::Conversation::OpenAi => bi("OpenAI conversation selected.", "Выбран разговор через OpenAI."),
            }
            .into()
        }
        Microphone(value) => {
            let devices = crate::voice::microphones();
            let normalized = value.to_lowercase();
            if matches!(
                normalized.as_str(),
                "по умолчанию" | "как в windows" | "default" | "system default"
            ) {
                prefs.mic.clear();
            } else {
                let choice = crate::commands::number(&normalized)
                    .and_then(|n| n.checked_sub(1))
                    .and_then(|n| devices.get(n))
                    .or_else(|| {
                        let mut matches = devices.iter().filter(|(_, label)| {
                            label.eq_ignore_ascii_case(value) || label.to_lowercase() == normalized
                        });
                        let first = matches.next();
                        if matches.next().is_none() { first } else { None }
                    });
                let Some((id, _)) = choice else {
                    return Some(Err(bi(
                        "Choose a microphone by its exact name or number.",
                        "Укажите точное имя или номер микрофона.",
                    )
                    .into()));
                };
                prefs.mic.clone_from(id);
            }
            save = true;
            bi(
                "Microphone saved for the next session.",
                "Микрофон выбран для следующего сеанса.",
            )
            .into()
        }
        MicrophoneDevice(id) => {
            // The menu can outlive a device's unplug/reconnect. Persist the
            // selected endpoint itself, never a new occupant of its row.
            if !id.is_empty() && !crate::voice::microphones().iter().any(|(current, _)| current == id) {
                return Some(Err(bi(
                    "That microphone is no longer available.",
                    "Этот микрофон больше недоступен.",
                )
                .into()));
            }
            prefs.mic.clone_from(id);
            save = true;
            bi(
                "Microphone saved for the next session.",
                "Микрофон выбран для следующего сеанса.",
            )
            .into()
        }
        MicrophoneStatus => {
            if prefs.mic.is_empty() {
                bi("System default microphone.", "Микрофон по умолчанию в Windows.").into()
            } else {
                let devices = crate::voice::microphones();
                match devices.iter().position(|(id, _)| id == &prefs.mic) {
                    Some(n) => format!("{} {}.", bi("Microphone", "Микрофон"), n + 1),
                    None => bi("The saved microphone is disconnected.", "Выбранный микрофон отключён.").into(),
                }
            }
        }
        _ => return None,
    };
    Some((|| {
        if save {
            settings::save_audio(&prefs)?;
        }
        if let Some(phrase) = preview {
            if crate::feedback::preview_voice(phrase).is_err() {
                return Ok(format!(
                    "{message} · {}",
                    bi("GigaEdge playback is unavailable.", "Озвучка GigaEdge недоступна.")
                ));
            }
            Ok(message)
        } else {
            confirm(&message, prefs.spoken)
        }
    })())
}

pub(crate) fn confirm(message: &str, speak: bool) -> Result<String, String> {
    if speak {
        let _ = crate::feedback::preview_voice(message);
    }
    Ok(message.into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn seeded_adversarial_arguments() {
        // The selected value must never absorb an ASR whitespace gap as a command word.
        for (text, expected) in [
            ("выбери  модель vendor/Model-2", Action::Model("vendor/Model-2".into())),
            ("select   model Vendor/Model-2", Action::Model("Vendor/Model-2".into())),
            ("выбери   микрофон USB Mic", Action::Microphone("USB Mic".into())),
            (
                "Компьютер, запомни правило в окне Блокнот не нажимать сохранить",
                Action::RememberRule("в окне Блокнот не нажимать сохранить".into()),
            ),
        ] {
            assert_eq!(parse(text), Some(expected), "{text:?}");
        }
        for text in [
            "запрет памяти в окне",
            "напиши сбросить память",
            "напиши поставь женский голос",
            "напиши включи тихий режим",
        ] {
            assert_eq!(parse(text), None, "{text:?}");
        }
    }

    #[test]
    fn argument_spacing_and_boundaries_stress() {
        use std::collections::HashSet;
        let mut seen = HashSet::new();
        for (verb, noun, model) in [
            ("выбери", "модель", true),
            ("select", "model", true),
            ("выбери", "микрофон", false),
            ("select", "microphone", false),
        ] {
            for value in ["Vendor/Model-2", "Device  (USB-C)", "モデル 7", "Value+7"] {
                for gap in [" ", "  ", "   ", "\u{a0}"] {
                    for wake in ["", "Компьютер, ", "WinDive, ", "вин дайв — "] {
                        let raw = format!("{wake}{verb}{gap}{noun}{gap}{value}");
                        assert!(seen.insert(raw.clone()), "duplicate: {raw:?}");
                        let expected = if model {
                            Action::Model(value.into())
                        } else {
                            Action::Microphone(value.into())
                        };
                        assert_eq!(parse(&raw), Some(expected), "{raw:?}");
                    }
                }
            }
        }
        assert_eq!(seen.len(), 256);
        for raw in [
            "select model",
            "выбери микрофон",
            "select model\nModel-2",
            "выбери\tмодель vendor",
            "select modelx Vendor",
            "please select model Vendor",
        ] {
            assert_eq!(parse(raw), None, "{raw:?}");
        }
        for raw in [
            "запомни правило\nсохранить",
            "Компьютер, запомни правило\tсохранить",
            &format!("запомни правило {}", "а".repeat(300)),
        ] {
            assert_eq!(parse(raw), Some(Action::RememberRule(String::new())), "{raw:?}");
        }
    }

    #[test]
    fn settings_are_complete_commands_and_literal_text_is_untouched() {
        for literal in [
            "напиши поставь женский голос",
            "скажи «тихий режим»",
            "мне нравится мужской голос",
            "когда я выберу тему",
        ] {
            assert_eq!(parse(literal), None);
        }
        assert_eq!(
            parse("Компьютер, поставь голос один!"),
            Some(Action::Voice(TtsVoice::Female))
        );
        assert_eq!(
            parse("отвечай на немецком"),
            Some(Action::Languages(Some(Lang::De), false))
        );
        assert_eq!(
            parse("выбери модель vendor/Model-2"),
            Some(Action::Model("vendor/Model-2".into()))
        );
        assert_eq!(parse("Компьютер, сбросить память!"), Some(Action::ResetMemory));
        assert_eq!(
            parse("запомни  правило Отвечай кратко."),
            Some(Action::RememberRule("Отвечай кратко".into()))
        );
        assert_eq!(
            parse("Компьютер, запомни правило в окне блокнот не нажимать кнопку сохранить!"),
            Some(Action::RememberRule(
                "в окне блокнот не нажимать кнопку сохранить".into()
            ))
        );
        assert_eq!(
            parse("Запомни правило в программе Chrome не нажимай отправить"),
            Some(Action::RememberRule("в программе Chrome не нажимай отправить".into()))
        );
        assert_eq!(
            parse("запомни правило не нажимать кнопку Save As."),
            Some(Action::RememberRule("не нажимать кнопку Save As".into()))
        );
        assert_eq!(parse("напиши сбросить память"), None);
        assert_eq!(
            parse("запомни правило\nпароль"),
            Some(Action::RememberRule(String::new()))
        );
        assert_eq!(
            parse(&format!("запомни правило {}", "а".repeat(300))),
            Some(Action::RememberRule(String::new()))
        );
    }
}
