use super::*;
use windows::Win32::{Graphics::Dwm::DwmFlush, System::Threading::*};

const ANSWER_SCALES: [f32; 2] = [1., 1.5];

fn answer_frame(text: &str, lang: Lang, scale: f32, width: i32) -> Surface {
    Surface::bubble(text, Kind::Answer, lang, scale, width, 1., 0.).unwrap()
}

#[test]
fn drag_shares_the_anchor_without_restore_stop_or_quit() {
    let origin=POINT{x:300,y:20};
    let press=Press{
        cursor:POINT{x:315,y:38},anchor:origin,dpi:1.,
        action:crate::ui::RESTORE_MAIN,dragged:false,last:None
    };
    let click=press.drag(POINT{x:317,y:40});
    assert!(click.last.is_none() && click.released(crate::ui::RESTORE_MAIN));
    let drag=press.drag(POINT{x:90,y:240});
    assert_eq!(drag.last,Some(POINT{x:75,y:222}));
    for action in [crate::ui::RESTORE_MAIN,END_SESSION,POWER] {
        assert!(!drag.released(action));
    }
    let grip=Press{action:0,..press};
    assert_eq!(grip.drag(POINT{x:90,y:240}).last,drag.last);
    assert!(!grip.released(crate::ui::RESTORE_MAIN));
    for action in [END_SESSION,POWER] {
        let button=Press{action,..press};
        assert!(button.drag(POINT::default()).last.is_none());
        assert!(button.released(action));
        assert!(!button.released(control_action(-1,ribbon::WIDTH)));
        assert!(!button.released(control_action(ribbon::WIDTH,ribbon::WIDTH)));
        assert!(!button.released(if action==END_SESSION {POWER} else {END_SESSION}));
    }
}

#[test]
fn message_grip_stays_small_at_fractional_dpi() {
    let _runtime=render::Runtime::start().unwrap();
    for scale in [1.,1.25,1.5,2.] {
        let frame=Surface::bubble("A readable answer",Kind::Answer,Lang::En,scale,1000,1.,0.).unwrap();
        let alpha=|x:i32,y:i32| frame.bytes()[((y*frame.size.cx+x)*4+3) as usize];
        // Layered hit testing uses alpha: the former grip point is still on the
        // draggable body, while the transparent corner passes through.
        assert!(alpha((34.*scale).round() as i32,(31.*scale).round() as i32)>0);
        assert_eq!(alpha(0,0),0);
        let anchor=POINT{x:-500,y:100};
        let start=POINT{x:-480,y:120};
        let press=Press{cursor:start,anchor,dpi:scale,action:0,dragged:false,last:None};
        let delta=(5.*scale).ceil() as i32;
        assert_eq!(press.drag(POINT{x:start.x+delta,y:start.y}).last,Some(POINT{x:anchor.x+delta,y:anchor.y}));
    }
}

#[test]
fn saved_anchor_clamps_and_survives_layout_changes() {
    let work=RECT{left:-1400,top:-900,right:0,bottom:0};
    for scale in [1.,1.5,2.] {
        let inset=(RIBBON_INSET*scale).round() as i32;
        let width=(ribbon::WIDTH as f32*scale).ceil() as i32;
        let height=(PAIR_HEIGHT*scale).ceil() as i32;
        let point=clamp_anchor(work,POINT{x:200,y:500},width,height,inset);
        let origin=POINT{x:point.x-width/2,y:point.y-inset};
        assert_eq!(origin,bounded(work,width,height,origin));
        assert_eq!(clamp_anchor(work,point,width,height,inset),point);
        assert_eq!(pair_position(work,origin,width,scale,None),origin);
        let message=message_position(work,origin,width,(500.*scale) as i32,scale);
        assert!(message.y+(180.*scale) as i32<=work.bottom);
    }
}

