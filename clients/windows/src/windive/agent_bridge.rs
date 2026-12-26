//! Local, bounded MCP adapter. The tray owns desktop actions and the audio queue.
mod ipc;
use crate::{drive::Drive, scene};
pub(crate) use ipc::listen;
use serde_json::{Value, json};
use std::{
    io::{BufRead, Read, Write},
    os::windows::process::CommandExt,
    path::PathBuf,
    process::Command,
    sync::{Arc, Mutex, atomic::AtomicBool, mpsc},
    time::{Duration, Instant},
};
const LIMIT: usize = 256 * 1024;
type R<T> = Result<T, String>;
static INBOX: Mutex<Option<String>> = Mutex::new(None);
static SESSION: Mutex<Option<mpsc::Sender<(Value, mpsc::Sender<Value>)>>> = Mutex::new(None);
fn tools() -> Value {
    let tool = |name: &str, desc: &str, props: Value, req: &[&str]| {
        json!({"name":name,"description":desc,
        "inputSchema":{"type":"object","properties":props,"required":req,"additionalProperties":false}})
    };
    let text = json!({"type":"string","maxLength":180});
    let i = json!({"type":"integer"});
    json!([
        tool(
            "windive_status",
            "Local session and foreground window. No content.",
            json!({}),
            &[]
        ),
        tool(
            "windive_see",
            "Observe foreground. Use absolute desktop pixels, add origin to image pixels. No action without verification.",
            json!({"mode":{"enum":["full","fast_canvas"]},"grid":{"type":"boolean"}}),
            &[]
        ),
        tool(
            "windive_act",
            "Ordered steps. Use action, absolute x,y, x2,y2 for drag, key, ms, text, dy, exe or strokes [[[x,y],...]]. Verify after. Never retry uncertain input. Observation only for protected games.",
            json!({
            "hwnd":i,"steps":{"type":"array","minItems":1,"maxItems":32,"items":{"type":"object","required":["action"],"properties":{"action":{"enum":["click","right_click","double_click","drag","strokes","press","press_hold","type_text","scroll","focus_window","open"]},"x":i,"y":i,"x2":i,"y2":i,"dy":i,"key":{"type":"string"},"text":{"type":"string"},"ms":i,"exe":{"type":"string"},"strokes":{"type":"array"}}}}}),
            &["steps"]
        ),
        tool(
            "windive_hint",
            "Show an explanation near a desktop point.",
            json!({"x":i,"y":i,"text":text,"shape":{"enum":["arrow","ring","drag"]},"x2":i,"y2":i}),
            &["x", "y", "text"]
        ),
        tool(
            "windive_speak",
            "Speak a short local phrase.",
            json!({"text":text}),
            &["text"]
        ),
        tool(
            "windive_inbox",
            "Take the latest explicit voice handoff once.",
            json!({}),
            &[]
        )
    ])
}
fn content(v: Value) -> Value {
    json!({"content":[{"type":"text","text":v.to_string()}]})
}
fn failure(msg: &str) -> Value {
    json!({"isError":true,"content":[{"type":"text","text":msg}]})
}
fn rpc(q: Value) -> Option<Value> {
    let id = q.get("id")?;
    let result = match q["method"].as_str()? {
        "initialize" => {
            json!({"protocolVersion":"2025-06-18","capabilities":{"tools":{}},"serverInfo":{"name":"WinDive","version":crate::VERSION}})
        }
        "ping" => json!({}),
        "tools/list" => json!({"tools":tools()}),
        "tools/call" => ipc::forward(&q["params"]),
        _ => return Some(json!({"jsonrpc":"2.0","id":id,"error":{"code":-32601,"message":"Method not found"}})),
    };
    Some(json!({"jsonrpc":"2.0","id":id,"result":result}))
}
pub(crate) fn serve() {
    let Ok(_apt) = crate::Apartment::new() else { return };
    let mut input = std::io::stdin().lock();
    let mut out = std::io::stdout().lock();
    loop {
        let mut line = String::new();
        if !matches!(input.by_ref().take(LIMIT as u64 + 1).read_line(&mut line), Ok(1..)) || line.len() > LIMIT {
            break;
        }
        let reply = match serde_json::from_str(&line) {
            Ok(v) => rpc(v),
            Err(_) => Some(json!({"jsonrpc":"2.0","id":null,"error":{"code":-32700,"message":"Parse error"}})),
        };
        if let Some(v) = reply
            && (writeln!(out, "{v}").is_err() || out.flush().is_err())
        {
            break;
        }
    }
}

