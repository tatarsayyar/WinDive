//! Opt-in: real headless Chromium and synthetic documents. No desktop input or clipboard content access.
//! The wheel probe uses production CDP transport but not the desktop scroll gesture.
//! From `clients/`: `cargo test -p windive --bin WinDive --features desktop-lab
//! drive::cdp::web_lab::isolated_scenarios -- --exact --nocapture`.
//! `WEB_LAB_CHROME` overrides the installed Chrome path; `WEB_LAB_SEED` replays the order.
use super::*;
use crate::drive::agent::scroll::WheelTimer;
use std::os::windows::io::AsHandle;
use std::{
    panic::{AssertUnwindSafe, catch_unwind},
    time::{SystemTime, UNIX_EPOCH},
};

mod tabs;

fn clipboard_sequence() -> u32 {
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetClipboardSequenceNumber() -> u32;
    }
    // Reads only the window-station counter; does not open the clipboard.
    unsafe { GetClipboardSequenceNumber() }
}

fn ok() -> Result<()> {
    Ok(())
}
fn page(t: &mut Tab, method: &'static str, params: Value) -> Value {
    t.call(method, params, &mut ok)
        .unwrap_or_else(|e| panic!("{method}: {e}"))
}
fn browser(t: &mut Tab, method: &'static str, params: Value) -> Value {
    t.browser_call(method, params, &mut ok)
        .unwrap_or_else(|e| panic!("{method}: {e}"))
}
fn fixture(t: &mut Tab, html: &str) {
    let frame = page(t, "Page.getFrameTree", json!({}));
    let html = format!("<!doctype html><meta http-equiv=Content-Security-Policy content=\"{CSP}\">{html}");
    page(
        t,
        "Page.setDocumentContent",
        json!({"frameId":frame["frameTree"]["frame"]["id"],"html":html}),
    );
}
fn js(t: &mut Tab, expr: &str) -> Value {
    t.eval(expr, &mut ok)
        .unwrap_or_else(|e| panic!("fixture probe {expr}: {e}"))
}

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn shuffle<T>(&mut self, xs: &mut [T]) {
        for i in (1..xs.len()).rev() {
            xs.swap(i, (self.next() % (i as u64 + 1)) as usize);
        }
    }
}

fn explicit_attach(t: &mut Tab, port: u16, variant: usize) -> Value {
    // This is a pre-existing target only relative to the attached client. It
    // belongs to this test's browser, not somebody's real profile or tabs.
    let marker = format!("Original document {variant} 😀");
    fixture(t, &format!("<title>Same title</title><p>{marker}</p>"));
    let list = |t: &mut Tab| browser(t, "Target.getBrowserContexts", json!({}))["browserContextIds"].clone();
    let before = list(t);
    let mut attached = Tab::open(Some(port), &mut ok).unwrap();
    assert!(attached.owned.is_none());
    assert_ne!(attached.context, t.context);
    assert_eq!(js(&mut attached, "document.URL"), "about:blank");
    assert_eq!(js(&mut attached, READ)["body"], "");
    fixture(&mut attached, "<title>Same title</title><p>Attached document</p>");
    assert_eq!(js(&mut attached, READ)["body"], "Attached document");
    assert_eq!(js(t, READ)["body"], marker);
    assert_eq!(list(t).as_array().unwrap().len(), before.as_array().unwrap().len() + 1);
    drop(attached);
    let until = Instant::now() + Duration::from_secs(1);
    while list(t) != before {
        assert!(Instant::now() < until, "attached context did not close");
        sleep(Duration::from_millis(10));
    }
    assert_eq!(js(t, READ)["body"], marker);
    json!({"independent_context":true,"discarded_on_disconnect":true,"original_document_unchanged":true})
}

const FIXTURE_URL: &str = "https://cdp-fixture.test/document";
const CSP: &str = "default-src 'none'; script-src 'unsafe-inline'; style-src 'unsafe-inline'; form-action 'none'";

