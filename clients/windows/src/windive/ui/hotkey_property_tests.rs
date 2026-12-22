//! Deterministic model tests; no hooks, windows, input injection, or OS state.
use super::*;

const SEED: u64 = 0x5eed_c7a1_9e37_2026;
const SEQUENCES: u64 = 6_000;

struct Rng(u64);
impl Rng {
    fn next(&mut self) -> u64 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        self.0
    }
    fn pick(&mut self, n: u64) -> usize {
        (self.next() % n) as usize
    }
}

fn modifier(vk: u32) -> bool {
    matches!(vk, 162 | 163 | 91 | 92)
}
fn canonical(vk: u32) -> u32 {
    if vk == 17 { 162 } else { vk }
}

// Specification by modifier-press history, not Chord's bit/armed state.
// A session is eligible only if exactly one Ctrl and one Win were pressed,
// without another key or a lost release. Repeats do not add to the history.
struct Oracle {
    held: [bool; 256],
    presses: Vec<u32>,
    spoiled: bool,
}
impl Default for Oracle {
    fn default() -> Self {
        Self {
            held: [false; 256],
            presses: Vec::new(),
            spoiled: false,
        }
    }
}
impl Oracle {
    fn mods(&self) -> usize {
        [162, 163, 91, 92].iter().filter(|&&k| self.held[k]).count()
    }
    fn clean(&self) -> bool {
        self.presses.len() == 2
            && !self.spoiled
            && self.presses.iter().any(|&k| k == 162 || k == 163)
            && self.presses.iter().any(|&k| k == 91 || k == 92)
    }
    fn reconcile_modifiers(&mut self, physical: &[bool; 256]) {
        let mut lost = false;
        for k in [162, 163, 91, 92] {
            if self.held[k] && !physical[k] {
                self.held[k] = false;
                lost = true;
            }
        }
        if lost {
            if self.mods() == 0 {
                self.presses.clear();
                self.spoiled = false;
            } else {
                self.spoiled = true;
            }
        }
    }
    fn sample_held(&mut self, physical: &[bool; 256]) {
        for k in 0..256 {
            self.held[k] = k != 17 && !(1..=6).contains(&k) && physical[k];
        }
        if self.mods() != 0 {
            self.spoiled = true;
        }
    }
    fn event(&mut self, vk: u32, down: bool, tag: usize) -> (bool, Option<VIRTUAL_KEY>) {
        if vk >= 256 || tag == crate::platform::keys::EXTRA_INFO {
            return (false, None);
        }
        let vk = canonical(vk);
        let k = vk as usize;
        if !modifier(vk) {
            if down && self.mods() != 0 {
                self.spoiled = true;
            }
            self.held[k] = down;
            return (false, None);
        }
        if down {
            let clean_before = self.clean();
            if !self.held[k] {
                if self.mods() == 0 {
                    self.presses.clear();
                    self.spoiled = (0..256).any(|i| !modifier(i as u32) && self.held[i]);
                }
                self.held[k] = true;
                self.presses.push(vk);
            }
            let mask = (!clean_before && self.clean()).then_some(if self.held[91] { VK_LWIN } else { VK_RWIN });
            return (false, mask);
        }
        let clean = self.clean();
        self.held[k] = false;
        let fire = self.mods() == 0 && clean;
        if self.mods() == 0 {
            self.presses.clear();
            self.spoiled = false;
        }
        (fire, None)
    }
}

