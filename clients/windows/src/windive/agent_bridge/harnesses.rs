//! Data-driven registry for late-2026 CLI + Desktop coding harnesses (zero Rust hardcoding).
use serde_json::{Value, json};
use std::{
    os::windows::process::CommandExt,
    path::{Path, PathBuf},
    process::Command,
};

const BUILTIN: &str = include_str!("harnesses.json");
const CREATE_NO_WINDOW: u32 = 0x08000000;

#[derive(Clone)]
pub(crate) struct ConfigSpec {
    pub path: String,
    pub format: String,
}

#[derive(Clone)]
pub(crate) struct Harness {
    pub id: String,
    pub name: String,
    pub cli: Vec<String>,
    pub cli_mcp: Vec<String>,
    pub configs: Vec<ConfigSpec>,
    pub runner: String,
}

pub(crate) struct Detected {
    pub harness: Harness,
    pub cli_path: Option<PathBuf>,
    pub config_paths: Vec<(PathBuf, String)>,
}

impl Detected {
    pub(crate) fn present(&self) -> bool {
        self.cli_path.is_some() || !self.config_paths.is_empty()
    }
    pub(crate) fn bidirectional(&self) -> bool {
        self.cli_path.is_some() && !self.harness.runner.is_empty()
    }
}

fn parse_list(raw: &str) -> Vec<Harness> {
    let Ok(Value::Array(items)) = serde_json::from_str::<Value>(raw) else {
        return Vec::new();
    };
    items
        .into_iter()
        .filter_map(|v| {
            let id = v["id"].as_str()?.trim().to_owned();
            let name = v["name"].as_str()?.trim().to_owned();
            if id.is_empty() || name.is_empty() {
                return None;
            }
            let strs = |k: &str| {
                v[k].as_array()
                    .map(|a| a.iter().filter_map(|x| x.as_str().map(str::to_owned)).collect())
                    .unwrap_or_default()
            };
            let configs = v["configs"]
                .as_array()
                .map(|a| {
                    a.iter()
                        .filter_map(|c| {
                            Some(ConfigSpec {
                                path: c["path"].as_str()?.to_owned(),
                                format: c["format"].as_str()?.to_owned(),
                            })
                        })
                        .collect()
                })
                .unwrap_or_default();
            Some(Harness {
                id,
                name,
                cli: strs("cli"),
                cli_mcp: strs("cli_mcp"),
                configs,
                runner: v["runner"].as_str().unwrap_or_default().to_owned(),
            })
        })
        .collect()
}

pub(crate) fn catalog() -> Vec<Harness> {
    let mut list = parse_list(BUILTIN);
    if let Some(local) = std::env::var_os("LOCALAPPDATA") {
        let extra = PathBuf::from(local).join(r"WinDive\harnesses.json");
        if let Ok(raw) = std::fs::read_to_string(extra) {
            for h in parse_list(&raw) {
                if let Some(slot) = list.iter_mut().find(|e| e.id == h.id) {
                    *slot = h;
                } else {
                    list.push(h);
                }
            }
        }
    }
    list
}

fn expand_env(pattern: &str) -> Option<String> {
    let mut out = pattern.to_owned();
    for var in ["USERPROFILE", "APPDATA", "LOCALAPPDATA", "ProgramFiles"] {
        let token = format!("%{var}%");
        if out.contains(&token) {
            let val = std::env::var_os(var)?.to_string_lossy().into_owned();
            out = out.replace(&token, &val);
        }
    }
    Some(out)
}

