//! Render only WinDive's own client area in a private test process.
//! No desktop DC, tray registration, hotkeys, update check or voice workers.
use super::*;
use crate::clipboard::test_isolation;
use std::{fs, path::Path};

#[test]
fn release_gallery() {
    if let Some(scratch) = test_isolation::run("ui::gallery::release_gallery", render_gallery)
        && let Some(output) = std::env::var_os("WINDIVE_GALLERY")
    {
        let output = Path::new(&output);
        assert!(output.is_absolute() && output.is_dir());
        let copy = |name: &str, dest: &Path| {
            let mut file = fs::File::open(scratch.path().join(name)).unwrap();
            std::io::copy(&mut file, &mut fs::File::create_new(dest).unwrap()).unwrap();
        };
        for lang in ["en", "ru"] {
            for page in ["home", "setup", "settings"] {
                let name = format!("{lang}-{page}.bgr");
                copy(&name, &output.join(&name));
            }
        }
        if let Some(dest) = std::env::var_os("WINDIVE_GALLERY_ANSWER") {
            copy("answer.bgr", Path::new(&dest));
        }
        if let Some(dest) = std::env::var_os("WINDIVE_UI_SHOWCASE") {
            copy("ui-v4.png", Path::new(&dest));
        }
        if let Some(frames) = std::env::var_os("WINDIVE_UI_FRAMES") {
            assert_eq!(Path::new(&frames), output);
            for lang in ["en", "ru"] {
                for theme in ["dark", "light"] {
                    for page in ["home", "pro"] {
                        let name = format!("ui-{page}-{lang}-{theme}.bgr");
                        copy(&name, &output.join(&name));
                    }
                }
            }
        }
    }
}

