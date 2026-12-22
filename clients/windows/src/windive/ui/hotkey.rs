//! A modifier-only chord cannot be registered with RegisterHotKey. Track it
//! on a dedicated hook thread and post only on full release.
use super::*;
use crate::platform::win::monitor::KeyboardLease;
use std::sync::atomic::{AtomicIsize, AtomicUsize};
use std::{fs, io, path::PathBuf};

pub(super) const MASK: u32 = WM_APP + 98;
static DEST: AtomicIsize = AtomicIsize::new(0);
static LIVE: AtomicUsize = AtomicUsize::new(0);
// A mask is valid only for the exact press that requested it, never a later
// Win-down under the same binding. The low bit identifies the right Win key.
static PENDING_MASK: AtomicUsize = AtomicUsize::new(0);
static NEXT_MASK: AtomicUsize = AtomicUsize::new(1);

pub(super) const TOGGLE: u32 = WM_APP + 53;
pub(super) const ALT_ID: i32 = 0x5745;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
enum Choice {
    CtrlWin = 1,
    CtrlAltD = 2,
    Off = 3,
}
impl Choice {
    fn decode(value: u8) -> Self {
        match value {
            1 => Self::CtrlWin,
            2 => Self::CtrlAltD,
            _ => Self::Off,
        }
    }
    fn label(self) -> &'static str {
        match self {
            Self::CtrlWin => "Ctrl+Win",
            Self::CtrlAltD => "Ctrl+Alt+D",
            Self::Off => bi("Off", "Выкл."),
        }
    }
}

#[derive(Clone, Copy, Default)]
struct Chord {
    modifiers: u8,
    armed: bool,
    blocked: bool,
    // Only the current down/up state, never text, key order or timestamps.
    others: [u64; 4],
}
impl Chord {
    fn input(
        &mut self,
        vk: u32,
        down: bool,
        tag: usize,
        mut held: impl FnMut(u32) -> bool,
    ) -> (bool, Option<VIRTUAL_KEY>) {
        if vk >= 256 || tag == crate::platform::keys::EXTRA_INFO {
            return (false, None);
        }
        // The OS reports the state *before* this edge. Reconcile lost ups
        // and pre-held modifiers in one pass; ordinary typing costs no polls.
        if self.modifiers != 0 || down && matches!(vk, 17 | 162 | 163 | 91 | 92) {
            self.reconcile_modifiers(&mut held);
        }
        self.transition(vk, down, tag)
    }

    fn reconcile_modifiers(&mut self, mut held: impl FnMut(u32) -> bool) {
        let mut physical = 0;
        for (bit, key) in [(1, 162), (2, 163), (4, 91), (8, 92)] {
            if held(key) {
                physical |= bit;
            }
        }
        if self.modifiers != physical {
            self.modifiers = physical;
            self.armed = false;
            self.blocked = physical != 0;
        }
    }

    // Timer only, never called on the hook stack. Revisit just the observed
    // held keys. Until the next tick a swallowed up conservatively blocks.
    fn repair(&mut self, mut held: impl FnMut(u32) -> bool) {
        for (index, word) in self.others.iter_mut().enumerate() {
            let mut pending = *word;
            while pending != 0 {
                let bit = pending.trailing_zeros();
                if !held(index as u32 * 64 + bit) {
                    *word &= !(1u64 << bit);
                }
                pending &= pending - 1;
            }
        }
    }

    fn transition(&mut self, vk: u32, down: bool, tag: usize) -> (bool, Option<VIRTUAL_KEY>) {
        let armed = self.armed;
        let fire = self.event(vk, down, tag);
        // Ask the owner for a best-effort mask on the *press*. A real Win-up
        // always passes through, even on backlog, queue failure or shutdown.
        let mask =
            (!armed && self.armed && !self.blocked).then_some(if self.modifiers & 4 != 0 { VK_LWIN } else { VK_RWIN });
        (fire, mask)
    }

