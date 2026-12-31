//! In-process steering & transient session-fact handoff across GUI submits.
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

static FACTS: Mutex<Option<(Instant, [u8; 32], session::Memory)>> = Mutex::new(None);
static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);
const FACT_TTL: u64 = 600;
const PAUSE: Duration = Duration::from_millis(2200);

pub(crate) fn expire_browser(force: bool) {
    if let Ok(mut facts) = FACTS.lock() && facts.as_ref().is_some_and(|(at, _, _)| force || at.elapsed().as_secs() >= FACT_TTL) {
        *facts = None;
    }
}

struct Scope(Weak<AtomicU64>);
impl Drop for Scope {
    fn drop(&mut self) {
        if let Ok(mut a) = ACTIVE.lock() && a.as_ref().is_some_and(|v| v.epoch.ptr_eq(&self.0)) { *a = None; }
    }
}

pub(crate) fn prefix(s: &str) -> bool {
    matches!(s.trim().trim_end_matches(['.', ',', '!', '?', ':', '…', '—']).trim_end().to_lowercase().as_str(), "поправка" | "correction")
}
pub(crate) fn correction(s: &str) -> Option<&str> {
    let (p, v) = s.trim().split_once([' ', ':', ',', '—', '.', '…'])?;
    if !matches!(p.to_lowercase().as_str(), "поправка"|"вместо"|"нет"|"передумал"|"correction"|"instead") { return None; }
    let t = v.trim_start_matches([' ', ':', ',', '—', '.', '…']);
    (!t.is_empty()).then_some(t)
}
pub(crate) fn idle() -> bool { ACTIVE.lock().is_ok_and(|a| a.is_none()) }
pub(crate) fn explicit(s: &str) -> Option<&str> {
    let first = s.trim().split([' ', ':', ',', '—', '.', '…']).next()?;
    (prefix(first) && !first.is_empty()).then(|| correction(s)).flatten()
}
fn waiting(wait: Option<(u64, Instant)>, epoch: u64, now: Instant) -> bool {
    wait.is_some_and(|(id, deadline)| epoch == id && now < deadline)
}

pub(crate) struct VoicePause { origin: Origin, epoch: u64, deadline: Instant }
impl VoicePause {
    pub(crate) fn begin(mut origin: Origin) -> Option<Self> {
        let mut lock = ACTIVE.lock().ok()?;
        let active = lock.as_mut()?;
        if active.editing || active.next.is_some() || !origin.valid() { return None; }
        let epoch = active.epoch.upgrade()?.fetch_add(1, SeqCst) + 1;
        if !origin.interrupt_for_steer() { return None; }
        let deadline = Instant::now() + PAUSE;
        active.waiting = Some((epoch, deadline));
        Some(Self { origin, epoch, deadline })
    }
    pub(crate) fn finish(self, text: &str) -> bool { submit_inner(text, Some(self.origin), Some((self.epoch, self.deadline))) }
    pub(crate) fn expired(&self) -> bool { Instant::now() >= self.deadline }
}

pub(crate) fn editing() {
    if let Ok(mut lock) = ACTIVE.lock() && let Some(a) = lock.as_mut() && !a.editing && a.next.is_none() && let Some(g) = a.epoch.upgrade() {
        a.editing = true; a.waiting = None; g.fetch_add(1, SeqCst); interrupt_typing();
    }
}
pub(crate) fn submit(text: &str) -> bool { submit_inner(text, None, None) }
pub(crate) fn voice(text: &str, origin: Origin) -> bool { submit_inner(text, Some(origin), None) }
pub(crate) fn allowed(text: &str) -> bool {
    let t = text.trim();
    !t.is_empty() && t.len() <= 2048 && !t.starts_with("::") && !t.starts_with('/') && !private_text(t) && !sensitive(t) && !t.chars().any(char::is_control)
}
fn submit_inner(text: &str, mut origin: Option<Origin>, wait: Option<(u64, Instant)>) -> bool {
    let t = text.trim();
    if !allowed(t) { return false; }
    let Ok(mut lock) = ACTIVE.lock() else { return false };
    let Some(a) = lock.as_mut() else { return false };
    let Some(g) = a.epoch.upgrade() else { return false };
    if wait.is_some() && (a.waiting != wait || !waiting(wait, g.load(SeqCst), Instant::now())) { return false; }
    if origin.as_ref().is_some_and(|o| !o.valid() || a.editing) { return false; }
    let id = g.fetch_add(1, SeqCst) + 1;
    if let Some(o) = origin.as_mut() { if wait.is_none() && !o.interrupt_for_steer() { return false; } } else { interrupt_typing(); }
    a.editing = false; a.waiting = None;
    a.next = Some((id, a.sequence.load(SeqCst), t.into(), origin));
    drop(lock);
    crate::diagnostic::accepted();
    true
}