#[test]
fn preview_cancel_drop_and_reset_do_not_write_the_profile() {
    let saved=POINT{x:-500,y:80};
    let preview=POINT{x:-1200,y:400};
    let mut anchors=Anchors{generation:4,saved:Some(saved)};
    let mut writes=Vec::new();
    assert_eq!(anchors.position(Some(preview)),Some(preview));
    assert_eq!(anchors.position(None),Some(saved)); // cancel
    assert!(!anchors.refresh(4,||panic!("unchanged generation must not load")));
    anchors.drop_at(preview,|p|writes.push(p));
    assert_eq!(writes,vec![preview]);
    assert_eq!(anchors.position(None),Some(preview));
    assert!(anchors.refresh(5,||None)); // reset during a drag invalidates its preview
    assert_eq!(anchors.position(None),None);
    assert_eq!(writes,vec![preview]);
}

#[test]
fn multiline_answers_have_no_corner_wave_at_100_and_150_percent() {
    let _runtime=render::Runtime::start().unwrap();
    for scale in ANSWER_SCALES {
        let mut previous=0;
        for lines in 3..=5 {
            let text=(0..lines).map(|_|"A short readable line.").collect::<Vec<_>>().join("\n");
            let frame=answer_frame(&text, Lang::En, scale, 1000);
            assert!(frame.size.cy>previous);
            previous=frame.size.cy;
            let mut rows=0;
            let mut last=false;
            for row in frame.bytes().chunks_exact(frame.size.cx as usize*4) {
                let ink=row.as_chunks::<4>().0.iter().any(|p|p[0]>180 && p[1]>180 && p[2]>180 && p[3]>230);
                if ink && !last { rows+=1; }
                last=ink;
                assert!(!row.as_chunks::<4>().0.iter().any(|p|p[2]>100 && p[2]>p[1].saturating_mul(2) && p[2]>p[0].saturating_mul(2)));
            }
            assert!(rows>=lines,"missing text lines at scale {scale}: {rows}/{lines}");
        }
    }
}

#[test]
fn showcase_answers_use_real_wrapping() {
    let _runtime=render::Runtime::start().unwrap();
    for (lang,answers) in [(Lang::En,&render::showcase::ANSWERS_EN),(Lang::Ru,&render::showcase::ANSWERS_RU)] {
        for (index,text) in answers.iter().enumerate() {
            assert_eq!(*text,text.split_whitespace().collect::<Vec<_>>().join(" "));
            for scale in ANSWER_SCALES {
                let frame=answer_frame(text, lang, scale, (540. * scale) as i32);
                let expected=((66.+(index as f32+2.)*21.)*scale).round() as i32;
                assert_eq!(frame.size.cy,expected,"{lang:?} at {scale}: {text}");
            }
        }
    }
}

#[test]
fn mode_changes_wait_for_the_button_release_but_shutdown_never_waits() {
    for (old,new) in [(1,7),(7,2),(7,3),(7,8),(3,5)] {
        assert!(!refresh_strip(new,old,true));
        assert!(refresh_strip(new,old,false));
        assert!(refresh_strip(0,old,true));
    }
}

#[test]
fn caption_moves_the_pair_together_without_changing_its_center() {
    let work=RECT{left:0,top:0,right:1920,bottom:1140};
    let title=RECT{left:577,top:177,right:1343,bottom:215};
    let origin=POINT{x:1160,y:15};
    let safe=pair_position(work,origin,390,1.25,Some(title));
    assert_eq!(safe,POINT{x:origin.x,y:title.bottom});
    for width in [150,430,655] {
        let p=message_position(work,safe,390,width,1.25);
        assert_eq!(p.x+width/2,safe.x+195);
        let visible_top=p.y+(render::BUBBLE_INSET*1.25).round() as i32;
        let strip_bottom=safe.y+(ribbon::BODY_BOTTOM*1.25).round() as i32;
        assert_eq!(visible_top-strip_bottom,10);
    }
}

