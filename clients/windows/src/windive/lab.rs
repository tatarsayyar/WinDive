//! Offline checks plus explicit, isolated desktop and live microphone acceptance runs.
pub(crate) mod acoustic;
mod full;
mod session;
use super::{Apartment, Settings, drive, load, settings, sha256, update, voice};
use serde_json::{Value,json};
use std::{ffi::OsString,path::Path,time::Instant};
use crate::brain;
use crate::runtime::{fixture,replay,self_test};
pub(crate) use crate::runtime::probe;

// A/B diagnostics pin one planner for this process only. No profile writes,
// credentials in arguments, or automatic failover masking an unsuccessful run.
mod soak;
mod interrupt;
pub(crate) static LIVE_WAV: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
pub(crate) static ROUTED: std::sync::OnceLock<()> = std::sync::OnceLock::new();
pub(crate) static MEASURE: std::sync::OnceLock<String> = std::sync::OnceLock::new();

// Only the explicitly requested hybrid measurement may use stored backup profiles.
pub(super) static HYBRID: std::sync::OnceLock<(Settings, Settings)> = std::sync::OnceLock::new();

pub(crate) fn baseline() -> bool {
    MEASURE.get().is_some() && std::env::var_os("WINDIVE_MEASURE_ORIGINAL").is_some_and(|v| v == "1")
}

