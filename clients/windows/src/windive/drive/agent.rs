//! Single-planner vision-action loop bound to one display, foreground owner, and UIA snapshot.
pub(crate) mod live;
use super::*;
use crate::{navigator, panorama, scene};
use crate::platform::win::{ax::LiveControl, probe};
use std::time::Instant;
use windows::{
    Win32::{
        System::Com::CoTaskMemFree,
        UI::{
            Shell::{FOLDERID_Downloads, KF_FLAG_DEFAULT, SHGetKnownFolderPath, ShellExecuteW},
            WindowsAndMessaging::SW_SHOWNORMAL,
        },
    },
    core::{PCWSTR, w},
};

const STALE: &str = "Цель устарела. Проверяю экран заново.";
const BLOCKED: &str = "Опасное действие остановлено. Подтвердите его самостоятельно.";
type ResultOf<T> = Result<T, String>;
type Point = (i32, i32);

struct Transition {
    window: isize,
    hash: [u8; 32],
    limit: u64,
    started: Instant,
}
impl Transition {
    fn new(window: isize, hash: [u8; 32], limit: u64) -> Self {
        Self { window, hash, limit, started: Instant::now() }
    }
    fn pending(&self, window: isize, hash: [u8; 32], elapsed: u64) -> bool {
        self.window == window && self.hash == hash && elapsed < self.limit
    }
}

#[test]
fn polling_ends_on_change_or_timeout() {
    let p = Transition::new(2, [1; 32], 95);
    assert!(p.pending(2, [1; 32], 16));
    assert!(!p.pending(2, [2; 32], 16));
    assert!(!p.pending(3, [1; 32], 16));
    assert!(!p.pending(2, [1; 32], 95));
}

fn guide_steps(steps: Vec<Value>) -> ResultOf<Vec<Value>> {
    let Some(a) = steps.first() else { return Err(brain::INVALID_ACTION.into()) };
    let hint = match a["action"].as_str() {
        Some("answer" | "say" | "done" | "error" | "highlight") if steps.len() == 1 => return Ok(steps),
        Some("ax") => json!({"action":"highlight","id":a["id"]}),
        Some("click" | "double_click" | "right_click" | "move") => {
            json!({"action":"highlight","x":a["x"],"y":a["y"]})
        }
        _ => return Err(crate::i18n::bi(
            "No visible target found. Open the relevant window and ask which button to highlight.",
            "Не нашёл видимую цель. Откройте нужное окно и укажите, какую кнопку подсветить.",
        ).into()),
    };
    brain::normalize_plan(&hint.to_string())
}

struct Targets {
    window: isize,
    nodes: Vec<LiveControl>,
    bounds: [f64; 4],
}

fn downloads_dir() -> ResultOf<String> {
    unsafe {
        let dir = SHGetKnownFolderPath(&FOLDERID_Downloads, KF_FLAG_DEFAULT, None).map_err(|_| "Нет папки загрузок")?;
        let path = dir.to_string();
        CoTaskMemFree(Some(dir.0.cast()));
        path.map_err(|_| "Не удалось прочитать путь".into())
    }
}

fn transient_uia(error: &str) -> bool {
    error == scene::BUSY || error == STALE || error == panorama::MOVED || error.contains("0x80131505")
}

impl Targets {
    fn read(
        nav: &mut navigator::Navigator,
        scene: &panorama::Scene,
        view: &panorama::View,
        guard: &scene::Guard,
        task: &str,
    ) -> Self {
        let mut nodes = Vec::new();
        let watcher = nav.observer();
        if guard.valid() && scene.current()
            && let Ok(f) = watcher.read(220)
            && f.window == guard.window
            && f.valid()
        {
            nodes = f.nodes;
            view.filter(&mut nodes);
            nodes.retain(|n| n.actionable() && n.rect[0] < n.rect[2] && n.rect[1] < n.rect[3]);
        }
        let task_low = task.to_lowercase();
        let words: Vec<_> = task_low.split(|c: char| !c.is_alphanumeric()).filter(|w| w.chars().count() >= 2).take(32).collect();
        nodes.sort_by_cached_key(|n| {
            let primary = matches!(
                crate::platform::uia::role(n.kind),
                "button" | "field" | "link" | "tab" | "menuitem" | "checkbox" | "radio" | "combobox"
            );
            let score = if words.is_empty() { 0 } else {
                let label = n.name.to_lowercase();
                words.iter().filter(|w| label.contains(**w)).count()
            };
            (!n.focus, std::cmp::Reverse(score), !primary, n.name.trim().is_empty())
        });
        Self { window: guard.window, nodes, bounds: scene.image_bounds }
    }