#[test]
fn strip_and_message_avoid_calculator_and_fit_after_drag() {
    for scale in [1.,1.25,1.5,2.] {
        let px=|v:f32|(v*scale).round() as i32;
        let work=RECT{left:-px(1500.),top:-px(900.),right:0,bottom:0};
        let calc=RECT{left:-px(940.),top:work.top,right:-px(560.),bottom:-px(180.)};
        let w=px(ribbon::WIDTH as f32);
        let h=px(ribbon::HEIGHT as f32);
        let (mw,mh)=(px(524.),px(180.));
        let start=auto_position(work,Some(calc),w,h,scale);
        let safe=pair_position(work,start,w,scale,None);
        let p=message_position(work,safe,w,mw,scale);
        assert!(safe.x+w<calc.left || safe.x>calc.right);
        assert!(p.x+mw<=calc.left || p.x>=calc.right);
        let bottom=pair_position(work,POINT{x:100,y:100},w,scale,None);
        let p=message_position(work,bottom,w,mw,scale);
        assert!(p.y+mh<=work.bottom);
        assert_eq!(p.x+mw,work.right);
        assert_eq!(p.y+px(render::BUBBLE_INSET)-bottom.y-px(ribbon::BODY_BOTTOM),px(RIBBON_GAP));
        assert_eq!(auto_position(work,Some(work),w,h,scale),auto_position(work,None,w,h,scale));
    }
}

#[test]
fn meter_animates_only_the_microphone_at_any_scale() {
    let _runtime = render::Runtime::start().unwrap();
    for dpi in [100, 125, 150, 175, 200, 225, 250] {
        let scale = dpi as f32 / 100.;
        let rest = Surface::controls(2, Lang::Ru, scale).unwrap();
        let active = Surface::meter(2, Lang::Ru, scale, 10, 0.8).unwrap();
        assert_eq!(rest.size, active.size);
        assert_ne!(rest.bytes(), active.bytes());
        let row = rest.size.cx as usize * 4;
        let controls = (75. * scale).ceil() as usize * 4;
        for (a,b) in rest.bytes().chunks_exact(row).zip(active.bytes().chunks_exact(row)) {
            assert!(a[controls..] == b[controls..]);
        }
    }
}

#[test]
fn premultiplied_surfaces() {
    let _runtime = render::Runtime::start().unwrap();
    for dpi in [100, 125, 150, 175, 200, 225, 250] {
        let s = dpi as f32 / 100.;
        for (name, frame) in [
            ("controls", Surface::controls(2,Lang::Ru,s).unwrap()),
            ("commands", Surface::controls(3,Lang::Ru,s).unwrap()),
            ("live", Surface::controls(8,Lang::Ru,s).unwrap()),
            ("choose", Surface::controls(7,Lang::Ru,s).unwrap()),
            ("choosehint", Surface::bubble("Скажите один режим и сделайте паузу.\nДиктовка   ·   Управление   ·   Живой разговор",Kind::Coach,Lang::Ru,s,2000,1.,0.).unwrap()),
            ("speaking", Surface::meter(2,Lang::Ru,s,10,0.8).unwrap()),
            (
                "idle",
                Surface::bubble("", Kind::Idle, Lang::Ru, s, 2000, 0., 0.).unwrap(),
            ),
            (
                "active",
                Surface::bubble("", Kind::Listening, Lang::Ru, s, 2000, 0., 1.).unwrap(),
            ),
            (
                "thinking",
                Surface::bubble("", Kind::Thinking, Lang::Ru, s, 2000, 0., 0.7).unwrap(),
            ),
            (
                "done",
                Surface::bubble("1,2 с", Kind::Done, Lang::Ru, s, 2000, 1., 0.).unwrap(),
            ),
            (
                "status",
                Surface::bubble("Нажимаю «Поиск»…", Kind::Status, Lang::Ru, s, 2000, 1., 0.).unwrap(),
            ),
            (
                "answer",
                Surface::bubble(
                    "Поле поиска находится в верхней части окна. Введите название приложения и нажмите Enter.",
                    Kind::Answer,
                    Lang::Ru,
                    s,
                    2000,
                    1.,
                    0.,
                )
                .unwrap(),
            ),
            (
                "rect",
                Surface::mark(Mark::Rect([0, 0, (144. * s) as i32, (32. * s) as i32]), s)
                    .unwrap()
                    .1,
            ),
            ("topic", Surface::bubble("Проверка профиля",Kind::Topic(Instant::now()),Lang::Ru,s,2000,1.,0.5).unwrap()),
            ("caption",Surface::annotated(Mark::Arrow(400,400),s,"Откройте список",RECT{left:0,top:0,right:960,bottom:800}).unwrap().1),
            ("ring", Surface::mark(Mark::Ring(0, 0), s).unwrap().1),
            ("arrow", Surface::mark(Mark::Arrow(0, 0), s).unwrap().1),
        ] {
            let mut levels = [false; 256];
            for p in frame.bytes().as_chunks::<4>().0 {
                assert!(p[..3].iter().all(|&v| v <= p[3]));
                levels[p[3] as usize] = true;
            }
            assert!(levels[0] && levels[245..].iter().any(|&v| v) && levels.iter().filter(|&&v| v).count() > 10);
            if let Some(dir) = std::env::var_os("WINDIVE_RENDER_DUMP") {
                let path = std::path::PathBuf::from(dir)
                    .join(format!("{dpi}-{name}-{}-{}.bgra", frame.size.cx, frame.size.cy));
                std::fs::write(path, frame.bytes()).unwrap();
            }
        }
    }
}