fn navigation(t: &mut Tab, port: u16, url: &str, variant: usize) -> Value {
    let id = page(t, "Target.getTargetInfo", json!({}))["targetInfo"]["targetId"].clone();
    // A second CDP connection supplies the fixture bytes so the production
    // Page.navigate/reload and new-loader verification can run unchanged.
    let mut route = Tab::socket(port, url, None).unwrap();
    route.session = Some(
        browser(
            &mut route,
            "Target.attachToTarget",
            json!({"targetId":id,"flatten":true}),
        )["sessionId"]
            .as_str()
            .unwrap()
            .to_owned(),
    );
    page(
        &mut route,
        "Fetch.enable",
        json!({"patterns":[{"urlPattern":FIXTURE_URL,"resourceType":"Document"}]}),
    );
    std::thread::scope(|scope| {
        let worker = scope.spawn(move || {
            for html in [
                "<title>First document 😀</title><p>Body 😀</p><pre>Excerpt 👩‍💻</pre>",
                if variant == 2 {
                    "<title>Protected document</title><p>Do not read</p><input type=password>"
                } else {
                    "<title>Reloaded document 😀</title><p>New body</p><pre>New excerpt</pre>"
                },
            ] {
                let until = Instant::now() + Duration::from_secs(5);
                let request = loop {
                    assert!(Instant::now() < until, "fixture navigation request did not arrive");
                    match route.ws.read() {
                        Ok(Message::Text(message)) => {
                            let event: Value = serde_json::from_str(&message).unwrap();
                            if event["method"] == "Fetch.requestPaused"
                                && event["sessionId"].as_str() == route.session.as_deref()
                            {
                                break event["params"].clone();
                            }
                        }
                        Ok(Message::Ping(_) | Message::Pong(_)) => continue,
                        Err(tungstenite::Error::Io(e))
                            if matches!(e.kind(), std::io::ErrorKind::WouldBlock | std::io::ErrorKind::TimedOut) =>
                        {
                            continue;
                        }
                        other => panic!("fixture interception: {other:?}"),
                    }
                };
                assert_eq!(request["request"]["url"], FIXTURE_URL);
                assert_eq!(request["request"]["method"], "GET");
                page(
                    &mut route,
                    "Fetch.fulfillRequest",
                    json!({
                        "requestId":request["requestId"],"responseCode":200,"responseHeaders":[
                            {"name":"Content-Type","value":"text/html; charset=utf-8"},
                            {"name":"Content-Security-Policy","value":CSP},
                            {"name":"Cache-Control","value":"no-store"}
                        ],"body":data_encoding::BASE64.encode(format!("<!doctype html>{html}").as_bytes())
                    }),
                );
            }
        });
        let command = format!("{FIXTURE_URL} {}", ["title", "pre", "text"][variant]);
        let (_, address, op) = parse(&command).unwrap();
        let cfg = Settings {
            key: String::new(),
            endpoint: String::new(),
            model: String::new(),
            speech: String::new(),
            provider: crate::settings::Provider::Api,
            opencode_model: String::new(),
            light: false,
            lang: None,
            ui_lang: None,
        };
        let stop = AtomicBool::new(false);
        let first_setup = Instant::now();
        let first = t.load(address, false, &mut ok).unwrap();
        let first_ms = ms(first_setup.elapsed());
        assert_eq!(
            respond(first, op, &cfg, &stop, ok, &mut *t).unwrap(),
            ["First document 😀", "Excerpt 👩‍💻", "Body 😀 Excerpt 👩‍💻"][variant]
        );
        let reload_setup = Instant::now();
        let next = t.load(address, true, &mut ok);
        let reload_ms = ms(reload_setup.elapsed());
        if variant == 2 {
            assert_eq!(next.unwrap_err(), DENIED);
        } else {
            let next = next.unwrap();
            assert_eq!(next["title"], "Reloaded document 😀");
            assert_eq!(
                respond(next, "reload", &cfg, &stop, ok, t).unwrap(),
                "Reloaded document 😀"
            );
        }
        worker.join().unwrap();
        json!({"initial_load_ms":first_ms,"reload_ms":reload_ms,"reply_op":op,"protected_reload_denied":variant==2})
    })
}

fn unicode(t: &mut Tab, variant: usize) -> Value {
    let (markup, expected) = match variant {
        0 => (format!("<p>{}😀end</p>", "x".repeat(6499)), "x".repeat(6499)),
        1 => ("<p>中😀e\u{301}</p><p>👩‍💻 мир</p>".into(), "中😀e\u{301}\n👩‍💻 мир".into()),
        _ => (
            format!("<p>{}</p><p>😀Z</p>", "Q".repeat(6497)),
            format!("{}\n😀", "Q".repeat(6497)),
        ),
    };
    let title = "t".repeat(239);
    fixture(
        t,
        &format!("<title>{title}😀end</title>{markup}<form><span>FORM-MARKER</span><input value=FIELD-MARKER></form>"),
    );
    let v = js(t, READ);
    assert_eq!(v["body"], expected);
    assert_eq!(v["title"], title);
    if variant == 1 {
        js(t, "document.querySelector('p').append(String.fromCharCode(0xd800))");
        assert_eq!(js(t, READ)["body"], "中😀e\u{301}\n�\n👩‍💻 мир");
    }
    json!({"body_utf16":expected.encode_utf16().count(),"title_utf16":title.encode_utf16().count(),"lone_surrogate":variant==1})
}