// A lost up updates physical state without delivering an event to the hook.
// The reference reconciliation is independent of the production input path.
fn step(
    c: &mut Chord,
    o: &mut Oracle,
    physical: &mut [bool; 256],
    vk: u32,
    down: bool,
    tag: usize,
    lost: bool,
) -> ((bool, Option<VIRTUAL_KEY>), (bool, Option<VIRTUAL_KEY>)) {
    let key = canonical(vk) as usize;
    if lost {
        if key < 256 {
            physical[key] = false;
        }
        return ((false, None), (false, None));
    }
    if vk < 256 && tag != crate::platform::keys::EXTRA_INFO {
        // Simulate a maintenance tick between deliveries, not inside input.
        c.repair(|k| physical[k as usize]);
        o.reconcile_modifiers(physical);
        if down && o.mods() == 0 && matches!(vk, 17 | 162 | 163 | 91 | 92) {
            o.sample_held(physical);
        }
    }
    let mut queries = 0;
    let actual = c.input(vk, down, tag, |k| {
        queries += 1;
        assert!(modifier(k) && queries <= 4);
        physical[k as usize]
    });
    let expected = o.event(vk, down, tag);
    if key < 256 && tag != crate::platform::keys::EXTRA_INFO {
        physical[key] = down;
    }
    (actual, expected)
}

#[test]
fn randomized_hook_sequences_against_history_oracle() {
    let keys = [162, 163, 91, 92, 17, 68, 160, 37, 0, 255, 256];
    // windows, tagged, lost held ups, repeats, fires, masks, resets, resets with keys held
    let mut coverage = [0u64; 8];
    for sequence in 0..SEQUENCES {
        let mut rng = Rng(SEED ^ (sequence + 1).wrapping_mul(0x9e37_79b9_7f4a_7c15));
        let (mut chord, mut oracle, mut physical) = (Chord::default(), Oracle::default(), [false; 256]);
        let mut window = 0;
        let mut trace = Vec::new();
        let mut pending = false;
        MODE.set(Mode::Stopping);
        DICTATING.set(true);
        begin_dictation_drain();
        for index in 0..128 {
            if rng.pick(10) == 0 {
                window = rng.pick(5);
                coverage[0] += 1;
            }
            if rng.pick(40) == 0 {
                coverage[6] += 1;
                if physical.iter().any(|&held| held) {
                    coverage[7] += 1;
                }
                chord = Chord::default();
                oracle = Oracle::default();
                for (k, &held) in physical.iter().enumerate() {
                    if held && !modifier(k as u32) {
                        chord.event(k as u32, true, 0);
                    }
                }
                trace.push((window, u32::MAX, false, 0, false)); // hook restart, physical state survives
            }
            let vk = keys[rng.pick(keys.len() as u64)];
            let down = rng.pick(2) == 0;
            let tag = if rng.pick(8) == 0 {
                crate::platform::keys::EXTRA_INFO
            } else {
                0
            };
            let lost = !down && tag == 0 && rng.pick(8) == 0;
            let key = canonical(vk) as usize;
            if tag != 0 {
                coverage[1] += 1;
            }
            if lost && key < 256 && physical[key] {
                coverage[2] += 1;
            }
            if down && tag == 0 && key < 256 && physical[key] {
                coverage[3] += 1;
            }
            trace.push((window, vk, down, tag, lost));
            let (actual, expected) = step(&mut chord, &mut oracle, &mut physical, vk, down, tag, lost);
            assert_eq!(
                actual, expected,
                "seed={SEED:#x} sequence={sequence} step={index} trace={trace:?}"
            );
            if expected.0 {
                coverage[4] += 1;
                pending = !pending;
                assert_eq!(
                    dictation_action(true),
                    Toggle::Pending(pending),
                    "sequence={sequence} step={index}"
                );
            }
            if expected.1.is_some() {
                coverage[5] += 1;
            }
        }
        assert_eq!(
            take_dictation_restart(
                Mode::Stopping,
                true,
                true,
                Some(crate::DictationCompletion::Clean),
                false,
                0
            ),
            pending
        );
        MODE.set(Mode::Idle);
        DICTATING.set(false);
    }
    assert!(
        coverage.iter().all(|&count| count > 0),
        "missing coverage: {coverage:?}"
    );
    eprintln!("{SEQUENCES} sequences x 128 steps; coverage={coverage:?}");
}