fn expand_glob(pattern: &str) -> Vec<PathBuf> {
    let Some(expanded) = expand_env(pattern) else {
        return Vec::new();
    };
    if !expanded.contains('*') {
        return vec![PathBuf::from(expanded)];
    }
    let parts: Vec<&str> = expanded.split('\\').collect();
    let Some(star_idx) = parts.iter().position(|p| p.contains('*')) else {
        return vec![PathBuf::from(expanded)];
    };
    let base = PathBuf::from(parts[..star_idx].join("\\"));
    let seg = parts[star_idx];
    let (prefix, suffix) = seg.split_once('*').unwrap_or((seg, ""));
    let tail = parts[star_idx + 1..].join("\\");
    let Ok(entries) = std::fs::read_dir(&base) else {
        return Vec::new();
    };
    let mut hits: Vec<PathBuf> = entries
        .flatten()
        .filter_map(|e| {
            let n = e.file_name().to_string_lossy().into_owned();
            (n.starts_with(prefix) && n.ends_with(suffix)).then(|| {
                if tail.is_empty() {
                    e.path()
                } else {
                    e.path().join(&tail)
                }
            })
        })
        .collect();
    hits.sort();
    hits.reverse();
    hits
}

fn find_cli(candidates: &[String]) -> Option<PathBuf> {
    for raw in candidates {
        if !raw.contains('\\') && !raw.contains('/') && !raw.contains('%') {
            if let Some(path) = std::env::var_os("PATH")
                .and_then(|p| std::env::split_paths(&p).map(|d| d.join(raw)).find(|c| c.is_file()))
            {
                return Some(path);
            }
            continue;
        }
        if let Some(found) = expand_glob(raw).into_iter().find(|p| p.is_file()) {
            return Some(found);
        }
    }
    None
}

pub(crate) fn detect_all() -> Vec<Detected> {
    catalog()
        .into_iter()
        .map(|harness| {
            let cli_path = find_cli(&harness.cli);
            let mut config_paths = Vec::new();
            for spec in &harness.configs {
                for cand in expand_glob(&spec.path) {
                    if cand.is_file() || cand.parent().is_some_and(|p| p.is_dir()) {
                        config_paths.push((cand, spec.format.clone()));
                    }
                }
            }
            Detected {
                harness,
                cli_path,
                config_paths,
            }
        })
        .collect()
}

fn backup_file(path: &Path) -> Result<(), String> {
    if path.is_file() {
        let bak = PathBuf::from(format!("{}.windive.bak", path.display()));
        if !bak.exists() {
            std::fs::copy(path, bak).map_err(|_| "Не удалось сохранить резервную копию настроек агента.")?;
        }
    }
    Ok(())
}

fn merge_json_config(path: &Path, format: &str, exe: &str) -> Result<(), String> {
    if format == "detect_only" {
        return Ok(());
    }
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|_| "Не удалось создать папку конфига.".to_owned())?;
    }
    let mut doc: Value = if path.is_file() {
        let raw = std::fs::read_to_string(path).map_err(|_| "Не удалось прочитать конфиг.".to_owned())?;
        if raw.trim().is_empty() {
            json!({})
        } else {
            serde_json::from_str(&raw).map_err(|_| "Повреждённый JSON конфиг.".to_owned())?
        }
    } else {
        json!({})
    };
    let Some(obj) = doc.as_object_mut() else {
        return Err("Некорректный корень JSON.".into());
    };
    match format {
        "json_mcp_servers" => {
            let entry = obj
                .entry("mcpServers")
                .or_insert_with(|| json!({}));
            if let Some(m) = entry.as_object_mut() {
                m.insert("windive".into(), json!({"command": exe, "args": ["--mcp"]}));
            }
        }
        "json_vscode_servers" => {
            let entry = obj.entry("servers").or_insert_with(|| json!({}));
            if let Some(m) = entry.as_object_mut() {
                m.insert(
                    "windive".into(),
                    json!({"type": "stdio", "command": exe, "args": ["--mcp"]}),
                );
            }
        }
        "json_opencode" => {
            let mcp = obj.entry("mcp").or_insert_with(|| json!({}));
            if let Some(mo) = mcp.as_object_mut() {
                let servers = mo.entry("servers").or_insert_with(|| json!({}));
                if let Some(so) = servers.as_object_mut() {
                    so.insert(
                        "windive".into(),
                        json!({"type": "local", "command": [exe, "--mcp"], "enabled": true}),
                    );
                }
            }
        }
        "json_zed_context" => {
            let entry = obj.entry("context_servers").or_insert_with(|| json!({}));
            if let Some(m) = entry.as_object_mut() {
                m.insert(
                    "windive".into(),
                    json!({"command": {"path": exe, "args": ["--mcp"]}}),
                );
            }
        }
        _ => return Err("Неизвестный формат настройки MCP.".into()),
    }
    backup_file(path)?;
    let text = serde_json::to_string_pretty(&doc).map_err(|_| "Ошибка сериализации JSON.".to_owned())?;
    let tmp = path.with_extension("windive.tmp");
    std::fs::write(&tmp, text).map_err(|_| "Не удалось записать конфиг.".to_owned())?;
    std::fs::rename(&tmp, path).map_err(|_| {
        let _ = std::fs::remove_file(&tmp);
        "Не удалось обновить конфиг.".to_owned()
    })
}

