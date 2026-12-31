//! Local, deterministic Russian commands. Unknown selectors never fall through to a cloud click.
#[cfg(feature="desktop-lab")]
use crate::platform::uia::control;
#[cfg(feature="desktop-lab")]
use crate::platform::win::ax::{DataRole, LiveControl};
#[derive(Clone, Debug, PartialEq)]
pub enum Intent {
    #[cfg(feature = "desktop-lab")]
    See(String),
    #[cfg(feature = "desktop-lab")]
    Press(String),
    #[cfg(feature = "desktop-lab")]
    Focus(String),
    #[cfg(feature = "desktop-lab")]
    Set(String, bool),
    #[cfg(feature = "desktop-lab")]
    Drag(String, String),
    #[cfg(feature = "desktop-lab")]
    Numbers,
    #[cfg(feature = "desktop-lab")]
    Hide,
    #[cfg(feature = "desktop-lab")]
    Next(i32),
    #[cfg(feature = "desktop-lab")]
    Choose(usize),
    #[cfg(feature = "desktop-lab")]
    Commit,
    #[cfg(feature = "desktop-lab")]
    Back,
    #[cfg(feature = "desktop-lab")]
    Read,
    Voice(bool),
    Dictate(bool),
    #[cfg(feature = "desktop-lab")]
    Screen(usize),
    #[cfg(feature = "desktop-lab")]
    Watch(String),
    #[cfg(feature = "desktop-lab")]
    Grid,
    #[cfg(feature = "desktop-lab")]
    Zoom(usize),
    #[cfg(feature = "desktop-lab")]
    Point(usize),
}
use Intent::*;
pub fn norm(s: &str) -> String {
    let mut out = String::new();
    for c in s.chars().flat_map(char::to_lowercase) {
        if c == '&' {
            continue;
        }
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
                if tens < 20 || tens % 10 != 0 || b.contains(' ') {
                    return None;
                }
                let ones = number(b)?;
                if ones > 9 {
                    return None;
                }
                tens + ones
            } else {
                s.parse::<usize>().ok()?
            }
        }
    };
    (1..=99).contains(&n).then_some(n)
}
#[cfg(feature = "desktop-lab")]
fn strip<'a>(s: &'a str, prefixes: &[&str]) -> Option<&'a str> {
    prefixes
        .iter()
        .find_map(|p| s.strip_prefix(p))
        .filter(|s| !s.is_empty())
}
pub fn parse(s: &str) -> Option<Intent> {
    let s = norm(s);
    let s = s.strip_prefix("компьютер ").unwrap_or(&s);
    match s {
        "включи голосовые ответы" | "отвечай голосом" | "включи озвучку" | "включи голос" => {
            return Some(Voice(true));
        }
        "выключи голосовые ответы" | "выключи озвучку" | "без озвучки" | "выключи голос" => {
            return Some(Voice(false));
        }
        "начни диктовку" | "включи диктовку" | "непрерывная диктовка" => {
            return Some(Dictate(true));
        }
        "закончи диктовку"
        | "выключи диктовку"
        | "заверши диктовку"
        | "останови диктовку"
        | "отключи диктовку"
        | "режим команд"
        | "перейди в режим команд" => return Some(Dictate(false)),
        _ => {}
    }
    #[cfg(feature = "desktop-lab")]
    {
        return parse_lab(s);
    }
    #[cfg(not(feature = "desktop-lab"))]
    None
}
#[cfg(feature = "desktop-lab")]
fn parse_lab(s: &str) -> Option<Intent> {
    Some(match s {
        "покажи номера" | "покажи кнопки" | "покажи элементы" | "номера" | "пронумеруй кнопки" => {
            Numbers
        }
        "убери подсказки" | "убери подсказку" | "скрой номера" | "убери номера" | "скрой сетку" | "убери сетку" => {
            Hide
        }
        "покажи сетку" | "сетка" => Grid,
        "другую" | "нет другую" | "другой" | "нет другой" | "следующий" | "следующая" | "следующую" => {
            Next(1)
        }
        "предыдущую" | "предыдущий" | "назад к предыдущей" => Next(-1),
        "вернись к предыдущему окну" | "вернись в предыдущее окно" | "вернись обратно" | "вернись" => {
            Back
        }
        "нажми" | "нажми ее" | "нажми его" | "нажми эту" | "выбери эту" | "нажми здесь" | "нажми выбранное" => {
            Commit
        }
        "что выбрано" | "что выделено" | "проверь результат" | "что изменилось" => {
            Read
        }
        _ => {
            if let Some(v) = strip(s, &["перетащи ", "перемести элемент "]) {
                let (a, b) = v.split_once(" на ").or_else(|| v.split_once(" в "))?;
                if a.is_empty() || b.is_empty() {
                    return None;
                }
                Drag(a.into(), b.into())
            } else if let Some(v) = strip(s, &["экран ", "монитор ", "выбери экран ", "выбери монитор "])
            {
                Screen(if matches!(v, "авто" | "автоматически" | "активного окна") {
                    0
                } else {
                    number(v)?
                })
            } else if let Some(v) = strip(s, &["приблизь ячейку ", "приблизь ", "увеличь ячейку "])
            {
                Zoom(number(v)?)
            } else if let Some(v) = strip(s, &["нажми ячейку сетки ", "нажми клетку "]) {
                Point(number(v)?)
            } else if let Some(v) = strip(s, &["нажми номер ", "нажми на номер ", "нажать номер "])
            {
                Press(format!("номер {}", number(v)?))
            } else if let Some(v) =
                strip(s, &["выбери номер ", "покажи номер ", "номер ", "нет ", "выбери "]).and_then(number)
            {
                Choose(v)
            } else if let Some(v) = strip(s, &["покажи где ", "подсвети ", "обведи ", "покажи элемент "])
            {
                See(v.into())
            } else if let Some(v) = s.strip_prefix("покажи ").filter(|v| {
                v.starts_with("кнопку ")
                    || v.starts_with("ссылку ")
                    || v.starts_with("вкладку ")
                    || v.starts_with("поле ")
            }) {
                See(v.into())
            } else if let Some(v) = s.strip_prefix("дождись кнопки ") {
                Watch(format!("кнопку {v}"))
            } else if let Some(v) = strip(s, &["следи за ", "найди когда появится "]) {
                Watch(v.into())
            } else if let Some(v) = strip(
                s,
                &["перейди в поле ", "выбери поле ", "фокус на ", "поставь курсор в поле "],
            ) {
                Focus(v.into())
            } else if let Some(v) = strip(s, &["включи флажок ", "отметь флажок ", "поставь галочку "])
            {
                Set(v.into(), true)
            } else if let Some(v) = strip(s, &["выключи флажок ", "сними флажок ", "сними галочку "])
            {
                Set(v.into(), false)
            } else if let Some(v) = s.strip_prefix("открой вкладку ").filter(|v| !v.is_empty()) {
                Press(format!("вкладку {v}"))
            } else if let Some(v) = strip(
                s,
                &["нажми на ", "нажми ", "нажать ", "кликни по ", "кликни ", "выбери "],
            ) {
                    if matches!(v, "ввод" | "энтер" | "ctrl+f" | "ctrl + f") {
                    return None;
                }
                Press(v.into())
            } else {
                return None;
            }
        }
    })
}
// Resolve a spoken role before ranking names. An exact match on the wrong
// kind of control must never outrank the requested link, row or field.
#[cfg(feature="desktop-lab")]
fn target_name<'a>(n: &LiveControl, query: &'a str) -> Option<&'a str> {
    use control::*;
    let Some((role, name)) = query.split_once(' ') else {
        return Some(query);
    };
    let ok = match role {
        "кнопка" | "кнопку" => matches!(n.kind, BUTTON | SPLIT_BUTTON),
        "ссылку" | "ссылка" => n.kind == HYPERLINK,
        "поле" => matches!(n.kind, EDIT | COMBO_BOX | DOCUMENT),
        "вкладку" | "вкладка" => n.kind == TAB_ITEM,
        "строку" | "строка" => {
            matches!(n.kind, DATA_ITEM | LIST_ITEM | TREE_ITEM) && n.data_role != DataRole::Cell
        }
        "ячейку" | "ячейка" => n.kind == DATA_ITEM && n.data_role != DataRole::Row,
        "меню" => n.kind == MENU_ITEM,
        "пункт" if name.starts_with("меню ") => {
            return (n.kind == MENU_ITEM).then_some(&name["меню ".len()..]);
        }
        "пункт" => matches!(n.kind, MENU_ITEM | LIST_ITEM | TREE_ITEM),
        "узел" => n.kind == TREE_ITEM,
        "список" => n.kind == COMBO_BOX,
        "переключатель" => n.kind == RADIO_BUTTON || n.toggle.is_some(),
        "флажок" | "галочку" => n.kind == CHECK_BOX || n.toggle.is_some(),
        "элемент" => true,
        _ => return Some(query),
    };
    ok.then_some(name)
}
#[cfg(feature="desktop-lab")]
pub fn score(n: &LiveControl, query: &str) -> u8 {
    if !n.enabled || n.data_role == DataRole::Wrapper {
        return 0;
    }
    let Some(mut q) = target_name(n, query) else { return 0 };
    if let Some(v) = q.strip_prefix("на ") {
        q = v
    }
    if q.is_empty() {
        return 0;
    }
    let name = norm(&n.name);
    let id = norm(&n.id);
    if n.kind == control::TAB_ITEM && query.starts_with("вкладку ") {
        // Russian ASR often hears the Office Home tab as «Главное».
        // An exact title still wins over this alias, and ties ask for a choice.
        if matches!(q, "главное" | "главные") && matches!(name.as_str(), "главная" | "home") {
            return 6;
        }
        let alias = match q {
            "данные" => "data",
            "вид" => "view",
            "главная" => "home",
            "вставка" => "insert",
            "формулы" => "formulas",
            "разметка страницы" => "page layout",
            "рецензирование" => "review",
            _ => "",
        };
        if !alias.is_empty() && name == alias {
            return 6;
        }
    }
    // Windows Calculator localizes names; its AutomationIds are stable across languages.
    let key = match q {
        "ноль" | "нуль" | "0" => "num0button",
        "один" | "единицу" | "1" => "num1button",
        "два" | "двойку" | "2" => "num2button",
        "три" | "3" => "num3button",
        "четыре" | "4" => "num4button",
        "пять" | "5" => "num5button",
        "шесть" | "6" => "num6button",
        "семь" | "7" => "num7button",
        "восемь" | "8" => "num8button",
        "девять" | "9" => "num9button",
        "плюс" | "+" => "plusbutton",
        "минус" | "−" => "minusbutton",
        "умножить" | "умножение" | "×" => "multiplybutton",
        "разделить" | "деление" | "÷" => "dividebutton",
        "равно" | "равняется" | "=" => "equalbutton",
        "очистить" | "сброс" => "clearbutton",
        _ => "",
    };
    if name == q && n.actionable() {
        return 9;
    }
    if q == id || (!key.is_empty() && id == key) {
        return 8;
    }
    let named = name == q || norm(n.name.split(['(', '[', '\t']).next().unwrap_or("")) == q;
    if named {
        return if n.actionable() { 7 } else { 5 };
    }
    if q.len() >= 3 && format!(" {name} ").contains(&format!(" {q} ")) {
        return if n.actionable() { 3 } else { 1 };
    }
    0
}
#[cfg(feature="desktop-lab")]
pub fn matches(nodes: &[LiveControl], q: &str, field: bool) -> Vec<LiveControl> {
    filtered(nodes, q, field, false)
}
#[cfg(feature="desktop-lab")]
pub fn filtered(nodes: &[LiveControl], q: &str, field: bool, toggle: bool) -> Vec<LiveControl> {
    let mut best = 1u8;
    let mut out = Vec::new();
    for n in nodes {
        if toggle && n.toggle.is_none() {
            continue;
        }
        if field && !matches!(n.kind, control::EDIT | control::DOCUMENT | control::COMBO_BOX) {
            continue;
        }
        let rank = score(n, q);
        if rank < best {
            continue;
        }
        if rank > best {
            best = rank;
            out.clear()
        }
        out.push(n.clone());
    }
    out
}
