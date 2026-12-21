//! A modifier-only chord cannot be registered with RegisterHotKey. Track it
//! on the window thread, pass every key through and post only on full release.
use super::*;
use std::{fs, io, path::PathBuf};
use windows::Win32::Foundation::HINSTANCE;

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
    fn lone_win_release(&self, vk: u32, down: bool) -> bool {
        !down && self.armed && !self.blocked && self.modifiers & 12 != 0
            && matches!(VIRTUAL_KEY(vk as u16), VK_CONTROL | VK_LCONTROL | VK_RCONTROL)
    }

    fn event(&mut self, vk: u32, down: bool, tag: usize) -> bool {
        if tag == freefall_windows::keys::EXTRA_INFO || vk >= 256 {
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
    static HOOK: Cell<Option<HHOOK>> = const { Cell::new(None) };
    static CHORD: Cell<Chord> = Cell::new(Chord::default());
}

unsafe extern "system" fn keyboard(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && ACTIVE.get() == Choice::CtrlWin {
        // SAFETY: HC_ACTION for WH_KEYBOARD_LL supplies a KBDLLHOOKSTRUCT.
        let event = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        let mut chord = CHORD.get();
        let armed=chord.armed;
        let down = matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let mask_release = chord.lone_win_release(event.vkCode, down);
        if super::coach::active() && event.flags.contains(LLKHF_INJECTED) {
            return unsafe { CallNextHookEx(None, code, wp, lp) };
        }
        let fire = chord.event(
            event.vkCode,
            down,
            event.dwExtraInfo,
        );
        CHORD.set(chord);
        // Do not consume either physical modifier: every down must see
        // its up. Mask the lone Win release using an unassigned key.
        if mask_release || !armed && chord.armed && !chord.blocked {
            use windows::Win32::UI::Input::KeyboardAndMouse::keybd_event;
            unsafe {
                keybd_event(0xE8,0,Default::default(),freefall_windows::keys::EXTRA_INFO);
                keybd_event(0xE8,0,windows::Win32::UI::Input::KeyboardAndMouse::KEYEVENTF_KEYUP,freefall_windows::keys::EXTRA_INFO);
            }
        }
        if fire && super::coach::active() {
            super::coach::toggle();
        } else if fire {
            let _ = unsafe { PostMessageW(Some(OWNER.get()), TOGGLE, WPARAM(0), LPARAM(0)) };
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

fn detach(hwnd: HWND, choice: Choice) {
    unsafe {
        match choice {
            Choice::CtrlWin => {
                if let Some(hook) = HOOK.take() {
                    let _ = UnhookWindowsHookEx(hook);
                }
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
    // Keep the old binding if the other application already owns Ctrl+Alt+D
    // or the selected preference cannot be committed.
    unsafe {
        match next {
            Choice::CtrlWin => {
                let module = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
                let hook = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0).map_err(|_| {
                    bi(
                        "Cannot enable Ctrl+Win. Try Ctrl+Alt+D.",
                        "Не удалось включить Ctrl+Win. Выберите Ctrl+Alt+D.",
                    )
                })?;
                HOOK.set(Some(hook));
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
    detach(hwnd, old);
    ACTIVE.set(next);
    freefall_windows::win::monitor::dictation_alt_shortcut(next == Choice::CtrlAltD);
    Ok(())
}

fn save_error() -> &'static str {
    bi("Cannot save the shortcut.", "Не удалось сохранить сочетание клавиш.")
}

pub(super) fn hint() -> String {
    match ACTIVE.get() {
        Choice::Off => bi(
            "Dictate now. Click the red stop button to finish.",
            "Говорите. Для завершения нажмите красную кнопку стоп.",
        )
        .into(),
        key => format!(
            "{}  ·  {}",
            key.label(),
            bi(
                "Dictate now. Press again to stop. No field? Paste with Ctrl+V.",
                "Говорите. Нажмите снова для остановки. Без поля вставьте через Ctrl+V."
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
        .and_then(|choice| apply(hwnd, choice, false));
    set(child(hwnd, PREF_MODE), &caption());
    if let Err(error) = result {
        status(hwnd, error, true);
    }
}

pub(super) fn remove(hwnd: HWND) {
    if OWNER.get() == hwnd {
        detach(hwnd, ACTIVE.replace(Choice::Off));
        OWNER.set(HWND::default());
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
        let mut pref = crate::settings::audio();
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
        let _ = AppendMenuW(menu, MF_STRING | MF_DISABLED, 0, PCWSTR(wide(bi("Dictation shortcut", "Клавиши диктовки")).as_ptr()));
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
        if result >= 10 {
            match result {
                10 => pref.spoken = !pref.spoken,
                11 => pref.mic.clear(),
                id if id >= 100 => {
                    let Some((device, _)) = mics.get((id-100) as usize) else {return};
                    pref.mic.clone_from(device);
                }
                _ => return,
            }
            if let Err(e) = crate::settings::save_audio(&pref) { return status(hwnd, &e, true); }
            setup::refresh_devices();
            let message = if result != 10 { bi("Microphone saved.", "Микрофон выбран.") }
                else if !pref.spoken { bi("Spoken replies off.", "Голосовые ответы выключены.") }
                else if !crate::giga::edge::present() { bi("Install GigaEdge under Spoken replies.", "Установите GigaEdge в разделе «Голосовые ответы».") }
                else { bi("Spoken replies on.", "Голосовые ответы включены.") };
            return status(hwnd, message, false);
        }
        Choice::decode(result as u8)
    };
    if let Err(error) = apply(hwnd, choice, true) {
        return status(hwnd, error, true);
    }
    set(child(hwnd, PREF_MODE), &caption());
    let message = if choice == Choice::Off {
        bi("Dictation shortcut off.", "Горячая клавиша диктовки выключена.")
    } else {
        bi(
            "Press once to start dictating, again to stop.",
            "Нажмите один раз для диктовки, ещё раз для остановки.",
        )
    };
    status(hwnd, message, false);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn release_ctrl_first_masks_start_menu_and_toggles_once() {
        let mut c = Chord::default();
        for _ in 0..2 {
            c.event(VK_LCONTROL.0.into(), true, 0);
            c.event(VK_LWIN.0.into(), true, 0);
            assert!(c.lone_win_release(VK_LCONTROL.0.into(), false));
            assert!(!c.event(VK_LCONTROL.0.into(), false, 0));
            assert!(c.event(VK_LWIN.0.into(), false, 0));
            assert!(!c.lone_win_release(VK_LCONTROL.0.into(), false));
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
            [VK_LCONTROL, VK_LWIN, VK_D],
            [VK_LSHIFT, VK_LCONTROL, VK_LWIN],
            [VK_RCONTROL, VK_LEFT, VK_LWIN],
            [VK_LWIN, VK_RWIN, VK_CONTROL],
        ] {
            let mut c = Chord::default();
            for key in keys {
                assert!(!c.event(key.0.into(), true, 0));
            }
            for key in keys.into_iter().rev() {
                assert!(!c.event(key.0.into(), false, 0));
            }
        }
        let mut c = Chord::default();
        for pressed in [true, false] {
            for key in [VK_CONTROL, VK_LWIN] {
                assert!(!c.event(key.0.into(), pressed, freefall_windows::keys::EXTRA_INFO));
            }
        }
    }

    #[test]
    fn settings_round_trip_and_unknown_preferences_stay_off() {
        for choice in [Choice::CtrlWin, Choice::CtrlAltD, Choice::Off] {
            assert_eq!(Choice::decode(choice as u8), choice);
        }
        assert_eq!(Choice::decode(255), Choice::Off);
    }
}