fn render_gallery(dir: &Path) {
    test_isolation::enter_private_desktop();
    let cfg = load();
    assert!(cfg.key.is_empty() && cfg.speech.starts_with(dir.to_str().unwrap()));
    let _com = crate::Apartment::new().unwrap();
    DPI.set(192);
    // SAFETY: the test owns the class, invisible window and all its children.
    unsafe {
        let instance = GetModuleHandleW(None).unwrap();
        let class = w!("WinDive.Gallery");
        let wc = WNDCLASSW {
            lpfnWndProc: Some(wndproc),
            hInstance: instance.into(),
            lpszClassName: class,
            ..Default::default()
        };
        assert_ne!(RegisterClassW(&wc), 0);
        for lang in [Lang::En, Lang::Ru] {
            DPI.set(192);
            THEME.replace(Theme::new(DARK));
            SETUP.set(false);
            PREFS.set(false);
            i18n::select(Some(lang), Some(lang));
            let h = CreateWindowExW(
                WINDOW_EX_STYLE(0),
                class,
                w!("WinDive"),
                WS_POPUP,
                0,
                0,
                px(WIDTH),
                px(HEIGHT),
                None,
                None,
                Some(instance.into()),
                None,
            )
            .unwrap();
            apply_theme(h, false);
            create_controls(h).unwrap();
            fill(h, &cfg);
            mark::reload(h);
            setup::home(h);
            assert!(!SETUP.get() && !PREFS.get() && !CLOUD.get());
            assert!(visible(CONNECT_PROVIDER, false) && visible(CONNECT_KEY, false));
            assert!(!visible(INSTALL, false));
            check_home_accessibility(h);
            assert!(mark::header().is_some(), "Windows SDK icon resource missing");
            frame(h, &dir.join(format!("{}-home.bgr", lang.code())));
            let view = child(h, ANSWER_VIEW);
            let before = GetForegroundWindow();
            for count in [180, 900, 2500] {
                let answer = format!("Ответ · {}", "Я".repeat(count));
                status(h, &answer, false);
                assert_eq!(GetAncestor(view, GA_ROOT), h);
                assert_eq!(text(view), "Я".repeat(count));
                assert_eq!(GetForegroundWindow(), before);
            }
            status(h, "OK", false);
            assert_eq!(text(view), "Я".repeat(2500));
            assert!(STATUS.with_borrow(|s| s.0 == "OK"));
            for dpi in [96, 144, 96, 192] {
                DPI.set(dpi);
                let old = THEME.replace(Theme::new(palette()));
                layout_answer(h);
                let mut bounds = RECT::default();
                GetWindowRect(view, &mut bounds).unwrap();
                let expected = rect(ANSWER_AREA);
                assert_eq!(bounds.right - bounds.left, expected.right - expected.left);
                assert_eq!(bounds.bottom - bounds.top, expected.bottom - expected.top);
                assert_eq!(SendMessageW(view, WM_GETFONT, None, None).0,
                    THEME.with_borrow(|t| t.fonts[0].0 as isize));
                assert_eq!(GetForegroundWindow(), before);
                for &(id, _, _) in CONTROLS {
                    SendMessageW(child(h, id), WM_SETFONT, Some(WPARAM(THEME.with_borrow(|t| t.fonts[1].0 as usize))), None);
                }
                drop(old);
            }
            if lang == Lang::Ru {
                let example = "Ответ · В Codex открыт пустой черновик. Продиктуйте задачу, и я введу её в поле сообщения. Текст останется в черновике. После проверки вы сможете отправить его самостоятельно.";
                status(h, example, false);
                assert!(!text(view).starts_with("Ответ · "));
                assert!(STATUS.with_borrow(|s| s.0.contains("прокрутите")));
                let shown = pixels(h);
                clear_answer(h);
                assert_ne!(shown, pixels(h));
                fs::write(dir.join("answer.bgr"), shown).unwrap();
            }
            clear_answer(h);
            assert!(text(view).is_empty());
            command(h, SETUP_BTN);
            frame(h, &dir.join(format!("{}-setup.bgr", lang.code())));
            // Exercise the same commands as mouse/Enter on a fresh installation.
            // The gallery runs silently, with no microphone, profiles or network.
            command(h, tour::START);
            assert!(tour::active());
            assert!(visible(tour::FORWARD,false) && !visible(INSTALL,false));
            command(h, tour::MUTE);
            command(h, tour::FORWARD);
            command(h, tour::BACK);
            command(h, tour::REPLAY);
            for i in 0..5 {
                assert!(tour::active());
                if i==2 { assert!(!pixels(h).is_empty()); }
                command(h,tour::FORWARD);
            }
            assert!(!tour::active() && SETUP.get());
            command(h, OPEN_HOME);
            command(h,tour::START);
            command(h,tour::CLOSE);
            assert!(!tour::active() && !SETUP.get());
            command(h, TAB);
            check_accessibility(h, lang);

            frame(h, &dir.join(format!("{}-settings.bgr", lang.code())));
            {
                let showcase = lang == Lang::Ru;
                let mut panels = Vec::new();
                for dpi in [96, 120, 144, 192] {
                    DPI.set(dpi);
                    MoveWindow(h, 0, 0, px(WIDTH), px(HEIGHT), false).unwrap();
                    let old = THEME.replace(Theme::new(palette()));
                    for &(id, _, area) in CONTROLS {
                        let [x, y, w, height] = control_bounds(id, page_bounds(id, area, PREFS.get()));
                        let ctrl = child(h, id);
                        SendMessageW(ctrl, WM_SETFONT, Some(WPARAM(THEME.with_borrow(|t| t.fonts[1].0 as usize))), None);
                        MoveWindow(ctrl, px(x), px(y), px(w), px(height), false).unwrap();
                    }
                    layout_answer(h);
                    drop(old);
                    mark::reload(h);
                    for light in [false, true] {
                        apply_theme(h, light);
                        page(h, false);
                        status(h, bi("Ready", "Готов к работе"), false);
                        assert!(!PREFS.get() && !SETUP.get() && LIGHT_MODE.get() == light);
                        assert_eq!(text(child(h, TAB)), bi("For pros", "Для профи"));
                        assert!(visible(CONNECT_PROVIDER, false) && !visible(ENDPOINT, false));
                        check_buttons(h, "home");
                        let home = (dpi == 120).then(|| pixels(h));
                        command(h, TAB);
                        assert!(PREFS.get() && !SETUP.get() && LIGHT_MODE.get() == light);
                        assert!(visible(ENDPOINT, true) && visible(MODEL, true) && !visible(CONNECT_PROVIDER, true));
                        check_buttons(h, "pro");
                        if let Some(home) = home {
                            let pro = pixels(h);
                            let theme = if light { "light" } else { "dark" };
                            fs::write(dir.join(format!("ui-home-{}-{theme}.bgr", lang.code())), &home).unwrap();
                            fs::write(dir.join(format!("ui-pro-{}-{theme}.bgr", lang.code())), &pro).unwrap();
                            if showcase { panels.extend([home, pro]); }
                        }
                        catalog::show(h, vec!["google/gemini-2.5-flash".into(); COUNT]);
                        check_buttons(h, "catalog");
                        command(h, TAB);
                        command(h, TAB);
                        command(h, SETUP_BTN);
                        check_buttons(h, "setup");
                        command(h, tour::START);
                        check_buttons(h, "tour");
                        command(h, tour::CLOSE);
                        command(h, OPEN_HOME);
                    }
                }
                if showcase {
                    assert_eq!(panels.len(), 4);
                    crate::overlay::ui_sheet(&dir.join("ui-v4.png"), &panels, (WIDTH*120+48)/96, (HEIGHT*120+48)/96).unwrap();
                }
            }
            DestroyWindow(h).unwrap();
        }
        UnregisterClassW(class, Some(instance.into())).unwrap();
    }
}

