use super::*;
use crate::drive::agent::browsing::{SwitchCycle, relative_tab_key, switch_tab_once};

struct Slot {
    target: String,
    session: String,
}

struct Tabs<'a> {
    tab: &'a mut Tab,
    slots: Vec<Slot>,
    dispatches: usize,
}

impl<'a> Tabs<'a> {
    fn new(tab: &'a mut Tab, count: usize) -> Self {
        let mut slots = Vec::new();
        let mut window = None;
        for i in 0..count {
            if i != 0 {
                tab.add(&mut ok).unwrap();
            }
            fixture(tab, &format!("<title>Same title</title><p>Tab {i} 😀</p>"));
            let info = page(tab, "Target.getTargetInfo", json!({}))["targetInfo"].take();
            assert_eq!(info["type"], "page");
            assert_eq!(info["browserContextId"].as_str(), tab.context.as_deref());
            let target = info["targetId"].as_str().unwrap().to_owned();
            let current = browser(tab, "Browser.getWindowForTarget", json!({"targetId":target}))["windowId"]
                .as_i64()
                .unwrap();
            assert_eq!(*window.get_or_insert(current), current, "tabs split across windows");
            slots.push(Slot {
                target,
                session: tab.session.clone().unwrap(),
            });
        }
        let mut tabs = Self { tab, slots, dispatches: 0 };
        tabs.verify_documents();
        tabs
    }

    fn verify_documents(&mut self) {
        let targets = browser(self.tab, "Target.getTargets", json!({}));
        let context_pages: Vec<_> = targets["targetInfos"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["type"] == "page" && t["browserContextId"].as_str() == self.tab.context.as_deref())
            .collect();
        assert_eq!(context_pages.len(), self.slots.len());
        for (i, slot) in self.slots.iter().enumerate() {
            assert!(context_pages.iter().any(|t| t["targetId"] == slot.target));
            self.tab.session = Some(slot.session.clone());
            assert_eq!(js(self.tab, READ)["body"], format!("Tab {i} 😀"));
            assert_eq!(js(self.tab, "document.title"), "Same title");
        }
    }

    fn focused(&mut self) -> Vec<usize> {
        self.slots
            .iter()
            .enumerate()
            .filter_map(|(i, slot)| {
                self.tab.session = Some(slot.session.clone());
                (js(self.tab, "document.hasFocus()") == true).then_some(i)
            })
            .collect()
    }

    fn watch_focus(&mut self) {
        for slot in &self.slots {
            self.tab.session = Some(slot.session.clone());
            js(
                self.tab,
                "window.labFocus = 0; addEventListener('focus', () => ++window.labFocus); true",
            );
        }
    }

    fn focus_counts(&mut self) -> Vec<u64> {
        self.slots
            .iter()
            .map(|slot| {
                self.tab.session = Some(slot.session.clone());
                js(self.tab, "window.labFocus").as_u64().unwrap()
            })
            .collect()
    }

    fn dispatch_activation(&mut self, target: usize) {
        self.dispatches += 1;
        browser(
            self.tab,
            "Target.activateTarget",
            json!({"targetId":self.slots[target].target}),
        );
    }

    fn relative_once(&mut self, key: &str, before: usize, reselect: bool) -> Result<()> {
        switch_tab_once(
            self,
            key,
            self.slots.len(),
            |tabs, step| {
                // Headless Chrome has no native tab strip. Translate the
                // production shortcut into a single browser-level CDP call.
                assert_eq!(*step, json!({"action":"press","value":"ctrl+tab"}));
                let target = if reselect { before } else { (before + 1) % tabs.slots.len() };
                tabs.dispatch_activation(target);
                Ok(())
            },
            |tabs, &()| Ok(matches!(tabs.focused().as_slice(), [active] if *active != before)),
        )
    }

    fn activate(&mut self, target: usize) -> usize {
        self.dispatch_activation(target);
        let until = Instant::now() + Duration::from_secs(1);
        loop {
            let focused = self.focused();
            if focused == [target] {
                return focused[0];
            }
            assert!(
                Instant::now() < until,
                "tab {target} activation unconfirmed: {focused:?}"
            );
            sleep(Duration::from_millis(10));
        }
    }
}