    fn event(&mut self, vk: u32, down: bool, tag: usize) -> bool {
        if tag == crate::platform::keys::EXTRA_INFO || vk >= 256 {
            return false;
        }
        let bit = match VIRTUAL_KEY(vk as u16) {
            VK_CONTROL | VK_LCONTROL => 1,
            VK_RCONTROL => 2,
            VK_LWIN => 4,
            VK_RWIN => 8,
            _ => {
                let word = &mut self.others[(vk / 64) as usize];
                let mask = 1_u64 << (vk % 64);
                if down {
                    *word |= mask;
                    self.blocked |= self.modifiers != 0;
                } else {
                    *word &= !mask;
                }
                return false;
            }
        };
        if down {
            if self.modifiers & bit != 0 {
                return false; // auto-repeat
            }
            self.modifiers |= bit;
            self.blocked |= self.armed || self.others != [0; 4] || matches!(self.modifiers, 3 | 12);
            self.armed = self.modifiers & 3 != 0 && self.modifiers & 12 != 0;
            return false;
        }
        self.modifiers &= !bit;
        if self.modifiers != 0 {
            return false;
        }
        let toggle = self.armed && !self.blocked;
        self.armed = false;
        self.blocked = false;
        toggle
    }
}

thread_local! {
    static ACTIVE: Cell<Choice> = const { Cell::new(Choice::Off) };
    static OWNER: Cell<HWND> = Cell::new(HWND::default());
    static LEASE: RefCell<Option<KeyboardLease>> = const { RefCell::new(None) };
    static TOKEN: Cell<usize> = const { Cell::new(0) };
    static SEEN: Cell<usize> = const { Cell::new(0) };
    static CHORD: Cell<Chord> = Cell::new(Chord::default());
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub(super) enum Toggle {
    Start,
    Finish,
    StopOther,
    Pending(bool),
    Busy,
}

fn send_mask(mut send: impl FnMut(&[INPUT]) -> u32) {
    let key = |vk, flags| INPUT {
        r#type: INPUT_KEYBOARD,
        Anonymous: INPUT_0 {
            ki: KEYBDINPUT {
                wVk: vk,
                dwFlags: flags,
                dwExtraInfo: crate::platform::keys::EXTRA_INFO,
                ..Default::default()
            },
        },
    };
    let mask = VIRTUAL_KEY(0xE8);
    let batch = [key(mask, KEYBD_EVENT_FLAGS::default()), key(mask, KEYEVENTF_KEYUP)];
    if send(&batch) == 1 {
        send(&batch[1..]);
    }
}

// UI window message handler only. Never synthesize a modifier release.
pub(super) fn mask_win(arg: isize) {
    let ticket = arg as usize;
    if claim_mask(&PENDING_MASK, ticket, |key| unsafe { GetAsyncKeyState(key) } < 0) {
        send_mask(|inputs| unsafe { SendInput(inputs, size_of::<INPUT>() as i32) });
    }
}

fn claim_mask(pending: &AtomicUsize, ticket: usize, held: impl Fn(i32) -> bool) -> bool {
    ticket != 0
        && pending.load(Ordering::Acquire) == ticket
        && held(91 + (ticket & 1) as i32)
        && held(17)
        && pending
            .compare_exchange(ticket, 0, Ordering::AcqRel, Ordering::Acquire)
            .is_ok()
}

pub(crate) fn initialize() {
    let mut chord = Chord::default();
    let mut state = [0u8; 256];
    if unsafe { GetKeyboardState(&mut state) }.is_ok() {
        for (vk, value) in state.into_iter().enumerate() {
            if value & 128 != 0 && !matches!(vk, 0..=6 | 16..=18 | 91 | 92 | 162 | 163) {
                chord.event(vk as u32, true, 0);
            }
        }
    }
    // GetKeyboardState is queue-local. Independently seed both sides of
    // Shift/Alt so holding one across a worker restart cannot arm Ctrl+Win.
    for vk in [160, 161, 164, 165] {
        chord.event(vk, unsafe { GetAsyncKeyState(vk as i32) } < 0, 0);
    }
    CHORD.set(chord);
}

pub(crate) fn repair() {
    let mut chord = CHORD.get();
    chord.repair(|vk| unsafe { GetAsyncKeyState(vk as i32) } < 0);
    CHORD.set(chord);
}

pub(crate) fn on_key(event: &KBDLLHOOKSTRUCT, down: bool) {
    let token = LIVE.load(Ordering::Acquire);
    if super::coaching() && event.flags.contains(LLKHF_INJECTED) {
        return;
    }
    // Any subsequent edge (including a third key or an early up) retires
    // a queued mask. The original physical key is always forwarded.
    PENDING_MASK.store(0, Ordering::Release);
    let mut chord = CHORD.get();
    if SEEN.replace(token) != token {
        chord = Chord {
            others: chord.others,
            ..Chord::default()
        };
    }
    if matches!(token, 0 | usize::MAX) {
        // Monitor-only: maintain foreign-key edges but never poll modifiers.
        if !matches!(event.vkCode, 17 | 162 | 163 | 91 | 92) {
            chord.event(event.vkCode, down, event.dwExtraInfo);
            CHORD.set(chord);
        }
        return;
    }
    let (fire, mask) = chord.input(
        event.vkCode,
        down,
        event.dwExtraInfo,
        |vk| unsafe { GetAsyncKeyState(vk as i32) } < 0,
    );
    CHORD.set(chord);
    if !fire && mask.is_none() {
        return;
    }
    let owner = HWND(DEST.load(Ordering::Acquire) as _);
    if LIVE.load(Ordering::Acquire) != token {
        return;
    }
    if super::coaching() {
        #[cfg(feature = "desktop-lab")]
        if fire {
            super::coach::toggle();
        }
    } else if !owner.is_invalid() {
        let (message, arg) = mask.map_or((TOGGLE, 0), |win| {
            let ticket = NEXT_MASK.fetch_add(1, Ordering::Relaxed) << 1 | usize::from(win == VK_RWIN);
            PENDING_MASK.store(ticket, Ordering::Release);
            (MASK, ticket as isize)
        });
        let _ = unsafe { PostMessageW(Some(owner), message, WPARAM(token), LPARAM(arg)) };
    }
}

fn profile() -> io::Result<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(r"WinDive\dictation-hotkey"))
        .ok_or(io::ErrorKind::NotFound.into())
}

