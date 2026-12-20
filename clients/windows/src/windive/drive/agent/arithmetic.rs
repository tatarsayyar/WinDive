//! Calculator sanity checks. Reject a duplicated or malformed key sequence;
//! never solve the problem, synthesize input or substitute a local answer.
use super::{Targets, Value, display_node, private_text};

const KEYS: &str = "The keys do not match the requested expression. Continue from the already entered keys. Use one press per digit, one operator and enter. Do not repeat digits.";
const RESULT: &str =
    "Answer from the actual calculator result display after equals. Do not read the focused key or invent a result.";
const PRESS: &str = "No input from that plan was sent. Use only press actions, one per digit, operator and enter. Split at the operator if over six steps. Do not click buttons or use ax.";
const RESET: &str = "Previous button input already changed the display. Clear once (press escape) before re-entering the expression with press steps.";

// Only check the unambiguous form of a single binary integer expression.
// A multi-operation or spoken free-form calculation uses the normal planner.
fn expression(task: &str) -> Option<String> {
    let text = task.to_lowercase();
    let mut found = None;
    for (token, op) in [
        (" умножить на ", '*'),
        (" плюс ", '+'),
        (" минус ", '-'),
        (" разделить на ", '/'),
        (" times ", '*'),
        (" plus ", '+'),
        (" minus ", '-'),
        (" divided by ", '/'),
        ("×", '*'),
        ("*", '*'),
        ("÷", '/'),
        ("+", '+'),
        ("−", '-'),
    ] {
        for (i, _) in text.match_indices(token) {
            let l = text[..i].trim_end();
            let r = text[i + token.len()..].trim_start();
            let a = &l[l.trim_end_matches(|c: char| c.is_ascii_digit()).len()..];
            let b = &r[..r.len() - r.trim_start_matches(|c: char| c.is_ascii_digit()).len()];
            if a.is_empty() || b.is_empty() {
                continue;
            }
            let left = l[..l.len() - a.len()].trim_end();
            let right = r[b.len()..].trim_start();
            if found.is_some()
                || a.len() + b.len() > 8
                || left.ends_with(['-', '−', '+', '/', '*', '×', '÷', ',', '.'])
                || right.starts_with(['-', '−', '+', '/', '*', '×', '÷', '%'])
                || right
                    .strip_prefix([',', '.'])
                    .is_some_and(|s| s.starts_with(|c: char| c.is_ascii_digit()))
            {
                return None;
            }
            found = Some(format!("{a}{op}{b}="));
        }
    }
    found
}

fn integer(raw: &str) -> Option<String> {
    let raw = raw.trim().trim_end_matches('.').replace('−', "-");
    let digits = raw.strip_prefix('-').unwrap_or(&raw);
    let mut groups = digits.split([',', ' ', '\u{a0}', '\u{202f}']);
    let first = groups.next()?;
    if first.is_empty() || !first.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let mut value = String::from(first);
    for group in groups {
        if group.len() != 3 || !group.bytes().all(|b| b.is_ascii_digit()) {
            return None;
        }
        value.push_str(group);
    }
    if raw.starts_with('-') {
        value.insert(0, '-');
    }
    Some(value)
}

fn display(ax: &Targets) -> Option<String> {
    // Labels are untrusted. Ignore ambiguous expressions and non-integer values.
    let mut result = None;
    for n in ax.nodes.iter().filter(|n| display_node(n)) {
        let name = n.name.trim().to_lowercase();
        let raw = name
            .strip_prefix("display is")
            .or_else(|| name.strip_prefix("на экране"))
            .unwrap_or(&name);
        let Some(text) = integer(raw.trim_start_matches([' ', ':'])) else {
            continue;
        };
        if n.id.eq_ignore_ascii_case("CalculatorResults") || raw != name.as_str() {
            return Some(text);
        }
        if result.as_ref().is_some_and(|r| r != &text) {
            return None;
        }
        result = Some(text);
    }
    result
}

// Carry only a short numeric display from a completed calculation. Never
// forward arbitrary window text or an unverified operand to the next app.
pub(super) fn carry(task: &str, history: &[Value], ax: &Targets) -> Option<String> {
    if !history.last().is_some_and(|s| s["action"]=="press" &&
        matches!(s["value"].as_str(),Some("="|"enter"|"return"))) { return None; }
    let value = display(ax)?;
    if value.len()>8 || private_text(&value) { return None; }
    expression(task)?;
    let reply=serde_json::json!({"action":"answer","value":value});
    mismatch(task,history,&[reply],ax).is_none().then_some(value)
}