#[test]
fn held_keys_at_hook_restart_and_invalid_events_are_safe() {
    let (mut chord, mut oracle, mut physical) = (Chord::default(), Oracle::default(), [false; 256]);
    // The hook starts with D already held; no D-down event was observed.
    physical[68] = true;
    chord.event(68, true, 0); // startup snapshot before installing
    for (vk, down, want) in [
        (162, true, false),
        (91, true, false),
        (91, false, false),
        (162, false, false),
        (68, false, false),
        (162, true, false),
        (91, true, false),
        (162, false, false),
        (91, false, true),
    ] {
        let (actual, expected) = step(&mut chord, &mut oracle, &mut physical, vk, down, 0, false);
        assert_eq!(actual, expected);
        assert_eq!(actual.0, want);
    }
    // A restart while Ctrl is held must not turn its repeat into a fresh press.
    physical[162] = true;
    chord = Chord::default();
    oracle = Oracle::default();
    for (vk, down, want) in [
        (162, true, false),
        (91, true, false),
        (162, false, false),
        (91, false, false),
        (162, true, false),
        (91, true, false),
        (162, false, false),
        (91, false, true),
    ] {
        let (actual, expected) = step(&mut chord, &mut oracle, &mut physical, vk, down, 0, false);
        assert_eq!(actual, expected);
        assert_eq!(actual.0, want);
    }
    // Lost Ctrl-up followed by Win-up must not mask Win or fire later when a
    // duplicate Ctrl-up arrives. No intervening keydown is required to recover.
    for (vk, down, lost) in [
        (162, true, false),
        (91, true, false),
        (162, false, true),
        (91, false, false),
        (162, false, false),
    ] {
        let (actual, expected) = step(&mut chord, &mut oracle, &mut physical, vk, down, 0, lost);
        assert_eq!(actual, expected);
        assert_eq!(actual, (false, (vk == 91 && down).then_some(VK_LWIN)));
    }
    // Out-of-range events and our echoes must not reconcile lost state.
    chord.event(162, true, 0);
    assert_eq!(chord.input(256, true, 0, |_| false), (false, None));
    assert_eq!(
        chord.input(91, true, crate::platform::keys::EXTRA_INFO, |_| false),
        (false, None)
    );
    assert_eq!(chord.modifiers, 1);
}

#[test]
fn randomized_lost_release_foreign_and_hook_restart_recover() {
    for sequence in 0..SEQUENCES {
        let mut rng = Rng(SEED ^ (sequence + 1).wrapping_mul(0xa076_1d64_78bd_642f));
        let ctrl = [162, 163][rng.pick(2)];
        let win = [91, 92][rng.pick(2)];
        let foreign = [68, 160, 37][rng.pick(3)];
        let (lost, delivered) = if rng.pick(2) == 0 { (ctrl, win) } else { (win, ctrl) };
        let (mut chord, mut oracle, mut physical) = (Chord::default(), Oracle::default(), [false; 256]);
        let events = [
            (ctrl, true, 0, false, false),
            (win, true, 0, false, false),
            (win, false, crate::platform::keys::EXTRA_INFO, false, false),
            (lost, false, 0, true, false),
            (delivered, false, 0, false, false),
            (foreign, true, 0, false, false),
            (ctrl, true, 0, false, false),
            (win, true, 0, false, false),
            (ctrl, false, 0, false, false),
            (win, false, 0, false, false),
            (foreign, false, 0, true, false), // swallowed foreign up, too
            (win, true, 0, false, false),
            (ctrl, true, 0, false, false),
            (win, false, 0, false, false),
            (ctrl, false, 0, false, true),
            (ctrl, true, 0, false, false), // held across the hook restart below
        ];
        for (vk, down, tag, swallowed, fire) in events {
            let (actual, expected) = step(&mut chord, &mut oracle, &mut physical, vk, down, tag, swallowed);
            assert_eq!(actual, expected, "seed={SEED:#x} sequence={sequence} vk={vk}");
            assert_eq!(actual.0, fire, "seed={SEED:#x} sequence={sequence} vk={vk}");
        }
        chord = Chord::default();
        oracle = Oracle::default();
        for (vk, down, fire) in [
            (win, true, false),
            (ctrl, false, false),
            (win, false, false),
            (ctrl, true, false),
            (win, true, false),
            (win, false, false),
            (ctrl, false, true),
        ] {
            let (actual, expected) = step(&mut chord, &mut oracle, &mut physical, vk, down, 0, false);
            assert_eq!(actual, expected, "restart seed={SEED:#x} sequence={sequence} vk={vk}");
            assert_eq!(actual.0, fire, "restart seed={SEED:#x} sequence={sequence} vk={vk}");
        }
    }
}

