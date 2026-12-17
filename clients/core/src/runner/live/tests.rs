use super::*;
use crate::protocol::{Envelope, encode};
use crate::transport::{Incoming, MemTransport, mem_pair};
use serde_json::{Value, json};

fn fixture() -> (Client<MemTransport>, MemTransport, fakes::FakeHandles) {
    let (transport, mut brain) = mem_pair();
    let (backends, h) = fakes::backends(None);
    let mut cfg = ClientConfig::new("freefall-windows/0.2");
    cfg.mode = Mode::Drive;
    cfg.drive_consent = true;
    let mut c = Client::new(cfg, transport, backends);
    emit(&mut brain, ev::SESSION_CREATED, json!({"session":"s_1","brain":"test"}));
    c.start(Duration::from_secs(1)).unwrap();
    c.capture_once().unwrap();
    (c, brain, h)
}

fn emit(brain: &mut MemTransport, kind: &str, data: Value) {
    brain.send_text(encode(kind, Some("s_1"), 0.0, 1, &data)).unwrap();
}

fn messages(brain: &mut MemTransport, kind: &str) -> Vec<Value> {
    let mut results = Vec::new();
    while let Some(event) = brain.recv(Duration::ZERO).unwrap() {
        match event {
            Incoming::Text(raw) => {
                let e = serde_json::from_str::<Envelope>(&raw).unwrap();
                if e.kind == kind {
                    results.push(e.data);
                }
            }
            Incoming::Closed => break,
            _ => {}
        }
    }
    results
}

#[test]
fn consecutive_turns_and_delegations_keep_refreshing() {
    let (mut c, mut brain, h) = fixture();
    emit(&mut brain, ev::LIVE_STATE, json!({"on":true}));
    emit(&mut brain, ev::ERROR, json!({"code":"instant","message":"no pointer"}));
    emit(
        &mut brain,
        ev::LIVE_TRANSCRIPT,
        json!({"text":"Привет\nsteps: 999","role":"user","final":true}),
    );
    emit(
        &mut brain,
        ev::TASK_UPDATED,
        json!({"task_id":1,"title":"Test","state":"done"}),
    );
    emit(
        &mut brain,
        ev::COMMANDS,
        json!({"frame_seq":2,"cmds":[{"cmd_id":"c_1","line":"type \"private\"","mode":"drive"}]}),
    );
    emit(&mut brain, ev::SAY, json!({"text":"Done"}));
    emit(
        &mut brain,
        ev::LIVE_TRANSCRIPT,
        json!({"text":"Готово","role":"agent","final":true}),
    );
    emit(&mut brain, ev::LIVE_STATE, json!({"on":false}));
    let mut output = Vec::new();
    let mut tick = 0;
    run(
        &mut c,
        None,
        || {
            tick += 125;
            Duration::from_secs(tick)
        },
        |s| output.push(s),
    )
    .unwrap();
    assert!(output.contains(&"Вы: Привет steps: 999".into()));
    assert!(output.contains(&"WinDive: Готово".into()));
    assert!(output.contains(&"Действие: отклонено · no pointer".into()));
    assert!(output.contains(&"say: Done".into()));
    assert!(output.contains(&"steps: 1".into()));
    assert!(output.iter().all(|s| !s.contains("private")));
    assert!(*h.grabs.borrow() > 4);
    assert!(!h.posted.borrow().is_empty());
    assert_eq!(messages(&mut brain, ev::LIVE_START), vec![json!({"speak":true})]);
}

#[test]
fn only_unexpected_provider_closure_reconnects_and_never_replays_text() {
    let (mut c, mut brain, _) = fixture();
    emit(&mut brain, ev::LIVE_STATE, json!({"on":true}));
    emit(
        &mut brain,
        ev::LIVE_STATE,
        json!({"on":false,"error":"live session closed"}),
    );
    emit(&mut brain, ev::LIVE_STATE, json!({"on":true}));
    emit(&mut brain, ev::LIVE_STATE, json!({"on":false}));
    let mut tick = 0;
    let mut output = vec![];
    run(
        &mut c,
        Some("one"),
        || {
            tick += 2;
            Duration::from_secs(tick)
        },
        |s| output.push(s),
    )
    .unwrap();
    assert!(output.iter().any(|s| s.contains("Восстанавливаю")));
    assert_eq!(output.iter().filter(|s| *s == "live: Разбираю команду…").count(), 1);
    assert_eq!(messages(&mut brain, ev::INPUT_TEXT_APPEND), vec![json!({"text":"one"})]);

    let (mut c, mut brain, _) = fixture();
    emit(&mut brain, ev::LIVE_STATE, json!({"on":false,"error":"unavailable"}));
    assert_eq!(run(&mut c, None, || Duration::ZERO, |_| {}), Err("unavailable".into()));
    assert_eq!(messages(&mut brain, ev::LIVE_START).len(), 1);
}