fn check_buttons(hwnd: HWND, page: &str) {
    let dpi = DPI.get();
    let lang = i18n::ui().code();
    let theme = if LIGHT_MODE.get() { "light" } else { "dark" };
    let prefs = PREFS.get();
    // Use the private window's real child bounds and the same GDI font and
    // format as the owner-draw path, but measure the full, unellipsized text.
    unsafe {
        assert!(!IsWindowVisible(hwnd).as_bool());
        let dc = CreateCompatibleDC(None);
        assert!(!dc.is_invalid());
        let mut origin = windows::Win32::Foundation::POINT::default();
        assert!(ClientToScreen(hwnd, &mut origin).as_bool());
        let mut client = RECT::default();
        GetClientRect(hwnd, &mut client).unwrap();
        let mut shown = Vec::<(i32, RECT)>::new();
        for &(id, _, area) in CONTROLS {
            let ctrl = child(hwnd, id);
            let shown_style = GetWindowLongW(ctrl, GWL_STYLE) as u32 & WS_VISIBLE.0 != 0;
            assert_eq!(shown_style, visible(id, prefs), "{page}/{id} visibility");
            if !shown_style { continue; }
            let mut r = RECT::default();
            GetWindowRect(ctrl, &mut r).unwrap();
            let [x, y, w, h] = control_bounds(id, page_bounds(id, area, prefs));
            assert_eq!((r.left - origin.x, r.top - origin.y, r.right - r.left, r.bottom - r.top),
                (px(x), px(y), px(w), px(h)), "{page}/{id} bounds at {dpi} DPI");
            assert!(r.left >= origin.x && r.top >= origin.y && r.right <= origin.x + client.right && r.bottom <= origin.y + client.bottom,
                "{page}/{id} clipped at {dpi} DPI");
            for &(other, b) in &shown {
                assert!(r.right <= b.left || r.left >= b.right || r.bottom <= b.top || r.top >= b.bottom,
                    "{page}/{id} overlaps {other} at {dpi} DPI");
            }
            shown.push((id, r));
            if is_edit(id) { continue; }

            let (inner, font, format) = button_text_layout(id, r);
            assert!(inner.left - r.left >= px(7) && r.right - inner.right >= px(7), "{page}/{id} lost inner padding");
            let caption = text(ctrl);
            assert!(!caption.is_empty(), "{page}/{id} has no caption");
            let mut letters: Vec<u16> = caption.encode_utf16().collect();
            let old = SelectObject(dc, THEME.with_borrow(|t| t.fonts[font]).into());
            assert!(!old.is_invalid());
            let mut natural = RECT::default();
            let height = DrawTextW(dc, &mut letters, &mut natural, format | DT_NOPREFIX | DT_CALCRECT);
            SelectObject(dc, old);
            let width = natural.right - natural.left;
            let available = inner.right - inner.left;
            let spare = available - width;
            assert!(width > 0 && height > 0);
            assert!(spare >= px(1) && height <= inner.bottom - inner.top,
                "{lang}/{theme}/{page} at {dpi} DPI: {id} {caption:?} measures {width}x{height}px; inner rect is {available}x{}px ({spare}px spare width after padding)",
                inner.bottom - inner.top);
        }
        assert!(DeleteDC(dc).as_bool());
    }
}

