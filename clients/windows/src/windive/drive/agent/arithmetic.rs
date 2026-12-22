//! Calculator sanity checks. Reject a duplicated or malformed key sequence;
//! never solve the problem, synthesize input or substitute a local answer.
use super::{Targets, Value, display_node, private_text};

const KEYS: &str = "The keys do not match the requested expression. Continue from the already entered keys. Use one press per digit, one operator and enter. Do not repeat digits.";
const RESULT: &str =
    "Answer from the actual calculator result display after equals. Do not read the focused key or invent a result.";
const PRESS: &str = "No input from that plan was sent. Use only press actions, one per digit, operator and enter. Split at the operator if over six steps. Do not click buttons or use ax.";
const RESET: &str = "Previous button input already changed the display. Clear once (press escape) before re-entering the expression with press steps.";
const EQUALS: [&str; 3] = ["enter", "=", "return"];

// Symbol, keyboard action, and accepted spellings in the request.
const OPERATORS: [(&str, &str, &[&str]); 4] = [
    ("*", "multiply", &[" умножить на ", " times ", "×", "*"]),
    ("+", "add", &[" плюс ", " plus ", "+"]),
    ("-", "subtract", &[" минус ", " minus ", "−"]),
    ("/", "divide", &[" разделить на ", " divided by ", "÷"]),
];

// Only an unambiguous binary integer expression is in scope.
fn expression(task: &str) -> Option<String> {
    let digit = |c: char| c.is_ascii_digit();
    let mut found = None;
    for (op, _, aliases) in OPERATORS {
        for (i, token) in aliases.iter().flat_map(|alias| task.match_indices(alias)) {
            let left = task[..i].trim_end();
            let right = task[i + token.len()..].trim_start();
            let (before, a) = left.split_at(left.trim_end_matches(digit).len());
            let (b, after) = right.split_at(right.len() - right.trim_start_matches(digit).len());
            if a.is_empty() || b.is_empty() {
                continue;
            }
            let after = after.trim_start();
            if found.is_some()
                || a.len() + b.len() > 8
                || before
                    .trim_end()
                    .ends_with(['-', '−', '+', '/', '*', '×', '÷', ',', '.'])
                || after.starts_with(['-', '−', '+', '/', '*', '×', '÷', '%'])
                || after.strip_prefix([',', '.']).is_some_and(|s| s.starts_with(digit))
            {
                return None;
            }
            found = Some(format!("{a}{op}{b}="));
        }
    }
    found
}

fn digits(s: &str) -> bool {
    !s.is_empty() && s.bytes().all(|b| b.is_ascii_digit())
}

fn integer(raw: &str) -> Option<String> {
    let mut groups = raw.trim().trim_end_matches('.').split([',', ' ', '\u{a0}', '\u{202f}']);
    let head = groups.next()?;
    if !digits(head.strip_prefix(['-', '−']).unwrap_or(head)) || !groups.clone().all(|g| g.len() == 3 && digits(g)) {
        return None;
    }
    let mut value = head.replace('−', "-");
    value.extend(groups);
    Some(value)
}

fn display(ax: &Targets) -> Option<String> {
    let mut fallback = None;
    for node in ax.nodes.iter().filter(|n| display_node(n)) {
        let label = node.name.trim().to_lowercase();
        let prefixed = label
            .strip_prefix("display is")
            .or_else(|| label.strip_prefix("на экране"));
        let Some(value) = integer(prefixed.unwrap_or(&label).trim_start_matches([' ', ':'])) else {
            continue;
        };
        if prefixed.is_some() || node.id.eq_ignore_ascii_case("CalculatorResults") {
            return Some(value);
        }
        // Conflicting unlabelled values are ambiguous, not result evidence.
        if fallback.as_ref().is_some_and(|seen| seen != &value) {
            return None;
        }
        fallback = Some(value);
    }
    fallback
}

// Return whether the current evidence supports answering, or the first plan error.
fn validate(task: &str, history: &[Value], plan: &[Value], ax: &Targets) -> Result<bool, &'static str> {
    let task = task.to_lowercase();
    let Some(expected) = expression(&task) else {
        return Ok(false);
    };
    let expected = Some(expected.as_str());
    let mentions = |hints: &[&str]| hints.iter().any(|hint| task.contains(hint));
    let keyboard = task.split(|c: char| !c.is_alphanumeric()).any(|word| {
        matches!(word, "press" | "keyboard" | "enter") || word.starts_with("клавиш") || word.starts_with("клавиатур")
    });
    let buttons = !keyboard && mentions(&["кнопк", "мыш", "клик", "click", "buttons"]);
    let numeric = mentions(&["только числ", "только цифр", "number only", "only the number"]);
    let complete = |rest, mixed| (rest == Some("") || buttons && rest == expected) && !(keyboard && mixed);
    let disagrees = |key| display(ax).is_some_and(|d| integer(key).map_or(numeric, |a| a != d));
    // None represents a diverged key sequence; only escape restores its prefix.
    let (mut rest, mut mixed) = (expected, false);
    for (i, step) in history.iter().chain(plan).enumerate() {
        let planned = i >= history.len();
        let key = step["value"].as_str().unwrap_or_default().trim();
        match (step["action"].as_str(), key) {
            (Some("press"), "escape" | "esc") => (rest, mixed) = (expected, false),
            (Some("press"), _) if planned && mixed => return Err(RESET),
            (Some("press"), _) => {
                let keys = match key {
                    k if EQUALS.contains(&k) => Some("="),
                    k if digits(k) => Some(k),
                    k => OPERATORS
                        .iter()
                        .find_map(|&(symbol, press, _)| (press == k).then_some(symbol)),
                };
                if let Some(keys) = keys {
                    rest = rest.and_then(|r| r.strip_prefix(keys));
                    if planned && (keys.len() != 1 || rest.is_none()) {
                        return Err(KEYS);
                    }
                } else if planned && keyboard {
                    return Err(PRESS);
                }
            }
            (Some("click" | "ax" | "type" | "double_click"), _) => {
                if planned && (!buttons || rest != expected) {
                    return Err(PRESS);
                }
                mixed = true;
            }
            (Some("answer" | "say" | "done"), _) if planned && (!complete(rest, mixed) || disagrees(key)) => {
                return Err(RESULT);
            }
            _ => (),
        }
    }
    Ok(complete(rest, mixed))
}