impl Drive {
    pub(crate) fn gui_task(&mut self, cfg: &Settings, task: &str, emit: &mut impl FnMut(String)) -> Result<(), String> {
        let profile = crate::settings::digest(format!("{}\0{}\0{}\0{}", self.local_only, cfg.endpoint, cfg.model, cfg.key).as_bytes()).ok();
        if let Ok(mut facts) = FACTS.lock() && let Some((at, owner, mem)) = facts.take() && at.elapsed().as_secs() < FACT_TTL && Some(owner) == profile {
            self.session_memory = mem;
        }
        let r = self.execute_task(cfg, task, emit);
        if let Some(owner) = profile && !self.stop.load(SeqCst) && let Ok(mut facts) = FACTS.lock() {
            *facts = Some((Instant::now(), owner, std::mem::take(&mut self.session_memory)));
        }
        r
    }
    pub fn execute_task(&mut self, cfg: &Settings, task: &str, emit: &mut impl FnMut(String)) -> Result<(), String> {
        self.redirected = false;
        let weak = Arc::downgrade(&self.generation);
        let _scope = Scope(weak.clone());
        {
            let mut active = ACTIVE.lock().map_err(|_| "Нет управления")?;
            if active.is_some() { return Err("Другая задача ещё активна.".into()); }
            *active = Some(Active { epoch: weak, sequence: self.sequence.clone(), next: None, waiting: None, editing: false });
        }
        let mut text = task.to_owned();
        loop {
            self.edit_risk = None;
            let result = self.run_once(cfg, &text, emit);
            let until = Instant::now() + Duration::from_secs(60);
            let mut released = false;
            let replacement = loop {
                let mut active = ACTIVE.lock().map_err(|_| "Нет управления")?;
                let voice_wait = active.as_ref().is_some_and(|a| waiting(a.waiting, self.generation.load(SeqCst), Instant::now()));
                if (voice_wait || active.as_ref().is_some_and(|a| a.editing)) && !self.stop.load(SeqCst) && Instant::now() < until {
                    drop(active);
                    if !released { if self.release_for_lab()? != 0 { return Err("Не удалось отпустить клавиши".into()); } released = true; }
                    if voice_wait { self.check(false)?; }
                    std::thread::sleep(Duration::from_millis(30));
                    continue;
                }
                let next = active.as_mut().and_then(|x| x.next.take());
                if next.is_none() { *active = None; }
                break next;
            };
            let Some((epoch, sequence, goal, origin)) = replacement else { return result };
            if self.release_for_lab()? != 0 || self.stop.load(SeqCst) || epoch != self.generation.load(SeqCst) { return Err("Задача остановлена".into()); }
            self.epoch = epoch; self.current = sequence; self.redirected = true; self.remote = false;
            self.nav.cancel(); self.annotation = None; self.caption = None;
            crate::overlay::hide(); crate::duplex::clear_focus_cache(); crate::panorama::clear_jpeg();
            self.check(false)?;
            if let Some(o) = origin { if !o.valid() { return Err("Управление перехвачено.".into()); } self.origin = Some(o); }
            if self.origin.as_ref().is_some_and(|o| !o.input_valid()) { return Err("Управление перехвачено.".into()); }
            if self.edit_risk.take().is_some_and(|h| h == crate::scene::window()) {
                let msg = crate::i18n::bi("Input interrupted. Check text before retrying.", "Ввод прерван. Проверьте текст перед повтором.");
                crate::overlay::answer(crate::scene::window(), msg, None); emit(msg.into());
                return Err(msg.into());
            }
            emit(crate::i18n::bi("Rechecking the new goal…", "Проверяю новую цель…").into());
            text = goal;
        }
    }
}

#[test]
fn steer_corrections_never_grant_authority() {
    assert!(prefix("Поправка,") && !prefix("нет"));
    assert_eq!(explicit("Поправка. Открой Блокнот"), Some("Открой Блокнот"));
    assert!(!allowed("/cdp") && !allowed("оплатить заказ") && !submit("password: demo"));
}