struct Backdrop(HWND);
impl Drop for Backdrop {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}
fn resources() -> (u32, u32) {
    unsafe {
        (
            GetGuiResources(GetCurrentProcess(), GR_GDIOBJECTS),
            GetGuiResources(GetCurrentProcess(), GR_USEROBJECTS),
        )
    }
}

#[test]
#[ignore = "requires an unlocked interactive Windows desktop"]
fn two_layers_on_desktop() {
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
        let _runtime = render::Runtime::start().unwrap();
        let front = GetForegroundWindow();
        assert!(!front.is_invalid());
        let mut status = Status {
            owner: front.0 as isize,

            physical: user_input_count(),
            input: None,
            label: "Проверка…".into(),
            target: None,
            at: Instant::now(),
            anchor: None,
            kind: Kind::Status,
        };
        let (pos, image) = capsule(&status, 1., 0.).unwrap();
        let (width, height) = (image.size.cx, image.size.cy + 82);
        let start = pos;
        let (work, dpi) = monitor(POINT::default()).unwrap();
        assert_eq!(pos.y, work.top + (10. * dpi) as i32);
        let x = pos.x + width / 2;
        assert!((x - (work.left + work.right) / 2).abs() <= 1);
        let y = pos.y + height - 41;
        let test = Backdrop(
            CreateWindowExW(
                WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                w!("STATIC"),
                None,
                WS_POPUP | WINDOW_STYLE(0x0106), /* SS_NOTIFY | SS_WHITERECT */
                start.x,
                start.y,
                width,
                height,
                None,
                None,
                None,
                None,
            )
            .unwrap(),
        );
        let _ = ShowWindow(test.0, SW_SHOWNOACTIVATE);
        let _ = UpdateWindow(test.0);
        let capture = || {
            DwmFlush().unwrap();
            DwmFlush().unwrap();
            Surface::sample(start, width, height)
        };
        let before = capture();
        assert!(
            before
                .as_chunks::<4>().0
                .iter()
                .filter(|p| p[0] > 230 && p[1] > 230 && p[2] > 230)
                .count()
                > before.len() / 5
        );
        assert_eq!(
            WindowFromPoint(POINT { x, y }),
            test.0,
            "backdrop must receive hit tests"
        );
        let mut bar = Popup::new(w!("WinDive.ActionOverlay")).unwrap();
        let mut mark = Popup::new(w!("WinDive.TargetOverlay")).unwrap();
        bar.replace(Some((pos, image)));
        mark.replace(Some(
            Surface::mark(Mark::Rect([x - 70, y - 14, x + 70, y + 14]), 1.).unwrap(),
        ));
        let check = |popup: &Popup, pt: POINT| {
            assert!(excluded(popup.h) && IsWindowVisible(popup.h).as_bool());
            assert_eq!(GetWindowLongW(popup.h, GWL_EXSTYLE) as u32 & FLAGS.0, FLAGS.0);
            assert_eq!(WindowFromPoint(pt), test.0);
            assert_eq!(GetForegroundWindow(), front);
            let diff = before.iter().zip(capture()).filter(|(a, b)| **a != *b).count();
            println!(
                "WDA=0x11 visible=true focus=true clickthrough=true bytes={} diff={diff}",
                before.len()
            );
            assert_eq!(diff, 0);
        };
        bar.present(0, 0, 255).unwrap();
        check(&bar, POINT { x, y: pos.y + 32 });
        mark.present(0, 0, 255).unwrap();
        check(&mark, POINT { x, y: y - 17 });
        let base = resources();
        for i in 0..200 {
            mark.replace(Some(if i%5==0 {
                Surface::animated(Mark::Drag((x-45,y),(x+48,y+13)),dpi,"Тяну",work,304).unwrap()
            }else if i%2==0 {
                Surface::annotated(Mark::Arrow(x,y),dpi,"Откройте список",work).unwrap()
            }else{Surface::mark(Mark::Ring(x,y),1.).unwrap()}));
            mark.present(i % 2, 0, 255).unwrap();
            status.kind = [Kind::Listening,Kind::Thinking,Kind::Answer,Kind::Status,Kind::Topic(Instant::now())][i as usize % 5];
            bar.replace(capsule(&status, (i % 10) as f32 / 9., 0.));
            bar.present(0, 0, 255).unwrap();
        }
        println!("GDI/USER before={base:?} after={:?}", resources());
        assert_eq!(base, resources());
        bar.clear();
        check(&mark, POINT { x: x + 15, y });
        mark.clear();
        let mut message=Popup::message(w!("WinDive.TestDraggableMessage")).unwrap();
        message.replace(capsule(&status,1.,0.));
        message.present(0,0,255).unwrap();
        let point=POINT{x:start.x+width/2,y:start.y+(31.*dpi) as i32};
        assert!(excluded(message.h));
        assert_eq!(WindowFromPoint(point),message.h);
        assert_eq!(GetForegroundWindow(),front);
        assert_eq!(gesture_proc(message.h,WM_MOUSEACTIVATE,WPARAM(0),LPARAM(0),false).0,MA_NOACTIVATE as isize);
        assert!(before == capture());
        let original=cursor().unwrap();
        VISIBLE_ANCHOR.set(POINT{x:400,y:200});
        SetCursorPos(point.x,point.y).unwrap();
        gesture_proc(message.h,WM_LBUTTONDOWN,WPARAM(0),LPARAM(0),false);
        assert!(PRESS.get().is_some());
        gesture_proc(message.h,WM_CAPTURECHANGED,WPARAM(0),LPARAM(0),false);
        assert!(PRESS.get().is_some());
        SetCursorPos(point.x+60,point.y+45).unwrap();
        gesture_proc(message.h,WM_LBUTTONUP,WPARAM(0),LPARAM(0),false);
        assert_eq!(DROPPED.take(),Some(POINT{x:460,y:245}));
        SetCursorPos(original.x,original.y).unwrap();
        assert_eq!(GetForegroundWindow(),front);
        message.clear();
        assert_eq!(WindowFromPoint(point),test.0);
    }
}

