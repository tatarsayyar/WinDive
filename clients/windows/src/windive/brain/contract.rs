//! Strict desktop plans share one wire schema and one pre-dispatch validator.
use super::{BAD_REPLY, settings::registry::Capabilities};
use serde_json::{Value, json};
use std::sync::OnceLock;

const PLAN: &str = "desktop_plan";
const MAX_STEPS: usize = 6;
const WINDOW_ACTIONS: [&str; 4] = ["focus_window", "minimize_window", "maximize_window", "close_window"];

fn closed(properties: Value) -> Value {
    let fields = properties.as_object().expect("static fields");
    let required = fields.keys().collect::<Vec<_>>();
    json!({"type":"object","additionalProperties":false,"required":required,"properties":properties})
}

pub(super) fn schema() -> &'static Value {
    static SCHEMA: OnceLock<Value> = OnceLock::new();
    SCHEMA.get_or_init(|| {
        let string = json!({"type":"string"});
        let coord = json!({"type":"integer","minimum":0,"maximum":1000});
        let boolean = json!({"type":"boolean"});
        let choices = |ids: &[&str]| json!({"type":"string","enum":ids});
        macro_rules! branch {
            ($actions:expr $(, $key:literal: $rule:expr)* $(,)?) => {
                closed(json!({"action":choices(&$actions) $(, $key:$rule)*}))
            };
        }
        let steps = [
            branch!([
                "open", "open_path", "open_url", "switch", "press", "answer", "done", "error", "say", "wait",
                "wait_for", "browser_read", "media", "objects",
            ], "value": string),
            branch!(["scroll", "smooth_scroll"], "value": string, "finish": boolean),
            branch!(["scroll_to"], "value": string, "direction": choices(&["up", "down"])),
            branch!(["list_windows", "sketch"]),
            branch!(WINDOW_ACTIONS, "hwnd": json!({"type":"integer"})),
            branch!(WINDOW_ACTIONS, "exe": string),
            branch!(["type_text"], "text": string, "finish": boolean),
            branch!(["ax"], "id": string, "op": choices(&["activate", "focus", "toggle"]), "value": string),
            branch!(["click", "double_click", "right_click", "move"], "x": coord, "y": coord),
            branch!(["drag"], "x": coord, "y": coord, "x2": coord, "y2": coord),
            branch!(["highlight"], "id": string, "shape": choices(&["arrow", "ring", "rect"]), "value": string),
            branch!(["highlight"], "x": coord, "y": coord, "shape": choices(&["arrow", "ring"]), "value": string),
            branch!(["highlight"], "x": coord, "y": coord, "x2": coord, "y2": coord, "shape": choices(&["rect"]), "value": string),
        ];
        closed(json!({"steps":{"type":"array","items":{"anyOf":steps},"minItems":1,"maxItems":MAX_STEPS}}))
    })
}

pub(super) fn configure(req: &mut Value, responses: bool, caps: &Capabilities) {
    let key = if responses { "text" } else { "response_format" };
    let wrap = |kind: &str, mut spec: Value| {
        if responses {
            spec["type"] = json!(kind);
            spec
        } else {
            json!({"type":kind,(kind):spec})
        }
    };
    if caps.schema {
        let spec = wrap("json_schema", json!({"name":PLAN,"strict":true,"schema":schema()}));
        req[key] = if responses { json!({"format":spec}) } else { spec };
    } else if caps.tools {
        req.as_object_mut().unwrap().remove(key);
        let spec = json!({"name":PLAN,"strict":true,"parameters":schema()});
        req["tools"] = json!([wrap("function", spec)]);
        req["tool_choice"] = wrap("function", json!({"name":PLAN}));
        req["parallel_tool_calls"] = json!(false);
    }
}