pub(crate) fn bound_pid() -> Option<u32> {
    std::env::var_os("WINDIVE_BOUND_PID").map(|s|s.to_string_lossy().parse().unwrap_or(0))
}
fn run_task(cfg: Settings, task: &OsString) -> Result<(), String> {
    let task = task.to_str().filter(|t| !t.trim().is_empty()).ok_or("Нужна команда")?;
    let mut engine = drive::Drive::new(Default::default())?;
    if let Some(pid)=bound_pid() {
        use crate::platform::win::{probe,input};
        use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
        let allowed=std::env::var("WINDIVE_START_WINDOW").unwrap_or_default();
        let handles:Vec<_>=probe::raw_windows().into_iter()
            .filter(|w| pid!=0 && w.pid==pid && w.visible && !w.tool && !w.cloaked
                && w.bounds[2]>w.bounds[0] && w.bounds[3]>w.bounds[1]
                && (allowed.is_empty() || drive::agent::title_matches(probe::hwnd(w.hwnd),&allowed)))
            .map(|w|probe::hwnd(w.hwnd)).collect();
        println!("bound_windows={}",handles.len());
        let front=unsafe{GetForegroundWindow()};
        let target=if handles.contains(&front) {front} else if let [h]=handles.as_slice(){*h}
            else {return Err("Нет однозначного окна проверки".into())};
        if probe::pid_of(target)!=pid {return Err("Окно проверки сменилось".into())}
        if front!=target {
            let start=Instant::now();
            let physical=crate::platform::win::monitor::user_input_count();
            input::activate_window(target);
            while unsafe{GetForegroundWindow()}!=target && start.elapsed().as_millis()<450 {
                if physical!=crate::platform::win::monitor::user_input_count() {return Err("Старт отменён".into());}
                std::thread::sleep(std::time::Duration::from_millis(12));
            }
        }
        if unsafe{GetForegroundWindow()}!=target {return Err("Окно проверки неактивно".into())}
        if task=="::activate" {return Ok(())}
        if task=="::interrupt-check" {return interrupt::check(&mut engine);}
        if task=="::snapshot" {
            use crate::platform::win::capture::WinCapture;
            use std::io::Write;
            let mut cap=WinCapture::new()?;
            let (scene,frame)=super::panorama::Scene::capture_mode(&mut cap,0,true)?;
            if !scene.current() || scene.window!=target.0 as isize || probe::pid_of(target)!=pid {
                return Err("Окно проверки сменилось".into());
            }
            std::fs::File::create_new("snapshot.jpg").and_then(|mut f|f.write_all(&frame.jpeg))
                .map_err(|_|"Не удалось создать snapshot.jpg")?;
            println!("snapshot={}x{}",frame.width,frame.height);
            return Ok(());
        }
    } else if matches!(task,"::activate"|"::snapshot") {return Err("Требуется тестовый PID".into());}
    // Use the same startup preheat as the tray while waiting for an explicitly
    // bound hybrid task. No screen, task or credentials go into the probe.
    if HYBRID.get().is_some() && !baseline() && bound_pid().is_some() {
        crate::brain::warm_start(&cfg);
    }
    // An attended run may wait for its designated starting window. Never capture another one while waiting.
    if let Ok(allowed) = std::env::var("WINDIVE_START_WINDOW")
        && !allowed.is_empty()
    {
        use crate::platform::win::monitor::{user_input_count, watch_motion};
        use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
        let _motion = watch_motion();
        let input = user_input_count();
        let mut activated = false;
        let waiting = Instant::now();
        let limit = if let Ok(url) = std::env::var("WINDIVE_START_URL") {
            drive::agent::start_url(&url)?;
            15
        } else {
            100
        };
        let until = waiting + std::time::Duration::from_secs(limit);
        let mut stable = None;
        loop {
            if input == u64::MAX || limit == 15 && input != user_input_count() {
                return Err("Старт отменён пользователем.".into());
            }
            let window = unsafe { GetForegroundWindow() };
            if drive::agent::title_matches(window, &allowed) {
                let (w, when) = *stable.get_or_insert((window, Instant::now()));
                if w != window {
                    stable = None;
                } else if when.elapsed().as_millis() >= 350 {
                    println!("start_window_ms={}", waiting.elapsed().as_millis());
                    break;
                }
            } else {
                stable = None;
            }
            if limit == 15 && !activated && stable.is_none() && waiting.elapsed().as_millis() >= 850 {
                activated = drive::agent::activate_named(&allowed, false, || input == user_input_count());
            }
            if Instant::now() > until {
                return Err("Выбранное начальное окно неактивно. Экран не отправлялся.".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
    }
    // Replay speech pulses before a bound, attended task. Never delay ordinary usage.
    if bound_pid().is_some() && !task.starts_with("::") && cfg.provider == settings::Provider::Api
        && let Some(ms)=std::env::var("WINDIVE_SPEECH_LEAD_MS").ok()
            .and_then(|v| v.parse::<u64>().ok()).filter(|ms| (100..=3000).contains(ms)) {
        use crate::platform::win::monitor::user_input_count;
        let input=user_input_count();
        let window=crate::scene::window();
        let tick=Instant::now();
        engine.preview=drive::agent::prefetch::Cache::start(cfg.endpoint.clone());
        while tick.elapsed().as_millis() < u128::from(ms) {
            if input!=user_input_count() || window!=crate::scene::window() {return Err("Старт отменён".into());}
            if let Some(c)=&engine.preview { c.request(&engine); }
            let left=ms.saturating_sub(tick.elapsed().as_millis() as u64);
            std::thread::sleep(std::time::Duration::from_millis(left.min(550)));
        }
        if input!=user_input_count() || window!=crate::scene::window() {return Err("Старт отменён".into());}
        println!("warmup lead_ms={}",tick.elapsed().as_millis());
    }
    let start = Instant::now();
    engine.trace = true;
    let result = if let Some(clip)=task.strip_prefix("::spoken-draft ").or_else(||task.strip_prefix("::spoken-fast ")) {
        let hwnd=crate::scene::window();
        let bound=|| bound_pid()==Some(crate::platform::win::probe::pid_of(crate::platform::win::probe::hwnd(hwnd))) && crate::scene::window()==hwnd;
        if !bound() || !Path::new(clip).is_file() || MEASURE.get().is_none(){return Err("No foreground fixture".into());}
        let fast=task.starts_with("::spoken-fast ");
        engine.local_only = !fast;
        let mut conversation=crate::live_fast::Session::new(fast);
        let mut draft=crate::duplex::Session::default();
        let cancel=engine.stop.clone();
        let mut hits=0;
        let path=speech_pack(&cfg)?;
        let replay=voice::replay_dictation(&path,&[OsString::from(clip)],&cancel,|_,sentence,end,origin|{
            if !bound() || !origin.as_ref().is_some_and(voice::Origin::valid) || hits!=0 {return Err("Focus or utterance changed".into());}
            hits+=1;
            if let Some(mode)=crate::addressed::control(sentence){
                println!("control={mode:?}");
                return Ok(());
            }
            engine.origin=origin;
            if fast {
                println!("giga_ms={}",end.elapsed().as_millis());
            conversation.run(&mut engine,&cfg,sentence,&mut |_|{})?;
                println!("fast_response_ms={}",end.elapsed().as_millis());
                if engine.result.is_some() && let Ok((a,b))=crate::feedback::playback_after(end,std::time::Duration::from_secs(10)){
                    println!("tts_start_ms={} fast_duration_ms={}",a.as_millis(),b.as_millis());
                }
            } else {
                draft.dictate(&mut engine,sentence,end,start)?;
                println!("dictation_verified={} fast_input_ms={}",engine.verified_note,end.elapsed().as_millis());
                if !engine.sent_text || draft.clipboard.active(){return Err("Direct input not confirmed".into());}
            }
            Ok(())
        });
        draft.cancel();
        println!("held={}",engine.release_for_lab()?);
        replay.and_then(|_|if hits==1{Ok(())}else{Err("No input".into())})
    } else if task=="::app-name" {
        use crate::platform::win::probe;
        let h=crate::scene::window();
        let pid=probe::pid_of(probe::hwnd(h));
        if bound_pid()!=Some(pid) {return Err("Окно проверки сменилось".into());}
        let path=probe::image_path(pid).ok_or("Нет имени приложения")?;
        let name=path.rsplit('\\').next().ok_or("Нет имени приложения")?;
        let reply=crate::brain::identify(&cfg,name)?;
        if crate::scene::window()!=h || probe::pid_of(probe::hwnd(h))!=pid {return Err("Окно проверки сменилось".into());}
        println!("Ответ · {reply}");
        Ok(())
    } else if let Some(path) = task.strip_prefix("::live-wav ") {
        LIVE_WAV.set(path.into()).map_err(|_| "Повтор аудиопроверки")?;
        engine.conversation(&cfg, None, &mut |line| {
            if !line.starts_with("Ответ") {
                println!("{line}")
            }
        })
    } else if task == "::conversation" {
        engine.conversation(&cfg, None, &mut |s| println!("{s}"))
    } else if let Some(request) = task.strip_prefix("::live ") {
        engine.conversation(&cfg, Some(request), &mut |s| println!("{s}"))
    } else if MEASURE.get().is_some() && task.starts_with("::turns ") {
        let run=|engine:&mut crate::drive::Drive| -> Result<(),String> {
        let turns:Vec<String> = serde_json::from_str(&task[8..]).map_err(|_|"Invalid turns")?;
        if turns.is_empty() || turns.len()>200 {return Err("Invalid turn count".into())}
        let soak = turns.len() >= 20;
        // Opt-in bounded stdin control for a local operator. No IPC listener.
        if std::env::var("WINDIVE_STEER_INPUT").as_deref()==Ok("1") && bound_pid().is_none() && std::env::var_os("WINDIVE_STEP_ACK").is_none() {
            std::thread::spawn(||{
                use std::io::{BufRead,Read};
                let mut msg=String::new();
                if std::io::stdin().lock().take(2049).read_line(&mut msg).is_ok() && msg.len()<=2048{
                    let accepted=drive::steer::submit(&msg);
                    println!("steer accepted={accepted}");
                }
            });
        }
        if soak {soak::sample(0);}
        // An independent verifier can inspect a document between turns and
        // acknowledge the next one. A closed pipe aborts, never auto-continues.
        let paced=ROUTED.get().is_some() && std::env::var("WINDIVE_STEP_ACK").as_deref()==Ok("1");
        for (i,turn) in turns.iter().enumerate(){
            if paced{
                use std::io::{Read,Write};
                println!("ready={i}");
                let mut ack=[0;1];
                std::io::stdout().flush().map_err(|_|"Verifier disconnected")?;
                std::io::stdin().read_exact(&mut ack).map_err(|_|"Verifier disconnected")?;
                if ack!=[b'+'] || crate::drive::agent::live::fixture_window(crate::platform::win::probe::hwnd(crate::scene::window()))!=Some(true){
                    return Err("Отменено. Нет подтверждения тестового окна.".into())
                }
            }
            let outcome=engine.execute_task(&cfg,turn,&mut |s|println!("{s}"));
            if let Err(e)=outcome {println!("total_ms={}",start.elapsed().as_millis());return Err(e)}
            println!("turn={} ms={}",i+1,start.elapsed().as_millis());
            if soak {soak::sample(i+1);}
            if engine.redirected {println!("steer tail_dropped={}",turns.len()-i-1);break}
        }
        Ok(())
        };
        let completed=run(&mut engine);
        let held=engine.release_for_lab()?;
        println!("held={held}");
        if held!=0 {return Err("input_held".into());}
        completed
    } else {
        engine.execute_task(&cfg, task, &mut |s| println!("{s}"))
    };
    println!("total_ms={}", start.elapsed().as_millis());
    // The CLI owns the overlay thread. Keep a requested visual hint alive
    // until dismissed, without delaying the GUI or ordinary text commands.
    if result.is_ok() && let Some(mark) = engine.annotation {
        let start = Instant::now();
        let mut shown = false;
        while start.elapsed().as_millis() < 5100 {
            if visible_layers().is_some() {
                if !shown {
                    println!("visible_annotation={mark:?} excluded=true");
                    shown = true;
                }
            } else if shown || start.elapsed().as_millis() > 800 {
                break;
            }
            std::thread::sleep(std::time::Duration::from_millis(25));
        }
        if !shown {
            return Err(super::i18n::bi("Could not display the hint.", "Не удалось показать подсказку.").into());
        }
    }
    result
}

fn visible_layers() -> Option<[windows::Win32::Foundation::HWND; 2]> {
    use windows::{
        Win32::UI::WindowsAndMessaging::{FindWindowW, IsWindowVisible},
        core::w,
    };
    // SAFETY: query only our own overlay windows; never accept another instance.
    unsafe {
        let layers = [
            FindWindowW(w!("WinDive.ActionOverlay"), None).ok()?,
            FindWindowW(w!("WinDive.TargetOverlay"), None).ok()?,
        ];
        layers
            .into_iter()
            .all(|h| {
                crate::platform::win::probe::pid_of(h) == std::process::id()
                    && IsWindowVisible(h).as_bool()
                    && crate::overlay::excluded(h)
            })
            .then_some(layers)
    }
}

fn overlay_check() -> Result<(), String> {
    use crate::{overlay, panorama::Scene};
    use windows::Win32::{
        Foundation::{POINT, RECT},
        Graphics::Dwm::DwmFlush,
        UI::WindowsAndMessaging::*,
    };
    let title = std::env::var("WINDIVE_BOUND_WINDOW").map_err(|_| "Нет окна проверки")?;
    let mut cap = crate::platform::win::capture::WinCapture::new()?;
    // SAFETY: use only an explicitly bound foreground window. No pixels leave the process.
    unsafe {
        let front = GetForegroundWindow();
        if title.is_empty() || !drive::agent::title_matches(front, &title) {
            return Err("Окно проверки сменилось".into());
        }
        let (scene, before) = Scene::capture(&mut cap, 0)?;
        if scene.window != front.0 as isize {
            return Err("Окно проверки сменилось".into());
        }
        let mut r = RECT::default();
        GetWindowRect(front, &mut r).map_err(|_| "Нет границ окна")?;
        let x = (r.left + r.right) / 2;
        let y = (r.top + r.bottom) / 2;
        let point = POINT { x, y: r.top + 25 };
        let under = WindowFromPoint(point);
        overlay::answer(
            front.0 as isize,
            "Проверка…",
            Some(overlay::Mark::Rect([x - 100, y - 60, x + 100, y + 60])),
        );
        let start = Instant::now();
        let layers = loop {
            if start.elapsed().as_millis() >= 380
                && let Some(layers) = visible_layers()
            {
                break layers;
            }
            if start.elapsed().as_secs() >= 2 {
                return Err("Оверлей отключён".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(8));
        };
        let _ = DwmFlush();
        let _ = DwmFlush();
        let (_, during) = Scene::capture(&mut cap, 0)?;
        let wda = layers.into_iter().all(overlay::excluded);
        let flags = WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW;
        let styles = layers
            .into_iter()
            .all(|h| GetWindowLongW(h, GWL_EXSTYLE) as u32 & flags.0 == flags.0);
        let focus = GetForegroundWindow() == front;
        let through = WindowFromPoint(point) == under && !layers.contains(&under);
        let visible = layers.into_iter().all(|h| IsWindowVisible(h).as_bool());
        let equal = before.jpeg == during.jpeg;
        let diff = before.jpeg.len().abs_diff(during.jpeg.len())
            + before.jpeg.iter().zip(during.jpeg.iter()).filter(|(a, b)| a != b).count();
        overlay::show(front.0 as isize, "", None);
        std::thread::sleep(std::time::Duration::from_millis(460));
        let idle = overlay::presented();
        std::thread::sleep(std::time::Duration::from_millis(550));
        let idle_draws = overlay::presented() - idle;
        let idle_visible = layers.iter().any(|&h| IsWindowVisible(h).as_bool());
        overlay::hide();
        println!("wda={wda} styles={styles} focus={focus} clickthrough={through} visible={visible} jpeg_equal={equal} diff={diff} idle_draws={idle_draws} idle_visible={idle_visible}");
        if !(wda && styles && focus && through && visible && equal && idle_visible && idle_draws == 0) {
            return Err("Проверка слоя не подтверждена".into());
        }
    }
    Ok(())
}

pub(super) fn speech_pack(cfg: &Settings) -> Result<std::path::PathBuf, String> {
    let path = Path::new(&cfg.speech);
    if !super::speech_setup::selected(path) {
        return Err("Выберите автономный пакет GigaAM v4 в настройках речи.".into());
    }
    Ok(path.to_path_buf())
}

pub fn cli(args: &[OsString]) -> Result<(), String> {
    let _com = Apartment::new()?;
    if args.len()==1 && args[0]=="--listen-system" {return crate::media::listen(&crate::AtomicBool::new(false)).map(|s|println!("{s}"));}
    if args[0].to_str().is_some_and(|s|s.starts_with("--media-")){return crate::media::cli(args);}
    match (args[0].to_str(), &args[1..]) {
        (Some("--edge-audit"), []) => edge_audit(false)?,
        (Some("--edge-comparison"), [voice]) => {
            let speaker=match voice.to_str() {
                Some("voice_1")=>0,
                Some("voice_2")=>1,
                _=>return Err("Use voice_1 or voice_2".into()),
            };
            edge_samples_for(speaker,&[
                "Вечером над рекой поднялся тёплый ветер. Ты слышишь, как шумят деревья?",
                "В 2026 году мы обработали 408 заявок.",
                "Открой Chrome, найди WinDive на GitHub.",
                if speaker == 0 { "Выбран женский голос." } else { "Выбран мужской голос." },
            ])?;
        }
        (Some("--edge-settings-corpus"), []) => edge_samples_for(0, &[
            "Компьютер, включи мужской голос.",
            "Компьютер, включи женский голос.",
            "Компьютер, тихий режим.",
            "Компьютер, покажи подсказки на экране.",
            "Компьютер, быстрый каскад.",
            "Компьютер, какой голос выбран?",
            "Компьютер, включи озвучку.",
            "Компьютер, выключи озвучку.",
            "Компьютер, тёмная тема.",
            "Компьютер, светлая тема.",
            "Компьютер, только офлайн.",
            "Компьютер, разреши ИИ.",
            "Компьютер, язык английский.",
            "Компьютер, язык русский.",
            "Компьютер, открой настройки.",
            "Компьютер, сверни себя.",
            "Компьютер, покажи себя.",
        ])?,
        (Some("--edge-asr-corpus"), []) => edge_samples_for(1,&[
            "Открой новое окно.",
            "Покажи окно браузера и найди заголовок статьи.",
            "Стоп. Диктовка.",
            "Сегодня вечером мы встретимся у станции метро.",
            "В две тысячи двадцать шестом году обработали четыреста восемь заявок.",
            "Мне удобно, когда программа читает текст вслух.",
            "Сверни Chrome и переключись на окно GitHub.",
            "Как узнать, где находится поиск по странице?",
            "Проверь второй абзац и запиши результат в документ.",
            "Температура понизилась, но на улице всё ещё тепло.",
            "После паузы продолжи dictation с того же места.",
            "Тридцать первого декабря мы подведём итоги.",
        ])?,
        (Some("--edge-v320"), []) => edge_samples(&[
            "Расскажи, что такое радуга?",
            "Медленно прокрути вниз.",
            "Спорт.",
        ])?,
        (Some("--edge-command-audit"), []) => edge_audit(true)?,
        (Some("--edge-replay" | "--edge-speakers"), [pack, paths @ ..]) if !paths.is_empty() => {
            edge_replay(Path::new(pack), paths, args[0] == "--edge-speakers")?;
        }
        (Some("--check-voice"), [owner]) => check_voice(owner)?,
        (Some("--version"), []) => println!("WinDive {}", super::VERSION),
        (Some("--check-session"), []) => session::run()?,
        (Some("--check-setup"), []) => {
            let cfg = load();
            println!("configured={} api={} codex={} opencode={} audio_input={}",
                drive::ai_configured(&cfg), cfg.provider == settings::Provider::Api,
                cfg.provider == settings::Provider::Codex, cfg.provider == settings::Provider::OpenCode,
                voice::check_input(&false.into()).is_ok());
        }
        (Some("--tray-status"), []) => println!("{}", super::ui::tray_status()),
        (Some("--coach-dictation"), []) => super::ui::coach::run()?,
        (Some("--overlay-check"), []) => overlay_check()?,
        (Some("--self-test"), []) => self_test()?,
        (Some("--full-test"), clips) if clips.is_empty() || clips.len() == 3 => {
            let now = Instant::now();
            exercise(&OsString::from("audit"), clips, false, false)?;
            println!("total_ms={}", now.elapsed().as_millis());
        }
        #[cfg(feature = "desktop-lab")]
        (Some("--exercise-excel"), [path, clips @ ..]) => super::excel::exercise(Path::new(path), clips)?,
        #[cfg(feature = "desktop-lab")]
        (Some("--exercise-ribbon"), [path, clips @ ..]) => super::excel::ribbon(Path::new(path), clips)?,
        (Some("--exercise-local" | "--exercise-wav"), [pid, commands @ ..]) if !commands.is_empty() => {
            exercise(pid, commands, args[0] == "--exercise-wav", false)?;
        }
        (Some("--exercise-stream"), [pid, clips @ ..])
            if !clips.is_empty() && pid.to_str().is_some_and(|s| s == "form" || s.starts_with("form-")) =>
        {
            exercise(pid, clips, true, true)?;
        }
        #[cfg(feature = "desktop-lab")]
        (Some("--exercise-coach"), clips) => {
            exercise(&OsString::from("coach"), clips, !clips.is_empty(), true)?;
        }
        #[cfg(feature = "desktop-lab")]
        (Some("--exercise-split"), clips) if !clips.is_empty() => {
            SPLIT.store(true, std::sync::atomic::Ordering::Relaxed);
            exercise(&OsString::from("halves"), clips, true, true)?;
        }
        (Some("--exercise-mic"), [pid]) if pid == "form" => {
            exercise(pid, &[], false, true)?;
        }
        (Some("--install-voice"), []) => {
            super::speech_setup::voice(&false.into(), &mut |s| println!("{s}"))?;
            println!("GigaEdge TTS OK");
        }
        (Some("--install-gigaam"), []) => {
            super::speech_setup::prepare(Path::new(&load().speech), &false.into(), &mut |s| println!("{s}"))?;
            println!("GigaAM v4 OK");
        }
        (Some("--verify-models"),[path])=>{
            super::giga::registry::Registry::parse(&std::fs::read(path).map_err(|_|"models.json")?)?;
            println!("models.json Ed25519 + RSA OK");
        }
        (Some("--check-gigaam"), []) => {
            let pack = speech_pack(&load())?;
            super::giga::verify_pack(&pack, &false.into())?;
            println!("GigaAM v4 · SHA-256 OK");
        }
        (Some("--check-desktop"), []) => super::livecheck::desktop(load(), &mut |s| println!("{s}"))?,
        (Some("--live-check"), []) => super::livecheck::run()?,
        (Some("--check-address"), [pack, clip, expected]) => {
            let selected;
            let folder=if pack=="auto" {selected=speech_pack(&load())?; &selected} else {Path::new(pack)};
            super::voice::check_address(folder, clip, expected.to_str().ok_or("Ожидаемый текст")?)?;
        }
        (Some("--check-dictation"), [pack, clip, expected]) => {
            let selected;
            let folder=if pack=="auto" {selected=speech_pack(&load())?; &selected} else {Path::new(pack)};
            super::livecheck::dictate(folder, clip, expected.to_str().ok_or("Ожидаемый текст")?)?;
        }
        (Some("--probe"), []) => probe(&load(), &false.into(), &mut |s| println!("{s}"))?,
        (Some("--routes-stdin"), []) => {
            use std::io::{IsTerminal, Read};
            let input = std::io::stdin();
            if input.is_terminal() {
                return Err("Нужен перенаправленный ввод.".into());
            }
            let profile: Value = serde_json::from_reader(input.take(65536)).map_err(|_| "Неверный профиль")?;
            settings::routes::import(&profile)?;
            println!("DPAPI OK");
        }
        (Some("--check-stream"), [])=>voice::check_stream()?,
        (Some("--measure-routed"), [task]) if bound_pid().is_some_and(|id|id!=0) => {
            let mut cfg=settings::for_endpoint(settings::GO);
            if !crate::brain::is_go(&cfg.endpoint) || cfg.key.is_empty(){return Err("Missing Go profile".into());}
            cfg.model=settings::registry::id("planner.standard", settings::GO_AUTO);
            settings::validate(&cfg)?;
            ROUTED.set(()).map_err(|_|"Already measuring")?;
            MEASURE.set("none".into()).map_err(|_|"Already measuring")?;
            let outcome=run_task(cfg,task);
            crate::brain::meter::report();
            outcome?
        }
        (Some("--task"), [task]) if task.to_str().is_some_and(|s| s.trim_start().starts_with('/')) => {
            return crate::runtime::cli(args);
        }
        (Some("--task"), [task]) => {
            let mut cfg=load();
            if std::env::var("WINDIVE_TEST_MODEL").as_deref()==Ok("gpt-6.1-terra") {
                cfg=settings::for_endpoint(settings::OPENAI);
                cfg.model="gpt-6.1-terra".into();
                MEASURE.set("none".into()).map_err(|_|"Повтор замера")?;
            }
            if task.to_str().is_some_and(|t|t.starts_with("::turns ")) && MEASURE.get().is_none(){
                MEASURE.set("none".into()).map_err(|_|"Повтор замера")?;
            }
            run_task(cfg, task)?
        }
        (Some("--google-stdin"), [task]) | (Some("--measure-stdin" | "--measure-profile" | "--measure-go-stdin" | "--measure-hybrid-stdin"), [_, _, task]) => {
            let stored = args[0] == "--measure-profile";
            // For attended diagnostics only. Never accept credentials in argv or write a profile.
            use std::io::{IsTerminal, Read};
            let input = std::io::stdin();
            if !stored && input.is_terminal() {
                return Err("Нужен перенаправленный ввод.".into());
            }
            let (model, endpoint) = if args.len() == 4 {
                let model = args[1].to_str().ok_or("Модель")?;
                let level = args[2].to_str().ok_or("Режим")?;
                let hybrid = args[0] == "--measure-hybrid-stdin";
                let endpoint = if hybrid || args[0] == "--measure-go-stdin" || (stored && settings::GO_MODELS.contains(&model) && model!= "gpt-6-luna") {
                    if hybrid {
                        if model != "deepseek-v4.1-flash-fast" || level != "none" {
                            return Err("Hybrid requires Go Fast none".into());
                        }
                        let openai = settings::for_endpoint(settings::OPENAI);
                        let relay = settings::for_endpoint(settings::ROUTER);
                        if openai.key.is_empty() || relay.key.is_empty() {
                            return Err("Missing hybrid backup profile".into());
                        }
                        HYBRID.set((openai, relay)).map_err(|_| "Повтор замера")?;
                    }
                    if settings::go_effort(model) != Some(level) {
                        return Err("Unknown Go model or effort".into());
                    }
                    settings::GO
                } else if (settings::GOOGLE_MODELS.contains(&model)
                    || model.starts_with("gemini-"))
                    && matches!(level, "none" | "minimal" | "low") {
                    settings::GOOGLE
                } else if level == "low" && model.strip_prefix("google/").is_some_and(|id|settings::GOOGLE_MODELS.contains(&id)) {
                    settings::ROUTER
                } else if settings::FAST_OPENAI.contains(&model) && matches!(level, "none" | "low") {
                    settings::OPENAI
                } else if model == settings::DEFAULT_MODEL && level == "none" {
                    settings::ROUTER
                } else {
                    return Err("Проверьте модель и режим замера.".into());
                };
                MEASURE.set(level.to_owned()).map_err(|_| "Повтор замера")?;
                (model, endpoint)
            } else {
                (settings::GOOGLE_MODELS[0], settings::GOOGLE)
            };
            let mut cfg = settings::for_endpoint(endpoint);
            cfg.model = model.into();
            if !stored {
                cfg.key.clear();
                input.take(8193).read_to_string(&mut cfg.key).map_err(|_| "Нет ключа")?;
                cfg.key.truncate(cfg.key.trim_end().len());
            }
            settings::validate(&cfg)?;
            if cfg.key.is_empty() {
                return Err("Нет ключа".into());
            }
            if task == "--probe" {
                probe(&cfg, &false.into(), &mut |v| println!("{v}"))?;
            } else if task == "--live-probe" {
                drive::agent::live::probe(&cfg)?;
            } else {
                run_task(cfg, task)?;
            }
        }
        (Some("--live-probe"), []) => drive::agent::live::probe(&load())?,
        (Some("--test-tiny-pack"), [zip])=>voice::tiny::install_lab(Path::new(zip))?,
        (Some("--test-google-wav"), paths) if !paths.is_empty()=>voice::transcribe::bench(paths)?,
        (Some("--list-google"), []) => {
            let cfg = settings::for_endpoint(settings::GOOGLE);
            let key = crate::brain::key_pool::split_keys(&cfg.key).into_iter().next().ok_or("Нет ключа Google")?;
            for id in crate::brain::list_models(settings::GOOGLE, &key, &false.into())? {
                println!("{id}");
            }
        }
        (Some("--profiles"), []) => {
            for (name, url) in settings::providers() {
                if matches!(url.as_str(), settings::ROUTER | settings::GO | settings::GOOGLE | settings::OPENAI) {
                    let profile = settings::for_endpoint(&url);
                    println!(
                        "{} · загружен {}",
                        name,
                        !profile.key.is_empty() && profile.endpoint == url
                    );
                }
            }
        }
        (Some("--verify-update"), [feed, exe]) => {
            let (version, hash) = update::authenticate(&std::fs::read(feed).map_err(|_| "Нет манифеста")?)?;
            if sha256(&std::fs::read(exe).map_err(|_| "Нет EXE")?)? != hash {
                return Err("SHA-256".into());
            }
            println!("Signature OK {version}");
        }
        (Some("--check-wav"), [pack, paths @ ..]) if !paths.is_empty() => {
            voice::replay_pcm(Path::new(pack), paths, &false.into(), |file, text, end| {
                let command = drive::spoken(text);
                let plan = replay(&command)?;
                println!(
                    "{}",
                    json!({"sample":file+1,"command":command,"plan":plan,"planned_ms":end.elapsed().as_millis()})
                );
                Ok(())
            })?;
        }
        (Some("--time-wav"), [pack, paths @ ..]) if !paths.is_empty() => voice::benchmark(Path::new(pack), paths)?,
        (Some("--test-dictation-wav"), [pack,paths @ ..]) if !paths.is_empty()=>{
            let path=if pack=="auto"{speech_pack(&load())?}else{std::path::PathBuf::from(pack)};
            voice::replay_dictation(&path, paths, &false.into(), |_,_,_,_|Ok(()))?;
        }
        (Some("--settings-wav"), [pack, paths @ ..]) if !paths.is_empty() => {
            let profile = std::env::var_os("LOCALAPPDATA").ok_or("Test profile required")?;
            let profile = Path::new(&profile);
            if !profile.is_absolute() || profile.exists() {
                return Err("Use a fresh LOCALAPPDATA directory for settings replay.".into());
            }
            voice::replay_mode(Path::new(pack), paths, &false.into(), true, |file, text, end, _| {
                let Some(action) = crate::addressed::command(text, true).as_deref()
                    .and_then(crate::settings_cmd::parse) else {
                    println!("settings_sample={} recognized=false", file + 1);
                    return Ok(());
                };
                use crate::settings_cmd::Action;
                let expected = match file {
                    0 => matches!(action, Action::Voice(settings::TtsVoice::Male)),
                    1 => matches!(action, Action::Voice(settings::TtsVoice::Female)),
                    2 => matches!(action, Action::Quiet(true)),
                    3 => matches!(action, Action::Quiet(false)),
                    4 => matches!(action, Action::Conversation(crate::settings_cmd::Conversation::Fast)),
                    5 => matches!(action, Action::VoiceStatus),
                    6 => matches!(action, Action::Spoken(true)),
                    7 => matches!(action, Action::Spoken(false)),
                    8 => matches!(action, Action::Theme(Some(false))),
                    9 => matches!(action, Action::Theme(Some(true))),
                    10 => matches!(action, Action::Offline(true)),
                    11 => matches!(action, Action::Offline(false)),
                    12 => matches!(action, Action::Languages(Some(crate::i18n::Lang::En), true)),
                    13 => matches!(action, Action::Languages(Some(crate::i18n::Lang::Ru), true)),
                    14 => matches!(action, Action::Page(crate::settings_cmd::Page::Settings)),
                    15 => matches!(action, Action::Page(crate::settings_cmd::Page::Minimize)),
                    16 => matches!(action, Action::Page(crate::settings_cmd::Page::Show)),
                    _ => false,
                };
                let saved = expected.then(|| crate::settings_cmd::preference(&action))
                    .flatten().map(|result| result.is_ok());
                println!("settings_sample={} matched_expected={expected} applied={saved:?} local_ms={}",
                    file + 1, end.elapsed().as_millis());
                Ok(())
            })?;
        }
        (Some("--test-asr"), [pack,paths @ ..]) if !paths.is_empty()=>{
            let path=if pack=="auto"{speech_pack(&load())?}else{std::path::PathBuf::from(pack)};
            voice::compare_asr(&path,paths)?;
        }
        (Some("--test-wav"), [pack, paths @ ..]) if !paths.is_empty() => {
            for path in paths {
                let t = Instant::now();
                let selected;
                let folder=if pack=="auto" {selected=speech_pack(&load())?; &selected} else {Path::new(pack)};
                let text = voice::transcribe(folder, Path::new(path))?;
                let ms = t.elapsed().as_millis();
                let plan = replay(&drive::spoken(&text)).ok();
                println!("{}", json!({"text":text,"replay":plan,"offline_decode_ms":ms}));
            }
        }
        _ => return Err("WinDive --version | --self-test | --probe | --test-wav PACK WAV...".into()),
    }
    Ok(())
}

#[cfg(feature = "desktop-lab")]
pub(super) static SPLIT: std::sync::atomic::AtomicBool = std::sync::atomic::AtomicBool::new(false);
#[cfg(feature = "desktop-lab")]
static SIGNAL: std::sync::OnceLock<std::path::PathBuf> = std::sync::OnceLock::new();
#[cfg(feature = "desktop-lab")]
pub(super) fn signal(step: &'static str) {
    if let Some(path) = SIGNAL.get() {
        let _ = std::fs::write(path, format!(":root{{--step:{step}}}"));
        println!("guide={step}");
    }
}

// Explicit foreground exercise. No provider, background actions, or arbitrary keyboard commands.
// The same Live event loop processes WAV and microphone input. Limit the
// exercise to an isolated local form. Only the test page exports counters.
#[derive(Clone, Copy)]
pub(super) struct Trial<'a> {
    pub paths: &'a [OsString],
    voice_only: bool,
    target: isize,
    owner: u32,
    born: u64,
}
impl Trial<'_> {
    pub(super) fn title(self) -> Option<String> {
        use crate::platform::win::probe;
        let hwnd = probe::hwnd(self.target);
        if super::scene::window() != self.target
            || probe::owner_of(hwnd).0 != self.owner
            || probe::start_time(self.owner) != Some(self.born)
        {
            return None;
        }
        let mut buf = [0u16; 256];
        let len = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(hwnd, &mut buf) };
        let title = String::from_utf16_lossy(&buf[..len.max(0) as usize]);
        title.strip_prefix("WinDive Lab · ").map(str::to_owned)
    }
    pub fn valid(self) -> bool {
        self.title().is_some()
    }
    pub fn reason(self) -> &'static str {
        use crate::platform::win::probe;
        if probe::start_time(self.owner) != Some(self.born) {
            "завершён процесс"
        } else if probe::owner_of(probe::hwnd(self.target)).0 != self.owner {
            "окно заменено"
        } else if super::scene::window() != self.target {
            let active = probe::hwnd(super::scene::window());
            if active.is_invalid() {
                "нет активного окна"
            } else if probe::owner_of(active).0 == self.owner {
                "другое окно того же процесса"
            } else {
                "активна другая программа"
            }
        } else {
            "изменился заголовок"
        }
    }
    pub fn permit(self, intent: Option<&super::commands::Intent>, literal: bool) -> bool {
        use super::commands::Intent::*;
        if self.voice_only {
            return self.valid() && !literal && matches!(intent, Some(Voice(_)));
        }
        self.valid()
            && (literal
                || match intent {
                    Some(
                        Numbers | Hide | Read | Voice(_) | Dictate(_) | Grid | Zoom(_) | Next(_) | Choose(_)
                        | Screen(_) | Commit,
                    ) => true,
                    Some(Focus(q)) => q == "поиск",
                    Some(Press(q)) => matches!(
                        q.as_str(),
                        "кнопку город" | "город" | "кнопку переставить" | "переставить"
                    ),
                    Some(Set(q, _)) => q == "почта",
                    Some(Drag(a, b)) => a == "товар" && b == "склад",
                    Some(See(q) | Watch(q)) => matches!(
                        q.as_str(),
                        "город" | "кнопку город" | "товар" | "склад" | "кнопку готово" | "готово"
                    ),
                    _ => false,
                })
    }
    pub fn report(
        self,
        start: Instant,
        intent: Option<&super::commands::Intent>,
        engine: &drive::Drive,
        previous: Option<&str>,
    ) {
        if self.voice_only {
            if !matches!(intent, Some(super::commands::Intent::Voice(true))) {
                return;
            }
            acoustic::begin(start);
            let ms = std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap_or_default()
                .as_millis()
                .saturating_sub(start.elapsed().as_millis());
            println!("voice_end={ms} processed_ms={}", start.elapsed().as_millis());
            return;
        }
        let mut proof = self.title();
        // The browser posts a title update asynchronously after the UIA event.
        // Record an independent observation, without reissuing any action.
        if !self.paths.is_empty() {
            use super::commands::Intent::*;
            let deadline = Instant::now() + std::time::Duration::from_millis(260);
            while Instant::now() < deadline
                && proof.as_ref().is_some_and(|s| match intent {
                    Some(Commit) => s.contains("выборов 0"),
                    Some(Set(_, true)) => s.contains("почта выключена"),
                    Some(Drag(_, _)) => s.contains("товаров 0"),
                    None if engine.sent_text => s.contains("фраз -1") || Some(s.as_str()) == previous,
                    _ => false,
                })
            {
                std::thread::sleep(std::time::Duration::from_millis(8));
                proof = self.title();
            }
        }
        let observed = start.elapsed().as_millis();
        if let Some(d) = super::hints::presented_after(start) {
            println!("overlay_ms={}", d.as_millis());
        }
        if !self.paths.is_empty()
            && let Some(playback) = super::feedback::started_since(start)
        {
            match playback {
                Ok(delay) => println!("audio_started_ms={}", delay.as_millis()),
                Err(e) => println!("audio_error={e}"),
            }
        }
        #[cfg(feature = "desktop-lab")]
        if SIGNAL.get().is_some() {
            use super::commands::Intent::*;
            use std::sync::atomic::{AtomicUsize, Ordering};
            static WORDS: AtomicUsize = AtomicUsize::new(0);
            let exact = match proof.as_deref() {
                Some("одна") => 1,
                Some("две") => 2,
                Some("иначе") => -1,
                _ => 0,
            };
            println!("expected_text_count={exact}");
            match intent {
                Some(Voice(true)) => signal("speaking"),
                Some(Numbers) => signal("quiet"),
                Some(Voice(false)) => signal("hide"),
                Some(Hide | Focus(_)) => signal("dictate"),
                Some(Read) => signal("second"),
                None if engine.sent_text => signal(if WORDS.fetch_add(1, Ordering::Relaxed) == 0 {
                    "read"
                } else {
                    "finish"
                }),
                _ => (),
            }
        }
        if self.paths.is_empty() {
            println!("live_check_ms={observed} edit={}", engine.verified_note);
        } else if let Some(proof) = proof {
            println!(
                "{}",
                json!({"observed_ms":observed,"state":proof,"status":engine.result,"edit":engine.verified_note})
            );
        }
    }
}
fn exercise(pid: &OsString, commands: &[OsString], wav: bool, full: bool) -> Result<(), String> {
    use super::{
        commands::{self, Intent},
        scene,
    };
    use crate::platform::win::{ax::LiveTree, probe};
    use std::sync::{Arc, atomic::AtomicBool};
    use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let request = pid.to_str().ok_or("PID")?;
    let coached = cfg!(feature = "desktop-lab") && request == "coach";
    let halves = cfg!(feature = "desktop-lab") && request == "halves";
    let audit = request == "audit" && !full && !wav;
    let request = if coached || halves || audit { "form" } else { request };
    let cfg = load();
    if full || wav {
        voice::warm(&speech_pack(&cfg)?);
        println!("model=standalone_gigaam_v4");
    }
    let stop = Arc::new(AtomicBool::new(false));
    let mut engine = drive::Drive::new(stop.clone())?;
    engine.local_only = true;
    if audit {
        if !commands.is_empty() {
            voice::warm(Path::new(&cfg.speech));
        }
        super::feedback::prepare(&stop)?;
    }
    // The built-in calculator exercise uses the production launcher and the same
    // renderer-independent command path. Never attach to a different foreground.
    let activate_form = |pid: u32| -> bool {
        for w in probe::raw_windows()
            .into_iter()
            .filter(|w| w.visible && !w.cloaked && !w.tool)
        {
            let h = probe::hwnd(w.hwnd);
            if probe::pid_of(h) != pid {
                continue;
            }
            let mut buf = [0u16; 256];
            let n = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(h, &mut buf) };
            if !String::from_utf16_lossy(&buf[..n.max(0) as usize]).starts_with("WinDive Lab") {
                continue;
            }
            if !probe::image_path(pid).is_some_and(|path| {
                let s = path.to_lowercase();
                s.ends_with("\\msedge.exe") || s.ends_with("\\chrome.exe")
            }) {
                continue;
            }
            crate::platform::win::input::activate_window(h);
            return true;
        }
        false
    };
    let _form;
    let pid = if let Some(number) = request.strip_prefix("form-") {
        let pid = number.parse::<u32>().map_err(|_| "PID")?;
        if !activate_form(pid) {
            return Err("Не найдено тестовое окно".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(300));
        pid
    } else if request == "form" {
        // Local, self-contained exercise; no network requests, no browser profile changes.
        let browser = [
            r"C:\Program Files\Google\Chrome\Application\chrome.exe",
            r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        ]
        .into_iter()
        .map(Path::new)
        .find(|p| p.is_file())
        .ok_or("Не найден Chrome или Edge")?;
        let run = crate::runtime_tmp::Run::new()?;
        let dir = run.path();
        let page = dir.join("exercise.html");
        let audit_html;
        let html: &[u8] = if audit {
            audit_html = include_str!("exercise.html")
                .replace("Казань", "Выбор А")
                .replace("Москва", "Выбор Б")
                .replace("Подготовка заказа", "Проверка девяти функций")
                .replace("3650", "50");
            audit_html.as_bytes()
        } else {
            include_bytes!("exercise.html")
        };
        #[cfg(feature = "desktop-lab")]
        let html: &[u8] = if coached {
            SIGNAL.set(dir.join("stage.css")).map_err(|_| "Already initialized")?;
            signal("wait");
            include_bytes!("coach.html")
        } else {
            html
        };
        std::fs::write(&page, html).map_err(|e| e.to_string())?;
        let url = page
            .to_string_lossy()
            .replace('\\', "/")
            .replace('%', "%25")
            .replace(' ', "%20")
            .replace('#', "%23");
        let mut browser_cmd = std::process::Command::new(browser);
        if halves {
            browser_cmd.arg("--start-maximized");
        }
        let child = browser_cmd
            .arg(format!("--user-data-dir={}", dir.join("profile").display()))
            .args([
                "--no-first-run",
                "--no-default-browser-check",
                "--disable-search-engine-choice-screen",
                "--force-renderer-accessibility=complete",
                "--disable-background-mode",
                "--disable-background-networking",
                "--window-size=1120,835",
            ])
            .arg(format!("--app=file:///{url}"))
            .stdout(std::process::Stdio::null())
            .stderr(std::process::Stdio::null())
            .stdin(std::process::Stdio::null())
            .spawn()
            .map_err(|e| e.to_string())?;
        _form = crate::drive::OwnedBrowser::new(child,run)?;
        let child = &_form;
        let begin = Instant::now();
        loop {
            let h = probe::hwnd(scene::window());
            let mut buf = [0u16; 256];
            let n = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(h, &mut buf) };
            if (probe::owner_of(h).0 == child.id()
                && String::from_utf16_lossy(&buf[..n.max(0) as usize]).starts_with("WinDive Lab"))
                || activate_form(child.id())
            {
                if !audit {
                    std::thread::sleep(std::time::Duration::from_millis(450));
                }
                break child.id();
            }
            if begin.elapsed().as_secs() > 18 || child.exited() {
                return Err("Тестовое окно не готово. Перейдите в форму WinDive Lab".into());
            }
            std::thread::sleep(std::time::Duration::from_millis(120));
        }
    } else if request == "calc" {
        if !drive::Drive::active_calculator() {
            engine.execute_task(&cfg, "открой калькулятор", &mut |_| {})?;
        }
        let begin = Instant::now();
        while !drive::Drive::active_calculator() && begin.elapsed().as_secs() < 6 {
            std::thread::sleep(std::time::Duration::from_millis(60));
        }
        if !drive::Drive::active_calculator() {
            return Err("Не удалось активировать Калькулятор".into());
        }
        std::thread::sleep(std::time::Duration::from_millis(380));
        if !drive::Drive::active_calculator() {
            return Err("Окно сменилось".into());
        }
        probe::owner_of(probe::hwnd(scene::window())).0
    } else {
        request.parse::<u32>().map_err(|_| "PID")?
    };
    let target = scene::window();
    let h = probe::hwnd(target);
    let (owner, _) = probe::owner_of(h);
    let path = probe::image_path(owner).ok_or("Процесс недоступен")?.to_lowercase();
    let calc = path.ends_with("\\calculatorapp.exe")
        || path.ends_with("\\win32calc.exe")
        || path.ends_with("\\calculator.exe");
    let test_page = || {
        let mut buf = [0u16; 256];
        let n = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(h, &mut buf) };
        String::from_utf16_lossy(&buf[..n.max(0) as usize]).starts_with("WinDive Lab")
    };
    let sandbox = (path.ends_with("\\msedge.exe") || path.ends_with("\\chrome.exe")) && test_page();
    let started = probe::start_time(owner).ok_or("Время запуска")?;
    let valid = || {
        scene::window() == target
            && probe::owner_of(h).0 == owner
            && probe::start_time(owner) == Some(started)
            && (pid == owner || pid == probe::pid_of(h))
            && (calc || sandbox && test_page())
    };
    if !valid() {
        return Err("Откройте тестовую вкладку WinDive Lab или Калькулятор и укажите PID".into());
    }
    if audit && sandbox {
        let outcome = self::full::run(&mut engine, &cfg, target, &valid, commands);
        if probe::owner_of(h).0 == owner && probe::start_time(owner) == Some(started) && test_page() {
            unsafe {
                use windows::Win32::{
                    Foundation::{LPARAM, WPARAM},
                    UI::WindowsAndMessaging::{PostMessageW, WM_CLOSE},
                };
                let _ = PostMessageW(Some(h), WM_CLOSE, WPARAM(0), LPARAM(0));
            }
        }
        return outcome;
    }
    if full && sandbox && (request == "form" || request.starts_with("form-")) {
        let trial = Trial {
            paths: commands,
            voice_only: false,
            target,
            owner,
            born: started,
        };
        println!("trial_pid={pid}");
        if coached && commands.is_empty() {
            let wait = Instant::now();
            while trial.title().as_deref() != Some("старт") {
                if wait.elapsed().as_secs() >= 210 || probe::start_time(owner) != Some(started) {
                    return Err("Микрофон не запущен. Ожидание завершено.".into());
                }
                std::thread::sleep(std::time::Duration::from_millis(80));
            }
        }
        let ready = Instant::now();
        let mut stable = Instant::now();
        while stable.elapsed() < std::time::Duration::from_millis(1650) {
            if !trial.valid() {
                if ready.elapsed() > std::time::Duration::from_secs(15) {
                    return Err(format!("Форма не готова · {}", trial.reason()));
                }
                stable = Instant::now();
            }
            std::thread::sleep(std::time::Duration::from_millis(40));
        }
        if !trial.valid() {
            return Err(trial.reason().into());
        }
        engine.nav.start();
        let result = super::live(
            engine,
            &cfg,
            super::Listening::Commands,
            &mut |msg| {
                if !commands.is_empty() {
                    println!("status={msg}")
                }
            },
            Some(trial),
        );
        super::hints::hide();
        super::feedback::quiet();
        #[cfg(feature = "desktop-lab")]
        signal("done");
        return result;
    }
    if full {
        return Err("Откройте изолированную тестовую форму".into());
    }
    let mut tree = LiveTree::new()?;
    engine.nav.start();
    let mut run = |t: &str, at: Instant| -> Result<(), String> {
        if !valid() {
            return Err("Окно изменилось".into());
        }
        if t == "@reset" && !wav && calc {
            engine.execute_task(&cfg, "нажми кнопку очистить", &mut |_| {})?;
            return Ok(());
        }
        if t == "@list" && !wav {
            for n in tree.snapshot(target)? {
                if n.actionable() || n.id == "CalculatorResults" {
                    use windows::Win32::{Foundation::POINT, UI::WindowsAndMessaging::*};
                    let (x, y) = n.center();
                    let hit = unsafe { GetAncestor(WindowFromPoint(POINT { x, y }), GA_ROOT) };
                    println!(
                        "{}",
                        json!({"name":n.name,"id":n.id,"kind":n.kind,"xy":n.rect,"toggle":n.toggle,"window":target,"root":hit.0 as isize,"pid":probe::pid_of(hit)})
                    );
                }
            }
            return Ok(());
        }
        if t == "@pause" && !wav {
            std::thread::sleep(std::time::Duration::from_millis(900));
            return Ok(());
        }
        let cmd = if wav {
            super::addressed::command(t, true).ok_or("Нет обращения")?
        } else {
            t.to_owned()
        };
        let parsed = commands::parse(&cmd).ok_or_else(|| format!("Нет локального действия для {cmd}"))?;
        if matches!(parsed, Intent::Back | Intent::Dictate(_)) {
            return Err("Вне стенда".into());
        }
        let heard = at.elapsed().as_millis();
        println!("{}", json!({"recognized":cmd,"heard_ms":heard}));
        engine.execute_task(&cfg, &cmd, &mut |_| {})?;
        let ms = at.elapsed().as_millis();
        if !valid() {
            return Err("Окно изменилось".into());
        }
        let value = tree
            .snapshot(target)?
            .into_iter()
            .find(|n| n.id == "CalculatorResults" || n.id == "proof")
            .map(|n| n.name);
        println!(
            "{}",
            json!({"command":cmd,"heard_ms":heard,"dispatch_ms":ms,"observed_ms":at.elapsed().as_millis(),"result":engine.result,"app":value})
        );
        Ok(())
    };
    if wav {
        let pack = speech_pack(&cfg)?;
        let mut count = 0;
        voice::replay_mode(&pack, commands, &stop, true, |_, s, end, _| {
            count += 1;
            run(s, end)
        })?;
        if count != commands.len() {
            return Err("Пропущена фраза".into());
        }
    } else {
        for t in commands {
            run(t.to_str().ok_or("command")?, Instant::now())?
        }
    }
    Ok(())
}