    fn coords(&self, (x, y): Point) -> [i64; 2] {
        let [l, t, w, h] = self.bounds;
        let axis = |v: i32, o: f64, s: f64| (((f64::from(v) - o) * 1000. / (s - 1.).max(1.)).round() as i64).clamp(0, 1000);
        [axis(x, l, w), axis(y, t, h)]
    }

    fn map(&self) -> Vec<Value> {
        self.nodes.iter().take(96).enumerate().map(|(i, n)| {
            let [l, t, r, b] = n.rect;
            let [x, y] = self.coords((l, t));
            let [x2, y2] = self.coords((r, b));
            let role = match n.data_role {
                crate::platform::win::ax::DataRole::Cell => "cell",
                crate::platform::win::ax::DataRole::Row => "row",
                _ => crate::platform::uia::role(n.kind),
            };
            let mut row = json!({
                "id": format!("@{}", i + 1),
                "role": role,
                "name": if private_text(&n.name) { String::from("[private]") } else { n.name.chars().take(56).collect::<String>() },
                "bounds": [x, y, x2, y2],
                "focus": n.focus,
            });
            for (k, st) in [("selected", n.selected), ("checked", n.toggle), ("expanded", n.expanded)] {
                if let Some(v) = st { row[k] = json!(v); }
            }
            row
        }).collect()
    }

    fn get(&self, id: &Value) -> ResultOf<&LiveControl> {
        id.as_str()
            .and_then(|s| s.strip_prefix('@'))
            .and_then(|s| s.parse::<usize>().ok())
            .and_then(|i| i.checked_sub(1))
            .filter(|i| *i < 96)
            .and_then(|i| self.nodes.get(i))
            .ok_or_else(|| "Нет такого элемента на текущем экране".into())
    }

    fn point(&self, a: &Value, end: bool) -> ResultOf<Point> {
        let id = if end { "to_id" } else if a["action"] == "drag" { "from_id" } else { "id" };
        if let Some(n) = a.get(id) { return Ok(self.get(n)?.center()); }
        let axis = |k: &str, i: usize| -> ResultOf<i32> {
            let n = a[k].as_u64().filter(|n| *n <= 1000).ok_or(STALE)?;
            Ok((self.bounds[i] + (n as f64 * (self.bounds[i + 2] - 1.) / 1000.).round()) as i32)
        };
        Ok((axis(if end { "x2" } else { "x" }, 0)?, axis(if end { "y2" } else { "y" }, 1)?))
    }

    fn annotation(&self, a: &Value) -> ResultOf<crate::overlay::Mark> {
        use crate::overlay::Mark;
        let (x, y) = self.point(a, false)?;
        Ok(match a["shape"].as_str().unwrap_or("ring") {
            "arrow" => Mark::Arrow(x, y),
            "rect" if a.get("id").is_some() => {
                let [l, t, r, b] = self.get(&a["id"])?.rect;
                let [left, top, w, h] = self.bounds;
                Mark::Rect([l.max(left as i32), t.max(top as i32), r.min((left + w) as i32), b.min((top + h) as i32)])
            }
            "rect" => {
                let (r, b) = self.point(a, true)?;
                Mark::Rect([x, y, r, b])
            }
            _ => Mark::Ring(x, y),
        })
    }

    fn indicate(&self, a: &Value) {
        use crate::overlay::{self, Mark};
        let action = a["action"].as_str().unwrap_or_default();
        if !matches!(action, "type"|"open"|"open_url"|"open_path"|"switch"|"scroll"|"move"|"drag"|"stroke"|"ax"|"click"|"double_click"|"right_click"|"press") {
            return;
        }
        let mark = match action {
            "click" | "double_click" | "right_click" | "ax" => self.point(a, false).ok().map(|(x, y)| Mark::Ring(x, y)),
            _ => None,
        };
        overlay::working(self.window, mark);
    }

    fn check(&self, a: &Value) -> ResultOf<()> { self.check_request(a, "") }

