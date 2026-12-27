//! One wire contract; native function arguments and structured JSON both
//! pass through the same action validator before any Win32 dispatch.
use super::{BAD_REPLY, settings::registry::Capabilities};
use serde_json::{Value, json};
use std::sync::OnceLock;

fn object(properties: Value) -> Value {
    let required = properties
        .as_object()
        .expect("static contract")
        .keys()
        .collect::<Vec<_>>();
    json!({"type":"object","additionalProperties":false,"required":required,"properties":properties})
}
pub(super) fn schema() -> &'static Value {
    static SCHEMA: OnceLock<Value> = OnceLock::new();
    SCHEMA.get_or_init(||{
        let string=json!({"type":"string"});
        let coord=json!({"type":"integer","minimum":0,"maximum":1000});
        let step=json!({"anyOf":[
            object(json!({"action":{"type":"string","enum":["open","open_path","open_url","switch","answer","done","error","say","wait","wait_for","browser_read","media","objects"]},"value":string})),
            object(json!({"action":{"type":"string","enum":["scroll","smooth_scroll","press","select_text"]},"value":string,"finish":{"type":"boolean"}})),
        object(json!({"action":{"type":"string","enum":["scroll_to"]},"value":string,"direction":{"type":"string","enum":["up","down"]}})),
            object(json!({"action":{"type":"string","enum":["list_windows"]}})),
            object(json!({"action":{"type":"string","enum":["focus_window","minimize_window","maximize_window","restore_window","close_window"]},"hwnd":{"type":"integer"},"finish":{"type":"boolean"}})),
            object(json!({"action":{"type":"string","enum":["focus_window","minimize_window","maximize_window","restore_window","close_window"]},"exe":string,"finish":{"type":"boolean"}})),
            object(json!({"action":{"type":"string","enum":["type_text"]},"text":string,"finish":{"type":"boolean"}})),
            object(json!({"action":{"type":"string","enum":["type_text"]},"fact":{"type":"integer","minimum":1,"maximum":8},"finish":{"type":"boolean"}})),
            object(json!({"action":{"type":"string","enum":["ax"]},"id":string,"op":{"type":"string","enum":["activate","focus","toggle"]},"value":string})),
            object(json!({"action":{"type":"string","enum":["click","double_click","right_click","move"]},"x":coord,"y":coord,"finish":{"type":"boolean"}})),
            object(json!({"action":{"type":"string","enum":["drag"]},"x":coord,"y":coord,"x2":coord,"y2":coord,"finish":{"type":"boolean"}})),
            object(json!({"action":{"type":"string","enum":["stroke"]},"points":{"type":"array","items":coord,"minItems":4,"maxItems":80},"finish":{"type":"boolean"}})),
            object(json!({"action":{"type":"string","enum":["highlight"]},"id":string,"shape":{"type":"string","enum":["arrow","ring","rect"]},"value":string})),
            object(json!({"action":{"type":"string","enum":["highlight"]},"x":coord,"y":coord,"shape":{"type":"string","enum":["arrow","ring"]},"value":string})),
            object(json!({"action":{"type":"string","enum":["highlight"]},"x":coord,"y":coord,"x2":coord,"y2":coord,"shape":{"type":"string","enum":["rect"]},"value":string}))
        ]});
        object(json!({"memo":string,"steps":{"type":"array","items":step,"minItems":1,"maxItems":6}}))
    })
}
pub(super) fn configure(req: &mut Value, responses: bool, caps: &Capabilities) {
    if caps.schema {
        if responses {
            req["text"] =
                json!({"format":{"type":"json_schema","name":"desktop_plan","strict":true,"schema":schema()}});
        } else {
            req["response_format"] =
                json!({"type":"json_schema","json_schema":{"name":"desktop_plan","strict":true,"schema":schema()}});
        }
    } else if caps.tools {
        req.as_object_mut()
            .unwrap()
            .remove(if responses { "text" } else { "response_format" });
        let mut f = json!({"name":"desktop_plan","strict":true,"parameters":schema()});
        if responses {
            f["type"] = json!("function");
            req["tools"] = json!([f]);
            req["tool_choice"] = json!({"type":"function","name":"desktop_plan"});
        } else {
            req["tools"] = json!([{"type":"function","function":f}]);
            req["tool_choice"] = json!({"type":"function","function":{"name":"desktop_plan"}});
        }
        req["parallel_tool_calls"] = json!(false);
    }
}