fn check_home_accessibility(hwnd: HWND) {
    use windows::Win32::{System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance}, UI::Accessibility::{CUIAutomation8, IUIAutomation, UIA_ButtonControlTypeId}};
    unsafe {
        label_accessible_controls(hwnd);
        let api: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).unwrap();
        let mut parent = RECT::default();
        GetWindowRect(hwnd, &mut parent).unwrap();
        for id in [GUIDE_BTN, tour::START, CONNECT_PROVIDER, CONNECT_LINK, CONNECT_GUIDE, CONNECT_SAVE] {
            let control = child(hwnd, id);
            assert!(visible(id, false) && IsWindowEnabled(control).as_bool());
            assert_ne!(GetWindowLongW(control, GWL_STYLE) as u32 & WS_VISIBLE.0, 0);
            let area = CONTROLS.iter().find(|(control_id, _, _)| *control_id == id).unwrap().2;
            let [x, y, w, h] = control_bounds(id, page_bounds(id, area, false));
            let mut bounds = RECT::default();
            GetWindowRect(control, &mut bounds).unwrap();
            assert_eq!((bounds.left - parent.left, bounds.top - parent.top, bounds.right - bounds.left, bounds.bottom - bounds.top),
                (px(x), px(y), px(w), px(h)), "native control {id}");
            let element = api.ElementFromHandle(control).unwrap();
            assert!(!element.CurrentName().unwrap().is_empty());
            assert_eq!(element.CurrentControlType().unwrap(), UIA_ButtonControlTypeId);
        }
        for (id, name) in [
            (GUIDE_BTN, bi("WinDive help", "Справка WinDive")),
            (CONNECT_GUIDE, bi("Guide", "Инструкция")),
            (CONNECT_LINK, bi("Open account", "Открыть кабинет")),
            (CONNECT_SAVE, bi("Save key", "Сохранить ключ")),
        ] {
            let element = api.ElementFromHandle(child(hwnd, id)).unwrap();
            assert_eq!(element.CurrentName().unwrap().to_string(), name);
        }
    }
}

fn check_accessibility(hwnd: HWND, language: Lang) {
    use windows::Win32::{
        System::Com::{CLSCTX_INPROC_SERVER, CoCreateInstance},
        UI::Accessibility::{CUIAutomation8, IUIAutomation, UIA_ButtonControlTypeId, UIA_EditControlTypeId},
    };
    // Read only accessible names, roles, and the Password flag. Never ask
    // the browser or WinDive's key control for a ValuePattern value.
    unsafe {
        label_accessible_controls(hwnd);
        let api: IUIAutomation = CoCreateInstance(&CUIAutomation8, None, CLSCTX_INPROC_SERVER).unwrap();
        let names = if language == Lang::Ru {
            ["Идентификатор модели ИИ", "Адрес API", "Защищённый ключ API", "Прослушать", "Переключить тему оформления", "Справка WinDive"]
        } else {
            ["AI model ID", "API address", "Protected API key", "Preview voice", "Switch app theme", "WinDive help"]
        };
        for (id, name) in [MODEL, ENDPOINT, KEY, TTS_PREVIEW, THEME_BTN, GUIDE_BTN].into_iter().zip(names) {
            let element = api.ElementFromHandle(child(hwnd, id)).unwrap();
            assert_eq!(element.CurrentName().unwrap().to_string(), name);
            let role = if is_edit(id) { UIA_EditControlTypeId } else { UIA_ButtonControlTypeId };
            assert_eq!(element.CurrentControlType().unwrap(), role);
            assert_eq!(element.CurrentIsPassword().unwrap().as_bool(), id == KEY);
        }
        let key = api.ElementFromHandle(child(hwnd, CONNECT_KEY)).unwrap();
        assert_eq!(key.CurrentName().unwrap().to_string(), if language == Lang::Ru { "Защищённый ключ API" } else { "Protected API key" });
        assert!(key.CurrentIsPassword().unwrap().as_bool());
        for id in [TTS_VOICE, QUIET, OFFLINE_TOGGLE, LANGUAGE, ROUTES, PREF_MODE, RESET_MEMORY, DIAGNOSTICS, CONNECT_GUIDE] {
            let element = api.ElementFromHandle(child(hwnd, id)).unwrap();
            assert!(!element.CurrentName().unwrap().is_empty());
            assert_eq!(element.CurrentControlType().unwrap(), UIA_ButtonControlTypeId);
        }
        eprintln!("uia_settings={language:?} named=12 key_password=true");
    }
}

