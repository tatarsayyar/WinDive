//! Local, deterministic Russian voice mode commands and spoken numbers.
#[derive(Clone, Debug, PartialEq)]
pub enum Intent {
    Voice(bool),
    Dictate(bool),
}
use Intent::*;
pub fn norm(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars().flat_map(char::to_lowercase) {
        if c == '&' { continue; }
        if c.is_alphanumeric() || matches!(c, '+' | '−' | '×' | '÷' | '=') {
            out.push(if c == 'ё' { 'е' } else { c });
        } else if !out.is_empty() && !out.ends_with(' ') {
            out.push(' ')
        }
    }
    out.trim_end().to_owned()
}
pub fn number(s: &str) -> Option<usize> {
    let n = match s {
        "один" | "одна" | "первый" | "первую" | "первое" => 1,
        "два" | "две" | "второй" | "вторую" | "второе" => 2,
        "три" | "третий" | "третью" | "третье" => 3,
        "четыре" | "четвертую" | "четвертый" => 4,
        "пять" | "пятую" => 5,
        "шесть" => 6,
        "семь" => 7,
        "восемь" => 8,
        "девять" => 9,
        "десять" => 10,
        "одиннадцать" => 11,
        "двенадцать" => 12,
        "тринадцать" => 13,
        "четырнадцать" => 14,
        "пятнадцать" => 15,
        "шестнадцать" => 16,
        "семнадцать" => 17,
        "восемнадцать" => 18,
        "девятнадцать" => 19,
        "двадцать" => 20,
        "тридцать" => 30,
        "сорок" => 40,
        "пятьдесят" => 50,
        "шестьдесят" => 60,
        "семьдесят" => 70,
        "восемьдесят" => 80,
        "девяносто" => 90,
        _ => {
            if let Some((a, b)) = s.split_once(' ') {
                let tens = number(a)?;
                if tens < 20 || tens % 10 != 0 || b.contains(' ') { return None; }
                let ones = number(b)?;
                if ones > 9 { return None; }
                tens + ones
            } else {
                s.parse::<usize>().ok()?
            }
        }
    };
    (1..=99).contains(&n).then_some(n)
}
pub fn parse(s: &str) -> Option<Intent> {
    let s = norm(s);
    let s = s.strip_prefix("компьютер ").unwrap_or(&s);
    match s {
        "включи голосовые ответы" | "отвечай голосом" | "включи озвучку" | "включи голос" => Some(Voice(true)),
        "выключи голосовые ответы" | "выключи озвучку" | "без озвучки" | "выключи голос" => Some(Voice(false)),
        "начни диктовку" | "включи диктовку" | "непрерывная диктовка" => Some(Dictate(true)),
        "закончи диктовку" | "выключи диктовку" | "заверши диктовку" | "останови диктовку"
        | "отключи диктовку" | "режим команд" | "перейди в режим команд" => Some(Dictate(false)),
        _ => None,
    }
}
