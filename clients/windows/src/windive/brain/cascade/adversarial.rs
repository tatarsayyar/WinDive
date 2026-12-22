use super::*;

fn profile(endpoint: &str, model: &str, key: &str) -> Settings {
    Settings {
        endpoint: endpoint.into(),
        model: model.into(),
        key: key.into(),
        provider: Provider::Api,
        speech: String::new(),
        opencode_model: String::new(),
        light: false,
        lang: None,
        ui_lang: None,
    }
}

pub(super) fn planner(endpoint: &str, model: &str, key: &str) -> Planner {
    Planner {
        cfg: profile(endpoint, model, key),
        native: endpoint == REST,
        level: "none".into(),
    }
}

#[test]
fn adversarial_roles_and_reserve_credentials_are_origin_bound() {
    let foreign = "https://origin-isolation.invalid";
    for model in [TERRA, ROUTER_STRONG, settings::DEFAULT_MODEL, settings::GO_MODELS[0]] {
        for endpoint in [foreign, REST, settings::OPENAI, settings::ROUTER, settings::GO] {
            let p = planner(endpoint, model, "fixture");
            assert_eq!(
                p.spatial(),
                (endpoint, model) == (settings::OPENAI, TERRA)
                    || (endpoint, model) == (settings::ROUTER, ROUTER_STRONG)
            );
            assert_eq!(
                p.fast(),
                (endpoint, model) == (settings::ROUTER, settings::DEFAULT_MODEL)
                    || (endpoint, model) == (settings::GO, settings::GO_MODELS[0])
            );
        }
    }
    let primary = profile(settings::GO, settings::GO_MODELS[0], "go-test-key");
    let plans = fast_plans(&primary, |endpoint| match endpoint {
        settings::OPENAI => profile(foreign, TERRA, "must-not-send"),
        settings::ROUTER => profile(endpoint, "stored-override", "relay-test-key"),
        _ => panic!("unexpected profile {endpoint}"),
    })
    .unwrap();
    assert_eq!(
        plans
            .iter()
            .map(|p| (origin(&p.cfg.endpoint), p.cfg.key.as_str()))
            .collect::<Vec<_>>(),
        [
            (settings::GO, "go-test-key"),
            (settings::ROUTER, "relay-test-key"),
            (settings::GO, "go-test-key")
        ]
    );
}

#[test]
fn adversarial_cascade_640_failovers_keep_advice_and_replay_separate() {
    let faults = [
        "HTTP 429 model",
        "HTTP 500",
        "WinHTTP 12002",
        BAD_REPLY,
        INVALID_ACTION,
        "HTTP 429 key",
        "Истекло время ответа",
        "HTTP 503",
    ];
    for i in 0..640u32 {
        // Per-case synthetic endpoints isolate the process-wide breakers from other tests.
        let origin_a = format!("https://a-{i}.phase-b.invalid");
        let origin_b = format!("https://b-{i}.phase-b.invalid");
        let a = planner(&origin_a, "plan-a", "key-a");
        let b = planner(&origin_b, STRONG, "key-b"); // Same spelling as Google's role, custom origin.
        let mut c = Cascade {
            plans: vec![a, b],
            decision: Some(Slot {
                url: origin_a.clone(),
                model: "plan-a".into(),
                ..Slot::default()
            }),
            attempted: vec![],
            escalate: false,
            committed: vec![],
            active: 0,
            rejected: None,
            manual: false,
        };
        let e = faults[i as usize % faults.len()];
        let fingerprint = |n: u8| {
            let mut key = [n; 32];
            key[..4].copy_from_slice(&i.to_le_bytes());
            key
        };
        let a_step = fingerprint(1);
        let b_step = fingerprint(2);
        let fresh = fingerprint(3);
        let (idx, first) = c.pick().unwrap();
        assert_eq!((idx, first.cfg.key.as_str()), (0, "key-a"));
        c.commit(idx, a_step);
        if matches!(e, BAD_REPLY | INVALID_ACTION | "HTTP 500" | "HTTP 503") {
            pause_decision(&origin_a, "plan-a", e);
            assert!(c.decision().is_some(), "one strike: {i} {e}");
        }
        pause_decision(&origin_a, "plan-a", "HTTP 429 model");
        assert!(c.decision().is_none());
        assert!(decision_available(&origin_b, "plan-a"));
        assert_eq!(c.pick().unwrap().0, 0, "advisory failure suppressed planner: {i} {e}");

        assert!(c.failed(0, e), "must find the custom reserve: {i} {e}");
        assert_eq!(c.detailed(), matches!(e, BAD_REPLY | INVALID_ACTION));
        assert_eq!(available(&origin_a, "sibling-model"), e != "HTTP 429 key");
        assert!(available(&origin_b, STRONG), "other provider's key suppressed: {i} {e}");
        decision_ok(&origin_a, "plan-a");
        assert!(c.decision().is_some());
        assert_eq!(available(&origin_a, "plan-a"), matches!(e, BAD_REPLY | INVALID_ACTION));
        let (idx, reserve) = c.pick().unwrap();
        assert_eq!(
            (idx, reserve.cfg.endpoint.as_str(), reserve.cfg.key.as_str()),
            (1, origin_b.as_str(), "key-b")
        );
        assert!(c.replay(idx, a_step) && c.already_executed(a_step));
        assert!(!c.replay(idx, fresh) && !c.already_executed(fresh));
        c.commit_layer(idx, b_step);
        for failure in FAILURES.lock().unwrap().iter_mut().filter(|f| f.endpoint == origin_a) {
            failure.until = Instant::now();
        }
        assert!(available(&origin_a, "plan-a"));
        assert_eq!(c.pick().unwrap().0, 1, "recovery moved a committed layer: {i} {e}");
        assert!(c.already_executed(b_step) && c.replay(0, b_step));
        c.commit(0, fresh); // Return to A: both earlier fingerprints must survive the ABA.
        assert!(c.already_executed(a_step) && c.already_executed(b_step) && c.already_executed(fresh));
        assert_eq!(c.pick().unwrap().0, 0);
        assert!(c.replay(0, b_step) && !c.replay(0, a_step));
    }
}