// Accept exactly one channel. Native arguments stay raw for the caller;
// gateway content must be a validated plan, never prose or a second decision.
pub(super) fn arguments(doc: &Value, responses: bool) -> Result<String, String> {
    let call = if responses {
        if doc["status"] != "completed" {
            return Err(BAD_REPLY.into());
        }
        let output = doc["output"].as_array().ok_or(BAD_REPLY)?;
        let mut calls = output.iter().filter(|item| item["type"] != "reasoning");
        let call = calls.next().ok_or(BAD_REPLY)?;
        if call["type"] != "function_call" || calls.next().is_some() {
            return Err(BAD_REPLY.into());
        }
        call
    } else {
        let choice = &doc["choices"][0];
        let message = &choice["message"];
        let reason = choice["finish_reason"].as_str();
        let tool_calls = &message["tool_calls"];
        let calls = tool_calls.as_array().map(Vec::as_slice);
        let content = &message["content"];
        let text = content.as_str().unwrap_or_default().trim();
        #[cfg(feature = "desktop-lab")]
        if crate::lab::MEASURE.get().is_some() {
            let stop = match reason {
                Some("stop" | "STOP") => "stop",
                Some("tool_calls") => "tool",
                Some("length") => "limit",
                _ => "other",
            };
            let args = match &tool_calls[0]["function"]["arguments"] {
                Value::String(_) => "string",
                Value::Object(_) => "object",
                Value::Null => "none",
                _ => "other",
            };
            println!(
                "wire stop={stop} calls={} args={args} content={} function={}",
                calls.unwrap_or_default().len(),
                !text.is_empty(),
                message["function_call"].is_object()
            );
        }
        if doc["choices"].as_array().map(Vec::len) != Some(1)
            || !message["refusal"].is_null()
            || !message["function_call"].is_null()
        {
            return Err(BAD_REPLY.into());
        }
        match (reason, calls) {
            (Some("stop" | "STOP"), None | Some([])) if tool_calls.is_null() || tool_calls.is_array() => {
                return canonical(text).map_err(|_| BAD_REPLY.into());
            }
            (Some("stop" | "STOP" | "tool_calls"), Some([call]))
                if call["type"] == "function" && text.is_empty() && (content.is_null() || content.is_string()) =>
            {
                &call["function"]
            }
            _ => return Err(BAD_REPLY.into()),
        }
    };
    match (call["name"].as_str(), &call["arguments"]) {
        (Some(PLAN), Value::String(s)) => Ok(s.clone()),
        (Some(PLAN), v @ Value::Object(_)) => Ok(v.to_string()),
        _ => Err(BAD_REPLY.into()),
    }
}

// Providers may acknowledge strict mode without enforcing it. Match the same
// closed branches here; the semantic validator below checks bounds and batches.
pub(super) fn validate(doc: &Value) -> Result<(), &'static str> {
    if !doc.as_object().is_some_and(|m| m.len() == 1 && m.contains_key("steps")) {
        return Err("bad_envelope");
    }
    let steps = doc["steps"].as_array().ok_or("bad_steps")?;
    if !(1..=MAX_STEPS).contains(&steps.len()) {
        return Err("bad_steps");
    }
    let items = &schema()["properties"]["steps"]["items"];
    let branches = items["anyOf"].as_array().expect("static branches");
    let valid = steps.iter().all(|step| {
        branches.iter().any(|branch| {
            let fields = branch["properties"].as_object().expect("static fields");
            step.as_object().is_some_and(|row| row.len() == fields.len())
                && fields.iter().all(|(key, rule)| {
                    let value = &step[key];
                    match (rule["enum"].as_array(), rule["type"].as_str()) {
                        (Some(ids), _) => ids.contains(value),
                        (_, Some("boolean")) => value.is_boolean(),
                        (_, Some("integer")) => value.is_u64(),
                        (_, Some("string")) => value.is_string(),
                        _ => false,
                    }
                })
        })
    });
    valid.then_some(()).ok_or("bad_field")
}

pub(super) fn canonical(reply: &str) -> Result<String, &'static str> {
    let mut doc: Value = serde_json::from_str(reply).map_err(|_| "invalid_json")?;
    if doc["action"].is_string() && doc.get("steps").is_none() {
        doc = json!({"steps":[doc]});
    }
    let steps = doc.get_mut("steps").ok_or("bad_envelope")?;
    let steps = steps.as_array_mut().ok_or("bad_envelope")?;
    if !(1..=MAX_STEPS).contains(&steps.len()) {
        return Err("bad_steps");
    }
    for step in steps {
        let row = step.as_object_mut().ok_or("bad_field")?;
        match row.get("action").and_then(Value::as_str) {
            Some("type" | "type_text") => {
                row.insert("action".into(), json!("type_text"));
                row.entry("finish").or_insert(json!(false));
                if !row.contains_key("text")
                    && let Some(value) = row.remove("value")
                {
                    row.insert("text".into(), value);
                }
            }
            Some("ax" | "done" | "highlight") => {
                row.entry("value").or_insert(json!(""));
            }
            Some("list_windows" | "sketch") if row.get("value").is_some_and(|v| v == "") => {
                row.remove("value");
            }
            Some(action) if WINDOW_ACTIONS.contains(&action) => {
                if !row.contains_key("exe")
                    && !row.contains_key("hwnd")
                    && let Some(value) = row.remove("value")
                {
                    let exe = value.as_str().is_some_and(|s| s.to_ascii_lowercase().ends_with(".exe"));
                    row.insert(if exe { "exe" } else { "hwnd" }.into(), value);
                }
                if let Some(hwnd) = row.get_mut("hwnd")
                    && let Some(id) = hwnd.as_str().and_then(|s| s.parse::<u64>().ok())
                {
                    *hwnd = json!(id);
                }
            }
            Some(action @ ("wait" | "press" | "scroll" | "smooth_scroll" | "answer")) => {
                if matches!(action, "scroll" | "smooth_scroll") {
                    row.entry("finish").or_insert(json!(false));
                }
                if let Some(value) = row.get_mut("value").filter(|v| v.is_number()) {
                    *value = json!(value.to_string());
                }
            }
            _ => (),
        }
    }
    validate(&doc)?;
    let checked_wire = |value: &Value| {
        let wire = value.to_string();
        super::normalize_plan(&wire).map_err(|_| super::invalid_reason(&wire))?;
        Ok(wire)
    };
    let steps = doc["steps"].as_array_mut().expect("validated steps");
    if steps.len() > 1
        && matches!(
            steps[0]["action"].as_str(),
            Some("objects" | "list_windows" | "focus_window")
        )
    {
        // A read or focus invalidates subsequent targets, but reject an invalid tail.
        for step in steps.iter() {
            checked_wire(step)?;
        }
        steps.truncate(1);
    }
    checked_wire(&doc)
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