// A gateway may serialize tool arguments in content. Accept exactly one
// channel and only a validated JSON plan, never prose or two decisions.
pub(super) fn arguments(doc: &Value, responses: bool) -> Result<String, String> {
    let call = if responses {
        if doc["status"] != "completed" {
            return Err(BAD_REPLY.into());
        }
        let mut calls = doc["output"]
            .as_array()
            .ok_or(BAD_REPLY)?
            .iter()
            .filter(|c| c["type"] != "reasoning");
        let f = calls.next().ok_or(BAD_REPLY)?;
        if f["type"] != "function_call" || calls.next().is_some() {
            return Err(BAD_REPLY.into());
        }
        f
    } else {
        let choice = &doc["choices"][0];
        let message = &choice["message"];
        let reason = choice["finish_reason"].as_str();
        let calls = message["tool_calls"].as_array();
        let text = message["content"].as_str().unwrap_or_default().trim();
        #[cfg(feature = "desktop-lab")]
        if crate::lab::MEASURE.get().is_some() {
            let stop = match reason {
                Some("stop" | "STOP") => "stop",
                Some("tool_calls") => "tool",
                Some("length") => "limit",
                _ => "other",
            };
            let args = match &message["tool_calls"][0]["function"]["arguments"] {
                Value::String(_) => "string",
                Value::Object(_) => "object",
                Value::Null => "none",
                _ => "other",
            };
            println!(
                "wire stop={stop} calls={} args={args} content={} function={}",
                calls.map_or(0, Vec::len),
                !text.is_empty(),
                message["function_call"].is_object()
            );
        }
        if doc["choices"].as_array().is_none_or(|v| v.len() != 1)
            || !message["refusal"].is_null()
            || !message["function_call"].is_null()
            || !matches!(reason, Some("tool_calls" | "stop" | "STOP"))
        {
            return Err(BAD_REPLY.into());
        }
        if calls.is_none_or(Vec::is_empty) {
            if !message["tool_calls"].is_null() && calls.is_none() || !matches!(reason, Some("stop" | "STOP")) {
                return Err(BAD_REPLY.into());
            }
            return canonical(text).map_err(|_| BAD_REPLY.to_owned());
        }
        let calls = calls.ok_or(BAD_REPLY)?;
        if calls.len() != 1
            || calls[0]["type"] != "function"
            || !text.is_empty()
            || !message["content"].is_null() && !message["content"].is_string()
        {
            return Err(BAD_REPLY.into());
        }
        &calls[0]["function"]
    };
    if call["name"] != "desktop_plan" {
        return Err(BAD_REPLY.into());
    }
    let args = match &call["arguments"] {
        Value::String(s) => s.clone(),
        v if v.is_object() => v.to_string(),
        _ => return Err(BAD_REPLY.into()),
    };
    Ok(args)
}

#[test]
fn tool_is_closed_and_never_runs_multiple_or_unknown_calls() {
    let mut req = json!({"response_format":{"type":"json_object"}});
    configure(
        &mut req,
        false,
        &Capabilities {
            tools: true,
            ..Default::default()
        },
    );
    assert_eq!(req["tools"][0]["function"]["strict"], true);
    assert!(req.get("response_format").is_none());
    let mut reply = json!({"choices":[{"finish_reason":"tool_calls","message":{"tool_calls":[
        {"type":"function","function":{"name":"desktop_plan","arguments":{"steps":[{"action":"list_windows"}]}}}
    ]}}]});
    assert_eq!(
        super::normalize_plan(&arguments(&reply, false).unwrap()).unwrap()[0]["action"],
        "list_windows"
    );
    let f = &mut reply["choices"][0]["message"]["tool_calls"];
    let ok = f[0].clone();
    f.as_array_mut().unwrap().push(ok);
    assert!(arguments(&reply, false).is_err());
    reply["choices"][0]["message"]["tool_calls"]
        .as_array_mut()
        .unwrap()
        .pop();
    reply["choices"][0]["message"]["tool_calls"][0]["function"]["name"] = json!("other");
    assert!(arguments(&reply, false).is_err());
    configure(
        &mut req,
        true,
        &Capabilities {
            schema: true,
            ..Default::default()
        },
    );
    assert_eq!(req["text"]["format"]["type"], "json_schema");
    assert_eq!(schema()["additionalProperties"], false);
}

