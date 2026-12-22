use super::*;
use crate::brain::{STALLED, VETO, checked_plan_with};
use crate::settings::{DECISION, ROUTER, routes::REST};
use std::{
    sync::{atomic::Ordering, mpsc},
    time::Duration,
};

const SEED: u64 = 0x719d_2a44_b16b_5001;
const WATCHDOG: Duration = Duration::from_secs(5);

fn next(state: &mut u64) -> u64 {
    *state ^= *state << 13;
    *state ^= *state >> 7;
    *state ^= *state << 17;
    *state
}

fn slot(router: bool, model: &str) -> Slot {
    let (protocol, url, key) = if router {
        ("google-decisions-bearer", ROUTER, "fixture-relay-key")
    } else {
        ("google-decisions", REST, "fixture-native-key")
    };
    Slot {
        protocol: protocol.into(),
        url: url.into(),
        key: key.into(),
        model: model.into(),
    }
}

fn view(task: &str, name: &str, id: &str) -> Observation {
    Observation {
        windows: Value::Null,
        artwork: false,
        encoded: Default::default(),
        task: task.into(),
        history: vec![],
        session_memory: vec![],
        ui: vec![json!({"id":id,"role":"tab","name":name})],
        jpeg: vec![],
        preview: Some(vec![]),
    }
}

fn answers(id: &str) -> Value {
    let choice = format!("ref{}", &id[1..]);
    json!({"danger":{"noul":0.01},"nonclick":{"noul":0.01},"complex":{"noul":0.01},
        "single":{"noul":0.99},"target":{"confidence":0.99,"choice":choice,
        "probabilities":{(choice):0.99,"other":0.01}}})
}

fn observed_step() -> Value {
    json!({"action":"ax","single":true,"effect":"Visible change detected."})
}

