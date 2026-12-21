//! Render only WinDive's own client area in a private test process.
//! No desktop DC, tray registration, hotkeys, update check or voice workers.
use super::*;
use std::{fs, path::Path};

#[test]
#[ignore = "Run via packaging/gallery.ps1 in an isolated process"]
fn release_gallery() {
    let dir = std::env::var_os("WINDIVE_GALLERY").expect("Run packaging/gallery.ps1");
    let dir = Path::new(&dir);
    assert!(dir.is_absolute());
    assert_eq!(std::env::var_os("LOCALAPPDATA").unwrap(), dir.join("empty"));
    assert!(!dir.join("empty").exists());
    let cfg = load();
    assert!(cfg.key.is_empty() && cfg.speech.starts_with(dir.to_str().unwrap()));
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
                if let Some(dest) = std::env::var_os("WINDIVE_GALLERY_ANSWER") {
                    fs::write(dest, shown).unwrap();
                }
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

            frame(h, &dir.join(format!("{}-settings.bgr", lang.code())));
            if lang==Lang::Ru && let Some(out)=std::env::var_os("WINDIVE_UI_SHOWCASE"){
                let mut panels=Vec::new();
                for dpi in [96,120,144,192] {
                    DPI.set(dpi);
                    let old=THEME.replace(Theme::new(palette()));
                    for &(id,_,area) in CONTROLS{
                        let [x,y,w,height]=control_bounds(id,area);
                        let ctrl=child(h,id);
                        SendMessageW(ctrl,WM_SETFONT,Some(WPARAM(THEME.with_borrow(|t|t.fonts[1].0 as usize))),None);
                        MoveWindow(ctrl,px(x),px(y),px(w),px(height),false).unwrap();
                    }
                    layout_answer(h);
                    drop(old);
                    mark::reload(h);
                    for light in [false,true] {
                        apply_theme(h,light);
                        page(h,false);
                        status(h,bi("Ready", "Готов к работе"),false);
                        let home=pixels(h);
                        command(h,TAB);
                        assert!(PREFS.get());
                        let settings=pixels(h);
                        if dpi==120 {panels.extend([home,settings]);}
                        command(h,TAB);
                    }
                }
                assert_eq!(panels.len(),4);
                crate::overlay::ui_sheet(Path::new(&out),&panels,(WIDTH*120+48)/96,(HEIGHT*120+48)/96).unwrap();
            }
            DestroyWindow(h).unwrap();
        }
        UnregisterClassW(class, Some(instance.into())).unwrap();
    }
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
            let [x, y, w, h] = control_bounds(id, area);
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
