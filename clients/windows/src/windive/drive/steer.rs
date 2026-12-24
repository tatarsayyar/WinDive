//! One in-process operator. Superseding an action invalidates
//! the same epoch used by UIA guards, keyboard dispatch and HTTP cancellation.
use super::*;
use crate::voice::Origin;
use std::sync::{Mutex, Weak};
use std::time::Instant;
struct Active {
    epoch: Weak<AtomicU64>,
    sequence: Arc<AtomicU64>,
    next: Option<(u64, u64, String, Option<Origin>)>,
    waiting: Option<(u64, Instant)>,
    editing: bool,
}
static PARKED: Mutex<Option<(std::time::Instant, cdp::Browser)>> = Mutex::new(None);
// A GUI submit creates a fresh executor. Carry only its filtered, transient facts.
static FACTS: Mutex<Option<(Instant, [u8; 32], session::Memory)>> = Mutex::new(None);
const FACT_TTL: u64 = 600;
pub(crate) fn expire_browser(force: bool) {
    if let Ok(mut facts) = FACTS.lock()
        && facts.as_ref().is_some_and(|(at, _, _)| force || at.elapsed().as_secs() >= FACT_TTL)
    {
        *facts = None;
    }
    let parked = if let Ok(mut slot) = PARKED.lock()
        && slot
            .as_ref()
            .is_some_and(|(when, _)| force || when.elapsed().as_secs() >= 180)
    {
        slot.take()
    } else {
        None
    };
    if let Some(browser) = parked {
        if force {
            drop(browser)
        } else {
            let _ = std::thread::Builder::new()
                .name("close-browser".into())
                .spawn(move || drop(browser));
        }
    }
}
static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);
struct Scope(Weak<AtomicU64>);
impl Drop for Scope {
    fn drop(&mut self) {
        if let Ok(mut a) = ACTIVE.lock()
            && a.as_ref().is_some_and(|v| v.epoch.ptr_eq(&self.0))
        {
            *a = None;
        }
    }
}
pub(crate) fn prefix(s: &str) -> bool {
    matches!(s.trim().trim_end_matches(['.', ',', '!', '?', ':', '…', '—']).trim_end()
        .to_lowercase().as_str(), "поправка" | "correction")
}
pub(crate) fn correction(s: &str) -> Option<&str> {
    let (prefix, v) = s.trim().split_once([' ', ':', ',', '—', '.', '…'])?;
    if !matches!(
        prefix.to_lowercase().as_str(),
        "поправка" | "вместо" | "нет" | "передумал" | "correction" | "instead"
    ) {
        return None;
    }
    let t = v.trim_start_matches([' ', ':', ',', '—', '.', '…']);
    (!t.is_empty()).then_some(t)
}
pub(crate) fn idle() -> bool {
    ACTIVE.lock().is_ok_and(|a| a.is_none())
}

pub(crate) fn explicit(s: &str) -> Option<&str> {
    let first = s.trim().split([' ', ':', ',', '—', '.', '…']).next()?;
    (prefix(first) && !first.is_empty()).then(|| correction(s)).flatten()
}

const PAUSE: Duration = Duration::from_millis(2200);
fn waiting(wait: Option<(u64, Instant)>, epoch: u64, now: Instant) -> bool {
    wait.is_some_and(|(id, deadline)| epoch == id && now < deadline)
}