// Providers can acknowledge strict mode without enforcing it. Validate the
// same finite set of branches locally, before semantic bounds/gesture checks.
pub(super) fn validate(doc: &Value) -> Result<(), &'static str> {
    let Some(map) = doc.as_object() else {
        return Err("bad_envelope");
    };
    if !map.contains_key("steps")
        || map.keys().any(|k| !matches!(k.as_str(), "steps" | "memo"))
        || map.get("memo").is_some_and(|m| !m.is_string())
    {
        return Err("bad_envelope");
    }
    let steps = doc["steps"]
        .as_array()
        .filter(|a| (1..=6).contains(&a.len()))
        .ok_or("bad_steps")?;
    let branches = schema()["properties"]["steps"]["items"]["anyOf"]
        .as_array()
        .expect("static branches");
    for step in steps {
        let row = step.as_object().ok_or("bad_field")?;
        if !branches.iter().any(|branch| {
            let props = branch["properties"].as_object().expect("static fields");
            props.len() == row.len()
                && props.iter().all(|(name, rule)| {
                    let Some(v) = row.get(name) else { return false };
                    if let Some(ids) = rule["enum"].as_array() {
                        return ids.contains(v);
                    }
                    match rule["type"].as_str() {
                        Some("boolean") => v.is_boolean(),
                        Some("integer") => v.is_u64(),
                        Some("string") => v.is_string(),
                        Some("array") => v.as_array().is_some_and(|a| {
                            (4..=80).contains(&a.len())
                                && a.len() % 2 == 0
                                && a.iter().all(|n| n.as_u64().is_some_and(|x| x <= 1000))
                        }),
                        _ => false,
                    }
                })
        }) {
            return Err("bad_field");
        }
    }
    Ok(())
}

