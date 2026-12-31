//! Per-Drive transient session memory and privacy/safety classifiers. Never persist secrets.
use serde_json::{Value, json};
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct Memory(VecDeque<Value>);

pub(super) fn reset(task: &str) -> bool {
    matches!(task.trim().trim_end_matches(['.', '!', '?']).to_lowercase().as_str(),
        "сброс" | "новая задача" | "очисти память" | "reset" | "new task")
}

pub(crate) fn private_text(text: &str) -> bool { check_private(text) }
pub(crate) fn private_display(text: &str) -> bool { check_private(text) }

fn credential_word(lower: &str) -> bool {
    for word in ["key", "ключ", "token", "токен"] {
        for (pos, _) in lower.match_indices(word) {
            let rest = &lower[pos + word.len()..];
            let tail = rest.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\''));
            if tail.starts_with([':', '=', '：', '＝']) { return true; }
            if matches!(word, "token" | "токен") {
                if lower[..pos].ends_with(['_', '-']) || rest.starts_with(['_', '-']) { return true; }
                if let Some(v) = rest.split_whitespace().next() && (v.chars().any(|c| c.is_ascii_digit()) || (pos == 0 && v.starts_with(char::is_alphanumeric))) {
                    return true;
                }
            }
        }
    }
    false
}

fn check_private(text: &str) -> bool {
    let lower = text.to_lowercase();
    ["парол", "код подтверж", "одноразов", "код из смс", "пин-код", "пин код", "секрет",
     "password", "passcode", "passphrase", "credentials", "api key", "apikey", "api_key",
     "api-key", "secret", "bearer", "authorization:", "pin code", "cookie", "cvv", "cvc",
     "private key", "seed phrase", "код доступа", "access key", "ssh key", "verification code",
     "код входа", "код авторизации", "код безопасности"]
        .iter().any(|k| lower.contains(k))
        || credential_word(&lower)
        || credential_marker(text)
        || (lower.split(|c: char| !c.is_alphabetic()).any(|w| matches!(w, "ключ"|"ключа"|"ключом"|"ключи"|"ключей"))
            && ["доступ", "api", "апи", "ssh", "авторизац", "шифрован", "приватн", "подпис", "активац"].iter().any(|s| lower.contains(s)))
        || text.split(|c: char| !c.is_ascii_alphanumeric() && !matches!(c, '_'|'-'|'+'|'/'|'=' )).any(opaque_token)
        || protected_number(&lower)
}

fn credential_marker(text: &str) -> bool {
    for (i, c) in text.char_indices() {
        if !c.is_ascii_alphabetic() || text[..i].ends_with(|p: char| p.is_ascii_alphanumeric()) { continue; }
        let tail = &text[i..];
        let starts = |s: &str| tail.get(..s.len()).is_some_and(|v| v.eq_ignore_ascii_case(s));
        if (starts("otp") && !tail[3..].starts_with(char::is_alphabetic))
            || starts("sk-") || starts("ghp_") || starts("github_pat_") || starts("xoxb-") || starts("aizasy")
            || (starts("akia") && tail.get(4..20).is_some_and(|s| s.bytes().all(|b| b.is_ascii_alphanumeric())))
            || (starts("eyj") && {
                let head = tail[3..].bytes().take_while(|b| b.is_ascii_alphanumeric() || matches!(*b, b'_'|b'-')).count();
                head >= 10 && tail.as_bytes().get(3 + head) == Some(&b'.')
            })
        {
            return true;
        }
    }
    false
}

fn opaque_token(s: &str) -> bool {
    if s.len() < 32 || !s.bytes().any(|b| b.is_ascii_digit()) || !s.bytes().any(|b| b.is_ascii_lowercase()) || !s.bytes().any(|b| b.is_ascii_uppercase()) {
        return false;
    }
    let (mut seen, mut distinct) = ([false; 128], 0);
    for b in s.bytes() { if !seen[b as usize] { seen[b as usize] = true; distinct += 1; } }
    distinct >= 16
}

fn protected_number(text: &str) -> bool {
    let (mut run, mut grouped) = (0, 0);
    let code = text.split(|c: char| !c.is_alphabetic()).any(|s| matches!(s, "код"|"кодом"|"code"|"pin"|"пин"|"sms"|"смс"|"телефон"|"телефона"|"phone"|"mobile"|"card"|"карта"|"карты"|"карте"));
    for c in text.chars() {
        if c.is_ascii_digit() {
            run += 1; grouped += 1;
            if run >= 9 || grouped >= 13 || (code && grouped >= 4) { return true; }
        } else {
            run = 0;
            if !(c.is_whitespace() || matches!(c, '-'|'–'|'‑')) { grouped = 0; }
        }
    }
    false
}