pub(crate) struct VoicePause {
    origin: Origin,
    epoch: u64,
    deadline: Instant,
}
impl VoicePause {
    pub(crate) fn begin(mut origin: Origin) -> Option<Self> {
        let mut lock = ACTIVE.lock().ok()?;
        let active = lock.as_mut()?;
        if active.editing || active.next.is_some() || !origin.valid() { return None; }
        let generation = active.epoch.upgrade()?;
        let epoch = generation.fetch_add(1, SeqCst) + 1;
        if !origin.interrupt_for_steer() { return None; }
        let deadline = Instant::now() + PAUSE;
        active.waiting = Some((epoch, deadline));
        Some(Self { origin, epoch, deadline })
    }
    pub(crate) fn finish(self, text: &str) -> bool {
        submit_inner(text, Some(self.origin), Some((self.epoch, self.deadline)))
    }
    pub(crate) fn expired(&self) -> bool { Instant::now() >= self.deadline }
}
// The application has regained focus for a typed correction. Invalidate
// queued input now, before the operator has finished typing the replacement.
pub(crate) fn editing() {
    if let Ok(mut lock) = ACTIVE.lock()
        && let Some(a) = lock.as_mut()
        && !a.editing
        && a.next.is_none()
        && let Some(g) = a.epoch.upgrade()
    {
        a.editing = true;
        a.waiting = None;
        g.fetch_add(1, SeqCst);
        interrupt_typing();
    }
}
pub(crate) fn submit(text: &str) -> bool {
    submit_inner(text, None, None)
}
pub(crate) fn voice(text: &str, origin: Origin) -> bool {
    submit_inner(text, Some(origin), None)
}
pub(crate) fn allowed(text: &str) -> bool {
    let t = text.trim();
    !t.is_empty() && t.len() <= 2048 && !t.starts_with("::") && !t.starts_with('/')
        && !private_text(t) && !sensitive(t) && !t.chars().any(char::is_control)
}
fn submit_inner(text: &str, mut origin: Option<Origin>, wait: Option<(u64, Instant)>) -> bool {
    let t = text.trim();
    if !allowed(t) { return false; }
    let Ok(mut lock) = ACTIVE.lock() else { return false };
    let Some(a) = lock.as_mut() else { return false };
    let Some(g) = a.epoch.upgrade() else { return false };
    if wait.is_some() && (a.waiting != wait || !waiting(wait, g.load(SeqCst), Instant::now())) {
        return false;
    }
    if origin.as_ref().is_some_and(|o| !o.valid() || a.editing) { return false; }
    let id = g.fetch_add(1, SeqCst) + 1;
    if let Some(o) = origin.as_mut() {
        if wait.is_none() && !o.interrupt_for_steer() { return false; }
    } else {
        interrupt_typing();
    }
    a.editing = false;
    a.waiting = None;
    // Earlier queued utterances belong to the old epoch. A phrase arriving
    // after acceptance must still be able to supersede the replacement.
    a.next = Some((id, a.sequence.load(SeqCst), t.into(), origin));
    drop(lock);
    crate::diagnostic::accepted();
    crate::health(format_args!("steer_accepted=true"));
    true
}
impl Drive {
    pub(crate) fn gui_task(&mut self, cfg: &Settings, task: &str, emit: &mut impl FnMut(String)) -> Result<(), String> {
        if !self.local_only
            && let Ok(mut slot) = PARKED.lock()
            && let Some((_, previous)) = slot.take()
        {
            self.browser = previous
        }
        let profile = crate::settings::digest(
            format!("{}\0{}\0{}\0{}", self.local_only, cfg.endpoint, cfg.model, cfg.key).as_bytes()
        ).ok();
        if let Ok(mut facts) = FACTS.lock()
            && let Some((at, owner, memory)) = facts.take()
            && at.elapsed().as_secs() < FACT_TTL && Some(owner) == profile
        {
            self.session_memory = memory;
        }
        let r = self.execute_task(cfg, task, emit);
        if let Some(owner) = profile
            && !self.stop.load(SeqCst)
            && let Ok(mut facts) = FACTS.lock()
        {
            *facts = Some((Instant::now(), owner, std::mem::take(&mut self.session_memory)));
        }
        if r.is_ok()
            && !self.stop.load(SeqCst)
            && self.browser.active()
            && let Ok(mut slot) = PARKED.lock()
        {
            *slot = Some((std::time::Instant::now(), std::mem::take(&mut self.browser)))
        }
        r
    }
    pub fn execute_task(&mut self, cfg: &Settings, task: &str, emit: &mut impl FnMut(String)) -> Result<(), String> {
        self.redirected = false;
        let weak = Arc::downgrade(&self.generation);
        let _scope = Scope(weak.clone());
        {
            let mut active = ACTIVE.lock().map_err(|_| "Нет управления")?;
            if active.is_some() {
                return Err("Другая задача ещё активна.".into());
            }
            *active = Some(Active {
                epoch: weak,
                sequence: self.sequence.clone(),
                next: None,
                waiting: None,
                editing: false,
            });
        }
        let mut text = task.to_owned();
        loop {
            self.edit_risk = None;
            let result = self.run_once(cfg, &text, emit);
            let until = std::time::Instant::now() + std::time::Duration::from_secs(60);
            let mut released = false;
            let replacement = loop {
                let mut active = ACTIVE.lock().map_err(|_| "Нет управления")?;
                let voice_wait = active.as_ref().is_some_and(|a|
                    waiting(a.waiting, self.generation.load(SeqCst), Instant::now()));
                if (voice_wait || active.as_ref().is_some_and(|a| a.editing))
                    && !self.stop.load(SeqCst)
                    && std::time::Instant::now() < until
                {
                    drop(active);
                    if !released {
                        if self.release_for_lab()? != 0 {
                            return Err("Не удалось отпустить клавиши".into());
                        }
                        released = true;
                    }
                    if voice_wait { self.check(false)?; }
                    std::thread::sleep(std::time::Duration::from_millis(30));
                    continue;
                }
                let next = active.as_mut().and_then(|x| x.next.take());
                if next.is_none() {
                    *active = None;
                }
                break next;
            };
            let Some((epoch, sequence, goal, origin)) = replacement else {
                return result;
            };
            let held = self.release_for_lab()?;
            if self.trace {
                println!(
                    "steer held={held} history={} facts={}",
                    self.session_memory.snapshot().len(),
                    self.session_memory.snapshot().len() + self.browser.confirmed()
                )
            }
            if held != 0 || self.stop.load(SeqCst) || epoch != self.generation.load(SeqCst) {
                return Err("Задача остановлена".into());
            }
            crate::health(format_args!("steer_held={held}"));
            self.epoch = epoch;
            self.current = sequence;
            self.redirected = true;
            self.preview = None;
            self.remote = false;
            self.nav.cancel();
            self.annotation = None;
            self.caption = None;
            crate::overlay::hide();
            crate::duplex::clear_focus_cache();
            crate::panorama::clear_jpeg();
            // No old action list or image crosses the boundary. Work::current
            // will recheck source identity/revision before reusing a fact.
            self.check(false)?;
            if let Some(origin) = origin {
                if !origin.valid() {
                    crate::health(format_args!("steer_rejected reason=origin"));
                    return Err("Управление перехвачено.".into());
                }
                self.origin = Some(origin);
            }
            if self.origin.as_ref().is_some_and(|o| !o.input_valid()) {
                return Err("Управление перехвачено.".into());
            }
            if self.edit_risk.take().is_some_and(|hwnd|hwnd==crate::scene::window()) {
                // Ctrl+Z may undo a user's prior edit. Do not type into a selection,
                // append to a fragment or attempt an unverified rollback.
                let msg=crate::i18n::bi(
                    "Input interrupted. Check the text before repeating your new command.",
                    "Ввод прерван. Проверьте текст и повторите новую команду.");
                crate::health(format_args!("steer_partial_edit=true"));
                crate::overlay::answer(crate::scene::window(), msg, None);
                emit(msg.into());
                return Err(msg.into());
            }
            emit(crate::i18n::bi("Rechecking the new goal…", "Проверяю новую цель…").into());
            text = goal;
        }
    }
}

#[test]
fn a_correction_never_becomes_a_new_authority() {
    assert!(prefix("Поправка,"));
    assert!(prefix("поправка…"));
    assert!(!prefix("нет"));
    assert!(!prefix("поправка к документу"));
    assert_eq!(explicit("Поправка. Открой Блокнот"), Some("Открой Блокнот"));
    assert_eq!(explicit("нет, открой Блокнот"), None);
    assert!(!allowed("/cdp example"));
    assert!(!allowed("оплатить заказ"));
    assert_eq!(correction("Поправка: открой сайт"), Some("открой сайт"));
    assert_eq!(correction("correction, read this"), Some("read this"));
    assert!(correction("текст в документ").is_none());
    assert!(!submit("оплатить заказ"));
    assert!(!submit("password: example"));
}

#[test]
fn a_split_correction_expires_on_timeout_and_cancellation() {
    let now = Instant::now();
    let wait = Some((4, now + PAUSE));
    assert!(waiting(wait, 4, now + Duration::from_millis(900)));
    assert!(!waiting(wait, 5, now));
    assert!(!waiting(wait, 4, now + PAUSE));
    assert!(!waiting(None, 4, now));
}