const FORM: &str = "<title>Form</title><form role=search><input id=query type=search><input id=other value=untouched><button>Submit</button></form><script>window.stats=[0,0];document.forms[0].onsubmit=e=>{e.preventDefault();stats[0]++};query.oninput=()=>stats[1]++</script>";
const INPUT: [&str; 3] = ["hello 😀 мир", "中 café 👩‍💻", "quotes '\" \\ <tag> e\u{301} 😀"];
fn form_state(t: &mut Tab) -> Value {
    js(t, "[query.value,other.value,...stats]")
}
fn form(t: &mut Tab, variant: usize) -> Value {
    fixture(t, FORM);
    let input = INPUT[variant];
    if variant == 1 {
        js(
            t,
            "window.extra=document.body.appendChild(document.createElement('input'));extra.type='search'",
        );
        assert!(t.search(input, &mut ok).is_err());
        assert_eq!(form_state(t), json!(["", "untouched", 0, 0]));
        assert_eq!(js(t, "extra.value"), "");
        js(t, "extra.remove()");
    } else if variant == 2 {
        js(t, "query.maxLength=2");
        assert!(t.search(input, &mut ok).is_err());
        assert_eq!(form_state(t), json!(["", "untouched", 0, 0]));
        js(t, "query.removeAttribute('maxlength')");
    }
    t.search(input, &mut ok).unwrap();
    assert_eq!(form_state(t), json!([input, "untouched", 0, 1]));
    assert!(t.search("overwrite", &mut ok).is_err());
    assert_eq!(form_state(t), json!([input, "untouched", 0, 1]));
    json!({"input_utf8":input.len(),"input_utf16":input.encode_utf16().count(),"input_events":1,"submits":0})
}
fn modal(t: &mut Tab, variant: usize) -> Value {
    fixture(t, FORM);
    // DOM changes occur in real renderer tasks. Test both delayed obstacles
    // and a particularly dangerous focus handler that moves the caret.
    let setup = [
        "window.openModal=()=>{const d=document.createElement('dialog');d.textContent='Modal';document.body.append(d);d.showModal();window.cover=d}",
        "window.openModal=()=>{const d=document.createElement('div');d.style='position:fixed;inset:0;z-index:30;background:white';document.body.append(d);window.cover=d}",
        "window.openModal=()=>{query.onfocus=()=>other.focus()}",
    ][variant];
    js(t, setup);
    js(t, "setTimeout(()=>{openModal();window.opened=true},35);true");
    let clock = Instant::now();
    while js(t, "window.opened===true") != true {
        assert!(clock.elapsed() < Duration::from_secs(1), "modal timer did not fire");
        sleep(Duration::from_millis(10));
    }
    assert!(t.search(INPUT[variant], &mut ok).is_err());
    assert_eq!(form_state(t), json!(["", "untouched", 0, 0]));
    js(t, "window.cover?.remove();query.onfocus=null;true");
    t.search(INPUT[variant], &mut ok).unwrap();
    assert_eq!(form_state(t), json!([INPUT[variant], "untouched", 0, 1]));
    let obstacle = ["dialog", "overlay", "focus_redirect"][variant];
    json!({"obstacle":obstacle,"untouched_while_blocked":true,"recovered":true,"submits":0})
}

fn ms(d: Duration) -> f64 {
    d.as_secs_f64() * 1000.0
}
fn gaps(times: &[f64]) -> Vec<f64> {
    times.windows(2).map(|w| w[1] - w[0]).collect()
}