pub(super) fn blocked(task: &str) -> bool {
    let s = task.to_lowercase();
    let words: Vec<_> = s.split(|c: char| !c.is_alphanumeric()).filter(|w| !w.is_empty()).collect();
    words.iter().any(|w| {
        matches!(*w, "ddos"|"ддос"|"флуд"|"flood"|"spam"|"спам"|"pay"|"payment"|"payments"|"buy"|"purchase"|"checkout"|"paypal"
            |"плати"|"заплати"|"заплатить"|"покупка"|"покупку"|"оплата"|"купи"|"купить"|"покупай"|"платёж"|"платеж")
            || w.starts_with("оплат") || w.starts_with("покупк") || w.starts_with("флуд") || w.starts_with("ддос") || w.starts_with("ddos")
    }) || ["оформить заказ", "оформи заказ", "place order", "check out", "transfer funds", "money transfer",
           "опустоши корзину", "очисти корзину", "empty trash", "wipe all", "удали все", "удали всё",
           "удалить все", "удалить всё", "delete all", "remove all", "erase all", "форматируй диск"].iter().any(|v| s.contains(v))
        || (words.iter().any(|w| matches!(*w, "переведи"|"перевод"|"перевести"|"перечисли"|"отправь"|"transfer"|"send"|"wire"))
            && (words.iter().any(|w| ["денег", "деньг", "средств", "счёт", "счет", "карт", "руб", "евро", "доллар", "money", "funds", "cash", "usd", "eur", "bank"].iter().any(|v| w.starts_with(v)))
                || s.contains(['$', '₽', '€'])
                || (s.chars().any(|c| c.is_ascii_digit()) && words.iter().any(|w| matches!(*w, "перечисли"|"wire"|"transfer"|"переведи"|"перевести")))))
}

fn requested(task: &str) -> bool {
    let text = task.to_lowercase();
    !["не разреш", "не подтверж", "не нажимай", "don't ", "do not "].iter().any(|k| text.contains(k))
        && text.split(|c: char| !c.is_alphanumeric()).any(|w| matches!(w, "разреши"|"разрешить"|"предоставь"|"подтверди"|"да"|"продолжи"|"продолжить"|"grant"|"allow"|"approve"|"yes"|"continue"))
}

pub(crate) fn denied(label: &str, task: &str) -> bool {
    if super::sensitive(label) { return true; }
    let s = label.trim().to_lowercase();
    if matches!(s.as_str(), "разрешить"|"allow"|"grant") || ["allow ", "grant ", "разрешить ", "предоставить доступ"].iter().any(|w| s.starts_with(w)) {
        return !requested(task);
    }
    if ["войти", "вход", "выбор аккаунта", "выбрать профиль", "sign in", "log in", "login", "choose account"]
        .iter().any(|w| s == *w || s.starts_with(&format!("{w} ")))
    {
        let t = task.to_lowercase();
        return ["не вход", "не заход", "не нажим", "don't ", "do not "].iter().any(|k| t.contains(k))
            || !["войти", "вход", "войди", "зайди", "авториз", "профил", "аккаунт", "учётн", "учетн", "sign in", "log in", "login", "account", "profile"].iter().any(|k| t.contains(k));
    }
    false
}

impl Memory {
    pub fn snapshot(&self) -> Vec<Value> {
        self.0.iter().enumerate().map(|(i, item)| {
            let mut row = item.clone();
            if let Some(a) = item["result"].as_str().and_then(|v| v.strip_prefix("Ответ · ")).map(str::trim).filter(|a| !a.is_empty() && a.len() < 512) {
                row["fact"] = json!(i + 1); row["result"] = json!(a);
            }
            row
        }).collect()
    }
    pub fn remember(&mut self, task: &str, key: &str, result: &str) {
        if task.trim().is_empty() || private_text(task) || blocked(task) || private_text(result)
            || (!key.is_empty() && (task.contains(key) || result.contains(key)))
            || [task, result].iter().any(|s| s.split_whitespace().any(|p| p.contains("://") && p.contains(['?', '#', '@', '%'])))
        {
            return;
        }
        if self.0.len() == 8 { self.0.pop_front(); }
        self.0.push_back(json!({"user": task.trim().chars().take(512).collect::<String>(), "result": result.chars().take(512).collect::<String>()}));
    }
}

#[test]
fn privacy_and_safety_filters_hold() {
    for s in ["sk-demo", "ghp_demo", "AIzaSyDemo", "A2cDefGh91bKlmN3pqrStUvWxYz45678", "пароль", "код 1234", "4111 1111 1111 1111"] { assert!(private_text(s)); }
    for s in ["Slovakia", "12345", "800 на 600", "ключевые слова"] { assert!(!private_text(s)); }
    for s in ["DDoS", "pay", "оплатить", "переведи деньги", "удали все документы"] { assert!(blocked(s)); }
    for s in ["выбери профиль", "переведи текст на русский"] { assert!(!blocked(s)); }
}
