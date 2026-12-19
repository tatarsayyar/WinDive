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
            command(h, SETUP_BTN);
            frame(h, &dir.join(format!("{}-setup.bgr", lang.code())));
            command(h, OPEN_HOME);
            command(h, TAB);
            command(h, PLAN);
            frame(h, &dir.join(format!("{}-settings.bgr", lang.code())));
            DestroyWindow(h).unwrap();
        }
        UnregisterClassW(class, Some(instance.into())).unwrap();
    }
}

fn frame(hwnd: HWND, output: &Path) {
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
                assert!(text(ctrl).is_empty());
            }
            SendMessageW(ctrl, WM_PRINTCLIENT, Some(WPARAM(dc.0 as usize)), None);
            assert!(RestoreDC(dc, save).as_bool());
        }
        assert!(GdiFlush().as_bool());
        let pixels = std::slice::from_raw_parts(bits.cast::<u8>(), (width * height * 4) as usize);
        let write = fs::write(output, pixels);
        SelectObject(dc, old);
        assert!(DeleteObject(bitmap.into()).as_bool());
        assert!(DeleteDC(dc).as_bool());
        write.unwrap();
    }
}