// WGC and the JPEG encoder stay on their owning COM thread during a burst.
// Only freshly observed frames leave it; release the device after two idle seconds.
type Shot = (isize, bool, mpsc::Sender<R<(Value, Vec<u8>)>>);
fn snapshot(owner: isize, grid: bool) -> R<(Value, Vec<u8>)> {
    static CAMERA: Mutex<Option<mpsc::SyncSender<Shot>>> = Mutex::new(None);
    let (tx, rx) = mpsc::channel();
    let mut slot = CAMERA.lock().map_err(|_| "Camera busy")?;
    if !slot
        .as_ref()
        .is_some_and(|c| c.try_send((owner, grid, tx.clone())).is_ok())
    {
        let (sender, requests) = mpsc::sync_channel::<Shot>(1);
        sender.send((owner, grid, tx)).map_err(|_| "Camera offline")?;
        std::thread::Builder::new()
            .spawn(move || {
                let Ok(_apt) = crate::Apartment::new() else { return };
                let Ok(mut cap) = crate::platform::win::capture::WinCapture::new() else {
                    return;
                };
                while let Ok((owner, grid, reply)) = requests.recv_timeout(Duration::from_secs(2)) {
                    let _ = reply.send((|| {
                        if scene::window() != owner {
                            return Err("Focus changed".into());
                        }
                        let (scene, frame) = crate::panorama::Scene::planner(&mut cap, 0)?;
                        let bytes = scene.bridge_image(grid)?;
                        if scene.window != owner || !scene.current() {
                            return Err("Focus changed".into());
                        }
                        Ok((
                            json!({"hwnd":owner,"bounds":scene.image_bounds,"pixels":[frame.width,frame.height]}),
                            bytes,
                        ))
                    })());
                }
            })
            .map_err(|_| "Camera unavailable")?;
        *slot = Some(sender);
    }
    rx.recv_timeout(Duration::from_secs(4))
        .map_err(|_| "Camera unavailable".to_string())?
}

fn see(a: &Value) -> R<Value> {
    let owner = scene::window();
    if !crate::duplex::bridge_safe(owner) {
        return Err("Protected or unavailable window".into());
    }
    let fast = a["mode"] == "fast_canvas";
    let mut nodes = Vec::new();
    if !fast {
        let frame = scene::Watcher::new().read(700)?;
        if !frame.valid() || frame.window != owner {
            return Err("Focus changed".into());
        }
        for n in frame
            .nodes
            .iter()
            .filter(|n| n.enabled && !n.name.is_empty() && !crate::drive::private_text(&n.name))
            .take(60)
        {
            nodes.push(json!({"name":n.name.chars().take(80).collect::<String>(),"rect":n.rect,"kind":n.kind}));
        }
    }
    let (mut meta, bytes) = snapshot(owner, a["grid"] == true)?;
    if !crate::duplex::bridge_safe(owner) {
        return Err("Focus changed".into());
    }
    meta["windows"] = crate::drive::bridge::windows();
    meta["uia"] = Value::Array(nodes);
    Ok(
        json!({"content":[{"type":"text","text":meta.to_string()},{"type":"image","mimeType":"image/jpeg","data":data_encoding::BASE64.encode(&bytes)}]}),
    )
}

fn invoke(q: &Value, tray: bool) -> Value {
    let a = &q["arguments"];
    let label = || {
        a["text"]
            .as_str()
            .filter(|s| !s.trim().is_empty() && s.chars().count() <= 180 && !crate::drive::private_text(s))
            .ok_or("Private or empty text")
    };
    let call = || -> R<Value> {
        match q["name"].as_str().unwrap_or("") {
            "windive_status" => Ok(content(
                json!({"version":crate::VERSION,"tray":tray,"pid":std::process::id(),"hwnd":scene::window(),"agent":SESSION.lock().is_ok_and(|s|s.is_some())}),
            )),
            "windive_see" => see(a),
            "windive_hint" => {
                let n = |k: &str| {
                    a[k].as_i64()
                        .and_then(|x| i32::try_from(x).ok())
                        .filter(|v| v.unsigned_abs() < 100000)
                        .ok_or("coordinate")
                };
                let (x, y) = (n("x")?, n("y")?);
                let mark = if a["shape"] == "drag" {
                    crate::overlay::Mark::Drag((x, y), (n("x2")?, n("y2")?))
                } else if a["shape"] == "ring" {
                    crate::overlay::Mark::Ring(x, y)
                } else {
                    crate::overlay::Mark::Arrow(x, y)
                };
                crate::overlay::answer(scene::window(), label()?, Some(mark));
                Ok(content(json!({"requested":true})))
            }
            "windive_speak" => {
                let text = label()?;
                let spoken = crate::settings::audio().spoken;
                if spoken {
                    crate::feedback::say(text)?;
                }
                Ok(content(json!({"requested":true,"spoken":spoken})))
            }
            "windive_inbox" => Ok(content(json!({"task":INBOX.lock().map_err(|_|"Inbox busy")?.take()}))),
            "windive_act" => {
                let slot = SESSION.lock().map_err(|_| "Busy")?.clone();
                let result = if let Some(tx) = slot {
                    let (reply, rx) = mpsc::channel();
                    tx.send((a.clone(), reply)).map_err(|_| "Session closed")?;
                    rx.recv_timeout(Duration::from_secs(60)).map_err(|_| "Unknown result")?
                } else {
                    Drive::new(Arc::new(AtomicBool::new(false)))?.bridge_steps(a)
                };
                let mut r = content(result.clone());
                r["isError"] = json!(result["ok"] != true);
                Ok(r)
            }
            _ => Err("Unknown tool".into()),
        }
    };
    call().unwrap_or_else(|_| failure("Unavailable, protected or interrupted. Observe before continuing."))
}

