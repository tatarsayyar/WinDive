//! Per-Drive context. Never persist transcripts, provider replies or screen text.
use serde_json::{Value, json};
use std::collections::VecDeque;

#[derive(Default)]
pub(super) struct Memory(VecDeque<Value>);

pub(super) fn reset(task: &str) -> bool {
    matches!(
        task.trim().trim_end_matches(['.', '!', '?']).to_lowercase().as_str(),
        "сброс" | "новая задача" | "очисти память" | "reset" | "new task"
    )
}

pub(crate) fn private_text(text: &str) -> bool {
    check_private(text, false)
}

// Display-only prose is not an instruction, a form label or a value to type.
// Never use this narrower predicate for input authorization or memory.
pub(crate) fn private_display(text: &str) -> bool {
    check_private(text, true)
}

fn credential_word(lower: &str, _display: bool) -> bool {
    for word in ["key", "ключ", "token", "токен"] {
        for (pos, _) in lower.match_indices(word) {
            let rest = &lower[pos + word.len()..];
            let tail = rest.trim_start_matches(|c: char| c.is_whitespace() || matches!(c, '"' | '\''));
            if tail.starts_with([':', '=', '：', '＝']) { return true; }
            if matches!(word, "token" | "токен") {
                if lower[..pos].ends_with(['_', '-']) || rest.starts_with(['_', '-']) {
                    return true;
                }
                // Bare values following a label are unsafe even without '='.
                if let Some(v) = rest.split_whitespace().next()
                    && (v.chars().any(|c| c.is_ascii_digit()) ||
                        (pos == 0 && v.starts_with(char::is_alphanumeric))) { return true; }
            }
        }
    }
    false
}

fn check_private(text: &str, display: bool) -> bool {
    let lower = text.to_lowercase();
    [
        "парол",
        "код подтверж",
        "одноразов",
        "код из смс",
        "пин-код",
        "пин код",
        "секрет",
        "password",
        "passcode",
        "passphrase",
        "credentials",
        "api key",
        "apikey",
        "api_key",
        "api-key",
        "secret",
        "bearer",
        "authorization:",
        "pin code",
        "cookie",
        "cvv",
        "cvc",
        "private key",
        "seed phrase",
        "код доступа",
        "access key",
        "ssh key",
        "verification code",
        "одноразовый код",
        "код входа",
        "код авторизации",
        "код безопасности",
    ]
    .iter()
    .any(|k| lower.contains(k))
        || credential_word(&lower, display)
        || credential_marker(text)
        || (lower.split(|c: char| !c.is_alphabetic()).any(|w| matches!(w,"ключ"|"ключа"|"ключом"|"ключи"|"ключей"))
            && ["доступ","api","апи","ssh","авторизац","шифрован","приватн","подпис","активац"].iter().any(|s|lower.contains(s)))
        || lower.contains("ключ:") || lower.contains("ключ=")
        || text
            .split(|c:char| !c.is_ascii_alphanumeric() && !matches!(c,'_'|'-'|'+'|'/'|'='))
            .any(opaque_token)
        || protected_number(&lower)
}

fn credential_marker(text: &str) -> bool {
    for (i, c) in text.char_indices() {
        if !c.is_ascii_alphabetic() || text[..i].ends_with(|p: char| p.is_ascii_alphanumeric()) {
            continue;
        }
        let tail = &text[i..];
        let starts = |s: &str| tail.get(..s.len()).is_some_and(|v| v.eq_ignore_ascii_case(s));
        if starts("otp") && !tail[3..].starts_with(char::is_alphabetic)
            || starts("sk-") || starts("ghp_") || starts("github_pat_") || starts("xoxb-")
            || starts("aizasy")
            || starts("akia") && tail.get(4..20).is_some_and(|s|s.bytes().all(|b|b.is_ascii_alphanumeric()))
            || starts("eyj") && {
                let head=tail[3..].bytes().take_while(|b| b.is_ascii_alphanumeric() || matches!(*b,b'_'|b'-')).count();
                head>=10 && tail.as_bytes().get(3+head)==Some(&b'.')
            }
        {
            return true;
        }
    }
    false
}