fn wheel(t: &mut Tab, variant: usize, targeted: bool, flip_panes: bool) -> Value {
    // Exercise both panes in each group, regardless of seed or trial order.
    let x = if variant % 2 == usize::from(flip_panes) {
        80
    } else {
        360
    };
    let delay = [4, 8, 14][variant];
    let top = if targeted { 120 * delay + 88 } else { 5000 };
    fixture(
        t,
        &format!(
            r#"<title>Wheel</title><style>
      body{{height:30000px}} section{{position:absolute;top:40px;width:230px;height:240px;overflow:auto;overscroll-behavior:contain}} #a{{left:40px}}#b{{left:320px}}
    </style><section id=a></section><section id=b></section><script>
      const pane={pane}, otherPane=pane===a?b:a;
      for (const e of [a,b]) e.innerHTML='<div style="height:{top}px"></div><div class=marker>Target</div><div style="height:7000px"></div>';
      const marker=pane.querySelector('.marker');
      const seen=()=>{{
        const r=marker.getBoundingClientRect(), p=pane.getBoundingClientRect();
        const left=p.left+pane.clientLeft, top=p.top+pane.clientTop;
        return r.left>=left&&r.right<=left+pane.clientWidth&&r.top>=top&&r.bottom<=top+pane.clientHeight;
      }};
      window.events=[];pane.addEventListener('wheel',e=>events.push([performance.now(),e.deltaY]),{{passive:true}});
      window.state=()=>[pane.scrollTop,otherPane.scrollTop,scrollY,seen()];
    </script>"#,
            pane = if x == 80 { "a" } else { "b" }
        ),
    );
    let mut down = js(t, "state()");
    assert_eq!(down, json!([0, 0, 0, false]));
    let dispatch = |t: &mut Tab, dy| {
        let mut checks = 0;
        let mut flushed = None;
        t.call(
            "Input.dispatchMouseEvent",
            json!({"type":"mouseWheel","x":x,"y":120,"deltaX":0,"deltaY":dy}),
            &mut || {
                // Tab::exchange checks just before sending and again after
                // WebSocket::send has flushed, before the first blocking read.
                if checks == 1 {
                    flushed = Some(Instant::now());
                }
                checks += 1;
                Ok(())
            },
        )
        .unwrap();
        flushed.unwrap()
    };
    let mut timer = WheelTimer::new(true);
    let clock = Instant::now();
    let mut sent = Vec::new();
    let mut acks = Vec::new();
    let mut checked = Vec::new();
    for _ in 0..(if targeted { delay + 4 } else { delay + 2 }) {
        timer.wait_next(ok).unwrap();
        let flushed = dispatch(t, 120);
        sent.push(ms(flushed - clock));
        acks.push(ms(flushed.elapsed()));
        timer.dispatched(flushed);
        if targeted {
            // Read actual geometry as soon as the ACK arrives. An ACK may
            // precede movement; do not issue another wheel until it is observed.
            let previous = down[0].as_u64().unwrap();
            loop {
                down = js(t, "state()");
                if down[0] != previous {
                    break;
                }
                assert!(flushed.elapsed() < Duration::from_millis(200), "wheel did not move pane: {down}");
                timer.wait_slice(Duration::from_millis(1));
            }
            checked.push(ms(flushed.elapsed()));
            assert_eq!(down[0], 120 * sent.len(), "wrong distance for one wheel: {down}");
            assert_eq!(down[1], 0);
            assert_eq!(down[2], 0);
            if down[3] == true {
                break;
            }
        }
    }
    assert_eq!(sent.len(), if targeted { delay - 1 } else { delay + 2 });
    sleep(Duration::from_millis(100));
    let expected = json!([120 * sent.len(), 0, 0, targeted]);
    if targeted {
        assert_eq!(down, expected);
    }
    let down = js(t, "state()");
    assert_eq!(down, expected, "wheel distance, spillover, or stop mismatch");
    dispatch(t, -120);
    sleep(Duration::from_millis(100));
    let reverse = js(t, "state()");
    assert_eq!(reverse[0], 120 * (sent.len() - 1));
    assert_eq!(reverse[1], 0);
    assert_eq!(reverse[2], 0);
    sleep(Duration::from_millis(100));
    assert_eq!(js(t, "state()"), reverse, "motion after reversing");
    let events = js(t, "events");
    let events = events.as_array().unwrap();
    assert_eq!(events.len(), sent.len() + 1);
    assert!(events[..sent.len()].iter().all(|event| event[1] == 120));
    assert_eq!(events[sent.len()][1], -120);
    let delivered: Vec<_> = events[..sent.len()].iter().map(|e| e[0].as_f64().unwrap()).collect();
    let sent_gaps = gaps(&sent);
    assert!(sent_gaps.iter().all(|n| *n >= 25.0), "burst: {sent_gaps:?}");
    json!({"x":x,"target_visible":targeted,"down_px":down[0],"reverse_px":reverse[0],"impulses":sent.len(),"requested_period_ms":ms(timer.period()),"send_gap_ms":sent_gaps,"browser_wheel_gap_ms":gaps(&delivered),"ack_ms":acks,"target_checked_ms":checked,"high_res_timer":timer.high_res()})
}