#[test]
fn localized_capsules() {
    let _runtime = render::Runtime::start().unwrap();
    for lang in i18n::ALL {
        let text = format!("{}  ·  {}", lang.name(), i18n::tr(lang, Key::Listening));
        let frame = Surface::bubble(&text, Kind::Status, lang, 1.5, 1000, 1., 0.).unwrap();
        assert!(frame.bytes().as_chunks::<4>().0.iter().filter(|p| p[0] > 160).count() > 120);
        if let Some(dir) = std::env::var_os("WINDIVE_RENDER_DUMP") {
            let path =
                std::path::PathBuf::from(dir).join(format!("{}-{}-{}.bgra", lang.code(), frame.size.cx, frame.size.cy));
            std::fs::write(path, frame.bytes()).unwrap();
        }
    }
}

#[test]
fn render_pngs() {
    let dir = crate::clipboard::test_isolation::Scratch::new();
    for (percent, width, height) in [(100, 1160u32, 1040u32), (150, 1740, 1560)] {
        let path = dir.path().join(format!("overlay-{percent}.png"));
        render::showcase::live(&path, percent).expect("GDI+ overlay PNG");
        let png = std::fs::read(path).unwrap();
        assert!(png.len() > 33, "empty PNG at {percent}%");
        assert_eq!(&png[..16], b"\x89PNG\r\n\x1a\n\0\0\0\x0dIHDR");
        assert_eq!(&png[16..20], &width.to_be_bytes());
        assert_eq!(&png[20..24], &height.to_be_bytes());
        assert!(png.ends_with(b"\0\0\0\0IEND\xaeB`\x82"));
    }
}