#[test]
fn settings_dispatcher() {
    test_isolation::run("ui::gallery::settings_dispatcher", |_| dispatch_settings());
}

fn dispatch_settings() {
    test_isolation::enter_private_desktop();
    let _com = crate::Apartment::new().unwrap();
    let cfg = load();
    assert!(cfg.key.is_empty());
    i18n::select(Some(Lang::Ru), Some(Lang::Ru));
    use crate::settings::{self, TtsVoice};
    unsafe {
        let instance = GetModuleHandleW(None).unwrap();
        let class = w!("WinDive.Settings.Gallery");
        let wc = WNDCLASSW { lpfnWndProc: Some(wndproc), hInstance: instance.into(), lpszClassName: class, ..Default::default() };
        assert_ne!(RegisterClassW(&wc), 0);
        let h = CreateWindowExW(WINDOW_EX_STYLE(0), class, w!("WinDive settings"), WS_POPUP,
            0, 0, px(WIDTH), px(HEIGHT), None, None, Some(instance.into()), None).unwrap();
        create_controls(h).unwrap();
        fill(h, &cfg);
        page(h, true);
        check_accessibility(h, Lang::Ru);

        // Native button notifications use the same path as a click.
        assert!(settings::quiet());
        SendMessageW(h, WM_COMMAND, Some(WPARAM(QUIET as usize)), Some(LPARAM(child(h, QUIET).0 as isize)));
        assert!(!settings::quiet());
        let command = |phrase| {
            let (send, receive) = mpsc::sync_channel(1);
            *PENDING_SETTING.lock().unwrap() = Some((settings_cmd::parse(phrase).unwrap(), send));
            SendMessageW(h, SETTING_REQUEST, None, None);
            receive.recv_timeout(Duration::from_secs(1)).unwrap().unwrap()
        };
        command("тихий режим");
        assert!(settings::quiet());
        command("поставь голос два");
        assert_eq!(settings::audio().tts_voice, TtsVoice::Male);
        assert!(text(child(h, TTS_VOICE)).contains("Мужской"));
        assert!(command("какой голос выбран").contains("Мужской"));
        command("поставь голос один");
        assert_eq!(settings::audio().tts_voice, TtsVoice::Female);
        command("светлая тема");
        assert!(LIGHT_MODE.get() && load().light);
        command("тёмная тема");
        assert!(!LIGHT_MODE.get() && !load().light);
        command("язык английский");
        assert_eq!(i18n::interface(), Some(Lang::En));
        check_accessibility(h, Lang::En);
        command("язык русский");
        assert_eq!(i18n::interface(), Some(Lang::Ru));
        command("быстрый каскад");
        assert!(settings::audio().fast_live);
        command("выключи ИИ");
        assert_eq!(settings::ui_route(), 4);
        command("разреши ИИ");
        assert_eq!(settings::ui_route(), 0);
        command("выбери микрофон по умолчанию");
        assert!(settings::audio().mic.is_empty());
        assert_eq!(text(child(h, KEY)), "");
        // These are isolated fixture profiles; no provider requests are made.
        for (index, endpoint, model) in [
            (0, settings::ROUTER, settings::DEFAULT_MODEL),
            (1, "https://openrouter.ai/api/v1", "deepseek/deepseek-chat"),
            (2, "https://api.deepseek.com/v1", "deepseek-chat"),
        ] {
            connect::select_for_test(index);
            set(child(h, CONNECT_KEY), "fixture-key");
            super::command(h, CONNECT_SAVE);
            let saved = load();
            assert_eq!((saved.endpoint.as_str(), saved.model.as_str(), saved.key.as_str()), (endpoint, model, "fixture-key"));
            assert!(text(child(h, CONNECT_KEY)).is_empty());
            let route = modes::config(&saved).unwrap();
            assert_eq!((route.endpoint.as_str(), route.model.as_str()), (endpoint, model));
            assert!(modes::fast_live(&saved));
        }
        // Shortcut opens the saved provider, never the previous provider's unsaved key.
        select_provider(h, settings::GOOGLE);
        set(child(h, KEY), "different-unsaved-key");
        select_model_shortcut(h, settings::OPENROUTER, "anthropic/claude-sonnet-4.5");
        assert_eq!(text(child(h, KEY)), "fixture-key");
        assert_eq!(text(child(h, MODEL)), "anthropic/claude-sonnet-4.5");
        assert_eq!(settings::for_endpoint(settings::OPENROUTER).model, "deepseek/deepseek-chat");
        save_ui_settings(h).unwrap();
        select_provider(h, settings::GOOGLE);
        select_provider(h, settings::OPENROUTER);
        assert_eq!(text(child(h, MODEL)), "anthropic/claude-sonnet-4.5");
        // Google uses a real saved planner; Decision is a separate automatic route.
        let mut google = settings::for_endpoint(settings::GOOGLE);
        google.key = "google-fixture-key".into();
        google.model = settings::GOOGLE_MODELS[1].into();
        settings::save_from_ui(&google).unwrap();
        select_provider(h, settings::GOOGLE);
        assert_eq!(text(child(h, KEY)), "google-fixture-key");
        assert_eq!(text(child(h, MODEL)), settings::GOOGLE_MODELS[1]);
        let cfg = settings(h);
        let decision = settings::routes::Routes::load(&cfg).unwrap().router;
        assert_eq!(decision.protocol, "google-decisions");
        assert_eq!(decision.url, settings::routes::REST);
        assert_eq!(decision.resolved(&cfg).unwrap().key, "google-fixture-key");
        assert_eq!(settings::for_endpoint(settings::GOOGLE).model, settings::GOOGLE_MODELS[1]);

        // Repair an old Decision-as-planner selection in the form, without silently saving it.
        google.model = settings::DECISION.into();
        settings::save_from_ui(&google).unwrap();
        fill(h, &load());
        assert_eq!(text(child(h, MODEL)), settings::GOOGLE_MODELS[0]);
        select_provider(h, settings::GOOGLE);
        assert_eq!(text(child(h, KEY)), "google-fixture-key");
        assert_eq!(text(child(h, MODEL)), settings::GOOGLE_MODELS[0]);
        assert_eq!(settings::for_endpoint(settings::GOOGLE).model, settings::DECISION);
        save_ui_settings(h).unwrap();
        assert_eq!(settings::for_endpoint(settings::GOOGLE).model, settings::GOOGLE_MODELS[0]);
        connect::select_for_test(0);
        #[cfg(feature = "desktop-lab")]
        if let (Some(pack), Some(wavs)) = (std::env::var_os("WINDIVE_SETTINGS_QA_PACK"), std::env::var_os("WINDIVE_SETTINGS_QA_WAV")) {
            replay_settings(h, Path::new(&pack), Path::new(&wavs));
        }
        DestroyWindow(h).unwrap();
        UnregisterClassW(class, Some(instance.into())).unwrap();
    }
}

