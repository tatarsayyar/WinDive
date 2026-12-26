use super::*;
use crate::platform::win::{monitor, probe};
use std::time::Instant;
use windows::Win32::{
    Foundation::POINT,
    UI::WindowsAndMessaging::{GA_ROOT, GetAncestor, WindowFromPoint},
};

fn integer(a: &Value) -> Result<i32, String> {
    a.as_i64()
        .and_then(|x| i32::try_from(x).ok())
        .ok_or_else(|| "integer required".into())
}
fn point(x: &Value, y: &Value) -> Result<POINT, String> {
    Ok(POINT {
        x: integer(x)?,
        y: integer(y)?,
    })
}
fn hit(hwnd: isize, p: POINT) -> bool {
    unsafe { GetAncestor(WindowFromPoint(p), GA_ROOT) == probe::hwnd(hwnd) }
}

pub(crate) fn windows() -> Value {
    let mut list = window::WindowRegistry::read().context("");
    if let Some(items) = list.as_array_mut() {
        for w in items {
            w.as_object_mut().unwrap().remove("title");
        }
    }
    list
}

impl Drive {
    pub(crate) fn bridge_steps(&mut self, args: &Value) -> Value {
        let mut count = 0;
        let _motion = monitor::watch_motion();
        let deadline = Instant::now() + Duration::from_secs(45);
        let before = monitor::user_input_count();
        let owner = crate::scene::window();
        let outcome = (|| -> Result<(), String> {
            let steps = args["steps"]
                .as_array()
                .filter(|a| (1..=32).contains(&a.len()))
                .ok_or("steps")?;
            if owner == 0 || args.get("hwnd").is_some_and(|v| v.as_i64() != Some(owner as i64)) {
                return Err("foreground".into());
            }
            for step in steps {
                self.check(true)?;
                if Instant::now() > deadline {
                    return Err("timeout".into());
                }
                if crate::scene::window() != owner || before != monitor::user_input_count() {
                    return Err("takeover".into());
                }
                let kind = step["action"].as_str().ok_or("action")?;
                if matches!(kind, "open" | "focus_window") {
                    if steps.len() != 1 {
                        return Err("separate window change".into());
                    }
                    let name = step["exe"]
                        .as_str()
                        .filter(|n| !n.is_empty() && n.chars().all(|c| c.is_alphanumeric() || " ._-".contains(c)))
                        .ok_or("exe")?;
                    if kind == "focus_window" {
                        self.window_tool(&window::WindowRegistry::read(), kind, name, name)?;
                    } else {
                        self.execute(&action("open", name), [0.; 4])?;
                    }
                    count += 1;
                    continue;
                }
                if !crate::duplex::bridge_safe(owner) {
                    return Err("protected".into());
                }
                match kind {
                    "click" | "double_click" | "right_click" => {
                        let p = point(&step["x"], &step["y"])?;
                        let allowed = match args["tray_target"].as_i64() {
                            Some(h) => steps.len() == 1 && args["hwnd"] == owner as i64
                                && crate::panorama::tray_hit(h as isize,p),
                            None => hit(owner, p),
                        };
                        if !allowed {
                            return Err("target".into());
                        }
                        self.execute(&json!({"action":kind,"x":0,"y":0}), [p.x.into(), p.y.into(), 1., 1.])?;
                    }
                    "type_text" => {
                        let s = step["text"]
                            .as_str()
                            .filter(|s| !s.is_empty() && s.len() <= 8192 && !private_text(s))
                            .ok_or("text")?;
                        self.execute(&action("type", s), [0.; 4])?;
                    }
                    "scroll" => self.execute(&action(kind, &integer(&step["dy"])?.to_string()), [0.; 4])?,
                    "press" => {
                        let key = step["key"].as_str().ok_or("key")?;
                        self.execute(&action("press", key), [0.; 4])?;
                    }
                    "press_hold" => {
                        let ms = integer(&step["ms"])?;
                        let key = step["key"].as_str().ok_or("key")?;
                        if !(1..=5000).contains(&ms) || key.contains('+') {
                            return Err("hold".into());
                        }
                        let ev = events(&action("press", key), [0.; 4])?;
                        self.input.post(&ev[..1])?;
                        let t = Instant::now();
                        while t.elapsed() < Duration::from_millis(ms as u64) {
                            self.check(true)?;
                            if crate::scene::window() != owner {
                                return Err("focus".into());
                            }
                            std::thread::sleep(Duration::from_millis(2));
                        }
                        self.input.release_all()?;
                    }
                    "drag" | "strokes" => {
                        let _precision = monitor::precision();
                        let lines = if kind == "drag" {
                            json!([[[step["x"], step["y"]], [step["x2"], step["y2"]]]])
                        } else {
                            step["strokes"].clone()
                        };
                        let lines = lines
                            .as_array()
                            .filter(|v| (1..=60).contains(&v.len()))
                            .ok_or("stroke count")?;
                        let mut paths = Vec::new();
                        let mut total = 0;
                        for line in lines {
                            let mut path = Vec::new();
                            for xy in line.as_array().filter(|v| v.len() >= 2).ok_or("stroke")? {
                                let p = point(&xy[0], &xy[1])?;
                                if !hit(owner, p) {
                                    return Err("outside".into());
                                }
                                total += 1;
                                if total > 3000 {
                                    return Err("points".into());
                                }
                                path.push(p);
                            }
                            paths.push(path);
                        }
                        let spacing = if crate::voice::session_rdp() { 12 } else { 4 };
                        for path in paths {
                            self.check(true)?;
                            let a = path[0];
                            if crate::scene::window() != owner || !hit(owner, a) {
                                return Err("focus".into());
                            }
                            self.input.pencil_move(a.x, a.y)?;
                            self.wait(20)?;
                            self.check(true)?;
                            if crate::scene::window()!=owner || !hit(owner,a){return Err("focus".into());}
                            self.input.post(&[E::MouseDown { button: Button::Left }])?;
                            for pair in path.windows(2) {
                                let (a, b) = (pair[0], pair[1]);
                                let n = a.x.abs_diff(b.x).max(a.y.abs_diff(b.y)).div_ceil(spacing).max(1) as i32;
                                for i in 1..=n {
                                    self.check(true)?;
                                    if Instant::now() > deadline {
                                        return Err("timeout".into());
                                    }
                                    let p = POINT {
                                        x: a.x + (b.x - a.x) * i / n,
                                        y: a.y + (b.y - a.y) * i / n,
                                    };
                                    if crate::scene::window() != owner || !hit(owner, p) {
                                        return Err("focus".into());
                                    }
                                    self.input.pencil_move(p.x, p.y)?;
                                    std::thread::sleep(Duration::from_millis(2));
                                }
                            }
                            self.input.release_all()?;
                            // Drawing surfaces can sample the current cursor while
                            // processing button-up. Wait for capture to return before
                            // moving the pointer to a disconnected stroke.
                            if kind == "strokes" {
                                self.wait(24)?;
                                let mut info = windows::Win32::UI::WindowsAndMessaging::GUITHREADINFO::default();
                                info.cbSize = std::mem::size_of_val(&info) as u32;
                                for _ in 0..12 {
                                    unsafe { windows::Win32::UI::WindowsAndMessaging::GetGUIThreadInfo(0, &mut info) }
                                        .map_err(|_|"capture")?;
                                    if info.hwndCapture.is_invalid() { break; }
                                    self.wait(10)?;
                                }
                                if !info.hwndCapture.is_invalid() { return Err("capture".into()); }
                            }
                        }
                    }
                    _ => return Err("unsupported".into()),
                }
                count += 1;
            }
            Ok(())
        })();
        let released = self.input.release_all().is_ok();
        let reason = outcome.err().map(|e| match e.as_str() {
            "outside" | "target" | "capture" | "focus" | "protected" | "takeover" | "foreground" | "timeout" => e,
            _ => "action failed".into(),
        });
        json!({"reason":reason,"dispatched":count,"held":self.input.held().len(),"ok":reason.is_none()&&released&&self.input.held().is_empty(),
               "stopped":self.stop.load(SeqCst),"interrupted":before!=monitor::user_input_count(),"verify_before_continuing":true})
    }
}