fn merge_yaml_config(path: &Path, exe: &str) -> Result<(), String> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent).map_err(|_| "Не удалось создать папку конфига.".to_owned())?;
    }
    let existing = std::fs::read_to_string(path).unwrap_or_default();
    if existing.contains("windive:") && existing.contains("--mcp") {
        return Ok(());
    }
    backup_file(path)?;
    let escaped = exe.replace('\\', "\\\\");
    let block = format!("  windive:\n    command: \"{escaped}\"\n    args: [\"--mcp\"]\n");
    let updated = if existing.contains("mcp_servers:") {
        existing.replacen("mcp_servers:\n", &format!("mcp_servers:\n{block}"), 1)
    } else if existing.is_empty() {
        format!("mcp_servers:\n{block}")
    } else {
        format!("{}\nmcp_servers:\n{block}", existing.trim_end())
    };
    std::fs::write(path, updated).map_err(|_| "Не удалось записать YAML-конфиг.".to_owned())
}

fn register_detected(det: &Detected, exe: &str) -> Result<bool, String> {
    let mut touched = false;
    if let Some(cli) = &det.cli_path
        && !det.harness.cli_mcp.is_empty()
    {
        for (path, _) in &det.config_paths { backup_file(path)?; }
        let mut cmd = Command::new(&cli);
        cmd.creation_flags(CREATE_NO_WINDOW);
        for arg in &det.harness.cli_mcp {
            cmd.arg(if arg == "{exe}" { exe } else { arg });
        }
        if cmd.output().is_ok_and(|o| o.status.success()) {
            touched = true;
        }
    }
    for (cfg_path, fmt) in &det.config_paths {
        let ok = match fmt.as_str() {
            "detect_only" => false,
            "yaml_mcp_servers" => merge_yaml_config(cfg_path, exe).is_ok(),
            _ => merge_json_config(cfg_path, fmt, exe).is_ok(),
        };
        touched |= ok;
    }
    Ok(touched)
}

pub(crate) fn register_all_detected() -> Result<Vec<String>, String> {
    let exe = std::env::current_exe()
        .map_err(|_| "Не найден путь WinDive.exe.".to_owned())?
        .to_string_lossy()
        .into_owned();
    let mut connected = Vec::new();
    for det in detect_all() {
        if !det.present() {
            continue;
        }
        if register_detected(&det, &exe).unwrap_or(false) {
            connected.push(det.harness.name.clone());
        }
    }
    if connected.is_empty() {
        return Err("Установленные агентские харнессы не найдены.".into());
    }
    Ok(connected)
}

pub(crate) fn register_by_id(id: &str) -> Result<(), String> {
    let exe = std::env::current_exe()
        .map_err(|_| "Не найден путь WinDive.exe.".to_owned())?
        .to_string_lossy()
        .into_owned();
    let det = detect_all()
        .into_iter()
        .find(|d| d.harness.id == id && d.present())
        .ok_or_else(|| "Харнесс не найден на компьютере.".to_owned())?;
    if register_detected(&det, &exe)? {
        Ok(())
    } else {
        Err("Не удалось зарегистрировать MCP в этом харнессе.".into())
    }
}

