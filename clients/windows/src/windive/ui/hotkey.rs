//! A modifier-only chord cannot be registered with RegisterHotKey. Track it
//! on the window thread and post only on full release.
use super::*;
use std::{
    fs, io,
    path::PathBuf,
    sync::{
        atomic::{AtomicBool, AtomicIsize, Ordering},
        mpsc,
    },
    thread,
    time::Duration,
};
use windows::Win32::{
    Foundation::HINSTANCE,
    System::Threading::{GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL},
};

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
    fn transition(&mut self, vk: u32, down: bool, tag: usize) -> (bool, Option<VIRTUAL_KEY>) {
        let clean = self.armed && !self.blocked;
        let held = self.modifiers;
        let fire = self.event(vk, down, tag);
        // Match only the real held -> released edge, in either release order.
        // Tagged echoes and duplicate ups leave the bits unchanged.
        let mask = match held & !self.modifiers & 12 {
            4 if clean => Some(VK_LWIN),
            8 if clean => Some(VK_RWIN),
            _ => None,
        };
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

struct HookThread {
    id: u32,
    worker: Option<thread::JoinHandle<()>>,
}
impl Drop for HookThread {
    fn drop(&mut self) {
        if unsafe { PostThreadMessageW(self.id, WM_QUIT, WPARAM(0), LPARAM(0)) }.is_ok()
            && let Some(worker) = self.worker.take()
        {
            let _ = worker.join();
        }
    }
}

static HOOK_ACTIVE: AtomicBool = AtomicBool::new(false);
static HOOK_OWNER: AtomicIsize = AtomicIsize::new(0);

thread_local! {
    static ACTIVE: Cell<Choice> = const { Cell::new(Choice::Off) };
    static OWNER: Cell<HWND> = Cell::new(HWND::default());
    static HOOK: RefCell<Option<HookThread>> = const { RefCell::new(None) };
    static CHORD: Cell<Chord> = Cell::new(Chord::default());
}

fn replace_win_up(win: VIRTUAL_KEY, mut send: impl FnMut(&[INPUT]) -> u32) -> bool {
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
    // Queue the unassigned key and matching Win-up together so a fast
    // release (including buffered RDP input) cannot overtake the mask.
    let mask = VIRTUAL_KEY(0xE8);
    let batch = [
        key(mask, KEYBD_EVENT_FLAGS::default()),
        key(mask, KEYEVENTF_KEYUP),
        key(win, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
    ];
    let sent = send(&batch);
    if sent == 1 {
        send(&batch[1..2]); // best effort to balance the mask on a partial write
    }
    sent == batch.len() as u32
}

unsafe extern "system" fn keyboard(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && HOOK_ACTIVE.load(Ordering::Acquire) {
        // SAFETY: HC_ACTION for WH_KEYBOARD_LL supplies a KBDLLHOOKSTRUCT.
        let event = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        let mut chord = CHORD.get();
        let down = matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        if super::coaching() && event.flags.contains(LLKHF_INJECTED) {
            return unsafe { CallNextHookEx(None, code, wp, lp) };
        }
        let (fire, mask) = chord.transition(event.vkCode, down, event.dwExtraInfo);
        CHORD.set(chord);
        // Publish state before SendInput can re-enter this hook. On failure
        // (e.g. UIPI) always forward the original Win-up to avoid a stuck key.
        let replaced = mask.is_some_and(|win| {
            replace_win_up(win, |inputs| unsafe { SendInput(inputs, size_of::<INPUT>() as i32) })
        });
        if fire && super::coaching() {
            #[cfg(feature="desktop-lab")]
            super::coach::toggle();
        } else if fire {
            let owner = HOOK_OWNER.load(Ordering::Acquire);
            if owner != 0 {
                let _ = unsafe { PostMessageW(Some(HWND(owner as *mut _)), TOGGLE, WPARAM(0), LPARAM(0)) };
            }
        }
        if replaced {
            return LRESULT(1);
        }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

fn profile() -> io::Result<PathBuf> {
    std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .filter(|p| p.is_absolute())
        .map(|p| p.join(r"WinDive\dictation-hotkey"))
        .ok_or(io::ErrorKind::NotFound.into())
}

fn decode_choice(bytes: &[u8]) -> io::Result<(Choice, bool)> {
    if let [code @ 1..=3] = bytes { return Ok((Choice::decode(*code), false)); }
    let label = std::str::from_utf8(bytes).unwrap_or_default().trim_start_matches('\u{feff}').trim();
    let choice = [Choice::CtrlWin, Choice::CtrlAltD, Choice::Off].into_iter()
        .find(|key| key.label().eq_ignore_ascii_case(label))
        .or_else(|| matches!(label, "Off" | "Выкл.").then_some(Choice::Off))
        .ok_or(io::ErrorKind::InvalidData)?;
    Ok((choice, true))
}

fn load_choice() -> io::Result<(Choice, bool)> {
    match fs::read(profile()?) {
        Ok(bytes) => decode_choice(&bytes),
        Err(e) if e.kind() == io::ErrorKind::NotFound => Ok((Choice::CtrlWin, false)),
        Err(e) => Err(e),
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

fn start_hook_thread() -> Result<HookThread, &'static str> {
    let err = bi(
        "Cannot enable Ctrl+Win. Try Ctrl+Alt+D.",
        "Не удалось включить Ctrl+Win. Выберите Ctrl+Alt+D.",
    );
    let (tx, rx) = mpsc::sync_channel(0);
    let worker = thread::Builder::new()
        .name("WinDive-Hotkey".into())
        .spawn(move || unsafe {
            let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
            let module = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
            let Ok(hook) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0) else {
                return;
            };
            struct HookGuard(HHOOK);
            impl Drop for HookGuard {
                fn drop(&mut self) {
                    unsafe { let _ = UnhookWindowsHookEx(self.0); }
                }
            }
            let _guard = HookGuard(hook);
            let mut m = MSG::default();
            let _ = PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE);
            if tx.send(GetCurrentThreadId()).is_err() {
                return;
            }
            while GetMessageW(&mut m, None, 0, 0).0 > 0 {
                let _ = TranslateMessage(&m);
                DispatchMessageW(&m);
            }
        })
        .map_err(|_| err)?;
    let id = rx.recv_timeout(Duration::from_secs(2)).map_err(|_| err)?;
    Ok(HookThread { id, worker: Some(worker) })
}

fn detach(hwnd: HWND, choice: Choice) {
    unsafe {
        match choice {
            Choice::CtrlWin => {
                HOOK_ACTIVE.store(false, Ordering::Release);
                HOOK.with_borrow_mut(|slot| { slot.take(); });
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
    if next == old && persist {
        return save_choice(next).map_err(|_| save_error());
    }
    HOOK_OWNER.store(hwnd.0 as isize, Ordering::Release);
    // Keep the old binding if the other application already owns Ctrl+Alt+D
    // or the selected preference cannot be committed.
    unsafe {
        match next {
            Choice::CtrlWin => {
                HOOK_ACTIVE.store(true, Ordering::Release);
                let ht = match start_hook_thread() {
                    Ok(ht) => ht,
                    Err(e) => {
                        HOOK_ACTIVE.store(old == Choice::CtrlWin, Ordering::Release);
                        return Err(e);
                    }
                };
                HOOK.with_borrow_mut(|slot| { *slot = Some(ht); });
            }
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
    if old != next {
        detach(hwnd, old);
    }
    ACTIVE.set(next);
    HOOK_ACTIVE.store(next == Choice::CtrlWin, Ordering::Release);
    crate::platform::win::monitor::dictation_alt_shortcut(next == Choice::CtrlAltD);
    Ok(())
}

fn save_error() -> &'static str {
    bi("Cannot save the shortcut.", "Не удалось сохранить сочетание клавиш.")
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
    bi("Sound and shortcuts ▾", "Звук и клавиши ▾").to_owned()
}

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
        .and_then(|(choice, legacy)| {
            apply(hwnd, choice, false)?;
            if legacy { save_choice(choice).map_err(|_| save_error())?; }
            Ok(())
        });
    set(child(hwnd, PREF_MODE), &caption());
    if let Err(error) = result {
        status(hwnd, error, true);
    }
}

pub(super) fn remove(hwnd: HWND) {
    if OWNER.get() == hwnd {
        detach(hwnd, ACTIVE.replace(Choice::Off));
        OWNER.set(HWND::default());
        HOOK_OWNER.store(0, Ordering::Release);
    }
}

pub(super) fn choose(hwnd: HWND) {
    let choice = unsafe {
        let Ok(menu) = CreatePopupMenu() else {
            return status(
                hwnd,
                bi("Cannot show the shortcuts.", "Не удалось открыть список сочетаний."),
                true,
            );
        };
        let pref = crate::settings::audio();
        let mics = crate::voice::microphones();
        let item = |id, checked, title: &str| {
            let flags = if checked { MF_STRING | MF_CHECKED } else { MF_STRING };
            let _ = AppendMenuW(menu, flags, id, PCWSTR(wide(title).as_ptr()));
        };
        let divider = || { let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()); };
        item(10, pref.spoken, bi("Spoken replies", "Голосовые ответы"));
        divider();
        item(11, pref.mic.is_empty(), bi("Microphone · system default", "Микрофон · как в Windows"));
        for (i, (id, label)) in mics.iter().enumerate() {
            item(100 + i, id == &pref.mic, &label.replace('&', "&&"));
        }
        item(12, false, bi("Microphone privacy…", "Доступ к микрофону…"));
        divider();
        let _ = AppendMenuW(menu, MF_STRING | MF_DISABLED, 0, PCWSTR(wide(bi("Shortcut action (Ctrl+Win)", "Действие по Ctrl+Win")).as_ptr()));
        let cw = pref.control_word_display().to_owned();
        let dictate_lbl = format!(
            "{} («{cw}» → {})",
            bi("Start dictation directly", "Сразу диктовка"),
            bi("control", "управление")
        );
        item(21, pref.hotkey_mode == 1, &dictate_lbl);
        item(22, pref.hotkey_mode == 2, bi("Start voice control directly", "Сразу управление"));
        item(20, pref.hotkey_mode == 0, bi("Ask: Control or dictation?", "Спрашивать: Управление или диктовка?"));
        divider();
        let cw_hdr = format!("{}: «{cw}»", bi("Control wake word", "Кодовое слово управления"));
        let _ = AppendMenuW(menu, MF_STRING | MF_DISABLED, 0, PCWSTR(wide(&cw_hdr).as_ptr()));
        item(30, cw.eq_ignore_ascii_case(crate::settings::DEFAULT_CONTROL_WORD) || cw.to_lowercase() == "ракомакафо",
            bi("«Ракомакафо» (default easter egg)", "«Ракомакафо» (по умолчанию)"));
        item(31, cw.to_lowercase() == "управление", bi("«Управление»", "«Управление»"));
        item(32, false, bi("Set custom word from command box…", "Взять своё слово из поля команды…"));
        divider();
        let _ = AppendMenuW(menu, MF_STRING | MF_DISABLED, 0, PCWSTR(wide(bi("Voice shortcut", "Горячая клавиша")).as_ptr()));
        for item in [Choice::CtrlWin, Choice::CtrlAltD, Choice::Off] {
            let flags = if item == ACTIVE.get() {
                MF_STRING | MF_CHECKED
            } else {
                MF_STRING
            };
            let _ = AppendMenuW(menu, flags, item as usize, PCWSTR(wide(item.label()).as_ptr()));
        }
        let mut rect = RECT::default();
        let _ = GetWindowRect(child(hwnd, PREF_MODE), &mut rect);
        let result = TrackPopupMenu(
            menu,
            TPM_RETURNCMD | TPM_NONOTIFY,
            rect.left,
            rect.bottom,
            None,
            hwnd,
            None,
        )
        .0;
        let _ = DestroyMenu(menu);
        if result == 0 {
            return;
        }
        if result == 12 { return setup::privacy(hwnd); }
        if matches!(result, 20..=22) {
            let mut next_pref = crate::settings::audio();
            next_pref.hotkey_mode = (result - 20) as u8;
            next_pref.hotkey_mode_set = true;
            if let Err(e) = crate::settings::save_audio(&next_pref) {
                return status(hwnd, &e, true);
            }
            let cw = next_pref.control_word_display().to_owned();
            let msg = match next_pref.hotkey_mode {
                1 => format!("{} «{cw}».", bi("Ctrl+Win starts dictation. For control say", "Ctrl+Win включает диктовку. Для управления скажите")),
                2 => bi("Ctrl+Win starts voice control.", "Ctrl+Win сразу включает управление.").to_owned(),
                _ => bi("Ctrl+Win asks: Control or dictation?", "Ctrl+Win спрашивает: Управление или диктовка?").to_owned(),
            };
            let _ = crate::settings_cmd::confirm(&msg, next_pref.spoken);
            return status(hwnd, &msg, false);
        }
        if matches!(result, 30..=32) {
            let word = match result {
                30 => crate::settings::DEFAULT_CONTROL_WORD.to_owned(),
                31 => "Управление".to_owned(),
                _ => {
                    let typed = text(child(hwnd, TASK)).trim().to_owned();
                    if typed.chars().count() < 3 || typed.len() > 48 {
                        page(hwnd, false);
                        unsafe { let _ = SetFocus(Some(child(hwnd, TASK))); }
                        return status(
                            hwnd,
                            bi(
                                "Type your wake word in the command box (or say «Кодовое слово …»), then pick this item.",
                                "Введите своё кодовое слово в поле команды (или скажите «Кодовое слово …») и выберите этот пункт снова.",
                            ),
                            false,
                        );
                    }
                    typed
                }
            };
            return apply_ui_setting(hwnd, Setting::ControlWord(word));
        }
        if result >= 10 {
            let action = match result {
                10 => Setting::Spoken(!pref.spoken),
                11 => Setting::MicrophoneDevice(String::new()),
                id if id >= 100 => {
                    let Some((device, _)) = mics.get((id - 100) as usize) else { return; };
                    Setting::MicrophoneDevice(device.clone())
                }
                _ => return,
            };
            return apply_ui_setting(hwnd, action);
        }
        Choice::decode(result as u8)
    };
    show_setting_result(hwnd, save_setting(hwnd, choice));
}

pub(super) fn select_setting(hwnd: HWND, shortcut: crate::settings_cmd::Shortcut) -> Result<String, String> {
    use crate::settings_cmd::Shortcut::{CtrlWin, CtrlAltD, Off};
    let choice = match shortcut { CtrlWin => Choice::CtrlWin, CtrlAltD => Choice::CtrlAltD, Off => Choice::Off };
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
mod tests {
    use super::*;

    #[test]
    fn only_the_matching_win_up_is_replaced_in_every_order() {
        for win in [VK_LWIN, VK_RWIN] {
            for ctrl in [VK_CONTROL, VK_LCONTROL, VK_RCONTROL] {
                let mut c = Chord::default();
                for [a, b] in [[ctrl, win], [win, ctrl]] {
                    for [first, last] in [[ctrl, win], [win, ctrl]] {
                        for key in [a, b, b] {
                            assert_eq!(c.transition(key.0.into(), true, 0), (false, None));
                        }
                        let tag = crate::platform::keys::EXTRA_INFO;
                        assert_eq!(c.transition(win.0.into(), false, tag), (false, None));
                        for (key, fire) in [(first, false), (last, true)] {
                            let mask = (key == win).then_some(win);
                            assert_eq!(c.transition(key.0.into(), false, 0), (fire, mask));
                            assert_eq!(c.transition(key.0.into(), false, 0), (false, None));
                        }
                    }
                }
            }
        }
    }

    #[test]
    fn forward_original_release_unless_the_entire_tagged_batch_was_accepted() {
        for accepted in 0..=3 {
            let mut calls = 0;
            let replaced = replace_win_up(VK_RWIN, |inputs| {
                calls += 1;
                // SAFETY: replace_win_up initializes only the keyboard union arm.
                let keys: Vec<_> = inputs.iter().map(|input| {
                    assert_eq!(input.r#type, INPUT_KEYBOARD);
                    let k = unsafe { input.Anonymous.ki };
                    assert_eq!(k.dwExtraInfo, crate::platform::keys::EXTRA_INFO);
                    (k.wVk, k.dwFlags)
                }).collect();
                let mask = VIRTUAL_KEY(0xE8);
                if calls == 1 {
                    assert_eq!(keys, [
                        (mask, KEYBD_EVENT_FLAGS::default()),
                        (mask, KEYEVENTF_KEYUP),
                        (VK_RWIN, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP),
                    ]);
                } else {
                    assert_eq!(keys, [(mask, KEYEVENTF_KEYUP)]);
                }
                accepted
            });
            assert_eq!(calls, if accepted == 1 { 2 } else { 1 });
            assert_eq!(replaced, accepted == 3);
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
                assert_eq!(c.transition(key.0.into(), true, 0), (false, None));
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
    #[ignore = "Requires a disposable LocalAppData and a live Windows keyboard hook"]
    fn migrate_live_shortcut() {
        let path = profile().unwrap();
        assert!(path.parent().unwrap().parent().unwrap().file_name().unwrap() == "WinDive.TestProfile");
        assert_eq!(fs::read(&path).unwrap(), b"Ctrl+Win");
        let window = unsafe { CreateWindowExW(WINDOW_EX_STYLE::default(), windows::core::w!("STATIC"),
            None, WINDOW_STYLE::default(), 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None).unwrap() };
        install(window);
        assert_eq!(shortcut(), Some("Ctrl+Win"));
        assert!(HOOK.with_borrow(Option::is_some));
        remove(window);
        unsafe { DestroyWindow(window).unwrap(); }
        assert_eq!(fs::read(&path).unwrap(), [1]);
        assert_eq!(load_choice().unwrap(), (Choice::CtrlWin, false));
    }

    #[test]
    fn settings_round_trip_and_unknown_preferences_stay_off() {
        for choice in [Choice::CtrlWin, Choice::CtrlAltD, Choice::Off] {
            assert_eq!(Choice::decode(choice as u8), choice);
        }
        assert_eq!(Choice::decode(255), Choice::Off);
        assert_eq!(decode_choice(b"Ctrl+Win").unwrap(), (Choice::CtrlWin, true));
        assert_eq!(decode_choice(b"Ctrl+Alt+D\r\n").unwrap(), (Choice::CtrlAltD, true));
        assert_eq!(decode_choice(&[3]).unwrap(), (Choice::Off, false));
        assert!(decode_choice(b"bad").is_err());
    }
}