pub(super) fn run(t: &mut Tab, variant: usize) -> Value {
    let count = [2, 3, 5][variant];
    let key = relative_tab_key("Перейти").expect("production relative-tab command");
    let one_tab_dispatches = {
        let mut single = Tabs::new(t, 1);
        let before = single.activate(0);
        let baseline = single.dispatches;
        assert_eq!(single.relative_once(key, before, false).unwrap_err(), crate::i18n::bi(
            "Two browser tabs could not be confirmed.", "Не удалось подтвердить две вкладки браузера."
        ));
        let sent = single.dispatches - baseline;
        assert_eq!(sent, 0, "one-tab guard reached the CDP dispatcher");
        assert_eq!(single.focused(), [before]);
        sent
    };

    let mut tabs = Tabs::new(t, count);
    let before = tabs.activate(0);
    assert_eq!(before, 0);
    tabs.watch_focus();
    let baseline = tabs.dispatches;
    let started = Instant::now();
    tabs.relative_once(key, before, false).unwrap();
    let switch_ms = ms(started.elapsed());
    let one_shot_dispatches = tabs.dispatches - baseline;
    assert_eq!(one_shot_dispatches, 1);
    tabs.verify_documents();
    let focused = tabs.focused();
    assert_eq!(focused, [1]);
    let focus_counts = tabs.focus_counts();
    let mut expected = vec![0; count];
    expected[1] = 1;
    assert_eq!(focus_counts, expected, "unexpected tab focus transition");

    // Each slot is bound to a verified CDP target, not a (shared) page title.
    // As in the agent loop, the guard evaluates the observation after a dispatch.
    let mut cycle = SwitchCycle::new();
    let mut trace = vec![before, focused[0]];
    cycle.dispatched(trace[0]);
    assert!(!cycle.observed(|| trace[1]));
    let baseline = tabs.dispatches;
    let mut cycle_switch_ms = Vec::new();
    // Queue a further move after the wrap so stopping the cycle is observable.
    for target in (2..count).chain([0, 1]) {
        let before = *trace.last().unwrap();
        let started = Instant::now();
        let after = tabs.activate(target);
        cycle_switch_ms.push(ms(started.elapsed()));
        trace.push(after);
        cycle.dispatched(before);
        if cycle.observed(|| after) {
            break;
        }
    }
    let cycle_dispatches = tabs.dispatches - baseline;
    assert_eq!(cycle_dispatches, count - 1, "guard must stop before the queued move");
    assert_eq!(trace, (0..count).chain([0]).collect::<Vec<_>>());
    assert_eq!(tabs.focused(), [0]);
    assert_eq!(tabs.focus_counts(), vec![1; count]);

    // Even with enough tabs, an acknowledged re-selection is not confirmation.
    let baseline = tabs.dispatches;
    let started = Instant::now();
    assert_eq!(tabs.relative_once(key, 0, true).unwrap_err(), crate::i18n::bi(
        "Tab change could not be confirmed.", "Смена вкладки не подтверждена."
    ));
    let unconfirmed_ms = ms(started.elapsed());
    let unconfirmed_dispatches = tabs.dispatches - baseline;
    assert_eq!(unconfirmed_dispatches, 1, "unconfirmed action was retried");
    assert_eq!(tabs.focused(), [0]);
    assert_eq!(tabs.focus_counts(), vec![1; count]);
    tabs.verify_documents();

    json!({
        "tabs":count,"focus_trace":trace[..2],"focus_events":focus_counts,"switch_ms":switch_ms,
        "one_shot_dispatches":one_shot_dispatches,"one_tab_guard_dispatches":one_tab_dispatches,
        "cycle_trace":trace,"cycle_dispatches":cycle_dispatches,"cycle_switch_ms":cycle_switch_ms,
        "unconfirmed_dispatches":unconfirmed_dispatches,"unconfirmed_ms":unconfirmed_ms
    })
}
