//! One bounded check against the private WinDive Lab window. No capture device.
use super::{Settings, drive::Drive};
use crate::{addressed, commands, dictation, duplex, feedback, voice};
use std::{
    ffi::OsString,
    sync::atomic::{AtomicBool, Ordering},
    time::{Duration, Instant},
};

fn require(ok: bool, reason: &str) -> Result<(), String> {
    if ok { Ok(()) } else { Err(reason.into()) }
}

pub(super) fn run(
    engine: &mut Drive,
    cfg: &Settings,
    window: isize,
    valid: impl Fn() -> bool,
    clips: &[OsString],
) -> Result<(), String> {
    let begin = Instant::now();
    let done = AtomicBool::new(false);
    dictation::reset();
    std::thread::scope(|scope| {
        scope.spawn(|| voice::track_for_check(&done));
        struct Finish<'a>(&'a AtomicBool);
        impl Drop for Finish<'_> {
            fn drop(&mut self) {
                self.0.store(true, Ordering::Release);
                crate::overlay::hide();
            }
        }
        let _finish = Finish(&done);
        // A visible browser title can precede its accessibility tree. Wait for
        // the two initial choices without dispatching or retrying an action.
        let mut scans = 0;
        loop {
            require(valid(), "Сменилось окно проверки")?;
            scans += 1;
            if let Ok(frame) = engine.nav.observer().read(350)
                && frame.window == window
                && frame.valid()
                && commands::matches(&frame.nodes, "город", false).len() == 2
            {
                println!("form_ready_ms={} scans={scans}", begin.elapsed().as_millis());
                break;
            }
            require(
                begin.elapsed() < Duration::from_secs(4),
                "Windows не показала элементы тестовой формы",
            )?;
            // Only while the accessibility provider is starting. Leave the
            // renderer CPU time instead of rescanning the same incomplete tree.
            std::thread::sleep(Duration::from_millis(40));
        }
        let mut peak = 0u128;
        let mut timing = |start: Instant, label: &str| -> Result<(), String> {
            let ms = start.elapsed().as_millis();
            println!("step={label} ms={ms}");
            peak = peak.max(ms);
            require(ms <= 1000, &format!("{label}: {ms} ms"))
        };
        let task = |e: &mut Drive, cmd: &str| -> Result<String, String> {
            require(valid(), "Сменилось окно проверки")?;
            e.execute_task(cfg, cmd, &mut |_| {})
                .map_err(|err| format!("{cmd}: {err}"))?;
            require(valid(), "Форма потеряла фокус")?;
            Ok(e.result.clone().unwrap_or_default())
        };
        let proof = |text: &str| -> Result<(), String> {
            let start = Instant::now();
            while start.elapsed() < Duration::from_millis(240) && valid() {
                let mut buf = [0u16; 256];
                let n = unsafe {
                    windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(
                        crate::platform::win::probe::hwnd(window),
                        &mut buf,
                    )
                };
                if String::from_utf16_lossy(&buf[..n.max(0) as usize]).contains(text) {
                    return Ok(());
                }
                std::thread::sleep(Duration::from_millis(5));
            }
            Err(format!("Нет подтверждения: {text}"))
        };
        proof("выборов 0")?;
        for (cmd, expected) in [
            ("нажми кнопку город", "номеров"),
            ("нет вторую", "2 из 2"),
            ("нажми", ""),
            ("включи флажок почта", ""),
            ("включи флажок почта", "уже"),
            ("перетащи товар на склад", ""),
            ("нажми кнопку переставить", ""),
            ("дождись кнопки готово", "1 из 1"),
            ("покажи сетку", "Сетка"),
            ("приблизь пять", "Сетка"),
            ("убери подсказки", "скрыты"),
            ("экран 1", "экран 1"),
            ("выбери экран авто", "Автовыбор"),
            ("перейди в поле поиск", "Фокус"),
        ] {
            let at = Instant::now();
            let status = task(engine, cmd)?;
            require(
                status.to_lowercase().contains(&expected.to_lowercase()),
                &format!("{cmd}: {status}"),
            )?;
            match cmd {
                "нажми" => {
                    proof("Выбор Б")?;
                    proof("выборов 1")?;
                }
                "включи флажок почта" => {
                    proof("почта включена")?;
                    proof("переключений 1")?;
                }
                "перетащи товар на склад" => proof("товаров 1")?,
                "покажи сетку" | "приблизь пять" => {
                    let start = Instant::now();
                    while super::visible_layers().is_none() {
                        require(valid() && start.elapsed() < Duration::from_millis(400), "Нет активного оверлея")?;
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                "убери подсказки" => {
                    let start = Instant::now();
                    while super::target_visible() {
                        require(valid() && start.elapsed() < Duration::from_millis(400), "Подсветка осталась")?;
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                "дождись кнопки готово" => {
                    // Single targets are drawn by the asynchronous ARGB overlay.
                    let start = Instant::now();
                    while super::visible_layers().is_none() {
                        require(
                            valid() && start.elapsed() < Duration::from_millis(400),
                            "Нет подсветки цели",
                        )?;
                        std::thread::sleep(Duration::from_millis(5));
                    }
                }
                _ => {}
            }
            timing(at, cmd)?;
        }
        let mut session = duplex::Session::default();
        engine.origin = Some(voice::Origin::current_for_check());
        let started = Instant::now();
        for phrase in ["стоп", "открой окно", "Компьютер, открой почту"] {
            require(
                duplex::dictated(phrase) == Some(duplex::Speech::Literal(phrase.into())),
                "Команда вместо текста",
            )?;
        }
        require(
            duplex::dictated("Компьютер, остановись") == Some(duplex::Speech::Command("стоп".into())),
            "Нет остановки",
        )?;
        for (text, count) in [
            ("Ранним утром началась встреча.", "фраз 1"),
            ("Решили перенести доставку.", "фраз 2"),
        ] {
            require(valid(), "Сменилось поле")?;
            let at = Instant::now();
            let Some(duplex::Speech::Literal(line)) = duplex::dictated(text) else {
                return Err("Ожидался текст".into());
            };
            session.dictate(engine, &line, at, started)?;
            proof(count)?;
            require(engine.verified_note, "Нет подтверждения поля")?;
            engine.nav.remember_edit(true);
            timing(at, "dictation")?;
            let check = Instant::now();
            require(
                task(engine, "проверь результат")?.contains("подтверждён"),
                "Нет подтверждения ввода",
            )?;
            timing(check, "verify")?;
        }
        session.cancel();
        engine.origin = None;
        let commands = ["включи голосовые ответы", "экран 1", "выбери экран авто"];
        let mut heard = 0;
        let mut speak = |index: usize, end: Instant| -> Result<(), String> {
            require(index == heard && index < commands.len(), "Порядок команд")?;
            task(engine, commands[index])?;
            let delay = feedback::started_since(end).ok_or("Нет ответа")??;
            println!("audio_ms={}", delay.as_millis());
            timing(end, commands[index])?;
            heard += 1;
            Ok(())
        };
        if clips.is_empty() {
            for index in 0..commands.len() {
                speak(index, Instant::now())?
            }
        } else {
            let pack = std::path::Path::new(&cfg.speech);
            voice::replay_mode(pack, clips, &done, true, |i, text, end, _| {
                let cmd = addressed::command(text, true).ok_or("Нет обращения")?;
                require(
                    i < commands.len() && commands::parse(&cmd) == commands::parse(commands[i]),
                    "Неверная команда",
                )?;
                require(
                    !feedback::reject_echo(end, addressed::addressed(text).is_some(), text),
                    "Команда отброшена как эхо",
                )?;
                speak(i, end)
            })?;
        }
        require(heard == 3, "Пропущен ответ")?;
        task(engine, "выключи голосовые ответы")?;
        println!(
            "PASS 9/9 peak_ms={peak} scenario_ms={} wav={}",
            begin.elapsed().as_millis(),
            clips.len()
        );
        Ok(())
    })
}