    fn check_request(&self, a: &Value, task: &str) -> ResultOf<()> {
        if brain::forbidden_input(a) { return Err(BLOCKED.into()); }
        let v = a["value"].as_str().unwrap_or("");
        if matches!(a["action"].as_str(), Some("type"|"ax"|"open_url"|"open_path"))
            && (session::blocked(v) || private_text(v))
        {
            return Err(BLOCKED.into());
        }
        if a["action"] == "press" && brain::activation_key(v)
            && self.nodes.iter().any(|n| n.focus && session::denied(&n.name, task))
        {
            return Err(BLOCKED.into());
        }
        match a["action"].as_str().unwrap_or("") {
            "open_path" | "open_url" => { destination(a)?; }
            "ax" => {
                let n = self.get(&a["id"])?;
                if !n.actionable() { return Err("Элемент не поддерживает ax".into()); }
                if !v.is_empty() && n.kind != crate::platform::uia::control::EDIT {
                    return Err("Ввод доступен только для поля".into());
                }
                if a["op"] == "toggle" && n.toggle.is_none() {
                    return Err("Элемент не поддерживает переключение".into());
                }
            }
            "stroke" => {
                let arr = a["points"].as_array().ok_or(STALE)?;
                if arr.len() < 4 || arr.len() % 2 != 0 { return Err(STALE.into()); }
                for pair in arr.chunks_exact(2) {
                    self.point(&json!({"x": pair[0], "y": pair[1]}), false)?;
                }
            }
            "drag" => { self.point(a, false)?; self.point(a, true)?; }
            "scroll" => {
                let n = a["value"].as_str().and_then(|s| s.parse::<i32>().ok()).ok_or("scroll")?;
                if n == 0 || n.unsigned_abs() > 30 { return Err("scroll".into()); }
                if a.get("id").is_some() || a.get("x").is_some() { self.point(a, false)?; }
            }
            "highlight" => return self.annotation(a).map(|_| ()),
            "done" | "say" | "answer" | "error" | "wait" | "switch" | "open" => return Ok(()),
            _ => { events(a, self.bounds)?; }
        }
        if matches!(a["action"].as_str(), Some("click"|"double_click"|"right_click"|"ax"|"drag")) {
            let start = self.point(a, false)?;
            let end = if a["action"] == "drag" { self.point(a, true)? } else { start };
            let win_area = self.bounds[2].max(1.0) * self.bounds[3].max(1.0);
            for n in &self.nodes {
                let [l, t, r, b] = n.rect;
                let node_area = f64::from((r - l).max(0)) * f64::from((b - t).max(0));
                if !n.actionable() && node_area > win_area * 0.6 { continue; }
                if [start, end].iter().any(|(x, y)| (l..r).contains(x) && (t..b).contains(y))
                    && session::denied(&n.name, task)
                {
                    return Err(BLOCKED.into());
                }
            }
        }
        Ok(())
    }
}

pub(crate) fn sensitive(name: &str) -> bool {
    if session::blocked(name) { return true; }
    let s = name.trim().to_lowercase();
    ["send", "pay", "buy", "purchase", "post", "отправить", "оплатить", "купить", "перевести деньги", "опубликовать"]
        .iter()
        .any(|w| s == *w || s.strip_prefix(w).is_some_and(|r| r.starts_with(char::is_whitespace)))
}

fn normalized_local(value: &str) -> ResultOf<String> {
    let s = value.replace('/', "\\");
    if s.starts_with('\\') || s.contains(['"', '\0']) || s.chars().any(char::is_control)
        || s.split('\\').any(|p| p.ends_with(['.', ' ']) || p.trim() == "..")
    {
        return Err(BLOCKED.into());
    }
    let mut parts = s.split('\\').filter(|p| !p.is_empty());
    let root = parts.next().ok_or(BLOCKED)?;
    let alias = root.eq_ignore_ascii_case("Downloads");
    let b = s.as_bytes();
    if !alias && (b.len() < 3 || !b[0].is_ascii_alphabetic() || b[1] != b':' || b[2] != b'\\') {
        return Err("Нужен абсолютный локальный путь".into());
    }
    let mut out = if alias { "Downloads".into() } else { format!("{}:", &s[..1]) };
    for part in parts {
        if part.contains(':') { return Err(BLOCKED.into()); }
        out.push('\\');
        out.push_str(part);
    }
    if out.len() == 2 { out.push('\\'); }
    Ok(out)
}