fn screenshot(t: &mut Tab, variant: usize) -> Value {
    fixture(
        t,
        [
            "<p>Screen 😀</p>",
            "<input autocomplete=current-password>",
            "<textarea>hidden detail</textarea>",
        ][variant],
    );
    if variant == 0 {
        json!({"jpeg_bytes":t.screenshot(&mut ok).unwrap().len()})
    } else {
        assert_eq!(t.screenshot(&mut ok).unwrap_err(), DENIED);
        if variant == 1 {
            assert_eq!(js(t, READ)["protected"], true);
        }
        json!({"capture_denied":true})
    }
}

fn interrupted(t: &mut Tab, variant: usize) -> Value {
    fixture(t, FORM);
    if variant == 2 {
        // Unwind through the Tab owner's scope; the runner checks cleanup.
        std::panic::resume_unwind(Box::new(ExpectedUnwind));
    }
    let mut checks = 0;
    let mut check = || {
        checks += 1;
        if checks <= variant {
            Ok(())
        } else {
            Err("synthetic cancellation".into())
        }
    };
    let error = if variant == 0 {
        t.search(INPUT[0], &mut check).unwrap_err()
    } else {
        // First check allows the send, second cancels before reading the
        // reply; it does not undo execution in Chromium.
        t.call(
            "Runtime.evaluate",
            json!({"expression":"new Promise(r=>{window.releaseLateReply=()=>r('stale reply')})","awaitPromise":true}),
            &mut check,
        )
        .unwrap_err()
    };
    assert_eq!(error, "synthetic cancellation");
    assert_eq!(checks, variant + 1);
    if variant == 1 {
        // Resolve the cancelled request before the current one and prove the
        // transport matches the current request instead of consuming its stale reply.
        let current = page(
            t,
            "Runtime.evaluate",
            json!({"expression":"new Promise(r=>{releaseLateReply();setTimeout(()=>r('current reply'),30)})",
                   "awaitPromise":true,"returnByValue":true}),
        );
        assert_eq!(current["result"]["value"], "current reply");
    }
    assert_eq!(form_state(t), json!(["", "untouched", 0, 0]));
    json!({"cancelled_before_send":variant==0,"cancelled_while_awaiting_reply":variant==1,"stale_reply_ignored":variant==1})
}
struct ExpectedUnwind;