#[test]
fn strict_envelope_rejects_ambiguous_tools_even_if_provider_accepts_them() {
    assert!(validate(&json!({"steps":[{"action":"type_text","text":"hello","finish":true}]})).is_ok());
    assert!(validate(&json!({"memo":"1/3 added box","steps":[{"action":"click","x":100,"y":200,"finish":false}]})).is_ok());
    assert!(validate(&json!({"memo":123,"steps":[{"action":"done","value":"ok"}]})).is_err());
    assert!(validate(&json!({"steps":[{"action":"type_text","text":"hello","value":"other"}]})).is_err());
    assert!(validate(&json!({"steps":[{"action":"focus_window","hwnd":"42"}]})).is_err());
    assert!(validate(&json!({"action":"click","steps":[{"action":"done","value":"ok"}]})).is_err());
    assert!(canonical(r#"{"steps":[{"action":"answer","text":"Привет","finish":true}]}"#).is_ok());
}

// A native read or focus invalidates all subsequent targets. Replan from its receipt.
pub(super) fn canonical(reply: &str) -> Result<String, &'static str> {
    let mut doc = serde_json::from_str::<Value>(reply).map_err(|_| "invalid_json")?;
    if doc["action"].is_string() && doc.get("steps").is_none() {
        doc = json!({"steps":[doc]});
    }
    let steps = doc.get_mut("steps").and_then(Value::as_array_mut).ok_or("bad_envelope")?;
    if !(1..=6).contains(&steps.len()) {
        return Err("bad_steps");
    }
    for step in steps {
        let a = step.as_object_mut().ok_or("bad_field")?;
        if matches!(a.get("action").and_then(Value::as_str),Some("scroll"|"smooth_scroll"|"press")) {
            a.entry("finish").or_insert(json!(false));
        }
        match a.get("action").and_then(Value::as_str) {
            Some("type" | "type_text") => {
                a.insert("action".into(), json!("type_text"));
                a.entry("finish").or_insert(json!(false));
                if !a.contains_key("text")
                    && let Some(val) = a.remove("value")
                {
                    a.insert("text".into(), val);
                }
            }
            Some("answer" | "say" | "error") => {
                a.remove("finish");
                if !a.contains_key("value")
                    && let Some(val) = a.remove("text")
                {
                    a.insert("value".into(), val);
                }
                if let Some(v) = a.get("value") && v.is_number() {
                    let s = v.to_string();
                    a.insert("value".into(), json!(s));
                }
                a.entry("value").or_insert(json!(""));
            }
            Some("open" | "open_path" | "open_url" | "switch" | "wait_for" | "browser_read" | "media" | "objects") => {
                a.remove("finish");
            }
            Some("ax" | "done" | "highlight" | "list_windows") => {
                a.remove("finish");
                if a["action"] == "list_windows" {
                    if a.get("value").is_some_and(|v| v == "") {
                        a.remove("value");
                    }
                } else {
                    a.entry("value").or_insert(json!(""));
                }
            }
            Some("stroke") => {
                a.entry("finish").or_insert(json!(false));
            }
            Some("focus_window" | "minimize_window" | "maximize_window" | "restore_window" | "close_window") => {
                a.entry("finish").or_insert(json!(false));
                if !a.contains_key("exe")
                    && !a.contains_key("hwnd")
                    && let Some(val) = a.remove("value")
                {
                    let k = if val.as_str().is_some_and(|v| v.to_ascii_lowercase().ends_with(".exe")) {
                        "exe"
                    } else {
                        "hwnd"
                    };
                    a.insert(k.into(), val);
                }
                if let Some(id) = a
                    .get("hwnd")
                    .and_then(Value::as_str)
                    .and_then(|v| v.parse::<u64>().ok())
                {
                    a.insert("hwnd".into(), json!(id));
                }
            }
            Some("click" | "double_click" | "right_click" | "move" | "drag") => {
                if a["action"] == "drag" {
                    for (alias, target) in [
                        ("x1", "x"),
                        ("y1", "y"),
                        ("start_x", "x"),
                        ("start_y", "y"),
                        ("end_x", "x2"),
                        ("end_y", "y2"),
                        ("from_x", "x"),
                        ("from_y", "y"),
                        ("to_x", "x2"),
                        ("to_y", "y2"),
                    ] {
                        if !a.contains_key(target)
                            && let Some(val) = a.remove(alias)
                        {
                            a.insert(target.into(), val);
                        }
                    }
                    for (pair, kx, ky) in [("from", "x", "y"), ("start", "x", "y"), ("to", "x2", "y2"), ("end", "x2", "y2")] {
                        if !a.contains_key(kx)
                            && !a.contains_key(ky)
                            && let Some(arr) = a.get(pair).and_then(Value::as_array)
                            && arr.len() == 2
                        {
                            let (vx, vy) = (arr[0].clone(), arr[1].clone());
                            a.remove(pair);
                            a.insert(kx.into(), vx);
                            a.insert(ky.into(), vy);
                        }
                    }
                }
                for key in ["x", "y", "x2", "y2"] {
                    if let Some(v) = a.get(key) {
                        let parsed = v
                            .as_f64()
                            .filter(|n| n.is_finite() && (0.0..=1000.0).contains(n))
                            .map(|n| n.round() as u64)
                            .or_else(|| {
                                v.as_str()
                                    .and_then(|s| s.trim().parse::<f64>().ok())
                                    .filter(|n| n.is_finite() && (0.0..=1000.0).contains(n))
                                    .map(|n| n.round() as u64)
                            });
                        if let Some(n) = parsed {
                            a.insert(key.into(), json!(n));
                        }
                    }
                }
                a.entry("finish").or_insert(json!(false));
                if a.get("value").is_some_and(|v| v == "") {
                    a.remove("value");
                }
            }
            Some("wait") => {
                a.remove("finish");
                if !a.contains_key("value")
                    && let Some(ms) = a.remove("ms").or_else(|| a.remove("duration_ms"))
                {
                    a.insert("value".into(), ms);
                }
                if let Some(v) = a.get("value") {
                    if v.is_number() {
                        let value = v.to_string();
                        a.insert("value".into(), json!(value));
                    } else if let Some(s) = v.as_str() {
                        let cleaned = s.trim().trim_end_matches("ms").trim();
                        if !cleaned.is_empty() && cleaned.bytes().all(|b| b.is_ascii_digit()) {
                            a.insert("value".into(), json!(cleaned));
                        }
                    }
                }
            }
            Some("press" | "scroll" | "smooth_scroll") if a.get("value").is_some_and(Value::is_number) => {
                let value = a["value"].to_string();
                a.insert("value".into(), json!(value));
            }
            _ => (),
        }
    }
    validate(&doc)?;
    let steps = doc["steps"].as_array_mut().ok_or("bad_steps")?;
    if steps.len() > 1 && matches!(steps[0]["action"].as_str(), Some("objects" | "list_windows" | "focus_window")) {
        // Validate every proposed step. Never enqueue input against a future window.
        for step in steps.iter() {
            let single = step.to_string();
            super::normalize_plan(&single).map_err(|_| super::invalid_reason(&single))?;
        }
        // A later step makes this focus an intermediate action, even if the
        // provider supplied a contradictory terminal flag.
        if steps[0]["action"] == "focus_window" {
            steps[0]["finish"] = json!(false);
        }
        steps.truncate(1);
    }
    if steps.len() > 1 {
        while steps.len() > 1 && steps.last().is_some_and(|s| s["action"] == "done") {
            steps.pop();
        }
        if let Some(wi) = steps.iter().position(|s| s["action"] == "wait") {
            steps.truncate(wi + 1);
        }
        if let Some(di) = steps.iter().position(|s| s["action"] == "drag")
            && di + 1 < steps.len()
            && !steps[di..].iter().all(|s| matches!(s["action"].as_str(), Some("click" | "drag")) && s.get("x").is_some())
        {
            steps.truncate(di + 1);
        }
        let last = steps.len() - 1;
        for step in &mut steps[..last] {
            if step.get("finish").is_some_and(|v| v == true) {
                step["finish"] = json!(false);
            }
        }
    }
    let wire = doc.to_string();
    super::normalize_plan(&wire).map_err(|_| super::invalid_reason(&wire))?;
    Ok(wire)
}
#[test]
fn compatibility_accepts_one_validated_channel_only() {
    for bad in ["[]","0","false","null","{}"] {assert!(canonical(bad).is_err());}
    let mut doc =
        json!({"choices":[{"finish_reason":"stop","message":{"content":r#"{"action":"type","value":"example"}"#}}]});
    let plan = arguments(&doc, false).unwrap();
    assert_eq!(super::normalize_plan(&plan).unwrap()[0]["action"], "type_text");
    doc["choices"][0]["message"]["tool_calls"] =
        json!([{"type":"function","function":{"name":"desktop_plan","arguments":plan}}]);
    assert!(arguments(&doc, false).is_err());
    assert!(canonical(r#"{"action":"type_text","value":"1","text":"2"}"#).is_err());
    assert!(canonical(r#"{"action":"click","x":-1,"y":1}"#).is_err());
    assert!(canonical(r#"{"action":"drag","x1":120,"y1":220,"x2":500,"y2":220,"finish":true}"#).is_ok());
    assert!(canonical(r#"{"action":"drag","from":[120,220],"to":[500,220]}"#).is_ok());
    assert!(canonical(r#"{"action":"click","x":450.4,"y":120.6,"finish":true,"value":""}"#).is_ok());
    assert!(canonical(r#"{"action":"wait_for","value":"field"}"#).is_err());
}

#[test]
fn new_snapshot_required_before_input() {
    let mut batch = json!({"steps":[{"action":"focus_window","hwnd":123},{"action":"type_text","text":"example","finish":true}]});
    let plan = super::normalize_plan(&canonical(&batch.to_string()).unwrap()).unwrap();
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0]["action"], "focus_window");
    assert_eq!(plan[0]["finish"], false);
    let fact = canonical(r#"{"action":"type_text","fact":2,"finish":true}"#).unwrap();
    assert_eq!(super::normalize_plan(&fact).unwrap()[0]["fact"], 2);
    assert!(canonical(r#"{"action":"type_text","text":"x","fact":2,"finish":true}"#).is_err());
    assert!(canonical(r#"{"action":"type_text","fact":9,"finish":true}"#).is_err());
    let one = canonical(r#"{"action":"focus_window","hwnd":123,"finish":true}"#).unwrap();
    assert_eq!(super::normalize_plan(&one).unwrap()[0]["finish"], true);
    batch["steps"][1] = json!({"action":"click","x":1234,"y":1});
    assert!(canonical(&batch.to_string()).is_err());
}

#[test]
fn wheel_tools_validate_before_dispatch() {
    for action in [
        json!({"action":"smooth_scroll","value":"-30"}),
        json!({"action":"scroll_to","value":"Overview","direction":"up"}),
    ] {
        let plan=canonical(&action.to_string()).unwrap();
        let steps=super::normalize_plan(&plan).unwrap();
        assert_eq!(steps[0]["action"],"scroll");
        assert_eq!(steps[0]["smooth"],true);
    }
    let done=canonical(r#"{"action":"smooth_scroll","value":-24,"finish":true}"#).unwrap();
    assert_eq!(super::normalize_plan(&done).unwrap()[0]["finish"],true);
    assert!(canonical(r#"{"action":"scroll_to","value":"x","direction":"sideways"}"#).is_err());
}