#[cfg(feature = "desktop-lab")]
fn replay_settings(hwnd: HWND, pack: &Path, wavs: &Path) {
    use crate::settings::{self, TtsVoice};
    use crate::settings_cmd::{Conversation, Page};
    let expected = [
        Setting::Voice(TtsVoice::Male), Setting::Voice(TtsVoice::Female),
        Setting::Quiet(true), Setting::Quiet(false), Setting::Conversation(Conversation::Fast),
        Setting::VoiceStatus, Setting::Spoken(true), Setting::Spoken(false),
        Setting::Theme(Some(false)), Setting::Theme(Some(true)), Setting::Offline(true), Setting::Offline(false),
        Setting::Languages(Some(Lang::En), true), Setting::Languages(Some(Lang::Ru), true),
        Setting::Page(Page::Settings), Setting::Page(Page::Minimize), Setting::Page(Page::Show),
    ];
    let paths = (1..=expected.len()).map(|i| wavs.join(format!("settings-{i:02}.wav")).into_os_string()).collect::<Vec<_>>();
    let mut applied = vec![false; expected.len()];
    crate::voice::replay_mode(pack, &paths, &AtomicBool::new(false), true, |file, text, end, _| {
        let Some(action) = crate::addressed::command(text, true).as_deref().and_then(settings_cmd::parse) else {
            eprintln!("voice_ui_sample={} recognized=false", file + 1);
            return Ok(());
        };
        if action != expected[file] {
            eprintln!("voice_ui_sample={} matched=false", file + 1);
            return Ok(());
        }
        apply_setting(hwnd, action.clone())?;
        applied[file] = match action {
            Setting::Voice(voice) => settings::audio().tts_voice == voice,
            Setting::Quiet(quiet) => settings::quiet() == quiet,
            Setting::Spoken(spoken) => settings::audio().spoken == spoken,
            Setting::Conversation(Conversation::Fast) => settings::audio().fast_live,
            Setting::Offline(offline) => (settings::ui_route() == 4) == offline,
            Setting::Languages(lang, _) => i18n::interface() == lang,
            Setting::Theme(Some(light)) => LIGHT_MODE.get() == light && load().light == light,
            Setting::Page(Page::Settings) => PREFS.get(),
            Setting::Page(Page::Show) => unsafe { IsWindowVisible(hwnd).as_bool() && !IsIconic(hwnd).as_bool() },
            Setting::Page(Page::Minimize) => unsafe { IsIconic(hwnd).as_bool() },
            Setting::VoiceStatus => settings::audio().tts_voice == TtsVoice::Female,
            _ => false,
        };
        eprintln!("voice_ui_sample={} verified={} local_ms={}", file + 1, applied[file], end.elapsed().as_millis());
        Ok(())
    }).unwrap();
    let passed = applied.iter().filter(|&&ok| ok).count();
    eprintln!("voice_ui_verified={passed}/{} model_cloud_calls=0", applied.len());
    assert!(applied.iter().all(|&ok| ok), "At least one local voice action was not confirmed");
}

