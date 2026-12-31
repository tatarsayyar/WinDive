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
        let mut bg_mode = false;
        let mut bg_results = Vec::new();
        let outcome = (|| -> Result<(), String> {
            let steps = args["steps"]
                .as_array()
                .filter(|a| (1..=32).contains(&a.len()))
                .ok_or("steps")?;
            bg_mode = args["background"] == true
                || (steps.len() == 1 && steps[0]["action"].as_str() == Some("bg_ax"));
            if bg_mode {
                let target_hwnd = args["hwnd"].as_i64().map(|x| x as isize).unwrap_or(owner);
                let mut tree = crate::platform::win::ax::LiveTree::new()?;
                for step in steps {
                    self.check(false)?;
                    if step["action"].as_str() != Some("bg_ax") {
                        return Err("unsupported".into());
                    }
                    let op = step["op"].as_str().ok_or("action")?;
                    let dy = step["dy"].as_i64().and_then(|v| i32::try_from(v).ok());
                    let res = tree.bg_perform(
                        target_hwnd,
                        step["name"].as_str(),
                        step["id"].as_str(),
                        op,
                        step["text"].as_str(),
                        dy,
                    )?;
                    bg_results.push(res);
                    count += 1;
                }
                return Ok(());
            }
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
                                if !hit(owner, p) { return Err("outside".into()); }
                                total += 1;
                                if total > 3000 { return Err("points".into()); }
                                path.push(p);
                            }
                            paths.push(path);
                        }
                        let stop_ref = self.stop.clone();
                        let before_in = before;
                        let use_pen = step["pen"] == true;
                        super::spinal::execute_strokes_opts(
                            &mut self.input,
                            &paths,
                            |p| {
                                if stop_ref.load(SeqCst) || before_in != monitor::user_input_count() {
                                    return Err("takeover".into());
                                }
                                if crate::scene::window() != owner || !hit(owner, p) {
                                    return Err("focus".into());
                                }
                                Ok(())
                            },
                            deadline,
                            use_pen,
                        )?;
                    }
                    "track" => {
                        let reg = step["region"].as_array().filter(|a| a.len() == 4).ok_or("region")?;
                        let region = [integer(&reg[0])?, integer(&reg[1])?, integer(&reg[2])?, integer(&reg[3])?];
                        let mode = match step["mode"].as_str().unwrap_or("follow") {
                            "intercept_click" => super::spinal::TrackMode::InterceptClick,
                            "track_key" => super::spinal::TrackMode::TrackKey,
                            _ => super::spinal::TrackMode::Follow,
                        };
                        let rgb = step["rgb"].as_array().filter(|a| a.len() == 3).map(|a| -> Result<[u8; 3], String> {
                            Ok([integer(&a[0])?.clamp(0, 255) as u8, integer(&a[1])?.clamp(0, 255) as u8, integer(&a[2])?.clamp(0, 255) as u8])
                        }).transpose()?;
                        let spec = super::spinal::TrackSpec {
                            region,
                            mode,
                            rgb,
                            tolerance: step["tolerance"].as_u64().unwrap_or(28).clamp(4, 96) as u8,
                            duration_ms: step["duration_ms"].as_u64().unwrap_or(1500),
                            lead_ms: step["lead_ms"].as_f64().unwrap_or(32.0),
                            key_left: step["key_left"].as_str().unwrap_or("left").into(),
                            key_right: step["key_right"].as_str().unwrap_or("right").into(),
                        };
                        let _ = super::spinal::run_tracker(&mut self.input, owner, &spec, &self.stop, before)?;
                    }
                    _ => return Err("unsupported".into()),
                }
                count += 1;
            }
            Ok(())
        })();
        let released = self.input.release_all().is_ok();
        let reason = outcome.err().map(|e| match e.as_str() {
            "outside" | "target" | "capture" | "focus" | "protected" | "takeover" | "foreground" | "timeout"
            | "control_not_found" | "ambiguous_control" | "no_scrollable_container" => e,
            _ => "action failed".into(),
        });
        let mut out = json!({"reason":reason,"dispatched":count,"held":self.input.held().len(),"ok":reason.is_none()&&released&&self.input.held().is_empty(),
               "stopped":self.stop.load(SeqCst),"interrupted":!bg_mode && before!=monitor::user_input_count(),"verify_before_continuing":true});
        if bg_mode {
            out["background"] = json!(true);
            out["results"] = json!(bg_results);
        }
        out
    }
}