#[test]
fn randomized_clean_chords_through_stopping_restart_cancel_restart() {
    use crate::DictationCompletion::{Clean, Incomplete};
    for sequence in 0..SEQUENCES {
        let mut rng = Rng(SEED ^ (sequence + 1).wrapping_mul(0xd134_2543_de82_ef95));
        let (mut chord, mut oracle, mut physical) = (Chord::default(), Oracle::default(), [false; 256]);
        MODE.set(Mode::Stopping);
        DICTATING.set(true);
        begin_dictation_drain();
        let mut pending = false;
        let mut fired = 0;
        for round in 0..3 {
            let ctrl = [162, 163][rng.pick(2)];
            let win = [91, 92][rng.pick(2)];
            let pair = if rng.pick(2) == 0 { [ctrl, win] } else { [win, ctrl] };
            let up = if rng.pick(2) == 0 { pair } else { [pair[1], pair[0]] };
            for (vk, down) in [
                (pair[0], true),
                (pair[1], true),
                (pair[1], true),
                (up[0], false),
                (up[1], false),
            ] {
                // The foreground window is deliberately not an input to Chord.
                let _window = rng.pick(7);
                let echo = [ctrl, win, 68][rng.pick(3)];
                let (a, e) = step(
                    &mut chord,
                    &mut oracle,
                    &mut physical,
                    echo,
                    rng.pick(2) == 0,
                    crate::platform::keys::EXTRA_INFO,
                    false,
                );
                assert_eq!(a, e, "tagged seed={SEED:#x} sequence={sequence}");
                let (a, e) = step(&mut chord, &mut oracle, &mut physical, vk, down, 0, false);
                assert_eq!(a, e, "seed={SEED:#x} sequence={sequence}");
                if e.0 {
                    fired += 1;
                    pending = !pending;
                    assert_eq!(dictation_action(true), Toggle::Pending(pending), "sequence={sequence}");
                }
            }
            assert_eq!(fired, round + 1, "seed={SEED:#x} sequence={sequence} round={round}");
            assert_eq!(pending, round % 2 == 0, "sequence={sequence} round={round}");
        }
        assert!(pending, "three chords must request restart: sequence={sequence}");
        let clean = rng.pick(2) == 0;
        let exit = rng.pick(2) == 0;
        let next = if rng.pick(2) == 0 { 0 } else { 1 };
        let ok = rng.pick(2) == 0;
        let expected = pending && clean && !exit && next == 0 && ok;
        assert_eq!(
            take_dictation_restart(
                Mode::Stopping,
                true,
                ok,
                Some(if clean { Clean } else { Incomplete }),
                exit,
                next
            ),
            expected,
            "sequence={sequence}"
        );
        assert!(!take_dictation_restart(
            Mode::Stopping,
            true,
            true,
            Some(Clean),
            false,
            0
        ));
        cancel_dictation_restart();
        MODE.set(Mode::Idle);
        DICTATING.set(false);
    }
}