fn load_choice() -> io::Result<Choice> {
    match fs::read(profile()?) {
        Ok(bytes) if bytes.len() == 1 => Ok(Choice::decode(bytes[0])),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok(Choice::CtrlWin),
        _ => Err(io::ErrorKind::InvalidData.into()),
    }
}

fn save_choice(choice: Choice) -> io::Result<()> {
    use io::Write;
    let path = profile()?;
    fs::create_dir_all(path.parent().unwrap())?;
    let run = crate::runtime_tmp::Run::new().map_err(io::Error::other)?;
    let tmp = run.path().join("hotkey.tmp");
    let mut file = fs::File::create_new(&tmp)?;
    let written = file.write_all(&[choice as u8]).and_then(|_| file.sync_all());
    drop(file);
    let result = written.and_then(|_| fs::rename(&tmp, path));
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

fn attach(hwnd: HWND) -> Result<(), &'static str> {
    static NEXT: AtomicUsize = AtomicUsize::new(1);
    let error = bi(
        "Cannot enable Ctrl+Win. Try Ctrl+Alt+D.",
        "Не удалось включить Ctrl+Win. Выберите Ctrl+Alt+D.",
    );
    let lease = KeyboardLease::acquire().map_err(|_| error)?;
    let token = NEXT.fetch_add(1, Ordering::Relaxed);
    // Reserve before publishing the destination. Only the owning UI can retire it.
    LIVE.compare_exchange(0, usize::MAX, Ordering::AcqRel, Ordering::Acquire)
        .map_err(|_| error)?;
    DEST.store(hwnd.0 as isize, Ordering::Release);
    TOKEN.set(token);
    LEASE.replace(Some(lease));
    LIVE.store(token, Ordering::Release);
    Ok(())
}

fn detach(hwnd: HWND, choice: Choice) {
    unsafe {
        match choice {
            Choice::CtrlWin => {
                PENDING_MASK.store(0, Ordering::Release);
                let token = TOKEN.replace(0);
                let _ = LIVE.compare_exchange(token, 0, Ordering::AcqRel, Ordering::Acquire);
                LEASE.take();
            }
            Choice::CtrlAltD => {
                let _ = UnregisterHotKey(Some(hwnd), ALT_ID);
            }
            Choice::Off => {}
        }
    }
    CHORD.set(Chord::default());
}