const OFFLINE: &str = "Agent unavailable. Connect the MCP server in Settings.";
fn local() -> R<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(|p| PathBuf::from(p).join("WinDive"))
        .ok_or_else(|| OFFLINE.into())
}
fn client(mode: u8) -> R<Command> {
    let dir = local()?.parent().unwrap().to_owned();
    let path = match mode {
        1 => {
            let direct = dir.join("agy/bin/agy.exe");
            if direct.is_file() {
                direct
            } else {
                std::env::var_os("PATH")
                    .and_then(|p| {
                        std::env::split_paths(&p)
                            .map(|d| d.join("agy.exe"))
                            .find(|cand| cand.is_file())
                    })
                    .unwrap_or(direct)
            }
        }
        2 => {
            let apps = PathBuf::from(std::env::var_os("ProgramFiles").ok_or(OFFLINE)?).join("WindowsApps");
            std::fs::read_dir(apps)
                .map_err(|_| OFFLINE)?
                .flatten()
                .filter(|e| {
                    let n = e.file_name().to_string_lossy().into_owned();
                    n.starts_with("OpenAI.Codex_") && n.ends_with("__2p2nqsd0c76g0")
                })
                .map(|e| e.path().join("app/resources/codex.exe"))
                .filter(|p| p.is_file())
                .max()
                .ok_or(OFFLINE)?
        }
        _ => return Err(OFFLINE.into()),
    };
    if !path.is_file() {
        return Err(OFFLINE.into());
    }
    let mut c = Command::new(path);
    c.creation_flags(0x08000000);
    Ok(c)
}
pub(crate) fn register(mode: u8) -> R<()> {
    let exe = std::env::current_exe().map_err(|_| OFFLINE)?;
    let mut cmd = client(mode)?;
    cmd.args(["mcp", "add", "windive", "--"]).arg(exe).arg("--mcp");
    if !cmd.output().is_ok_and(|o| o.status.success()) {
        return Err(OFFLINE.into());
    }
    Ok(())
}
fn session_key(mode: u8) -> &'static str {
    if mode == 1 { "antigravity" } else { "codex" }
}
fn valid_id(v: &str) -> bool {
    (8..=128).contains(&v.len()) && v.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'-')
}
fn record(mode: u8, path: &std::path::Path, mut state: Value, line: &str) -> Value {
    if let Ok(v) = serde_json::from_str::<Value>(line) {
        for name in ["conversation_id", "thread_id", "session_id"] {
            if let Some(id) = v[name].as_str().filter(|s| valid_id(s)) {
                if state[session_key(mode)] != id {
                    state[session_key(mode)] = json!(id);
                    let tmp = path.with_extension("new");
                    if std::fs::write(&tmp, state.to_string()).is_ok() {
                        let _ = std::fs::rename(tmp, path);
                    }
                }
                break;
            }
        }
    }
    state
}
pub(crate) fn route(d: &mut Drive, mode: u8, task: &str) -> R<String> {
    if mode == 3 {
        let mut item = INBOX.lock().map_err(|_| "Inbox busy")?;
        if item.is_some() {
            return Err("Сначала заберите предыдущую задачу в windive_inbox.".into());
        }
        *item = Some(task.to_owned());
        return Ok("Задача доступна в windive_inbox.".into());
    }
    if d.local_only {
        return Err("Офлайн. Включите ИИ для внешнего агента.".into());
    }
    let root = local()?;
    let dir = root.join("brain");
    std::fs::create_dir_all(dir.join("skills")).map_err(|_| OFFLINE)?;
    let path = root.join("agent-session.json");
    let mut state = std::fs::read(&path)
        .ok()
        .and_then(|b| serde_json::from_slice::<Value>(&b).ok())
        .filter(Value::is_object)
        .unwrap_or_else(|| json!({}));
    let id = state[session_key(mode)].as_str().filter(|s| valid_id(s));
    let mut cmd = client(mode)?;
    let prompt = format!(
        "WinDive companion. Use only windive_* tools for desktop; verify target before and after, stop on takeover. No credentials or sending/deletion/payment. For protected games observe and hint only. Read relevant local skills/*.md if needed. User request: {task}"
    );
    let line = if mode == 1 {
        cmd.args([
            "--print=",
            "--input-format",
            "stream-json",
            "--output-format",
            "stream-json",
            "--add-dir",
        ])
        .arg(&dir);
        if let Some(id) = id {
            cmd.args(["--resume", id]);
        }
        json!({"event":"user","message":{"role":"user","text":prompt,"content":prompt}}).to_string()
    } else {
        cmd.args(["--disable", "computer_use", "exec"]);
        if let Some(id) = id {
            cmd.args(["resume", id]);
        }
        cmd.args(["--json", "--skip-git-repo-check", "-"]);
        prompt
    };
    use std::process::Stdio;
    let (tx, rx) = mpsc::channel();
    let mut slot = SESSION.lock().map_err(|_| OFFLINE)?;
    if slot.is_some() {
        return Err(OFFLINE.into());
    }
    *slot = Some(tx);
    drop(slot);
    struct Reset;
    impl Drop for Reset {
        fn drop(&mut self) {
            if let Ok(mut s) = SESSION.lock() {
                s.take();
            }
        }
    }
    let _reset = Reset;
    let mut child = cmd
        .current_dir(&dir)
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .map_err(|_| OFFLINE)?;
    let output = child.stdout.take().ok_or(OFFLINE)?;
    let (events, lines) = mpsc::sync_channel(32);
    std::thread::spawn(move || {
        for line in std::io::BufReader::new(output.take(8 << 20))
            .lines()
            .map_while(Result::ok)
        {
            if events.send(line).is_err() {
                break;
            }
        }
    });
    let start = Instant::now();
    let result = (|| -> R<String> {
        writeln!(child.stdin.take().ok_or(OFFLINE)?, "{line}").map_err(|_| OFFLINE)?;
        let mut reply = None;
        loop {
            d.check(true)?;
            if start.elapsed() > Duration::from_secs(180) {
                return Err("Agent timeout".into());
            }
            if let Ok((args, reply)) = rx.recv_timeout(Duration::from_millis(15)) {
                let report = d.bridge_steps(&args);
                let _ = reply.send(report);
            }
            while let Ok(line) = lines.try_recv() {
                state = record(mode, &path, state, &line);
                if let Ok(v) = serde_json::from_str::<Value>(&line) {
                    let text = if v["item"]["type"] == "agent_message" {
                        v["item"]["text"].as_str()
                    } else {
                        if v["result"]["denied_actions"].as_array().is_some_and(|a| !a.is_empty()) {
                            return Err("Агент не разрешил действие. Проверьте разрешения MCP.".into());
                        }
                        v["result"]["response"].as_str().or_else(|| v["result"].as_str())
                    };
                    if let Some(s) = text.filter(|s| !s.is_empty() && !crate::drive::private_display(s)) {
                        reply = Some(s.chars().take(900).collect());
                    }
                }
            }
            if let Some(exit) = child.try_wait().map_err(|_| OFFLINE)? {
                if exit.success()
                    && let Some(text) = reply
                {
                    return Ok(text);
                }
                return Err("Нет подтверждения агента. Проверьте результат.".into());
            }
        }
    })();
    if result.is_err() {
        let _ = child.kill();
        let _ = child.wait();
    }
    result
}

#[test]
fn bridge_envelope_and_boundaries() {
    for name in [
        "windive_act",
        "windive_see",
        "windive_status",
        "windive_speak",
        "windive_hint",
        "windive_inbox",
    ] {
        assert!(tools().as_array().unwrap().iter().any(|v| v["name"] == name));
    }
    assert!(rpc(json!({"method":"notifications/initialized"})).is_none());
    assert_eq!(rpc(json!({"id":54,"method":"bad"})).unwrap()["error"]["code"], -32601);
    assert!(!valid_id("../../outside"));
    assert!(invoke(&json!({"name":"windive_speak","arguments":{"text":""}}), false)["isError"] == true);
}