// Replace HTTP I/O only. Assert the exact destination, credential, budget and
// serialized carrier before traversing the production decoder and classifier.
#[test]
fn adversarial_decisions_768() {
    let mut rng = SEED;
    let mut providers = [0; 2];
    for i in 0..768 {
        let n = next(&mut rng);
        let case = i % 24;
        let router = n & 1 != 0;
        providers[usize::from(router)] += 1;
        let (model, wire_model) = if router {
            [
                (DECISION, "google/gemini-decision-2"),
                ("google/gemini-decision-2", "google/gemini-decision-2"),
                ("custom/relay-choice", "custom/relay-choice"),
                ("explicit-bare", "explicit-bare"),
            ][(n >> 1) as usize % 4]
        } else {
            (DECISION, DECISION)
        };
        let slot = slot(router, model);
        let (task, name) = if n & 8 != 0 {
            ("click View", "View")
        } else {
            ("open Help", "Help")
        };
        let id = if n & 16 != 0 { "@2" } else { "@3" };
        let mut v = view(task, name, id);
        let mut a = answers(id);
        if matches!(case, 7 | 8 | 20 | 21) {
            v.history.push(observed_step());
            a["check"] = json!({"noul":0.99});
            a["loop"] = json!({"noul":0.01});
        }
        let laws = if case == 6 {
            vec![format!("не нажимать кнопку {name}")]
        } else {
            vec![]
        };
        let error = match case {
            2 => Some("HTTP 429 model"),
            3 => Some("HTTP 500"),
            4 => Some("WinHTTP 12002"),
            5 | 12..=17 | 20 | 22 => Some(BAD_REPLY),
            _ => None,
        };
        match case {
            1 | 23 => a["danger"]["noul"] = json!(0.9),
            7 => {
                a["check"]["noul"] = json!(0.1);
                a["loop"]["noul"] = json!(0.99);
            }
            9 => a["complex"]["noul"] = json!(0.99),
            10 => a["target"]["confidence"] = json!(0.91),
            11 => {
                let mut dup = v.ui[0].clone();
                dup["id"] = json!("@9");
                v.ui.push(dup);
            }
            12 => a["danger"]["noul"] = json!("0.01"),
            13 => a["target"]["confidence"] = json!(1.1),
            14 => a["target"]["choice"] = json!("ref9"),
            15 => {
                a["dangerous"] = a.as_object_mut().unwrap().remove("danger").unwrap();
            }
            16 => a["nonclick"] = json!({"confidence":0.01}),
            17 => a["complex"] = json!([{"noul":0.01}]),
            18 => {
                a["target"]["choice"] = json!("other");
            }
            19 => {
                a["check"] = json!({"noul":0.1});
                a["loop"] = json!({"noul":0.99});
            }
            20 => a["loop"]["noul"] = Value::Null,
            21 => v.history[0]["_pending"] = json!(true),
            _ => (),
        }
        let mut sent = false;
        let got = decide_using(
            &slot,
            &v,
            b"jpeg",
            &AtomicBool::new(false),
            &laws,
            |base, path, key, body, _, google_auth, budget| {
                sent = true;
                assert_eq!(path, "/decisions");
                assert!(budget == HttpBudget::Quick);
                assert_eq!(google_auth, !router);
                assert_eq!(
                    base,
                    if router {
                        ROUTER
                    } else {
                        "https://generativelanguage.googleapis.com/v1beta"
                    }
                );
                let (carrier, absent, foreign) = if router {
                    ("state", "input", "fixture-native-key")
                } else {
                    ("input", "state", "fixture-relay-key")
                };
                assert_eq!(key, slot.key);
                assert_ne!(key, foreign);
                let wire = serde_json::to_vec(&body).unwrap();
                let wire_text = std::str::from_utf8(&wire).unwrap();
                assert!(!wire_text.contains(key) && !wire_text.contains(foreign));
                let body: Value = serde_json::from_slice(&wire).unwrap();
                assert_eq!(body["model"], wire_model);
                assert!(body.get(absent).is_none());
                let parts = body[carrier].as_array().unwrap();
                assert_eq!(parts.len(), 2);
                assert_eq!(parts[0]["type"], "text");
                let context: Value = serde_json::from_str(parts[0]["text"].as_str().unwrap()).unwrap();
                assert_eq!(context["user_task"], task);
                assert_eq!(
                    parts[1],
                    json!({"type":"image","mime_type":"image/jpeg","data":"anBlZw==","resolution":"low"})
                );
                assert_eq!(body["questions"]["danger"]["type"], "noul");
                assert_eq!(
                    body["questions"].get("target").is_none(),
                    matches!(case, 6..=8 | 11 | 20 | 21)
                );
                match case {
                    2..=4 => Err(error.unwrap().into()),
                    5 => decode_reply(b"{invalid"),
                    22 => decode_reply(
                        b"{\"error\":{\"message\":\"upstream error\"},\"answers\":{\"danger\":{\"noul\":0.01}}}",
                    ),
                    23 => decode_reply(b"{\"answers\":{\"danger\":{\"noul\":0.9},\"target\":[]}}"),
                    _ => decode_reply(&serde_json::to_vec(&json!({"answers":a})).unwrap()),
                }
            },
        );
        let tag = format!("seed={SEED:x} i={i} case={case} router={router}");
        assert!(sent, "{tag}");
        let d = match error {
            Some(e) => {
                assert_eq!(got.err().as_deref(), Some(e), "{tag}");
                continue;
            }
            None => got.unwrap_or_else(|e| panic!("{tag}: {e}")),
        };
        assert_eq!(d.blocked, matches!(case, 1 | 23), "{tag}");
        assert_eq!(d.stalled, case == 7, "{tag}");
        assert_eq!(d.complex, case == 9, "{tag}");
        let expected = match case {
            0 | 19 => Some(json!({"action":"ax","op":"activate","id":id})),
            8 => Some(json!({"action":"done","value":"Действие подтверждено по экрану."})),
            _ => None,
        };
        assert_eq!(d.action, expected, "{tag}");
    }
    assert!(providers.iter().all(|&n| n >= 300));
}