fn destination(a: &Value) -> ResultOf<String> {
    let value = a["value"].as_str().ok_or(BLOCKED)?;
    if value.contains(['\0', '"', '\r', '\n']) { return Err(BLOCKED.into()); }
    if a["action"] == "open_url" {
        let rest = value.strip_prefix("https://").or_else(|| value.strip_prefix("http://")).ok_or(BLOCKED)?;
        let host = rest.split(['/', '#', '?']).next().unwrap_or_default();
        if host.is_empty() || host.starts_with(['.', '-']) || host.contains('@')
            || value.contains('\\') || value.chars().any(|c| c.is_control() || c.is_whitespace())
        {
            return Err(BLOCKED.into());
        }
        return Ok(value.into());
    }
    let normalized = normalized_local(value)?;
    let path = if normalized == "Downloads" || normalized.starts_with("Downloads\\") {
        let mut base = downloads_dir()?;
        if let Some(tail) = normalized.strip_prefix("Downloads") {
            if tail.contains("..") { return Err(BLOCKED.into()); }
            base.push_str(tail);
        }
        base
    } else {
        normalized
    };
    let invalid = "Выберите существующий локальный файл или папку.";
    let local_disk = |s: &str| {
        let root = [s.as_bytes()[0] as u16, 58, 92, 0];
        matches!(unsafe { windows::Win32::Storage::FileSystem::GetDriveTypeW(PCWSTR(root.as_ptr())) }, 2 | 3 | 5 | 6)
    };
    let bytes = path.as_bytes();
    if bytes.len() < 3 || !bytes[0].is_ascii_alphabetic() || bytes[1] != b':' || !matches!(bytes[2], b'/' | b'\\')
        || path[2..].contains(':') || !local_disk(&path)
    {
        return Err(invalid.into());
    }
    let canon = std::fs::canonicalize(&path).map_err(|_| invalid)?;
    let s = canon.to_str().ok_or(invalid)?;
    let local = s.strip_prefix(r"\\?\").unwrap_or(s);
    if local.as_bytes().get(1) != Some(&b':') || !matches!(local.as_bytes().get(2), Some(b'\\')) || !local_disk(local) {
        return Err(invalid.into());
    }
    if !canon.is_dir() {
        let ext = canon.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
        if !canon.is_file() || matches!(ext.as_str(),
            ""|"exe"|"com"|"msi"|"msp"|"cmd"|"bat"|"lnk"|"url"|"reg"|"ps1"|"vbs"|"js"|"jse"|"wsf"|"hta"|"scr"|"pif"|"cpl"|"msc"|"dll"|"scf"|"application"|"jar"|"py"|"wsh"|"vbe")
        {
            return Err(BLOCKED.into());
        }
    }
    Ok(local.to_owned())
}

pub(crate) fn start_url(url: &str) -> ResultOf<()> {
    open(&destination(&json!({"action":"open_url","value":url}))?)
}

fn open(target: &str) -> ResultOf<()> {
    let path: Vec<_> = target.encode_utf16().chain([0]).collect();
    let r = unsafe { ShellExecuteW(None, w!("open"), PCWSTR(path.as_ptr()), PCWSTR::null(), PCWSTR::null(), SW_SHOWNORMAL) };
    if r.0 as isize <= 32 { return Err("Windows не открыла адрес или путь".into()); }
    Ok(())
}

fn validate(scene: &mut panorama::Scene, cap: &mut WinCapture, ax: &Targets, a: &Value) -> ResultOf<()> {
    if matches!(a["action"].as_str(), Some("drag"|"ax"|"highlight")) || a.get("id").is_some() {
        for end in [false, true] {
            if end && a["action"] != "drag" && a.get("x2").is_none() { break; }
            let [x, y] = ax.coords(ax.point(a, end)?);
            scene.validate(cap, &json!({"action":"move","x":x,"y":y}))?;
        }
        Ok(())
    } else {
        scene.validate(cap, a)
    }
}

struct Cancel(Arc<AtomicBool>);
impl Drop for Cancel { fn drop(&mut self) { self.0.store(true, SeqCst); } }

thread_local! { static DEVICE: std::cell::RefCell<Option<WinCapture>> = const { std::cell::RefCell::new(None) }; }
pub(crate) fn clear_device() { let _ = DEVICE.try_with(|slot| slot.take()); }

impl Drive {
    fn active(&mut self) -> ResultOf<()> {
        self.check(true)?;
        let mut w = unsafe { GetForegroundWindow() };
        if w.is_invalid() {
            for _ in 0..10 {
                self.wait(10)?;
                w = unsafe { GetForegroundWindow() };
                if !w.is_invalid() { break; }
            }
            if w.is_invalid() { return Err(STALE.into()); }
        }
        if !w.is_invalid() && probe::pid_of(w) == std::process::id() {
            return self.leave_window();
        }
        Ok(())
    }

    fn capture_view(&mut self, cap: &mut WinCapture, crop: bool, tray: bool)
        -> ResultOf<(panorama::Scene, crate::platform::backend::Frame, panorama::View)>
    {
        let start = Instant::now();
        loop {
            self.active()?;
            let number = self.nav.screen.number()?;
            let image = if tray { panorama::Scene::tray(cap) }
                else if !crop { panorama::Scene::planner(cap, number) }
                else { panorama::Scene::capture_mode(cap, number, true) };
            match image.and_then(|(s, f)| {
                let view = self.nav.screen.bind(s.window)?;
                if !s.current() { return Err(panorama::MOVED.into()); }
                Ok((s, f, view))
            }) {
                Err(e) if e == panorama::MOVED && start.elapsed() < Duration::from_millis(900) => self.wait(15)?,
                other => return other,
            }
        }
    }

    fn apply(&mut self, a: &Value, targets: &Targets, g: &scene::Guard, task: &str) -> ResultOf<()> {
        self.active()?;
        if !g.valid() { return Err(STALE.into()); }
        if a["action"] == "highlight" {
            crate::overlay::answer(
                g.window,
                a["value"].as_str().filter(|s| !s.is_empty()).unwrap_or(crate::i18n::hint(crate::i18n::Key::Here)),
                Some(targets.annotation(a)?),
            );
            return Ok(());
        }
        self.check_activation(a, task)?;
        if !g.valid() { return Err(STALE.into()); }
        targets.indicate(a);
        let value = a["value"].as_str().unwrap_or_default();
        match a["action"].as_str().unwrap_or_default() {
            "open_url" | "open_path" => {
                let target = destination(a)?;
                self.active()?;
                if !g.valid() { return Err(STALE.into()); }
                open(&target)
            }
            "ax" => {
                let n = targets.get(&a["id"])?;
                if !n.actionable() { return Err(BLOCKED.into()); }
                let typing = !value.is_empty();
                let watcher = self.nav.observer();
                if !watcher.act(n.clone(), typing || a["op"] == "focus", g.clone())? {
                    watcher.verify(n, g)?;
                    navigator::click(&mut self.input, g, n.center())?;
                }
                if typing {
                    self.wait(40)?;
                    self.execute(&action("type", value), targets.bounds)?;
                }
                Ok(())
            }
            "stroke" => {
                let arr = a["points"].as_array().ok_or(STALE)?;
                let mut raw = Vec::with_capacity(arr.len() / 2);
                for pair in arr.chunks_exact(2) {
                    let (x, y) = targets.point(&json!({"x": pair[0], "y": pair[1]}), false)?;
                    raw.push(windows::Win32::Foundation::POINT { x, y });
                }
                super::spinal::execute_strokes(
                    &mut self.input,
                    &[raw],
                    |p| if !g.valid() || !g.view.is_some_and(|v| v.contains((p.x, p.y))) { Err(STALE.into()) } else { Ok(()) },
                    Instant::now() + Duration::from_secs(5),
                )
            }
            "drag" => navigator::drag_points(&mut self.input, g, targets.point(a, false)?, targets.point(a, true)?, |_| Ok(())),
            "scroll" => {
                if a.get("id").is_some() || a.get("x").is_some() {
                    let (x, y) = targets.point(a, false)?;
                    self.input.post(&[E::MouseMove { x: x.into(), y: y.into() }])?;
                }
                self.execute(a, targets.bounds)
            }
            "wait" => self.wait(value.parse().map_err(|_| "Неверное время ожидания")?),
            _ => self.execute(a, targets.bounds),
        }
    }

    pub(super) fn agent(&mut self, cfg: &Settings, task: &str, emit: &mut impl FnMut(String)) -> ResultOf<()> {
        let mut device = DEVICE.with(|d| d.take());
        let result = self.plan_turns(cfg, task, emit, &mut device);
        if let Some(mut cap) = device {
            cap.end_preview();
            if result.is_ok() { DEVICE.with(|d| d.replace(Some(cap))); }
            else { crate::panorama::clear_jpeg(); }
        }
        result
    }

    fn plan_turns(&mut self, cfg: &Settings, task: &str, emit: &mut impl FnMut(String), device: &mut Option<WinCapture>) -> ResultOf<()> {
        let capture = |slot: &mut Option<WinCapture>| -> ResultOf<()> {
            if slot.is_none() { *slot = Some(WinCapture::new()?); }
            Ok(())
        };
        let mut history: Vec<Value> = Vec::new();
        let mut working_memo = String::new();
        let mut last_note: Option<Value> = None;
        let mut last_pointer: Option<(panorama::View, (u32, u32))> = None;
        let mut transition = None::<Transition>;
        let mut signal = None::<panorama::Signal>;
        let mut progress = Progress::default();
        let mut turns = 0u32;
        let mut stagnant = 0u8;
        let mut last_failure: Option<(u32, String, String)> = None;
        let guide_only = super::guidance_only(task);
        let request = task.to_lowercase();
        let tray = ["трей", "трее", "трея", "область уведомлений", "system tray", "notification area"]
            .iter().any(|w| request.contains(w));
        let max_turns = std::env::var("WINDIVE_MAX_TURNS").ok().and_then(|s| s.parse().ok()).unwrap_or(48).clamp(8, 100);

        'observe: loop {
            self.active()?;
            if let (Some(t), Some(probe)) = (transition.take(), signal) {
                capture(device)?;
                while t.started.elapsed().as_millis() < u128::from(t.limit) {
                    self.active()?;
                    let h = crate::scene::window();
                    if h != t.window { break; }
                    let Some(now) = probe.poll(device.as_mut().ok_or(STALE)?) else { break };
                    let elapsed = t.started.elapsed().as_millis() as u64;
                    if !t.pending(h, now, elapsed) { break; }
                    self.wait((t.limit - elapsed).min(16))?;
                }
            }
            turns += 1;
            if turns > max_turns || stagnant >= 10 {
                return Err("Задача требует уточнения после серии попыток.".into());
            }

            capture(device)?;
            let (mut scene, frame, view) = match self.capture_view(device.as_mut().ok_or(STALE)?, false, tray) {
                Ok(s) => s,
                Err(e) if transient_uia(&e) => { self.wait(35)?; continue; }
                Err(e) => return Err(e),
            };
            self.active()?;
            signal = scene.signal;
            let hash = match signal { Some(p) => p.hash, None => settings::digest(&frame.jpeg)? };
            let window = scene.window;
            let guard = scene::Guard {
                window, view: Some(view), physical: self.physical,
                stop: self.stop.clone(), generation: self.generation.clone(), epoch: self.epoch,
            };

            let ax = if tray { Targets { window, nodes: vec![], bounds: scene.image_bounds } }
                else { Targets::read(&mut self.nav, &scene, &view, &guard, task) };
            self.active()?;
            if !scene.current() { continue; }

            let ui = ax.map();
            let ui_count = ui.len();
            last_pointer = last_pointer.filter(|(owner, _)| *owner == view);
            let jpeg = scene.annotated(1280, true, None, true, last_pointer.map(|(_, at)| at))
                .map(|(b, _)| b)
                .unwrap_or(frame.jpeg);
            if jpeg.is_empty() { continue; }

            let mut context = history[history.len().saturating_sub(12)..].to_vec();
            if !working_memo.is_empty() { context.push(json!({"action":"memo","text":working_memo})); }
            if turns == 1
                && let Some(app_name) = probe::image_path(probe::owner_of(probe::hwnd(window)).0)
                    .and_then(|p| std::path::Path::new(&p).file_stem().map(|s| s.to_string_lossy().into_owned()))
                && let Some(hints) = crate::memory::pitfall_hints(&app_name, task)
            {
                context.push(json!({"action":"hints","text":hints}));
            }
            if let Some(note) = last_note.take() { context.push(note); }

            let registry = window::WindowRegistry::read();
            let mut windows = registry.context(&cfg.key);
            if ui_count <= 4 && let Ok(pixels) = scene.bridge_pixels() {
                let lines = crate::ocr::frame(&pixels, scene.image_bounds, ui_count);
                let labels: Vec<_> = lines.iter().filter(|l| cfg.key.is_empty() || !l.text.contains(&cfg.key))
                    .take(20).map(|l| {
                        let [x, y, w, h] = l.rect;
                        let [cx, cy] = ax.coords((x + w / 2, y + h / 2));
                        format!("[{cx},{cy}] {}", json!(l.text))
                    }).collect();
                if !labels.is_empty() && let Some(rows) = windows.as_array_mut() {
                    if let Some(row) = rows.iter_mut().find(|v| v["hwnd"] == window as i64) { row["ocr"] = json!(labels); }
                    else { rows.push(json!({"hwnd": window, "ocr": labels})); }
                }
            }
            if !cfg.key.is_empty() && ui.iter().any(|v| v.to_string().contains(&cfg.key)) { return Err(BLOCKED.into()); }
            let input = brain::Observation {
                task: task.to_owned(), history: context, session_memory: self.session_memory.snapshot(),
                ui, jpeg, windows,
            };
            crate::diagnostic::progress(turns as usize, history.len(), None);
            crate::overlay::working(window, None);

            let cancel = Cancel(Arc::new(AtomicBool::new(false)));
            let stop = cancel.0.clone();
            let cfg_clone = cfg.clone();
            let (tx, rx) = mpsc::sync_channel(1);
            thread::spawn(move || { let _ = tx.send(brain::plan_steps(&cfg_clone, input, &stop)); });
            let result = loop {
                self.active()?;
                if !scene.current() { continue 'observe; }
                match rx.recv_timeout(Duration::from_millis(10)) {
                    Ok(reply) => break reply,
                    Err(mpsc::RecvTimeoutError::Timeout) => continue,
                    _ => return Err("Прерван запрос к модели".into()),
                }
            };
            drop(cancel);

            let mut steps = match result {
                Ok(s) => s,
                Err(e) if matches!(e.as_str(), brain::INVALID_ACTION | brain::BAD_REPLY) => {
                    stagnant = stagnant.saturating_add(1);
                    last_note = Some(json!({"action":"invalid_plan","effect":"Return one valid JSON object matching schema."}));
                    continue;
                }
                Err(e) if stagnant < 2 && (e.contains("Истекло время") || e.contains("WinHTTP")) => {
                    stagnant = stagnant.saturating_add(1);
                    self.wait(150)?;
                    continue;
                }
                Err(e) => return Err(e),
            };
            if let Some(first) = steps.first_mut().and_then(Value::as_object_mut)
                && let Some(m) = first.remove("_memo").and_then(|v| v.as_str().map(str::to_owned))
                && !private_text(&m) && (cfg.key.is_empty() || !m.contains(&cfg.key))
            {
                working_memo = m;
            }
            if guide_only { steps = guide_steps(steps)?; }

            for step in steps {
                self.active()?;
                if !scene.current() { continue 'observe; }
                let kind = step["action"].as_str().unwrap_or_default().to_owned();
                crate::health(format_args!("agent turn={turns} action={kind}"));
                let v = step["value"].as_str().unwrap_or_default().to_owned();
                if matches!(kind.as_str(), "list_windows"|"focus_window"|"minimize_window"|"maximize_window"|"restore_window"|"close_window") {
                    if guide_only { return Err(BLOCKED.into()); }
                    if kind == "close_window" && !request.split_whitespace().any(|w| matches!(w, "close"|"закрой"|"закрыть")) {
                        return Err(BLOCKED.into());
                    }
                    if let Err(e) = self.window_tool(&registry, &kind, &v, task) {
                        stagnant = stagnant.saturating_add(1);
                        last_note = Some(json!({"action":"unavailable","effect":format!("Window action failed ({e}).")}));
                        continue 'observe;
                    }
                    stagnant = 0;
                    history.push(json!({"action": kind, "value": v}));
                    continue 'observe;
                }
                if kind == "error" { return Err(v); }
                if matches!(kind.as_str(), "done"|"say"|"answer"|"highlight") {
                    let mark = (kind == "highlight" && guide_only).then(|| ax.annotation(&step)).transpose()?;
                    let answer = if !v.is_empty() { v.as_str() }
                        else if mark.is_some() { crate::i18n::hint(crate::i18n::Key::Here) }
                        else { crate::i18n::hint(crate::i18n::Key::Done) };
                    self.caption = Some((window, answer.to_owned(), mark));
                    let text = format!("Ответ · {answer}");
                    self.result = Some(text.clone());
                    if self.origin.is_none() { emit(text); }
                    return Ok(());
                }
                if let Err(e) = ax.check_request(&step, task) {
                    if e == BLOCKED { return Err(e); }
                    stagnant = stagnant.saturating_add(1);
                    last_note = Some(json!({"action":"invalid_plan","effect":format!("Step rejected ({e}).")}));
                    continue 'observe;
                }
                capture(device)?;
                if validate(&mut scene, device.as_mut().ok_or(STALE)?, &ax, &step).is_err() {
                    self.wait(60)?;
                    continue 'observe;
                }
                progress.observe(hash, &step.to_string(), kind == "wait")?;
                let app_name = probe::image_path(probe::owner_of(probe::hwnd(window)).0)
                    .and_then(|p| std::path::Path::new(&p).file_stem().map(|s| s.to_string_lossy().into_owned()))
                    .unwrap_or_default();
                match self.apply(&step, &ax, &guard, task) {
                    Ok(()) => {
                        if let Some((ft, app, failed_op)) = last_failure.take()
                            && turns.saturating_sub(ft) <= 3 && !app.is_empty()
                        {
                            crate::memory::record_pitfall(&app, &failed_op, &kind);
                        }
                        stagnant = 0;
                    }
                    Err(e) if e == BLOCKED || e.contains("прервано") => return Err(e),
                    Err(e) => {
                        stagnant = stagnant.saturating_add(1);
                        last_failure = Some((turns, app_name, kind.clone()));
                        last_note = Some(json!({"action":"error","effect":format!("{kind} failed: {e}")}));
                        continue 'observe;
                    }
                }
                if matches!(kind.as_str(), "click"|"double_click"|"right_click"|"drag")
                    && let Ok(pt) = ax.point(&step, kind == "drag")
                {
                    let [x, y] = ax.coords(pt);
                    last_pointer = Some((view, (x as u32, y as u32)));
                }
                if history.len() >= 64 { history.remove(0); }
                history.push(json!({"action": kind, "value": if private_text(&v) { "[private]" } else { &v }}));
                if history.len() > 16 && turns.is_multiple_of(8) {
                    compact_memo(&mut working_memo, &history, &cfg.key);
                }
                if step["finish"] == true && allow_early_finish(&kind, &request) {
                    return Ok(());
                }
                if kind == "open_url" {
                    self.settle_open_url(device, window, hash, signal)?;
                    transition = None;
                } else {
                    transition = Some(Transition::new(window, hash, if kind == "scroll" { 150 } else { 110 }));
                }
            }
        }
    }

    /// Adaptive paint settle after `open_url`: fast pages finish in ~600 ms,
    /// slower sites get up to 2400 ms so turn 2 never captures a blank loading tab.
    fn settle_open_url(
        &mut self,
        device: &mut Option<WinCapture>,
        origin_window: isize,
        origin_hash: [u8; 32],
        signal: Option<panorama::Signal>,
    ) -> ResultOf<()> {
        let start = Instant::now();
        self.wait(350)?;
        let Some(probe) = signal else {
            return self.wait(850);
        };
        let mut last = origin_hash;
        let mut painted_at: Option<Instant> = None;
        while start.elapsed() < Duration::from_millis(2400) {
            self.active()?;
            let now_win = crate::scene::window();
            let cur = device.as_mut().and_then(|d| probe.poll(d)).unwrap_or(last);
            if cur != last || now_win != origin_window {
                last = cur;
                painted_at = Some(Instant::now());
            } else if painted_at.is_some_and(|t| t.elapsed() >= Duration::from_millis(280))
                && start.elapsed() >= Duration::from_millis(650)
            {
                break;
            }
            self.wait(45)?;
        }
        Ok(())
    }
}

fn compact_memo(memo: &mut String, history: &[Value], key: &str) {
    let tail: Vec<String> = history.iter().rev().take(8).rev().filter_map(|h| {
        let act = h["action"].as_str()?;
        let val = h["value"].as_str().unwrap_or("");
        if private_text(val) || (!key.is_empty() && val.contains(key)) { return None; }
        Some(if val.is_empty() { act.to_owned() } else { format!("{act}({})", val.chars().take(24).collect::<String>()) })
    }).collect();
    if tail.is_empty() { return; }
    let joined = tail.join("->");
    let merged = if memo.is_empty() { joined } else { format!("{memo} | {joined}") };
    *memo = merged.chars().rev().take(320).collect::<String>().chars().rev().collect();
}

fn allow_early_finish(kind: &str, request_lower: &str) -> bool {
    if matches!(kind, "open_url" | "open" | "open_path" | "switch" | "wait") {
        return false;
    }
    !["прочитай", "прочти", "ответь", "скажи", "назови", "заголовок", "что на экране", "что написано",
      "read", "answer", "tell me", "heading", "title", "what is"]
        .iter().any(|w| request_lower.contains(w))
}

#[test]
fn early_finish_blocks_open_and_read_tasks() {
    assert!(!allow_early_finish("open_url", "открой сайт example.com и прочитай заголовок"));
    assert!(!allow_early_finish("click", "открой страницу и скажи заголовок"));
    assert!(allow_early_finish("press", "нажми enter"));
    assert!(allow_early_finish("scroll", "прокрути страницу вниз"));
    let mut memo = String::new();
    let hist = vec![
        json!({"action": "open_url", "value": "https://example.org"}),
        json!({"action": "click", "value": "e2e4"}),
        json!({"action": "type", "value": "sk-secret-key-value"}),
    ];
    compact_memo(&mut memo, &hist, "sk-secret-key-value");
    assert!(memo.contains("open_url(https://example.org)"));
    assert!(memo.contains("click(e2e4)"));
    assert!(!memo.contains("sk-secret"));
    assert!(memo.chars().count() <= 320);
}

#[test]
fn paths_accept_mixed_slashes_not_traversal() {
    assert_eq!(normalized_local(r"C:/folder\\дата/").unwrap(), r"C:\folder\дата");
    assert_eq!(normalized_local("downloads/one").unwrap(), r"Downloads\one");
    for bad in [r"Downloads\..\file", r"C:/dir/../file", r"//server/share", r"C:relative", r"C:\dir\file:alt"] {
        assert!(normalized_local(bad).is_err());
    }
}