fn frame(hwnd: HWND, output: &Path) {
    fs::write(output,pixels(hwnd)).unwrap();
}
fn pixels(hwnd:HWND)->Vec<u8> {
    let (width, height) = (px(WIDTH), px(HEIGHT));
    let info = BITMAPINFO {
        bmiHeader: BITMAPINFOHEADER {
            biSize: size_of::<BITMAPINFOHEADER>() as u32,
            biWidth: width,
            biHeight: -height,
            biPlanes: 1,
            biBitCount: 32,
            biCompression: BI_RGB.0,
            ..Default::default()
        },
        ..Default::default()
    };
    // SAFETY: draw into an owned, top-down DIB. Flush before reading and
    // deselect it before releasing the bitmap and memory DC.
    unsafe {
        assert!(!IsWindowVisible(hwnd).as_bool());
        assert!(text(child(hwnd, KEY)).is_empty());
        let mut bits = std::ptr::null_mut();
        let bitmap = CreateDIBSection(None, &info, DIB_RGB_COLORS, &mut bits, None, 0).unwrap();
        let dc = CreateCompatibleDC(None);
        let old = SelectObject(dc, bitmap.into());
        paint_surface(dc, &rect([0, 0, WIDTH, HEIGHT]));
        for &(id, _, area) in CONTROLS {
            if !visible(id, PREFS.get()) {
                continue;
            }
            let [x, y, w, h] = control_bounds(id, page_bounds(id, area, PREFS.get()));
            let ctrl = child(hwnd, id);
            let save = SaveDC(dc);
            assert_ne!(save, 0);
            assert!(SetViewportOrgEx(dc, px(x), px(y), None).as_bool());
            IntersectClipRect(dc, 0, 0, px(w), px(h));
            // No editable user content is allowed on a published screen.
            if is_edit(id) {
                match id {
                    ENDPOINT => assert!(text(ctrl)==crate::settings::ROUTER),
                    MODEL => assert!(text(ctrl)==crate::settings::DEFAULT_MODEL),
                    _ => assert!(text(ctrl).is_empty()),
                }
            }
            SendMessageW(ctrl, WM_PRINTCLIENT, Some(WPARAM(dc.0 as usize)), None);
            assert!(RestoreDC(dc, save).as_bool());
        }
        if ANSWER_VISIBLE.get() {
            let r = rect(ANSWER_AREA);
            let save = SaveDC(dc);
            assert_ne!(save, 0);
            assert!(SetViewportOrgEx(dc, r.left, r.top, None).as_bool());
            IntersectClipRect(dc, 0, 0, r.right-r.left, r.bottom-r.top);
            SendMessageW(child(hwnd, ANSWER_VIEW), WM_PRINTCLIENT, Some(WPARAM(dc.0 as usize)), None);
            assert!(RestoreDC(dc, save).as_bool());
        }
        assert!(GdiFlush().as_bool());
        let pixels = std::slice::from_raw_parts(bits.cast::<u8>(), (width * height * 4) as usize);
        let out=pixels.to_vec();
        SelectObject(dc, old);
        assert!(DeleteObject(bitmap.into()).as_bool());
        assert!(DeleteDC(dc).as_bool());
        out
    }
}