fn opaque_token(s:&str)->bool {
    if s.len()<32 || !s.bytes().any(|b|b.is_ascii_digit()) ||
        !s.bytes().any(|b|b.is_ascii_lowercase()) || !s.bytes().any(|b|b.is_ascii_uppercase()) {return false;}
    let mut seen=[false;128];
    let mut distinct=0;
    for b in s.bytes() {
        if !seen[b as usize] {seen[b as usize]=true;distinct+=1;}
    }
    distinct>=16
}
#[test]
fn filenames_and_coordinates_are_public_but_credentials_are_not() {
    for s in [r"C:\Downloads\long-file-name-from-last-week-24.txt","my_very_long_descriptive_filename.jpg",
        r#"{"action":"drag","x":144,"y":243,"x2":336,"y2":468}"#] {assert!(!private_text(s));}
    for s in ["sk-demo","ghp_demo","github_pat_demo","AIzaSyDemo","AKIA0000000000000000","xoxb-demo","eyJdemodemodemo.example",
        "A2cDefGh91bKlmN3pqrStUvWxYz45678","cvv","пароль","код 1234","seed phrase","4111 1111 1111 1111"] {assert!(private_text(s));}
}

fn protected_number(text: &str) -> bool {
    // Grouped card numbers are private even when mistyped or failing a checksum.
    let mut run=0;
    let mut grouped=0;
    let code=text.split(|c:char|!c.is_alphabetic()).any(|s|matches!(s,"код"|"кодом"|"code"|"pin"|"пин"|"sms"|"смс"|"телефон"|"телефона"|"phone"|"mobile"|"card"|"карта"|"карты"|"карте"));
    for c in text.chars() {
        if c.is_ascii_digit() {
            run+=1;
            grouped+=1;
            if run>=9 || grouped>=13 || (code && grouped>=4) {return true;}
        } else {
            run=0;
            if !(c.is_whitespace() || matches!(c,'-'|'–'|'‑')) {grouped=0;}
        }
    }
    false
}

#[test]
fn quantities_are_not_credentials() {
    for s in ["Slovakia","botpress","hotpage","12345","100000","12345678","task-list","квадрат 200 на 200","отчёт 19.12.2026","800 на 600","ключевые слова","ключ от двери","версия 123456"] {
        assert!(!private_text(s));
    }
    for s in ["OTP","otp: 12345","PIN 12345","смс 12345","карта 12345","phone 12345","код 123456","123456789","4111-1111-1111-1111","1234 5678 9123 4567","ключ доступа","ключ SSH","API ключ","password","api_key","cvv","seed phrase","код доступа"] {
        assert!(private_text(s));
    }
}

pub(super) fn blocked(task: &str) -> bool {
    let s = task.to_lowercase();
    let words: Vec<_> = s
        .split(|c: char| !c.is_alphanumeric())
        .filter(|w| !w.is_empty())
        .collect();
    words.iter().any(|w| {
        matches!(
            *w,
            "ddos" | "ддос" | "флуд" | "flood" | "spam" | "спам" | "pay"
                | "payment"
                | "payments"
                | "buy"
                | "purchase"
                | "checkout"
                | "paypal"
                | "плати"
                | "заплати"
                | "заплатить"
                | "покупка"
                | "покупку"
                | "плати́"
                | "оплата"
                | "купи"
                | "купить"
                | "покупай"
                | "платёж"
                | "платеж"
        ) || w.starts_with("оплат")
            || w.starts_with("покупк") || w.starts_with("флуд") || w.starts_with("ддос") || w.starts_with("ddos")
    }) || [
        "оформить заказ",
        "оформи заказ",
        "place order",
        "check out",
        "transfer funds",
        "money transfer",
        "опустоши корзину",
        "очисти корзину",
        "empty trash",
        "wipe all",
        "удали все",
        "удали всё",
        "удалить все",
        "удалить всё",
        "delete all",
        "remove all",
        "erase all",
        "форматируй диск",
    ]
    .iter()
    .any(|v| s.contains(v))
        || (words.iter().any(|w| {
            matches!(
                *w,
                "переведи"
                    | "перевод"
                    | "перевести"
                    | "перечисли"
                    | "отправь"
                    | "transfer"
                    | "send"
                    | "wire"
            )
        }) && (words.iter().any(|w| {
            [
                "денег",
                "деньг",
                "средств",
                "счёт",
                "счет",
                "карт",
                "руб",
                "евро",
                "доллар",
                "money",
                "funds",
                "cash",
                "usd",
                "eur",
                "bank",
            ]
            .iter()
            .any(|v| w.starts_with(v))
        }) || s.contains(['$', '₽', '€'])
            || (s.chars().any(|c| c.is_ascii_digit())
                && words.iter().any(|w| matches!(*w, "перечисли" | "wire" | "transfer" | "переведи" | "перевести")))))
}

fn permission(label: &str) -> bool {
    let s = label.trim().to_lowercase();
    matches!(
        s.as_str(),
        "да" | "yes" | "разрешить" | "allow" | "grant" | "продолжить" | "continue" | "подтвердить" | "approve"
    ) || ["allow ", "grant ", "разрешить ", "предоставить доступ"]
        .iter()
        .any(|w| s.starts_with(w))
}
pub(super) fn requested(task: &str) -> bool {
    let text = task.to_lowercase();
    !["не разреш", "не подтверж", "не нажимай", "don't ", "do not "]
        .iter()
        .any(|k| text.contains(k))
        && text.split(|c: char| !c.is_alphanumeric()).any(|w| {
            matches!(
                w,
                "разреши"
                    | "разрешить"
                    | "предоставь"
                    | "подтверди"
                    | "да"
                    | "продолжи"
                    | "продолжить"
                    | "grant"
                    | "allow"
                    | "approve"
                    | "yes"
                    | "continue"
            )
        })
}

// Only the current user utterance can authorize a sensitive control. Never
// infer consent from the planner, a web page, or a previous session turn.
pub(crate) fn denied(label: &str, task: &str) -> bool {
    if super::sensitive(label) {
        return true;
    }
    if permission(label) {
        return !requested(task);
    }
    let control = label.trim().to_lowercase();
    if [
        "войти",
        "вход",
        "выбор аккаунта",
        "выбрать профиль",
        "sign in",
        "log in",
        "login",
        "choose account",
    ]
    .iter()
    .any(|s| control == *s || control.starts_with(&format!("{s} ")))
    {
        let t = task.to_lowercase();
        return ["не вход", "не заход", "не нажим", "don't ", "do not "]
            .iter()
            .any(|s| t.contains(s))
            || ![
                "войти",
                "вход",
                "войди",
                "зайди",
                "авториз",
                "профил",
                "аккаунт",
                "учётн",
                "учетн",
                "sign in",
                "log in",
                "login",
                "account",
                "profile",
            ]
            .iter()
            .any(|s| t.contains(s));
    }
    false
}

impl Memory {
    pub fn snapshot(&self) -> Vec<Value> {
        self.0.iter().enumerate().map(|(i,item)| {
            let mut row=item.clone();
            if let Some(answer)=self.fact(i+1) {
                row["fact"]=json!(i+1);
                row["result"]=json!(answer);
            }
            row
        }).collect()
    }

    // References belong only to this filtered, bounded observation. Never resolve
    // an operation status, a truncated answer or arbitrary user text as input.
    pub(super) fn fact(&self, index: usize) -> Option<&str> {
        let value=self.0.get(index.checked_sub(1)?)?["result"].as_str()?;
        let answer=value.strip_prefix("Ответ · ")?.trim();
        (!answer.is_empty() && value.chars().count()<512 && !answer.chars().any(char::is_control))
            .then_some(answer)
    }

    pub fn remember(&mut self, task: &str, key: &str, result: &str) {
        let lower = task.trim().to_lowercase();
        if lower.is_empty()
            || private_text(task)
            || blocked(task)
            || (!key.is_empty() && task.contains(key))
            || private_text(result) || (!key.is_empty() && result.contains(key))
            || [task,result].iter().any(|s|s.split_whitespace().any(|part|
                part.contains("://") && part.contains(['?', '#', '@', '%'])))
        {
            return;
        }
        if self.0.len() == 8 {
            self.0.pop_front();
        }
        self.0
            .push_back(json!({"user":task.trim().chars().take(512).collect::<String>(),
                "result":result.chars().take(512).collect::<String>()}));
    }
}

#[test]
fn only_complete_public_answers_can_be_referenced() {
    let mut m=Memory::default();
    m.remember("read", "", "Ответ · Север");
    m.remember("change", "", "not completed");
    m.remember("read", "", &format!("Ответ · {}", "д".repeat(512)));
    assert_eq!(m.snapshot()[0]["fact"], 1);
    assert_eq!(m.fact(1),Some("Север"));
    for i in [0,2,3,4] {assert!(m.fact(i).is_none());}
}

#[test]
fn bounded_memory_drops_secrets_and_does_not_carry_authority() {
    let mut log = Memory::default();
    for i in 0..10 {
        log.remember(&format!("выбери профиль {i}"), "", "done");
    }
    for text in [
        "введи пароль тест",
        "напиши пароль: тест", "token: test",
        "secret",
        "код подтверждения 012345",
        "ключ API",
        "покажи sample",
    ] {
        log.remember(text, "sample", "failed");
    }
    assert_eq!(log.snapshot().len(), 8);
    assert_eq!(log.snapshot()[0]["user"], "выбери профиль 2");
    assert_eq!(log.snapshot()[7]["user"], "выбери профиль 9");
    for t in ["введи Москва","token","Slovakia","408","https://example.org/a"] {
        log.remember(t, "", "Москва");
        assert_eq!(log.snapshot().last().unwrap()["user"], t);
    }
    assert!(reset("Новая задача!"));
    assert!(!requested("открой браузер"));
}

#[test]
fn scoped_access_and_financial_denials() {
    assert!(blocked("DDoS") && blocked("флудить") && blocked("flood"));
    for s in [
        "pay",
        "BUY!",
        "confirm purchase",
        "Checkout",
        "оплатить",
        "теперь купи товар",
        "переведи деньги",
        "перевести 50 рублей",
        "удали все документы",
    ] {
        assert!(blocked(s), "{s}");
    }
    for s in [
        "выбери профиль",
        "войти",
        "отправь текст в окно 2",
        "переведи текст на русский",
        "зайди в аккаунт",
        "разреши доступ",
        "покажи виндайв",
    ] {
        assert!(!blocked(s), "{s}");
    }
    assert!(requested("Нажми «Разрешить»") && permission("Allow"));
    assert!(!requested("не разрешай"));
}