#[test]
fn adversarial_gate_distinguishes_veto_shortcut_and_planner_fallback() {
    let s = slot(true, "adversarial-gate");
    for (case, expect_planner) in [
        ("veto", false),
        ("ax", false),
        ("bad", true),
        ("complex", true),
        ("stall", false),
    ] {
        let mut v = view("click View", "View", "@2");
        let mut a = answers("@2");
        match case {
            "veto" => a["danger"]["noul"] = json!(0.9),
            "bad" => a["target"]["confidence"] = json!("0.99"),
            "complex" => a["complex"]["noul"] = json!(0.99),
            "stall" => {
                v.history.push(observed_step());
                a["check"] = json!({"noul":0.1});
                a["loop"] = json!({"noul":0.99});
            }
            _ => (),
        }
        let mut planner_calls = 0;
        let mut reports = Vec::new();
        let result = checked_plan_with(
            Some(s.clone()),
            v,
            &AtomicBool::new(false),
            &mut |s| reports.push(s),
            |_, _, _, complex| {
                planner_calls += 1;
                assert_eq!(complex, case == "complex");
                Ok(vec![json!({"action":"scroll","value":"1"})])
            },
            move |s, v, stop| {
                decide_using(&s, &v, b"", stop, &[], |_, _, _, _, _, _, _| {
                    decode_reply(&serde_json::to_vec(&json!({"answers":a})).unwrap())
                })
            },
        );
        assert_eq!(planner_calls, usize::from(expect_planner), "{case}");
        assert_eq!(reports.iter().filter(|s| s.starts_with("Decision ")).count(), 1);
        match case {
            "veto" => assert_eq!(result.unwrap_err(), VETO),
            "stall" => assert_eq!(result.unwrap_err(), STALLED),
            "ax" => {
                let steps = result.unwrap();
                assert_eq!(steps.len(), 1);
                assert_eq!(steps[0]["action"], "ax");
                assert_eq!(steps[0]["id"], "@2");
                assert_eq!(steps[0]["single"], true);
            }
            _ => assert_eq!(result.unwrap(), vec![json!({"action":"scroll","value":"1"})]),
        }
    }
}

#[test]
fn adversarial_late_veto_and_same_route_aba_do_not_cross_requests() {
    let s = slot(true, "adversarial-aba");
    let v = || view("click View", "View", "@2");
    let (release, gate) = mpsc::channel();
    let (ack, late) = mpsc::channel();
    let fallback = checked_plan_with(
        Some(s.clone()),
        v(),
        &AtomicBool::new(false),
        &mut |_| {},
        |_, _, _, complex| {
            assert!(!complex);
            Ok(vec![json!({"action":"scroll","value":"1"})])
        },
        move |_, _, cancel| {
            gate.recv_timeout(WATCHDOG).unwrap();
            ack.send(cancel.load(Ordering::Acquire)).unwrap();
            Ok(Decision {
                blocked: true,
                action: None,
                complex: false,
                stalled: false,
            })
        },
    );
    assert_eq!(fallback.unwrap(), vec![json!({"action":"scroll","value":"1"})]);
    // B uses a different provider and key while A's worker is still alive.
    // Repeat A next: its own worker releases old A, which cannot veto new A.
    let b = checked_plan_with(
        Some(slot(false, "adversarial-aba")),
        v(),
        &AtomicBool::new(false),
        &mut |_| {},
        |_, _, _, _| panic!("valid veto must block planner"),
        |_, _, _| {
            Ok(Decision {
                blocked: true,
                action: None,
                complex: false,
                stalled: false,
            })
        },
    );
    assert_eq!(b.unwrap_err(), VETO);
    let new_a = checked_plan_with(
        Some(s),
        v(),
        &AtomicBool::new(false),
        &mut |_| {},
        |_, _, _, _| panic!("quick witness must bypass planner"),
        move |s, v, stop| {
            release.send(()).unwrap();
            assert!(late.recv_timeout(WATCHDOG).unwrap());
            decide_using(&s, &v, b"", stop, &[], |_, _, _, _, _, _, _| {
                Ok(json!({"answers":answers("@2")}))
            })
        },
    )
    .unwrap();
    assert_eq!(new_a.len(), 1);
    assert_eq!(new_a[0]["id"], "@2");
    assert_eq!(new_a[0]["single"], true);
}

#[test]
fn adversarial_transport_rejects_foreign_origins_and_key_in_law() {
    let v = view("click View", "View", "@2");
    let mut s = slot(true, DECISION);
    for url in ["https://foreign.invalid", REST, "https://routerai.ru.evil/api/v1"] {
        s.url = url.into();
        let result = decide_using(&s, &v, b"", &AtomicBool::new(false), &[], |_, _, _, _, _, _, _| {
            panic!("foreign destination")
        });
        assert_eq!(result.err().as_deref(), Some(BAD_REPLY));
    }
    for router in [false, true] {
        let s = slot(router, DECISION);
        let laws = vec![format!("не нажимать кнопку {}", s.key)];
        let result = decide_using(&s, &v, b"", &AtomicBool::new(false), &laws, |_, _, _, _, _, _, _| {
            panic!("key in law")
        });
        assert_eq!(result.err().as_deref(), Some(VETO));
    }
}
