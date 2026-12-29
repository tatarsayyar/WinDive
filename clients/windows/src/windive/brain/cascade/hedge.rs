//! A hedge only plans. Neither request owns desktop input or dispatch.
use super::{Cascade, Planner, Slot};
use crate::brain::{Observation, checked_plan, main_plan, plan_steps};
use serde_json::Value;
use std::{
    sync::{
        Arc,
        atomic::{AtomicBool, AtomicUsize, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

#[cfg(test)]
use std::thread;
#[cfg(test)]
const DELAY: Duration = Duration::from_millis(3200);
const STOP: &str = "Запрос отменён.";
type Steps = Result<Vec<Value>, String>;

struct Cancel(Arc<AtomicBool>);
impl Drop for Cancel {
    fn drop(&mut self) {
        // request() polls this flag during connect/send/read. Its RAII guard
        // closes the request; HANDLE_CLOSING owns the last buffer reference.
        self.0.store(true, Ordering::Release);
    }
}

pub(crate) struct Reserve(pub(super) Vec<(usize, Planner)>);

impl Reserve {
    // Preserve signed order on transport failure. A high-confidence
    // complexity signal may instead start the configured spatial provider.
    fn next(&self, primary: &Planner, complex: bool) -> Option<&(usize, Planner)> {
        let ready = self
            .0
            .iter()
            .filter(|(_, p)| super::available_for(&p.cfg.endpoint, &p.cfg.key, &p.cfg.model));
        if complex && let Some(hit) = ready.clone().find(|(_, p)| p.spatial()) {
            return Some(hit);
        }
        // When racing a slow primary, prefer a DIFFERENT origin/model from `primary`
        // over another key on the same stalled model so an overloaded backend never blocks hedging.
        if let Some(diff) = ready.clone().find(|(_, p)| {
            super::origin(&p.cfg.endpoint) != super::origin(&primary.cfg.endpoint)
                || p.cfg.model != primary.cfg.model
        }) {
            return Some(diff);
        }
        ready.clone().next()
    }
}

fn attempt(p: &Planner, view: &Observation, cancel: &AtomicBool, log: &mut Vec<String>) -> Steps {
    if cancel.load(Ordering::Acquire) {
        return Err(STOP.into());
    }
    main_plan(p, view, cancel, &mut |s| log.push(s)).inspect_err(|e| {
        if super::transient(e) && !cancel.load(Ordering::Acquire) {
            super::record_for(&p.cfg.endpoint, &p.cfg.key, &p.cfg.model, Some(e));
        }
    })
}

impl Cascade {
    pub fn plan(
        slot: usize,
        primary: Planner,
        backup: Option<Reserve>,
        decision: Option<Slot>,
        input: Observation,
        stop: &AtomicBool,
        log: &mut Vec<String>,
    ) -> (usize, Steps) {
        let Some(routes) = backup else {
            return (slot, plan_steps(&primary, decision, input, stop, &mut |s| log.push(s)));
        };
        if input.exposes(&primary.cfg.key) || routes.0.iter().any(|(_, p)| input.exposes(&p.cfg.key)) {
            return (slot, Err(crate::brain::VETO.into()));
        }
        let winner = Arc::new(AtomicUsize::new(slot));
        let selected = winner.clone();
        let result = checked_plan(
            decision,
            input,
            stop,
            &mut |s| log.push(s),
            move |view, halt, lines, complex| {
                // All providers inspect one immutable capture. HTTP failures do
                // not consume an observation or invalidate a UIA witness.
                let routes = Arc::new(routes);
                let alternate = Arc::new(AtomicUsize::new(usize::MAX));
                let (mut idx, mut result) = if primary.fast() {
                    let first = view.clone();
                    let second = view.clone();
                    let options = routes.clone();
                    let used = alternate.clone();
                    let signal = complex.clone();
                    let lane = crate::brain::meter::lane(&primary.cfg.endpoint, &primary.cfg.model, false);
                    let primary_ref = primary.clone();
                    let (i, result) = race(
                        (super::registry::hedge(crate::brain::meter::delay(lane)), &complex),
                        halt,
                        lines,
                        (slot, move |cancel, out| attempt(&primary, &first, cancel, out)),
                        (usize::MAX, move |cancel, out| {
                            if cancel.load(Ordering::Acquire) {
                                return Err(STOP.into());
                            }
                            let Some((i, p)) = options.next(&primary_ref, signal.load(Ordering::Acquire)) else {
                                return Err("Резерв временно недоступен.".into());
                            };
                            used.store(*i, Ordering::Release);
                            out.push(format!("reserve slot={i}"));
                            attempt(p, &second, cancel, out)
                        }),
                    );
                    let other = alternate.load(Ordering::Acquire);
                    if result.is_ok()
                        && let Some((_, p)) = routes.0.iter().find(|(k, _)| *k == other)
                    {
                        crate::brain::meter::lost(if i == slot {
                            crate::brain::meter::lane(&p.cfg.endpoint, &p.cfg.model, false)
                        } else {
                            lane
                        });
                    }
                    (if i == slot { slot } else { other }, result)
                } else {
                    (slot, attempt(&primary, &view, halt, lines))
                };
                for (n, p) in &routes.0 {
                    let Err(e) = &result else { break };
                    if !super::transient(e) || halt.load(Ordering::Acquire) {
                        break;
                    }
                    if *n == alternate.load(Ordering::Acquire) || !super::available_for(&p.cfg.endpoint, &p.cfg.key, &p.cfg.model) {
                        continue;
                    }
                    lines.push(format!("same_frame slot={n}"));
                    idx = *n;
                    result = attempt(p, &view, halt, lines);
                }
                selected.store(idx, Ordering::Release);
                result
            },
        );
        (winner.load(Ordering::Acquire), result)
    }
}

type Reply = (usize, Steps, Vec<String>);

fn launch(
    (idx, plan): (
        usize,
        impl FnOnce(&AtomicBool, &mut Vec<String>) -> Steps + Send + 'static,
    ),
    tx: mpsc::Sender<Reply>,
    stop: Arc<AtomicBool>,
    won: Arc<AtomicBool>,
) -> bool {
    crate::brain::planner_worker(move || {
        if stop.load(Ordering::Acquire) {
            return;
        }
        crate::brain::meter::register_race(won);
        let mut log = Vec::new();
        let result = plan(&stop, &mut log);
        let _ = tx.send((idx, result, log));
    })
}

fn race(
    (delay, complex): (Duration, &AtomicBool),
    stop: &AtomicBool,
    log: &mut Vec<String>,
    primary: (
        usize,
        impl FnOnce(&AtomicBool, &mut Vec<String>) -> Steps + Send + 'static,
    ),
    reserve: (
        usize,
        impl FnOnce(&AtomicBool, &mut Vec<String>) -> Steps + Send + 'static,
    ),
) -> (usize, Steps) {
    let slot = primary.0;
    if stop.load(Ordering::Acquire) {
        return (slot, Err(STOP.into()));
    }
    let (tx, rx) = mpsc::channel();
    let cancel = Cancel(Arc::new(AtomicBool::new(false)));
    let won = Arc::new(AtomicBool::new(false));
    if !launch(primary, tx.clone(), cancel.0.clone(), won.clone()) {
        return (slot, Err("Не удалось запустить запрос к модели.".into()));
    }
    let mut pending = Some((reserve, tx));
    let deadline = Instant::now() + delay;
    let mut racing = false;
    let mut failure = None;
    loop {
        if stop.load(Ordering::Acquire) {
            return (slot, Err(STOP.into()));
        }
        let mut wait = Duration::from_millis(6);
        if pending.is_some() {
            wait = wait.min(deadline.saturating_duration_since(Instant::now()));
        }
        match rx.recv_timeout(wait) {
            Ok((idx, result, lines)) => {
                log.extend(lines);
                if let Err(e) = &result
                    && super::transient(e)
                    && !stop.load(Ordering::Acquire)
                    && let Some((backup, tx)) = pending.take()
                {
                    let id = backup.0;
                    racing = launch(backup, tx, cancel.0.clone(), won.clone());
                    if racing {
                        log.push(if id == usize::MAX {
                            "same_frame".into()
                        } else {
                            format!("same_frame slot={id}")
                        });
                    }
                }
                if result.is_ok() || !racing {
                    if racing && result.is_ok() {
                        won.store(true, Ordering::Release);
                    }
                    return (idx, result);
                }
                // An error from the faster lane must not discard a valid slower
                // response. If both fail, preserve the primary's diagnostics.
                if let Some(first) = failure {
                    return if idx == slot { (idx, result) } else { first };
                }
                failure = Some((idx, result));
            }
            Err(mpsc::RecvTimeoutError::Disconnected) => {
                return failure.unwrap_or_else(|| (slot, Err("Прерван запрос к модели".into())));
            }
            Err(mpsc::RecvTimeoutError::Timeout) => {
                if (Instant::now() >= deadline || complex.load(Ordering::Acquire))
                    && !stop.load(Ordering::Acquire)
                    && let Some((backup, tx)) = pending.take()
                {
                    let id = backup.0;
                    racing = launch(backup, tx, cancel.0.clone(), won.clone());
                    if racing {
                        log.push(if id == usize::MAX {
                            "hedge".into()
                        } else {
                            format!("hedge slot={id}")
                        });
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn stalled_winhttp_request_closes_at_production_hedge_deadline() {
        use crate::brain::{Endpoint, request};
        use std::{
            io::{ErrorKind, Read},
            net::TcpListener,
        };
        let server = TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!("http://{}", server.local_addr().unwrap());
        server.set_nonblocking(true).unwrap();
        let start = Instant::now();
        let peer = thread::spawn(move || {
            let mut stream = loop {
                match server.accept() {
                    Ok((s, _)) => break s,
                    Err(e) if e.kind() == ErrorKind::WouldBlock && start.elapsed() < DELAY => {
                        thread::sleep(Duration::from_millis(5));
                    }
                    _ => panic!("No planner request"),
                }
            };
            stream.set_nonblocking(false).unwrap();
            stream.set_read_timeout(Some(Duration::from_secs(6))).unwrap();
            let mut headers = [0u8; 4096];
            let mut n = 0;
            while !headers[..n].ends_with(b"\r\n\r\n") {
                let bytes = stream.read(&mut headers[n..]).unwrap();
                assert_ne!(bytes, 0);
                n += bytes;
            }
            // This peer deliberately sends no response, including after 3.5 s.
            match stream.read(&mut headers) {
                Ok(0) => (),
                Err(e) if matches!(e.kind(), ErrorKind::ConnectionReset | ErrorKind::ConnectionAborted) => (),
                _ => panic!("The losing HTTP connection remained open"),
            }
            Instant::now()
        });
        let mut log = vec![];
        let (winner, result) = race(
            (DELAY, &false.into()),
            &false.into(),
            &mut log,
            (0, move |cancel, _| {
                let ep = Endpoint::parse(&url)?;
                request(&ep, "/plan", "", None, cancel, false, false)?;
                Ok(vec![])
            }),
            (1, |_, _| Ok(vec![Value::Bool(true)])),
        );
        let returned = Instant::now();
        assert!(result.is_ok());
        assert_eq!(winner, 1);
        assert!(returned.duration_since(start) >= DELAY);
        assert!(peer.join().unwrap().saturating_duration_since(returned) < Duration::from_secs(1));
    }

    #[test]
    fn slow_primary_is_cancelled_when_hedge_wins() {
        assert_eq!(DELAY.as_millis(), 3200);
        let (tx, rx) = mpsc::sync_channel(1);
        let mut log = vec![];
        let start = Instant::now();
        let delay = Duration::from_millis(25);
        let (lane, got) = race(
            (delay, &false.into()),
            &false.into(),
            &mut log,
            (0, move |stop, _| {
                while !stop.load(Ordering::Acquire) && start.elapsed() < Duration::from_secs(2) {
                    thread::sleep(Duration::from_millis(1));
                }
                tx.send(stop.load(Ordering::Acquire)).unwrap();
                Err("cancel".into())
            }),
            (1, move |_, _| {
                assert!(start.elapsed() >= delay);
                Ok(vec![Value::Bool(true)])
            }),
        );
        assert_eq!(lane, 1);
        assert!(got.is_ok());
        assert_eq!(log, ["hedge slot=1"]);
        assert_eq!(rx.recv_timeout(Duration::from_secs(1)), Ok(true));
    }

    #[test]
    fn no_duplicate_when_fast_and_no_loss_on_hedge_error() {
        let mut log = vec![];
        let (lane, got) = race(
            (DELAY, &false.into()),
            &false.into(),
            &mut log,
            (0, |_, _| Ok(vec![])),
            (1, |_, _| panic!("unneeded request")),
        );
        assert_eq!(lane, 0);
        assert!(got.is_ok() && log.is_empty());
        let (tx, rx) = mpsc::channel();
        let (lane, got) = race(
            (Duration::from_millis(5), &false.into()),
            &false.into(),
            &mut log,
            (0, move |_, _| {
                rx.recv_timeout(Duration::from_secs(1)).unwrap();
                Ok(vec![])
            }),
            (1, move |_, _| {
                tx.send(()).unwrap();
                Err("HTTP 429".into())
            }),
        );
        assert_eq!(lane, 0);
        assert!(got.is_ok());
    }
}

#[test]
fn retryable_error_does_not_wait_for_hedge_deadline_or_recapture() {
    let mut log = vec![];
    let (i, result) = race(
        (Duration::from_secs(30), &false.into()),
        &false.into(),
        &mut log,
        (0, |_, _| Err("HTTP 429 key".into())),
        (1, |_, _| Ok(vec![Value::Bool(true)])),
    );
    assert_eq!(i, 1);
    assert!(result.is_ok());
    assert_eq!(log, ["same_frame slot=1"]);
}