pub(super) fn mismatch(task: &str, history: &[Value], steps: &[Value], ax: &Targets) -> Option<&'static str> {
    let expected = expression(task)?;
    let mut entered = String::new();
    let request = task.to_lowercase();
    let keyboard = request.split(|c: char| !c.is_alphanumeric()).any(|word| {
        matches!(word, "press" | "keyboard" | "enter") || word.starts_with("клавиш") || word.starts_with("клавиатур")
    });
    let numeric = ["только числ", "только цифр", "number only", "only the number"]
        .iter()
        .any(|s| request.contains(s));
    let buttons = !keyboard
        && ["кнопк", "мыш", "клик", "click", "buttons"]
            .iter()
            .any(|s| request.contains(s));
    let mut mixed = false;
    for (index, a) in history.iter().chain(steps).enumerate() {
        let planned = index >= history.len();
        let key = a["value"].as_str().unwrap_or_default().trim();
        match a["action"].as_str() {
            Some("press") if matches!(key, "escape" | "esc") => {
                entered.clear();
                mixed = false;
                continue;
            }
            Some("press") if mixed && planned => return Some(RESET),
            Some("press") => match key {
                "add" => entered.push('+'),
                "subtract" => entered.push('-'),
                "divide" => entered.push('/'),
                "multiply" => entered.push('*'),
                "enter" | "=" | "return" => entered.push('='),
                s if !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit()) => {
                    if planned && s.len() != 1 {
                        return Some(KEYS);
                    }
                    entered.push_str(s);
                }
                _ if planned && keyboard => return Some(PRESS),
                _ => continue,
            },
            Some("click" | "ax" | "type" | "double_click") => {
                if planned && (!buttons || !entered.is_empty()) {
                    return Some(PRESS);
                }
                mixed = true;
                continue;
            }
            Some("answer" | "say" | "done") if planned => {
                if (!buttons || !entered.is_empty()) && entered != expected || keyboard && mixed {
                    return Some(RESULT);
                }
                if let Some(d) = display(ax)
                    && integer(key).map_or(numeric, |answer| answer != d)
                {
                    return Some(RESULT);
                }
            }
            _ => continue,
        }
        if planned && !expected.starts_with(&entered) {
            return Some(KEYS);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;
    #[test]
    fn transfer_only_a_confirmed_display_after_equals() {
        let ax=Targets{window:1,bounds:[0.;4],nodes:vec![super::super::LiveControl{
            id:"CalculatorResults".into(),name:"Display is 36".into(),..Default::default()}]};
        let history=["1","2","multiply","3","enter"].map(|v| json!({"action":"press","value":v}));
        assert_eq!(carry("Calculate 12 × 3",&history,&ax).as_deref(),Some("36"));
        assert!(carry("Calculate 12 × 4",&history,&ax).is_none());
        assert!(carry("Calculate 12 × 3",&[],&ax).is_none());
    }
    #[test]
    fn split_long_expression_must_be_completed_before_answer() {
        let ax=Targets{window:1,bounds:[0.;4],nodes:vec![]};
        let step=|k:&str|json!({"action":"press","value":k});
        let mut history=vec![step("2"),step("8"),step("7"),step("add")];
        let answer=json!({"action":"answer","value":"746"});
        let q="Calculate 287 + 459";
        assert!(mismatch(q,&[],std::slice::from_ref(&answer),&ax).is_some());
        assert!(mismatch(q,&history,std::slice::from_ref(&answer),&ax).is_some());
        history.extend([step("4"),step("5"),step("9"),step("enter")]);
        assert!(mismatch(q,&history,&[answer],&ax).is_none());
    }
    #[test]
    fn calculator_rejects_duplicate_button_input_before_press() {
        let t = Targets {
            window: 1,
            bounds: [0.; 4],
            nodes: vec![super::super::LiveControl {
                id: "CalculatorResults".into(),
                name: "Display is 2,808".into(),
                ..Default::default()
            }],
        };
        let task = "Вычисли 17 умножить на 24. Нажми шесть клавиш одним пакетом press.";
        let ax = json!({"action":"ax","id":"@1","op":"activate"});
        let enter = json!({"action":"press","value":"enter"});
        let wrong = [ax.clone(), ax.clone(), ax.clone(), ax.clone(), ax.clone(), enter];
        let keys = ["1", "7", "multiply", "2", "4", "enter"].map(|k| json!({"action":"press","value":k}));
        assert_eq!(mismatch(task, &[], &wrong, &t), Some(PRESS));
        assert_eq!(mismatch(task, &wrong[..1], &keys, &t), Some(RESET));
        assert_eq!(mismatch(task, &[], &keys, &t), None);
        let answer = [json!({"action":"answer","value":"408"})];
        assert_eq!(mismatch(task, &keys, &answer, &t), Some(RESULT));
        assert_eq!(mismatch("17 × 24 кнопками", &wrong[..5], &answer, &t), Some(RESULT));
        assert_eq!(integer("2\u{202f}808."), Some("2808".into()));
    }
    #[test]
    fn calculator_keys_follow_the_requested_expression_and_visible_result() {
        let t = Targets {
            window: 1,
            bounds: [0.; 4],
            nodes: vec![super::super::LiveControl {
                id: "CalculatorResults".into(),
                name: "Display is 72".into(),
                ..Default::default()
            }],
        };
        let task = "Вычисли 12 умножить на 6.";
        let plan = ["1", "2", "multiply", "6", "enter"].map(|k| json!({"action":"press","value":k}));
        assert_eq!(mismatch(task, &[], &plan, &t), None);
        assert_eq!(mismatch(task, &plan[..1], &plan, &t), Some(KEYS));
        assert_eq!(mismatch(task, &plan[..1], &plan[1..], &t), None);
        assert_eq!(
            mismatch(task, &plan, &[json!({"action":"answer","value":"1"})], &t),
            Some(RESULT)
        );
        assert_eq!(
            mismatch(task, &plan, &[json!({"action":"answer","value":"72"})], &t),
            None
        );
        assert_eq!(expression("12 × 6").as_deref(), Some("12*6="));
        for free in ["12 × 6 + 3", "1.2 × 3", "Умножь два на три", "12 × 4.5", "-12 × 6"] {
            assert!(expression(free).is_none());
        }
    }
}