fn apply(hwnd: HWND, next: Choice, persist: bool) -> Result<(), &'static str> {
    let old = ACTIVE.get();
    if next == old {
        return if persist {
            save_choice(next).map_err(|_| save_error())
        } else {
            Ok(())
        };
    }
    // Keep the old binding if the other application already owns Ctrl+Alt+D
    // or the selected preference cannot be committed.
    unsafe {
        match next {
            Choice::CtrlWin => attach(hwnd)?,
            Choice::CtrlAltD => {
                RegisterHotKey(Some(hwnd), ALT_ID, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, VK_D.0.into()).map_err(
                    |_| {
                        bi(
                            "Ctrl+Alt+D is unavailable. Try Ctrl+Win.",
                            "Ctrl+Alt+D недоступно. Выберите Ctrl+Win.",
                        )
                    },
                )?;
            }
            Choice::Off => {}
        }
    }
    if persist && save_choice(next).is_err() {
        detach(hwnd, next);
        return Err(save_error());
    }
    detach(hwnd, old);
    ACTIVE.set(next);
    crate::platform::win::monitor::dictation_alt_shortcut(next == Choice::CtrlAltD);
    Ok(())
}

fn save_error() -> &'static str {
    bi("Cannot save the shortcut.", "Не удалось сохранить сочетание клавиш.")
}

pub(super) fn accepts_alt() -> bool {
    ACTIVE.get() == Choice::CtrlAltD
}

pub(super) fn accepts(token: usize) -> bool {
    binding_matches(ACTIVE.get(), TOKEN.get(), LIVE.load(Ordering::Acquire), token)
}

fn binding_matches(choice: Choice, current: usize, live: usize, token: usize) -> bool {
    choice == Choice::CtrlWin && token != 0 && token == current && token == live
}

pub(super) fn shortcut() -> Option<&'static str> {
    match ACTIVE.get() {
        Choice::Off => None,
        key => Some(key.label()),
    }
}

pub(super) fn hint() -> String {
    match ACTIVE.get() {
        Choice::Off => bi(
            "Dictate now. Say «Стоп диктовка» or click the square to finish.",
            "Говорите. Для завершения скажите «Стоп диктовка» или нажмите квадрат.",
        )
        .into(),
        key => format!(
            "{}  ·  {}",
            key.label(),
            bi(
                "Press again or say «Стоп диктовка» to finish.",
                "Для завершения нажмите ещё раз или скажите «Стоп диктовка»."
            )
        ),
    }
}

pub(super) fn caption() -> String {
    bi("Sound & keys ▾", "Звук и клавиши ▾").to_owned()
}

#[cfg(feature = "desktop-lab")]
pub(super) fn coach_hook() -> Result<(), &'static str> {
    apply(HWND::default(), Choice::CtrlWin, false)
}

pub(super) fn install(hwnd: HWND) {
    if !OWNER.get().is_invalid() {
        return;
    }
    OWNER.set(hwnd);
    let result = load_choice()
        .map_err(|_| {
            bi(
                "Cannot read the dictation shortcut.",
                "Не удалось прочитать сочетание клавиш диктовки.",
            )
        })
        .and_then(|choice| apply(hwnd, choice, false));
    set(child(hwnd, PREF_MODE), &caption());
    if let Err(error) = result {
        status(hwnd, error, true);
    }
}

pub(super) fn remove(hwnd: HWND) {
    if OWNER.get() == hwnd {
        detach(hwnd, ACTIVE.replace(Choice::Off));
        crate::platform::win::monitor::dictation_alt_shortcut(false);
        OWNER.set(HWND::default());
    }
}