// Explicit foreground diagnostic. It enters the same local live path, but
// cannot click, type, switch windows or launch applications. The only audio
// sent to stdout is the synthesizer's reference, never microphone samples.
fn check_voice(owner: &OsString) -> Result<(), String> {
    use crate::platform::win::probe;
    use std::sync::{Arc, atomic::AtomicBool};
    let owner: u32 = owner.to_str().and_then(|s| s.parse().ok()).ok_or("PID")?;
    let target = super::scene::window();
    let trial = Trial {
        paths: &[],
        voice_only: true,
        target,
        owner,
        born: probe::start_time(owner).ok_or("Нет тестового окна")?,
    };
    if trial.title().as_deref() != Some("Голос") {
        return Err("Откройте окно WinDive Lab · Голос".into());
    }
    let cfg = load();
    let model = speech_pack(&cfg)?;
    voice::warm(&model);
    let pcm = super::feedback::warm()?
        .recv_timeout(std::time::Duration::from_secs(90))
        .map_err(|_| "Загрузка GigaEdge превысила лимит времени")??;
    if !trial.valid() {
        return Err(trial.reason().into());
    }
    acoustic::init(&pcm);
    let raw: Vec<u8> = pcm.iter().flat_map(|x| x.to_le_bytes()).collect();
    println!("reference={}", data_encoding::BASE64.encode(&raw));
    let mut engine = drive::Drive::new(Arc::new(AtomicBool::new(false)))?;
    engine.local_only = true;
    engine.nav.start();
    let run = super::live(engine, &cfg, super::Listening::Commands, &mut |_| {}, Some(trial));
    super::feedback::quiet();
    run
}
// No UI hooks, capture or dispatch. Feed real-time clips into Live's recognizer,
// then route an allowlist of simulated outcomes to the production voice engine.
fn edge_replay(pack: &Path, paths: &[OsString], audible: bool) -> Result<(), String> {
    use super::{
        commands::{Intent::*, parse},
        feedback,
        giga::edge::ENABLE,
    };
    use std::time::Duration;
    let mut voice = if audible {
        feedback::warm()?
            .recv_timeout(Duration::from_secs(90))
            .map_err(|_| "GigaEdge не готов")??;
        None
    } else {
        Some(feedback::Voice::new()?)
    };
    let mut enabled = false;
    voice::replay_mode(pack, paths, &false.into(), true, |file, text, end, _| {
        let command = super::addressed::command(text, true);
        let intent = command.as_deref().and_then(parse);
        let recognized = end.elapsed().as_millis();
        let screen;
        let (kind, reply) = match intent {
            Some(Voice(on)) => {
                enabled = on;
                if on { ("on", ENABLE) } else { ("off", "") }
            }
            Some(Numbers) => ("numbers", "Видно номеров — 12. Скажите «Нажми номер два»"),
            Some(Screen(n)) => {
                screen = feedback::screen_reply(n);
                ("screen", screen.as_str())
            }
            Some(Hide) => ("hide", "Подсказки скрыты"),
            Some(Read) => ("read", "Ввод подтверждён"),
            _ if command.is_none() => ("ignored", ""),
            _ => ("other", ""),
        };
        let mut first = None;
        let mut complete = None;
        if enabled && !reply.is_empty() {
            if let Some(v) = voice.as_mut() {
                v.synthesize(reply, |_| {
                    first.get_or_insert_with(|| end.elapsed().as_millis());
                    Ok(())
                })?;
                complete = Some(end.elapsed().as_millis());
            } else {
                feedback::say(reply)?;
                let (a, b) = feedback::playback_after(end, Duration::from_secs(12))?;
                first = Some(a.as_millis());
                complete = Some(b.as_millis());
            }
        }
        println!(
            "{}",
            json!({"clip": file + 1, "kind":kind, "asr_ms":recognized,
            "audible":audible, "first_ms":first, "complete_ms":complete})
        );
        Ok(())
    })
}
fn edge_audit(commands: bool) -> Result<(), String> {
    // Fixed synthetic inputs to exercise the wake-word path separately from
    // the existing unaddressed status/echo corpus. Never accept arbitrary text.
    let phrases = if commands { [
        "Компьютер, включи голосовые ответы.",
        "Компьютер, покажи номера.",
        "Компьютер, проверь результат.",
        "Компьютер, убери подсказки.",
        "Компьютер, выключи голосовые ответы.",
        "Открой блокнот и напиши слово стоп.",
    ] } else { [
        super::giga::edge::ENABLE,
        "Видно номеров — 12. Скажите «Нажми номер два»",
        "Экран 2",
        "Ввод подтверждён",
        "Подсказки скрыты",
        "Команда отправлена",
    ] };
    edge_samples(&phrases)
}

fn edge_samples(phrases: &[&str]) -> Result<(), String> {
    edge_samples_for(1,phrases)
}

fn edge_samples_for(speaker:i32,phrases: &[&str]) -> Result<(), String> {
    let began = Instant::now();
    let v = super::giga::edge::Edge::new()?;
    println!("edge_load_ms={}", began.elapsed().as_millis());
    for phrase in phrases {
        let start = Instant::now();
        let mut first = None;
        let mut bytes = Vec::new();
        v.stream_with_speaker(phrase,speaker,|pcm| {
            first.get_or_insert_with(|| start.elapsed().as_millis());
            bytes.extend(pcm.iter().flat_map(|x| x.to_le_bytes()));
            Ok(())
        })?;
        println!(
            "{} {} {}",
            first.ok_or("Пустой ответ")?,
            start.elapsed().as_millis(),
            data_encoding::BASE64.encode(&bytes)
        );
    }
    Ok(())
}