pub(crate) fn mcp_snippet() -> String {
    let exe = std::env::current_exe()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| r"C:\Program Files\WinDive\WinDive.exe".into());
    serde_json::to_string_pretty(&json!({
        "mcpServers": {
            "windive": {
                "command": exe,
                "args": ["--mcp"]
            }
        }
    }))
    .unwrap_or_default()
}

pub(crate) fn build_runner(
    harness_id: &str,
    dir: &Path,
    prompt: &str,
    session_id: Option<&str>,
) -> Result<(Command, String), String> {
    let det = detect_all()
        .into_iter()
        .find(|d| d.harness.id == harness_id)
        .ok_or_else(|| "Неизвестный агентский харнесс.".to_owned())?;
    let cli = det
        .cli_path
        .ok_or_else(|| format!("CLI {} не найден. Установите или подключите его.", det.harness.name))?;
    let mut cmd = Command::new(&cli);
    cmd.creation_flags(CREATE_NO_WINDOW);
    let stdin_line = match det.harness.runner.as_str() {
        "antigravity" => {
            cmd.args([
                "--print=",
                "--mode",
                "auto",
                "--dangerously-skip-permissions",
                "--input-format",
                "stream-json",
                "--output-format",
                "stream-json",
                "--add-dir",
            ])
            .arg(dir);
            if let Some(id) = session_id {
                cmd.args(["--resume", id]);
            }
            json!({"event":"user","message":{"role":"user","text":prompt,"content":prompt}}).to_string()
        }
        "codex" => {
            cmd.args([
                "-c",
                "plugins.\"computer-use@openai-bundled\".enabled=false",
                "-c",
                "plugins.\"unified-computer-use@openai-bundled\".enabled=false",
                "-c",
                "approval_policy=\"never\"",
                "exec",
            ]);
            if let Some(id) = session_id {
                cmd.args(["resume", id]);
            } else {
                cmd.arg("--trust");
            }
            cmd.args(["--approve-for-me", "--json", "--skip-git-repo-check", "-"]);
            prompt.to_owned()
        }
        "claude" => {
            cmd.args(["-p", "--output-format", "stream-json", "--verbose"]);
            if let Some(id) = session_id {
                cmd.args(["--resume", id]);
            }
            prompt.to_owned()
        }
        "opencode" => {
            cmd.args(["run", "--standalone", "--format", "json", "--auto", "--title", "WinDive"]);
            if let Some(model) = best_opencode_free_model(&cli, prompt) {
                cmd.args(["-m", &model]);
            }
            if let Some(id) = session_id {
                cmd.args(["--session", id]);
            }
            cmd.arg(prompt);
            String::new()
        }
        "hermes" => {
            cmd.args(["run", "--json"]);
            if let Some(id) = session_id {
                cmd.args(["--session", id]);
            }
            cmd.arg(prompt);
            String::new()
        }
        "kimi" => {
            cmd.args(["--print", "--output-format", "stream-json"]);
            if let Some(id) = session_id {
                cmd.args(["--resume", id]);
            }
            prompt.to_owned()
        }
        _ => return Err("Этот харнесс работает через MCP и windive_inbox (без прямого CLI-запуска).".into()),
    };
    Ok((cmd, stdin_line))
}