pub(super) fn choose(hwnd: HWND) {
    let pref = crate::settings::audio();
    let mics = crate::voice::microphones();
    let Some(result) = popup(hwnd, PREF_MODE, |menu| unsafe {
        let item = |id, checked, title: &str| {
            let flags = if checked { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, flags, id, PCWSTR(wide(title).as_ptr()));
        };
        let divider = || {
            let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null());
        };
        item(10, pref.spoken, bi("Spoken replies", "Голосовые ответы"));
        divider();
        item(
            11,
            pref.mic.is_empty(),
            bi("Microphone · system default", "Микрофон · как в Windows"),
        );
        for (i, (id, label)) in mics.iter().enumerate() {
            item(100 + i, id == &pref.mic, &label.replace('&', "&&"));
        }
        item(12, false, bi("Microphone privacy…", "Доступ к микрофону…"));
        divider();
        let _ = AppendMenuW(
            menu,
            MF_STRING | MF_DISABLED,
            0,
            PCWSTR(wide(bi("Dictation shortcut", "Клавиши диктовки")).as_ptr()),
        );
        for item in [Choice::CtrlWin, Choice::CtrlAltD, Choice::Off] {
            let flags = if item == ACTIVE.get() {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            };
            let _ = AppendMenuW(menu, flags, item as usize, PCWSTR(wide(item.label()).as_ptr()));
        }
    }) else {
        return status(
            hwnd,
            bi("Cannot show the shortcuts.", "Не удалось открыть список сочетаний."),
            true,
        );
    };
    if result == 0 {
        return;
    }
    if result == 12 {
        return setup::privacy(hwnd);
    }
    if result >= 10 {
        let action = match result {
            10 => Setting::Spoken(!pref.spoken),
            11 => Setting::MicrophoneDevice(String::new()),
            id if id >= 100 => {
                let Some((device, _)) = mics.get((id - 100) as usize) else {
                    return;
                };
                Setting::MicrophoneDevice(device.clone())
            }
            _ => return,
        };
        return apply_ui_setting(hwnd, action);
    }
    show_setting_result(hwnd, save_setting(hwnd, Choice::decode(result as u8)));
}

pub(super) fn select_setting(hwnd: HWND, shortcut: crate::settings_cmd::Shortcut) -> Result<String, String> {
    use crate::settings_cmd::Shortcut::{CtrlAltD, CtrlWin, Off};
    let choice = match shortcut {
        CtrlWin => Choice::CtrlWin,
        CtrlAltD => Choice::CtrlAltD,
        Off => Choice::Off,
    };
    save_setting(hwnd, choice)
}

fn save_setting(hwnd: HWND, choice: Choice) -> Result<String, String> {
    apply(hwnd, choice, true)?;
    set(child(hwnd, PREF_MODE), &caption());
    let message = if choice == Choice::Off {
        bi("Dictation shortcut off.", "Горячая клавиша диктовки выключена.")
    } else {
        bi(
            "Press once to start dictating, again to stop.",
            "Нажмите один раз для диктовки, ещё раз для остановки.",
        )
    };
    crate::settings_cmd::confirm(message, crate::settings::audio().spoken)
}

#[cfg(test)]
#[path = "hotkey_property_tests.rs"]
mod property_tests;

#[cfg(test)]
mod tests {
    use super::*;

    fn assert_quiet(c: &mut Chord, keys: &[VIRTUAL_KEY], down: bool) {
        for key in keys {
            assert!(!c.event(key.0.into(), down, 0));
        }
    }