#[test]
fn pending_voice_turn_is_visible_until_text_or_silent_completion() {
    let (mut c, mut brain, h) = fixture();
    emit(&mut brain, ev::LIVE_STATE, json!({"on":true}));
    emit(&mut brain, ev::LIVE_ACTIVITY, json!({"who":"user","active":true}));
    // The previous reply can be cancelled while the next utterance is in progress.
    emit(
        &mut brain,
        ev::LIVE_ACTIVITY,
        json!({"who":"agent","active":false,"interrupted":true}),
    );
    emit(&mut brain, ev::LIVE_ACTIVITY, json!({"who":"user","active":false}));
    emit(
        &mut brain,
        ev::LIVE_TRANSCRIPT,
        json!({"text":"Что на экране?","role":"user","final":true}),
    );
    emit(
        &mut brain,
        ev::LIVE_TRANSCRIPT,
        json!({"text":"Текст","role":"agent","final":false}),
    );
    emit(
        &mut brain,
        ev::LIVE_TRANSCRIPT,
        json!({"text":"Текст.","role":"agent","final":true}),
    );
    emit(&mut brain, ev::LIVE_ACTIVITY, json!({"who":"user","active":true}));
    emit(&mut brain, ev::LIVE_ACTIVITY, json!({"who":"user","active":false}));
    emit(&mut brain, ev::LIVE_ACTIVITY, json!({"who":"agent","active":false}));
    emit(&mut brain, ev::LIVE_STATE, json!({"on":false}));
    let mut output = vec![];
    run(&mut c, None, || Duration::ZERO, |line| output.push(line)).unwrap();
    assert_eq!(
        output,
        [
            "live: Подключаюсь…",
            "live: Слушаю",
            "live: Слышу голос",
            "live: Разбираю команду…",
            "Вы: Что на экране?",
            "live: Отвечаю",
            "WinDive: Текст.",
            "live: Слушаю",
            "live: Слышу голос",
            "live: Разбираю команду…",
            "live: Слушаю",
            "live: Остановлено",
        ]
    );
    assert!(h.posted.borrow().is_empty());
}

#[test]
fn barge_in_cancels_queued_input_and_new_turn_can_act() {
    let (mut c, mut brain, h) = fixture();
    emit(&mut brain, ev::LIVE_STATE, json!({"on":true}));
    emit(
        &mut brain,
        ev::COMMANDS,
        json!({"frame_seq":2,"cmds":[
            {"cmd_id":"c_1","line":"wait 1000","mode":"drive"},
            {"cmd_id":"c_2","line":"type \"old\"","mode":"drive"}
        ]}),
    );
    emit(
        &mut brain,
        ev::LIVE_ACTIVITY,
        json!({"who":"agent","active":false,"interrupted":true}),
    );
    emit(
        &mut brain,
        ev::COMMANDS,
        json!({"frame_seq":2,"cmds":[{"cmd_id":"c_3","line":"type \"new\"","mode":"drive"}]}),
    );
    emit(&mut brain, ev::LIVE_STATE, json!({"on":false}));
    run(&mut c, None, || Duration::ZERO, |_| {}).unwrap();
    let posted = format!("{:?}", h.posted.borrow());
    assert!(posted.contains("new") && !posted.contains("old"), "{posted}");
    assert_eq!(messages(&mut brain, ev::INPUT_NACK).len(), 1);
}

#[test]
fn escape_twice_stops_even_while_connecting() {
    use crate::safety::{UserEvent, UserEventKind};
    let (mut c, mut brain, h) = fixture();
    c.set_user_monitor(Box::new(|| {
        [1.0, 1.05]
            .map(|t| UserEvent {
                kind: UserEventKind::KeyDown { escape: true },
                tag: 0,
                t,
            })
            .to_vec()
    }));
    run(&mut c, None, || Duration::ZERO, |_| {}).unwrap();
    assert!(c.stopped());
    assert!(h.posted.borrow().is_empty());
    assert_eq!(messages(&mut brain, ev::INPUT_NACK)[0]["scope"], "escape");
}