#[test]
fn randomized_worker_generation_rejects_retired_messages() {
    let mut rng = Rng(SEED ^ 0x776f_726b_6572);
    let mut current = 0usize;
    let mut enabled = false;
    let mut choice = Choice::Off;
    let mut live = 0;
    for index in 0..(SEQUENCES * 10) {
        match rng.pick(4) {
            0 => {
                current += 1;
                live = current;
                enabled = true;
                choice = Choice::CtrlWin;
                ACTIVE.set(choice);
            }
            1 => {
                live = 0;
                enabled = false;
            }
            2 => {
                choice = [Choice::Off, Choice::CtrlAltD, Choice::CtrlWin][rng.pick(3)];
                ACTIVE.set(choice);
            }
            _ => {}
        }
        let token = if rng.pick(2) == 0 {
            current
        } else {
            rng.pick((current + 2) as u64)
        };
        assert_eq!(
            binding_matches(ACTIVE.get(), current, live, token),
            current != 0 && token == current && enabled && choice == Choice::CtrlWin,
            "seed={SEED:#x} step={index} token={token} current={current}"
        );
        assert_eq!(accepts_alt(), choice == Choice::CtrlAltD);
    }
    ACTIVE.set(Choice::Off);
}

#[test]
fn callback_source_contract() {
    let monitor = include_str!("../platform/win/monitor.rs");
    let hotkey = include_str!("hotkey.rs");
    let slice = |start, end| hotkey.split_once(start).unwrap().1.split_once(end).unwrap().0;
    let callbacks = monitor
        .split_once("fn clock(")
        .unwrap()
        .1
        .split_once("struct Pump")
        .unwrap()
        .0;
    for part in [
        slice("fn input(", "// Timer only"),
        slice("fn transition(", "thread_local!"),
        slice("pub(crate) fn on_key(", "fn profile("),
        callbacks,
    ] {
        for forbidden in [
            "SendInput",
            "sample_others",
            "0..256",
            "0..=255",
            "SendMessage",
            ".lock(",
            "sleep(",
            "GetKeyboardState",
            "repair(",
        ] {
            assert!(!part.contains(forbidden), "{forbidden} must stay outside callbacks");
        }
    }
    assert_eq!(monitor.matches("SetWindowsHookExW(WH_KEYBOARD_LL").count(), 1);
    assert!(!hotkey.contains("SetWindowsHookExW"));
}

#[test]
fn delayed_maintenance_is_conservative_and_plain_typing_never_polls() {
    let mut c = Chord::default();
    let mut count = 0;
    let start = std::time::Instant::now();
    for i in 0..100_000 {
        for down in [true, false] {
            let vk = 65 + i % 26;
            assert_eq!(
                c.input(vk, down, 0, |_| {
                    count += 1;
                    false
                }),
                (false, None)
            );
        }
    }
    eprintln!("200000 model edges in {:?}; polls={count}", start.elapsed());
    assert_eq!(count, 0);
    c.event(68, true, 0);
    for (vk, down) in [(162, true), (91, true), (162, false), (91, false)] {
        assert_eq!(c.transition(vk, down, 0), (false, None));
    }
    c.repair(|vk| {
        assert_eq!(vk, 68);
        false
    });
    assert_eq!(c.others, [0; 4]);
}

#[test]
fn queued_mask_never_follows_a_later_win_press() {
    let pending = AtomicUsize::new(2);
    assert!(!claim_mask(&pending, 2, |key| key == 91)); // Ctrl already up
    pending.store(4, Ordering::Release); // same Win key, new press
    assert!(!claim_mask(&pending, 2, |_| true));
    assert!(claim_mask(&pending, 4, |key| matches!(key, 17 | 91)));
    assert!(!claim_mask(&pending, 4, |_| true));
    pending.store(5, Ordering::Release);
    assert!(!claim_mask(&pending, 5, |key| {
        if key == 17 {
            pending.store(0, Ordering::Release);
        } // interrupted during query
        true
    }));
    pending.store(7, Ordering::Release);
    assert!(claim_mask(&pending, 7, |key| matches!(key, 17 | 92)));
}