#[test]
fn isolated_scenarios() {
    let seed = match std::env::var("WEB_LAB_SEED") {
        Ok(s) => s.parse().expect("WEB_LAB_SEED must be a u64"),
        Err(_) => SystemTime::now().duration_since(UNIX_EPOCH).unwrap().as_nanos() as u64,
    };
    let chrome = std::env::var_os("WEB_LAB_CHROME")
        .map(std::path::PathBuf::from)
        .or_else(|| find_browser(|p| p.ends_with("chrome.exe") && p.is_file()).map(Path::to_owned))
        .filter(|p| p.is_absolute() && p.ends_with("chrome.exe") && p.is_file())
        .expect("install Chrome or set WEB_LAB_CHROME to an absolute Chrome/Chromium chrome.exe path");
    // Reserve an isolated loopback sink; nothing accepts or forwards requests.
    let sink = std::net::TcpListener::bind(localhost(0)).unwrap();
    let proxy = format!("--proxy-server=http://{}", sink.local_addr().unwrap());
    let offline = [
        proxy.as_str(),
        "--proxy-bypass-list=<-loopback>",
        "--host-resolver-rules=MAP * ~NOTFOUND",
        "--disable-quic",
        "--disable-component-update",
    ];
    let mut rng = Rng(seed.max(1));
    let kinds = [
        "unicode_read",
        "unicode_form",
        "dynamic_modal",
        "explicit_attach",
        "navigation_reload",
        "cdp_wheel_target",
        "cdp_wheel_budget",
        "screenshot",
        "interrupted",
        "tab_switch",
    ];
    let mut order: Vec<_> = (0..kinds.len() * 3).collect();
    rng.shuffle(&mut order);
    let flip_panes = rng.next() & 1 != 0;
    println!(
        "WEB_LAB_START {}",
        json!({"seed":seed,"order":order,"chrome":chrome.display().to_string()})
    );
    let suite_clipboard = clipboard_sequence();
    // The API may return zero without clipboard access; do not credit an all-zero probe.
    assert_ne!(suite_clipboard, 0, "no observable clipboard sequence on this window station");
    let mut failures = 0;
    for &id in &order {
        let kind = id / 3;
        let variant = id % 3;
        let start = Instant::now();
        let case_clipboard = clipboard_sequence();
        let mut proof = None;
        let mut port = None;
        let mut version = Value::Null;
        let mut job_before = None;
        let result = catch_unwind(AssertUnwindSafe(|| {
            let owned = spawn_at(&chrome, false, &offline).unwrap();
            proof = Some((
                owned._run.path().to_owned(),
                owned.job.as_ref().unwrap().try_clone().unwrap(),
                owned.child.as_handle().try_clone_to_owned().unwrap(),
                owned.id(),
            ));
            let (p, url) = started(&owned, &mut ok).unwrap();
            port = Some(p);
            let mut t = Tab::connect(p, &url, Some(owned), &mut ok).unwrap();
            version = browser(&mut t, "Browser.getVersion", json!({}))["product"].clone();
            assert!(version.as_str().is_some_and(|s| s.starts_with("Chrome/")));
            job_before = job_active(&proof.as_ref().unwrap().1);
            assert!(job_before.is_some_and(|n| n > 1));
            match kind {
                0 => unicode(&mut t, variant),
                1 => form(&mut t, variant),
                2 => modal(&mut t, variant),
                3 => explicit_attach(&mut t, p, variant),
                4 => navigation(&mut t, p, &url, variant),
                5 | 6 => wheel(&mut t, variant, kind == 5, flip_panes),
                7 => screenshot(&mut t, variant),
                8 => interrupted(&mut t, variant),
                9 => tabs::run(&mut t, variant),
                _ => unreachable!(),
            }
        }));
        let cleanup_check = Instant::now();
        let (cleaned, workers_left, exited, pid) = proof
            .as_ref()
            .map(|(path, job, process, pid)| {
                let cleaned = loop {
                    match path.try_exists() {
                        Ok(false) => break true,
                        Ok(true) if cleanup_check.elapsed() < Duration::from_secs(1) => {
                            sleep(Duration::from_millis(10))
                        }
                        _ => break false,
                    }
                };
                (
                    cleaned,
                    job_active(job),
                    unsafe { WaitForSingleObject(HANDLE(process.as_raw_handle()), 0) == WAIT_OBJECT_0 },
                    *pid,
                )
            })
            .unwrap_or_default();
        let cleanup_check_ms = ms(cleanup_check.elapsed());
        let port_closed =
            port.is_some_and(|p| TcpStream::connect_timeout(&localhost(p), Duration::from_millis(100)).is_err());
        let data = match result {
            Ok(v) => Some(v),
            Err(e) if kind == 8 && variant == 2 && e.is::<ExpectedUnwind>() => Some(json!({"unwound":true})),
            Err(_) => None,
        };
        let clipboard_unchanged = case_clipboard != 0 && clipboard_sequence() == case_clipboard;
        let passed = data.is_some() && cleaned && exited && workers_left == Some(0) && port_closed
            && clipboard_unchanged;
        failures += usize::from(!passed);
        println!(
            "WEB_LAB_CASE {}",
            json!({"id":id,"kind":kinds[kind],"variant":variant,"ok":passed,"browser":version,"pid":pid,"process_exited":exited,"job_processes_before":job_before,"job_processes_left":workers_left,"port_closed":port_closed,"profile_cleaned":cleaned,"profile_verify_after_drop_ms":cleanup_check_ms,"clipboard_sequence_unchanged":clipboard_unchanged,"elapsed_ms":ms(start.elapsed()),"data":data})
        );
    }
    let clipboard_unchanged = clipboard_sequence() == suite_clipboard;
    println!("WEB_LAB_END {}", json!({"total":order.len(),"failed":failures,"clipboard_sequence_unchanged":clipboard_unchanged}));
    assert!(clipboard_unchanged, "clipboard sequence changed during the suite");
    assert_eq!(failures, 0, "one or more isolated scenarios failed");
}