#[test]
fn showcase() {
    if let Some(path) = std::env::var_os("WINDIVE_SHOWCASE") {
        render::showcase::draw(std::path::Path::new(&path)).expect("GDI+ overlay PNG");
    }
    if let Some(dir) = std::env::var_os("WINDIVE_SHOWCASE_DPI_DIR") {
        for percent in [100,125,150,200] {
            let path = std::path::Path::new(&dir).join(format!("overlay-{percent}.png"));
            render::showcase::live(&path,percent).expect("GDI+ live overlay PNG");
        }
    }
}

#[test]
fn progress_grows_at_fixed_origin_without_repositioning_the_target() {
    let _runtime=render::Runtime::start().unwrap();
    let work=RECT{left:-800,top:0,right:0,bottom:640};
    for mark in [Mark::Arrow(-6,8),Mark::Rect([-420,96,-140,136]),Mark::Ring(-40,628)] {
        let mut last=None;
        let mut count=0;
        for ms in [0,48,104,184,244,304] {
            let (point,frame)=Surface::animated(mark,1.5,"Here",work,ms).unwrap();
            let next=frame.bytes().as_chunks::<4>().0.iter().map(|p|u64::from(p[3])).sum::<u64>();
            assert!(next>count || ms==0 && next==0);
            count=next;
            let bounds=(point.x,point.y,frame.size.cx,frame.size.cy);
            assert_eq!(*last.get_or_insert(bounds), bounds);
        }
    }
}

#[test]
fn mixed_dpi_drag_progress_and_negative_origin() {
    let _runtime=render::Runtime::start().unwrap();
    for scale in [1.,1.25,1.5,2.] {
        let work=RECT{left:-1500,top:-900,right:-20,bottom:-10};
        for t in [16,72,142,304] {
            let (pos,img)=Surface::animated(Mark::Drag((-300,-140),(-680,-357)),scale,"Рисую",work,t).unwrap();
            assert!(pos.x>=work.left && pos.y>=work.top && pos.x+img.size.cx<=work.right && pos.y+img.size.cy<=work.bottom);
            assert!(img.bytes().as_chunks::<4>().0.iter().any(|p|p[3]>80));
        }
        let (pos,img)=Surface::flight(POINT{x:-710,y:-260},POINT{x:-300,y:-140},scale,71).unwrap();
        assert_eq!(pos.x+img.size.cx/2,-505);
        assert_eq!(pos.y+img.size.cy/2,-200);
        for opacity in [0.,0.5,1.] {
            let bubble=Surface::progress_bubble("Проверяю",Kind::Topic(Instant::now()),Lang::Ru,scale,720,(1.,0.5),("Шаг 2 · Ищу статью",opacity)).unwrap();
            assert!(bubble.size.cx<=720);
            assert!(bubble.bytes().as_chunks::<4>().0.iter().all(|p|p[..3].iter().all(|&v|v<=p[3])));
        }
    }
}

#[test]
fn reading_time_counts_characters_and_coach_waits_for_the_user() {
    assert_eq!(Kind::Coach.lifetime(""), u128::MAX);
    assert_eq!(Kind::Status.lifetime(""), 4500);
    assert_eq!(Kind::Done.lifetime(""), 3300);
    assert_eq!(Kind::Answer.lifetime("Привет"), 5360);
    assert_eq!(Kind::Answer.lifetime(&"字".repeat(320)), 14000);
}
