//! One in-process operator. Superseding an action invalidates
//! the same epoch used by UIA guards, keyboard dispatch and HTTP cancellation.
use super::*;
use std::sync::{Mutex, Weak};
struct Active {
    epoch: Weak<AtomicU64>,
    next: Option<(u64, String)>,
    editing: bool,
}
static PARKED: Mutex<Option<(std::time::Instant, cdp::Browser)>> = Mutex::new(None);
pub(crate) fn expire_browser(force: bool) {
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
pub(crate) fn correction(s: &str) -> Option<&str> {
    let (prefix, v) = s.trim().split_once([' ', ':', ','])?;
    if !matches!(
        prefix.to_lowercase().as_str(),
        "поправка" | "вместо" | "нет" | "передумал" | "correction" | "instead"
    ) {
        return None;
    }
    let t = v.trim_start_matches([' ', ':', ',']);
    (!t.is_empty()).then_some(t)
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
        g.fetch_add(1, SeqCst);
        interrupt_typing();
    }
}
pub(crate) fn submit(text: &str) -> bool {
    let t = text.trim();
    if t.is_empty()
        || t.len() > 2048
        || t.starts_with("::")
        || t.starts_with('/')
        || private_text(t)
        || sensitive(t)
        || t.chars().any(char::is_control)
    {
        return false;
    }
    let Ok(mut lock) = ACTIVE.lock() else { return false };
    let Some(a) = lock.as_mut() else { return false };
    let Some(g) = a.epoch.upgrade() else { return false };
    let id = g.fetch_add(1, SeqCst) + 1;
    a.editing = false;
    a.next = Some((id, t.into()));
    interrupt_typing();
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
        let r = self.execute_task(cfg, task, emit);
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
                next: None,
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
                if active.as_ref().is_some_and(|a| a.editing)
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
                    std::thread::sleep(std::time::Duration::from_millis(30));
                    continue;
                }
                let next = active.as_mut().and_then(|x| x.next.take());
                if next.is_none() {
                    *active = None;
                }
                break next;
            };
            let Some((epoch, goal)) = replacement else {
                return result;
            };
            let held = self.release_for_lab()?;
            if self.trace {
                println!(
                    "steer held={held} history={} facts={}",
                    self.session_memory.snapshot().len(),
                    self.work.fact_count() + self.browser.confirmed()
                )
            }
            if held != 0 || self.stop.load(SeqCst) || epoch != self.generation.load(SeqCst) {
                return Err("Задача остановлена".into());
            }
            crate::health(format_args!("steer_held={held}"));
            self.epoch = epoch;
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
    assert_eq!(correction("Поправка: открой сайт"), Some("открой сайт"));
    assert_eq!(correction("correction, read this"), Some("read this"));
    assert!(correction("текст в документ").is_none());
    assert!(!submit("оплатить заказ"));
    assert!(!submit("password: example"));
}