    #[test]
    fn only_the_first_clean_arm_requests_a_mask_in_every_order() {
        for win in [VK_LWIN, VK_RWIN] {
            for ctrl in [VK_CONTROL, VK_LCONTROL, VK_RCONTROL] {
                let mut c = Chord::default();
                for [a, b] in [[ctrl, win], [win, ctrl]] {
                    for [first, last] in [[ctrl, win], [win, ctrl]] {
                        for (key, mask) in [(a, None), (b, Some(win)), (b, None)] {
                            assert_eq!(c.transition(key.0.into(), true, 0), (false, mask));
                        }
                        let tag = crate::platform::keys::EXTRA_INFO;
                        assert_eq!(c.transition(win.0.into(), false, tag), (false, None));
                        for (key, fire) in [(first, false), (last, true)] {
                            let mask = None;
                            assert_eq!(c.transition(key.0.into(), false, 0), (fire, mask));
                            assert_eq!(c.transition(key.0.into(), false, 0), (false, None));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn repeated_sessions_ignore_our_live_insertion_in_every_release_order() {
        for win in [VK_LWIN, VK_RWIN] {
            for ctrl in [VK_LCONTROL, VK_RCONTROL] {
                for reverse in [false, true] {
                    let mut chord = Chord::default();
                    cancel_dictation_restart();
                    MODE.set(Mode::Idle);
                    DICTATING.set(false);
                    for action in [Toggle::Start, Toggle::Finish, Toggle::Start, Toggle::Finish] {
                        for key in [ctrl, win] {
                            assert_eq!(
                                chord.transition(key.0.into(), true, 0),
                                (false, (key == win).then_some(win))
                            );
                        }
                        // Unicode insertion and the Win-up mask are tagged and cannot arm or poison the chord.
                        for key in [VIRTUAL_KEY(0xE7), VIRTUAL_KEY(0xE8), win] {
                            for down in [true, false] {
                                assert_eq!(
                                    chord.transition(key.0.into(), down, crate::platform::keys::EXTRA_INFO),
                                    (false, None)
                                );
                            }
                        }
                        let releases = if reverse { [win, ctrl] } else { [ctrl, win] };
                        assert!(!chord.transition(releases[0].0.into(), false, 0).0);
                        assert!(chord.transition(releases[1].0.into(), false, 0).0);
                        assert_eq!(dictation_action(true), action);
                        DICTATING.set(action == Toggle::Start);
                        MODE.set(if action == Toggle::Start {
                            Mode::Live
                        } else {
                            Mode::Idle
                        });
                    }
                    assert_eq!(chord.modifiers, 0);
                    assert!(!chord.armed && !chord.blocked && DICTATION_DRAINING.get().is_none());
                }
            }
        }
    }

    #[test]
    fn fast_chords_during_drain_are_not_lost_or_started_early() {
        use crate::DictationCompletion::Clean;
        MODE.set(Mode::Stopping);
        DICTATING.set(true);
        begin_dictation_drain();
        let mut chord = Chord::default();
        for want in [true, false, true] {
            assert_quiet(&mut chord, &[VK_LWIN, VK_LCONTROL], true);
            assert!(!chord.event(VK_LWIN.0.into(), false, 0));
            assert!(chord.event(VK_LCONTROL.0.into(), false, 0));
            assert_eq!(dictation_action(true), Toggle::Pending(want));
        }
        assert!(take_dictation_restart(
            Mode::Stopping,
            true,
            true,
            Some(Clean),
            false,
            0
        ));
        MODE.set(Mode::Idle);
        DICTATING.set(false);
        assert_eq!(dictation_action(true), Toggle::Start);
        MODE.set(Mode::Live);
        DICTATING.set(true);
        assert_eq!(dictation_action(true), Toggle::Finish);
        assert!(!take_dictation_restart(
            Mode::Stopping,
            true,
            true,
            Some(Clean),
            false,
            0
        ));
        DICTATING.set(false);
        MODE.set(Mode::Idle);
    }

    #[test]
    fn foreign_keys_block_only_the_current_chord_and_reset_clears_lost_ups() {
        let mut c = Chord::default();
        assert_quiet(&mut c, &[VK_D, VK_LCONTROL, VK_LWIN], true);
        assert_quiet(&mut c, &[VK_LWIN, VK_LCONTROL], false);
        // A genuinely held foreign key still blocks the next chord.
        c.repair(|vk| vk == u32::from(VK_D.0));
        assert_quiet(&mut c, &[VK_LCONTROL, VK_LWIN], true);
        assert_quiet(&mut c, &[VK_LCONTROL, VK_LWIN], false);
        // Its key-up may have been consumed by another hook.
        c.repair(|_| false);
        assert_quiet(&mut c, &[VK_LCONTROL, VK_LWIN], true);
        assert!(!c.event(VK_LWIN.0.into(), false, 0));
        assert!(c.event(VK_LCONTROL.0.into(), false, 0));
        CHORD.set(c);
        CHORD.set({
            let mut dirty = c;
            dirty.event(VK_D.0.into(), true, 0);
            dirty
        });
        detach(HWND::default(), Choice::Off);
        let reset = CHORD.get();
        assert_eq!(reset.others, [0; 4]);
        assert_eq!(reset.modifiers, 0);
        assert!(!reset.armed && !reset.blocked);
    }

    #[test]
    fn missing_modifier_ups_cannot_poison_or_fire_a_later_chord() {
        let mut c = Chord::default();
        c.event(VK_LCONTROL.0.into(), true, 0);
        c.event(VK_LWIN.0.into(), true, 0);
        // Ctrl-up was swallowed; Win remains physically held.
        c.reconcile_modifiers(|vk| vk == 91);
        assert!(!c.event(VK_LCONTROL.0.into(), true, 0));
        assert!(!c.event(VK_LCONTROL.0.into(), false, 0));
        assert!(!c.event(VK_LWIN.0.into(), false, 0));
        c.event(VK_LCONTROL.0.into(), true, 0);
        c.event(VK_LWIN.0.into(), true, 0);
        // Both ups were swallowed: the next complete chord works normally.
        c.reconcile_modifiers(|_| false);
        assert!(!c.event(VK_LCONTROL.0.into(), true, 0));
        assert!(!c.event(VK_LWIN.0.into(), true, 0));
        assert!(!c.event(VK_LCONTROL.0.into(), false, 0));
        assert!(c.event(VK_LWIN.0.into(), false, 0));
    }

    #[test]
    fn retired_worker_messages_are_not_accepted() {
        assert!(binding_matches(Choice::CtrlWin, 42, 42, 42));
        assert!(!binding_matches(Choice::CtrlWin, 42, 42, 41));
        assert!(!binding_matches(Choice::CtrlWin, 42, 0, 42));
        assert!(!binding_matches(Choice::Off, 42, 42, 42));
    }

    #[test]
    fn mask_never_synthesizes_a_win_release_and_balances_partial_writes() {
        for accepted in 0..=2 {
            let mut calls = 0;
            send_mask(|inputs| {
                calls += 1;
                // SAFETY: send_mask initializes only the keyboard union arm.
                let keys: Vec<_> = inputs
                    .iter()
                    .map(|input| {
                        assert_eq!(input.r#type, INPUT_KEYBOARD);
                        let k = unsafe { input.Anonymous.ki };
                        assert_eq!(k.dwExtraInfo, crate::platform::keys::EXTRA_INFO);
                        (k.wVk, k.dwFlags)
                    })
                    .collect();
                let mask = VIRTUAL_KEY(0xE8);
                if calls == 1 {
                    assert_eq!(keys, [(mask, KEYBD_EVENT_FLAGS::default()), (mask, KEYEVENTF_KEYUP),]);
                } else {
                    assert_eq!(keys, [(mask, KEYEVENTF_KEYUP)]);
                }
                accepted
            });
            assert_eq!(calls, if accepted == 1 { 2 } else { 1 });
        }
    }

    #[test]
    fn one_toggle_after_both_modifiers_are_released() {
        for (a, b) in [(VK_LCONTROL, VK_RWIN), (VK_LWIN, VK_RCONTROL), (VK_CONTROL, VK_LWIN)] {
            let mut c = Chord::default();
            for _ in 0..2 {
                for key in [a, b, b] {
                    assert!(!c.event(key.0.into(), true, 0));
                }
                assert!(!c.event(a.0.into(), false, 0));
                assert!(c.event(b.0.into(), false, 0));
                assert!(!c.event(b.0.into(), false, 0));
            }
        }
    }

    #[test]
    fn other_shortcuts_and_own_input_do_not_toggle() {
        for keys in [
            &[VK_LWIN][..],
            &[VK_RWIN, VK_D],
            &[VK_LCONTROL, VK_LWIN, VK_D],
            &[VK_LSHIFT, VK_LCONTROL, VK_LWIN],
            &[VK_RCONTROL, VK_LEFT, VK_LWIN],
            &[VK_LWIN, VK_RWIN, VK_CONTROL],
        ] {
            let mut c = Chord::default();
            for key in keys {
                assert!(!c.transition(key.0.into(), true, 0).0);
            }
            for key in keys.iter().rev() {
                assert_eq!(c.transition(key.0.into(), false, 0), (false, None));
            }
        }
        let mut c = Chord::default();
        for pressed in [true, false] {
            for key in [VK_CONTROL, VK_LWIN] {
                assert!(!c.event(key.0.into(), pressed, crate::platform::keys::EXTRA_INFO));
            }
        }
    }

    #[test]
    fn shortcut_reports_only_the_active_binding() {
        let saved = ACTIVE.get();
        for (choice, expected) in [
            (Choice::Off, None),
            (Choice::CtrlWin, Some("Ctrl+Win")),
            (Choice::CtrlAltD, Some("Ctrl+Alt+D")),
        ] {
            ACTIVE.set(choice);
            assert_eq!(shortcut(), expected);
        }
        ACTIVE.set(saved);
    }

    #[test]
    fn settings_round_trip_and_unknown_preferences_stay_off() {
        for choice in [Choice::CtrlWin, Choice::CtrlAltD, Choice::Off] {
            assert_eq!(Choice::decode(choice as u8), choice);
        }
        assert_eq!(Choice::decode(255), Choice::Off);
    }
}
