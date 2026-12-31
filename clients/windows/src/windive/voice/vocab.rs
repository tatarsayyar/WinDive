//! Context-aware vocabulary from the active window title/process + optional MCP hints.
//! Never reads edit fields, clipboard, or password controls; filters all secrets.
use crate::platform::win::probe;
use std::sync::Mutex;

const MAX_MCP: usize = 30;
const MAX_MERGED: usize = 32;

static MCP_TERMS: Mutex<Vec<String>> = Mutex::new(Vec::new());

fn clean_term(raw: &str) -> Option<String> {
    let trimmed = raw
        .trim()
        .trim_matches(|c: char| !c.is_alphanumeric() && !matches!(c, '-' | '_' | '+' | '.'));
    let chars = trimmed.chars().count();
    if !(3..=36).contains(&chars)
        || trimmed.chars().any(char::is_control)
        || trimmed.chars().all(|c| c.is_ascii_digit() || matches!(c, '-' | '_' | '.'))
        || crate::drive::private_text(trimmed)
        || crate::drive::sensitive(trimmed)
    {
        return None;
    }
    let lower = trimmed.to_lowercase();
    if matches!(
        lower.as_str(),
        "windows" | "microsoft" | "untitled" | "безымянный" | "новый" | "файл" | "окно" | "chrome" | "edge" | "exe"
    ) {
        return None;
    }
    Some(trimmed.to_owned())
}

fn push_unique(out: &mut Vec<String>, raw: &str, cap: usize) {
    if out.len() >= cap {
        return;
    }
    let Some(term) = clean_term(raw) else { return };
    if !out.iter().any(|existing| existing.eq_ignore_ascii_case(&term)) {
        out.push(term);
    }
}

/// Extract safe domain terms from the active foreground window's title & executable stem.
pub(crate) fn active_terms(hwnd: isize) -> Vec<String> {
    let mut out = Vec::new();
    if hwnd == 0 {
        return out;
    }
    let h = probe::hwnd(hwnd);
    let pid = probe::pid_of(h);
    if pid != 0 && pid != std::process::id() {
        if let Some(path) = probe::image_path(pid)
            && let Some(stem) = std::path::Path::new(&path).file_stem().and_then(|s| s.to_str())
        {
            push_unique(&mut out, stem, 24);
        }
        let mut buf = [0u16; 256];
        let n = unsafe { windows::Win32::UI::WindowsAndMessaging::GetWindowTextW(h, &mut buf) };
        let title = if n > 0 { String::from_utf16_lossy(&buf[..(n as usize).min(buf.len())]) } else { String::new() };
        if !crate::drive::private_text(&title) {
            for token in title.split(|c: char| !c.is_alphanumeric() && !matches!(c, '-' | '_' | '+')) {
                push_unique(&mut out, token, 24);
            }
        }
    }
    out
}

/// Update session-scoped MCP project vocabulary (e.g. from Codex/Antigravity).
pub(crate) fn set_mcp_vocab(terms: &[String]) -> Vec<String> {
    let mut clean = Vec::new();
    for t in terms {
        push_unique(&mut clean, t, MAX_MCP);
    }
    if let Ok(mut guard) = MCP_TERMS.lock() {
        *guard = clean.clone();
    }
    clean
}

/// Merged vocabulary for Google Live `customVocabulary` and MCP `windive_status`/`windive_inbox`.
pub(crate) fn merged(hwnd: isize) -> Vec<String> {
    let mut out = Vec::new();
    let prefs = crate::settings::audio();
    for cw in prefs.all_codewords() {
        push_unique(&mut out, &cw, MAX_MERGED);
    }
    if let Ok(guard) = MCP_TERMS.lock() {
        for t in guard.iter() {
            push_unique(&mut out, t, MAX_MERGED);
        }
    }
    for t in active_terms(hwnd) {
        push_unique(&mut out, &t, MAX_MERGED);
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn vocab_filters_secrets_dedupes_and_merges_codewords() {
        let kept = set_mcp_vocab(&[
            "SurrealKV".into(),
            "surrealkv".into(),
            "WinDive".into(),
            "sk-secret-token-123456".into(),
            "пароль".into(),
            "12345".into(),
            "ab".into(),
            "RichEdit50W".into(),
        ]);
        assert_eq!(kept, vec!["SurrealKV", "WinDive", "RichEdit50W"]);
        let all = merged(0);
        assert!(all.iter().any(|t| t == "SurrealKV"));
        assert!(all.iter().any(|t| t == "RichEdit50W"));
        assert!(all.len() <= MAX_MERGED);
        set_mcp_vocab(&[]);
    }
}