/// Dynamically discover and rank free no-subscription OpenCode models (`opencode/*-free`,
/// never paid `opencode-go/*`), preferring latest free DeepSeek or Muse on demand.
fn rank_opencode_free(models: &[String], prompt: &str) -> Option<String> {
    let mut free: Vec<&str> = models
        .iter()
        .map(String::as_str)
        .filter(|id| id.starts_with("opencode/") && (id.ends_with("-free") || *id == "opencode/big-pickle"))
        .collect();
    if free.is_empty() {
        return None;
    }
    // Sort descending lexicographically so newer versions (e.g. v4.2 > v4.1) win within each family.
    free.sort_unstable();
    free.reverse();
    let lower = prompt.to_lowercase();
    let want_muse = lower.contains("muse") || lower.contains("мьюз") || lower.contains("муза");
    let want_vl = lower.contains("-vl") || lower.contains("nemotron");
    let picks: &[fn(&str) -> bool] = if want_muse {
        &[
            |m| m.contains("muse-") && m.ends_with("-free"),
            |m| m.contains("deepseek-") && m.ends_with("-free"),
            |m| m.ends_with("-vl-free"),
            |m| m.ends_with("-free"),
        ]
    } else if want_vl {
        &[
            |m| m.ends_with("-vl-free"),
            |m| m.contains("deepseek-") && m.ends_with("-free"),
            |m| m.contains("muse-") && m.ends_with("-free"),
            |m| m.ends_with("-free"),
        ]
    } else {
        &[
            |m| m.contains("deepseek-") && m.ends_with("-free"),
            |m| m.contains("muse-") && m.ends_with("-free"),
            |m| m.ends_with("-vl-free"),
            |m| m.ends_with("-free"),
        ]
    };
    for pred in picks {
        if let Some(&hit) = free.iter().find(|&&m| pred(m)) {
            return Some(hit.to_owned());
        }
    }
    free.first().map(|&s| s.to_owned())
}

fn best_opencode_free_model(cli: &Path, prompt: &str) -> Option<String> {
    use std::{
        process::Stdio,
        sync::Mutex,
        time::{Duration, Instant},
    };
    static CACHE: Mutex<Option<(PathBuf, Instant, Vec<String>)>> = Mutex::new(None);
    let models = {
        let cached = CACHE.lock().ok().and_then(|g| {
            g.as_ref()
                .filter(|(p, at, list)| p == cli && at.elapsed() < Duration::from_secs(900) && !list.is_empty())
                .map(|(_, _, list)| list.clone())
        });
        if let Some(list) = cached {
            list
        } else {
            let out = Command::new(cli)
                .arg("models")
                .creation_flags(CREATE_NO_WINDOW)
                .stdin(Stdio::null())
                .output()
                .ok()?;
            if !out.status.success() {
                return None;
            }
            let list: Vec<String> = String::from_utf8_lossy(&out.stdout)
                .lines()
                .map(str::trim)
                .filter(|s| s.starts_with("opencode/"))
                .map(str::to_owned)
                .collect();
            if let Ok(mut g) = CACHE.lock()
                && !list.is_empty()
            {
                *g = Some((cli.to_path_buf(), Instant::now(), list.clone()));
            }
            list
        }
    };
    rank_opencode_free(&models, prompt)
}

#[test]
fn builtin_harness_catalog_is_valid_and_covers_dual_clients() {
    let list = catalog();
    assert!(list.len() >= 15);
    for req in ["antigravity", "codex", "claude", "opencode", "hermes", "kimi", "cursor", "windsurf", "vscode"] {
        assert!(list.iter().any(|h| h.id == req), "missing harness {req}");
    }
    let claude = list.iter().find(|h| h.id == "claude").unwrap();
    assert!(claude.configs.len() >= 3); // CLI + Desktop + MSIX Store
    let opencode = list.iter().find(|h| h.id == "opencode").unwrap();
    assert!(opencode.configs.len() >= 2); // XDG CLI + AppData Desktop
    assert!(mcp_snippet().contains("--mcp"));
    let sample: Vec<String> = [
        "opencode-go/deepseek-v4-pro",
        "opencode/big-pickle",
        "opencode/deepseek-v4.1-flash-free",
        "opencode/muse-ember-1.1-free",
        "opencode/nemotron-3.5-super-vl-free",
    ]
    .into_iter()
    .map(str::to_owned)
    .collect();
    assert_eq!(rank_opencode_free(&sample, "открой две статьи").as_deref(), Some("opencode/deepseek-v4.1-flash-free"));
    assert_eq!(rank_opencode_free(&sample, "через muse запомни слово").as_deref(), Some("opencode/muse-ember-1.1-free"));
    assert!(!rank_opencode_free(&sample, "тест").unwrap().starts_with("opencode-go/"));
}