// Carry only a short numeric display from a completed calculation.
pub(super) fn carry(task: &str, history: &[Value], ax: &Targets) -> Option<String> {
    let last = history.last()?;
    if last["action"] != "press" || !EQUALS.contains(&last["value"].as_str()?) {
        return None;
    }
    let value = display(ax).filter(|value| value.len() <= 8 && !private_text(value))?;
    (validate(task, history, &[], ax) == Ok(true)).then_some(value)
}

pub(super) fn mismatch(task: &str, history: &[Value], steps: &[Value], ax: &Targets) -> Option<&'static str> {
    validate(task, history, steps, ax).err()
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn targets(display: Option<&str>) -> Targets {
        Targets {
            window: 1,
            bounds: [0.; 4],
            nodes: display.map(|name| vec![super::super::LiveControl {
                id: "CalculatorResults".into(),
                name: name.into(),
                ..Default::default()
            }]).unwrap_or_default(),
        }
    }
    #[test]
    fn transfer_only_a_confirmed_display_after_equals() {
        let ax = targets(Some("Display is 36"));
        let history=["1","2","multiply","3","enter"].map(|v| json!({"action":"press","value":v}));
        assert_eq!(carry("Calculate 12 × 3",&history,&ax).as_deref(),Some("36"));
        assert!(carry("Calculate 12 × 4",&history,&ax).is_none());
        assert!(carry("Calculate 12 × 3",&[],&ax).is_none());
    }
    #[test]
    fn split_long_expression_must_be_completed_before_answer() {
        let ax = targets(None);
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
        let t = targets(Some("Display is 2,808"));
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
        let t = targets(Some("Display is 72"));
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

    #[test]
    fn replay_distinguishes_historical_presses_from_planned_presses() {
        let ax = targets(Some("Display is 36"));
        let task = "Calculate 12 × 3";
        let press = |key: &str| json!({"action": "press", "value": key});
        let compact = ["12", "multiply", "3", "enter"].map(press);
        assert_eq!(carry(task, &compact, &ax).as_deref(), Some("36"));
        assert_eq!(mismatch(task, &[], &compact, &ax), Some(KEYS));

        let bad = [press("9"), json!({"action": "click"})];
        let plan = ["esc", "1", "2", "multiply", "3", "enter"].map(press);
        assert_eq!(mismatch(task, &bad, &plan[1..], &ax), Some(RESET));
        assert_eq!(mismatch(task, &bad, &plan, &ax), None);
        assert_eq!(mismatch(task, &bad[..1], &plan[1..], &ax), Some(KEYS));

        let mut padded = compact;
        padded[3] = press(" enter ");
        let reply = [json!({"action": "answer", "value": "36"})];
        assert_eq!(mismatch(task, &padded, &reply, &ax), None);
        assert_eq!(carry(task, &padded, &ax), None);
    }

    #[test]
    fn visible_evidence_preserves_display_order_and_answer_policy() {
        let mut ax = targets(None);
        let text = |name: &str| super::super::LiveControl {
            name: name.into(),
            kind: crate::platform::uia::control::TEXT,
            ..Default::default()
        };
        ax.nodes = vec![text("31"), text("32"), text("На экране: −2\u{202f}808.")];
        assert_eq!(display(&ax), None);
        ax.nodes.swap(1, 2);
        assert_eq!(display(&ax).as_deref(), Some("-2808"));

        let answer = |value: &str| [json!({"action": "done", "value": value})];
        assert_eq!(mismatch("3 + 1 buttons", &[], &answer("-2,808"), &ax), None);
        assert_eq!(
            mismatch("3 + 1 buttons", &[], &answer("The result is -2808"), &ax),
            None
        );
        assert_eq!(
            mismatch("3 + 1 buttons, number only", &[], &answer("The result is -2808"), &ax),
            Some(RESULT)
        );
        assert_eq!(
            mismatch("3 + 1 buttons, keyboard", &[], &answer("-2808"), &ax),
            Some(RESULT)
        );
    }
}