#[test]
fn strict_envelope_rejects_ambiguous_tools_even_if_provider_accepts_them() {
    assert!(validate(&json!({"steps":[{"action":"type_text","text":"hello","finish":true}]})).is_ok());
    assert!(validate(&json!({"steps":[{"action":"type_text","text":"hello","value":"other"}]})).is_err());
    assert!(validate(&json!({"steps":[{"action":"focus_window","hwnd":"42"}]})).is_err());
    assert!(validate(&json!({"action":"click","steps":[{"action":"done","value":"ok"}]})).is_err());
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
    assert!(canonical(r#"{"action":"wait_for","value":"field"}"#).is_err());
}

#[test]
fn new_snapshot_required_before_input() {
    let mut batch = json!({"steps":[{"action":"focus_window","hwnd":123},{"action":"type_text","text":"example","finish":true}]});
    let plan = super::normalize_plan(&canonical(&batch.to_string()).unwrap()).unwrap();
    assert_eq!(plan.len(), 1);
    assert_eq!(plan[0]["action"], "focus_window");
    batch["steps"][1] = json!({"action":"click","x":1234,"y":1});
    assert!(canonical(&batch.to_string()).is_err());
}

#[test]
fn sketch_requests_an_adapter_not_arbitrary_ink() {
    assert!(canonical(r#"{"action":"sketch"}"#).is_ok());
    assert!(canonical(r#"{"action":"sketch","paths":[]}"#).is_err());
    assert!(canonical(r#"{"steps":[{"action":"sketch"},{"action":"press","value":"enter"}]}"#).is_err());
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

#[test]
fn wire_schema_preserves_branch_and_required_order() {
    let steps = &schema()["properties"]["steps"];
    assert_eq!(schema()["required"], json!(["steps"]));
    assert_eq!(steps["minItems"], 1);
    assert_eq!(steps["maxItems"], 6);
    let branches = steps["items"]["anyOf"].as_array().unwrap();
    let signature = branches
        .iter()
        .map(|branch| {
            assert_eq!(branch["additionalProperties"], false);
            json!([branch["properties"]["action"]["enum"], branch["required"]])
        })
        .collect::<Vec<_>>();
    assert_eq!(
        json!(signature),
        json!([
            [
                [
                    "open",
                    "open_path",
                    "open_url",
                    "switch",
                    "press",
                    "answer",
                    "done",
                    "error",
                    "say",
                    "wait",
                    "wait_for",
                    "browser_read",
                    "media",
                    "objects"
                ],
                ["action", "value"]
            ],
            [["scroll", "smooth_scroll"], ["action", "finish", "value"]],
            [["scroll_to"], ["action", "direction", "value"]],
            [["list_windows", "sketch"], ["action"]],
            [
                ["focus_window", "minimize_window", "maximize_window", "close_window"],
                ["action", "hwnd"]
            ],
            [
                ["focus_window", "minimize_window", "maximize_window", "close_window"],
                ["action", "exe"]
            ],
            [["type_text"], ["action", "finish", "text"]],
            [["ax"], ["action", "id", "op", "value"]],
            [["click", "double_click", "right_click", "move"], ["action", "x", "y"]],
            [["drag"], ["action", "x", "x2", "y", "y2"]],
            [["highlight"], ["action", "id", "shape", "value"]],
            [["highlight"], ["action", "shape", "value", "x", "y"]],
            [["highlight"], ["action", "shape", "value", "x", "x2", "y", "y2"]]
        ])
    );
    assert_eq!(
        branches[8]["properties"]["x"],
        json!({"type":"integer","minimum":0,"maximum":1000})
    );
}

#[test]
fn responses_accepts_one_named_native_call_and_preserves_raw_arguments() {
    let raw = " \n{} "; // Native extraction is not canonicalization.
    let call = json!({"type":"function_call","name":"desktop_plan","arguments":raw});
    let reasoning = json!({"type":"reasoning"});
    let reply = |output| json!({"status":"completed","output":output});
    assert_eq!(
        arguments(&reply(json!([reasoning, call, reasoning])), true).unwrap(),
        raw
    );
    assert_eq!(canonical(raw), Err("bad_envelope"));
    for output in [
        json!([reasoning]),
        json!([call, call]),
        json!([call, {"type":"message"}]),
    ] {
        assert_eq!(arguments(&reply(output), true), Err(BAD_REPLY.into()));
    }
    assert_eq!(
        arguments(&json!({"status":"incomplete","output":[call]}), true),
        Err(BAD_REPLY.into())
    );
}
