//! Global dictation/voice shortcut hook (Ctrl+Win, Ctrl+Alt+D, Custom, Off) + Sound & Shortcuts menu.
use super::*;
use std::{
    fs, io, path::PathBuf,
    sync::{atomic::{AtomicBool, AtomicIsize, Ordering}, mpsc},
    thread, time::Duration,
};
use windows::Win32::{
    Foundation::HINSTANCE,
    System::Threading::{GetCurrentThread, GetCurrentThreadId, SetThreadPriority, THREAD_PRIORITY_ABOVE_NORMAL},
};

pub(super) const TOGGLE: u32 = WM_APP + 53;
pub(super) const ALT_ID: i32 = 0x5745;
const KEY_READY: u32 = WM_APP + 81;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
#[repr(u8)]
enum Choice { CtrlWin = 1, CtrlAltD = 2, Off = 3, Custom = 4 }
impl Choice {
    fn decode(v: u8) -> Self { match v { 1 => Self::CtrlWin, 2 => Self::CtrlAltD, 4 => Self::Custom, _ => Self::Off } }
    fn label(self) -> &'static str {
        match self { Self::CtrlWin => "Ctrl+Win", Self::CtrlAltD => "Ctrl+Alt+D", Self::Custom => bi("Custom", "Своя клавиша"), Self::Off => bi("Off", "Выкл.") }
    }
}

#[derive(Clone, Copy, Default)]
struct Chord { modifiers: u8, armed: bool, blocked: bool, others: [u64; 4] }
impl Chord {
    fn sync_mods(&mut self, real: u8) {
        let before = self.modifiers;
        self.modifiers &= real;
        if self.modifiers != before {
            crate::diagnostic::anomaly(crate::diagnostic::Subsystem::Hotkey, 0, 0, "hotkey_sync_dirty", u32::from(before), [real as i32, 0, 0, 0]);
        }
        if self.modifiers == 0 { self.armed = false; self.blocked = false; self.others = [0; 4]; }
    }
    fn transition(&mut self, vk: u32, down: bool, tag: usize) -> (bool, Option<VIRTUAL_KEY>) {
        let (clean, held) = (self.armed && !self.blocked, self.modifiers);
        let fire = self.event(vk, down, tag);
        let mask = match held & !self.modifiers & 12 { 4 if clean => Some(VK_LWIN), 8 if clean => Some(VK_RWIN), _ => None };
        (fire, mask)
    }
    fn event(&mut self, vk: u32, down: bool, tag: usize) -> bool {
        if tag == crate::platform::keys::EXTRA_INFO || vk >= 256 { return false; }
        let bit = match VIRTUAL_KEY(vk as u16) {
            VK_CONTROL | VK_LCONTROL => 1, VK_RCONTROL => 2, VK_LWIN => 4, VK_RWIN => 8,
            _ => {
                let (w, m) = (&mut self.others[(vk / 64) as usize], 1_u64 << (vk % 64));
                if down { *w |= m; self.blocked |= self.modifiers != 0; } else { *w &= !m; }
                return false;
            }
        };
        if down {
            if self.modifiers & bit != 0 { return false; }
            self.modifiers |= bit;
            self.blocked |= self.armed || self.others != [0; 4] || matches!(self.modifiers, 3 | 12);
            self.armed = self.modifiers & 3 != 0 && self.modifiers & 12 != 0;
            return false;
        }
        self.modifiers &= !bit;
        if self.modifiers != 0 { return false; }
        let toggle = self.armed && !self.blocked;
        self.armed = false; self.blocked = false;
        toggle
    }
}

struct HookThread { id: u32, worker: Option<thread::JoinHandle<()>> }
impl Drop for HookThread {
    fn drop(&mut self) {
        if unsafe { PostThreadMessageW(self.id, WM_QUIT, WPARAM(0), LPARAM(0)) }.is_ok()
            && let Some(w) = self.worker.take() { let _ = w.join(); }
    }
}

static HOOK_ACTIVE: AtomicBool = AtomicBool::new(false);
static HOOK_OWNER: AtomicIsize = AtomicIsize::new(0);
static BINDING: std::sync::atomic::AtomicU16 = std::sync::atomic::AtomicU16::new(0);
static RECORD: AtomicIsize = AtomicIsize::new(0);

#[derive(Default, Clone, Copy)]
struct Custom { mods: u16, pending: u16, blocked: bool, swallowed: bool }
thread_local! {
    static ACTIVE: Cell<Choice> = const { Cell::new(Choice::Off) };
    static OWNER: Cell<HWND> = Cell::new(HWND::default());
    static HOOK: RefCell<Option<HookThread>> = const { RefCell::new(None) };
    static CHORD: Cell<Chord> = Cell::new(Chord::default());
    static CUSTOM: Cell<Custom> = Cell::new(Custom::default());
    static WORD: RefCell<String> = const { RefCell::new(String::new()) };
}

fn replace_win_up(win: VIRTUAL_KEY, mut send: impl FnMut(&[INPUT]) -> u32) -> bool {
    let key = |vk, flags| INPUT { r#type: INPUT_KEYBOARD, Anonymous: INPUT_0 { ki: KEYBDINPUT { wVk: vk, dwFlags: flags, dwExtraInfo: crate::platform::keys::EXTRA_INFO, ..Default::default() } } };
    let mask = VIRTUAL_KEY(0xE8);
    let batch = [key(mask, KEYBD_EVENT_FLAGS::default()), key(mask, KEYEVENTF_KEYUP), key(win, KEYEVENTF_EXTENDEDKEY | KEYEVENTF_KEYUP)];
    let sent = send(&batch);
    if sent == 1 { send(&batch[1..2]); }
    sent == batch.len() as u32
}

fn modifier(k: u16) -> u16 { match k { 164|165|18 => 1, 162|163|17 => 2, 160|161|16 => 4, 91|92 => 8, _ => 0 } }
fn allowed(code: u16) -> bool {
    let (k, m) = (code & 255, code >> 8);
    if k == 0 { return m <= 15 && m.count_ones() >= 2; }
    if m > 15 || matches!(k, 0..=7|27|231|255) { return false; }
    if modifier(k) != 0 { return m == 0 && matches!(k, 163|165); }
    m != 0 || matches!(k, 19|20|45|112..=135|145)
}
fn key_name(code: u16) -> String {
    let k = code & 255;
    let mut out = String::new();
    for (bit, name) in [(2, "Ctrl+"), (1, "Alt+"), (4, "Shift+"), (8, "Win+")] { if (code >> 8) & bit != 0 { out.push_str(name); } }
    if k == 0 { out.pop(); return out; }
    let name = match k {
        163 => "RCtrl".into(), 165 => "RAlt".into(), 45 => "Insert".into(), 19 => "Pause".into(),
        20 => "CapsLock".into(), 145 => "ScrollLock".into(), 32 => "Space".into(),
        112..=135 => format!("F{}", k - 111), 48..=57 | 65..=90 => (k as u8 as char).to_string(),
        _ => unsafe {
            let scan = MapVirtualKeyW(k as u32, MAPVK_VK_TO_VSC_EX);
            let mut buf = [0u16; 48];
            let len = GetKeyNameTextW((((scan & 255) << 16) | if scan > 255 { 1 << 24 } else { 0 }) as i32, &mut buf);
            if len > 0 { String::from_utf16_lossy(&buf[..len as usize]) } else { format!("VK {k:02X}") }
        },
    };
    out.push_str(&name);
    out
}

fn live_ctrl_win() -> u8 {
    let down = |vk: i32| unsafe { GetAsyncKeyState(vk) < 0 };
    let mut m = 0u8;
    if down(162) { m |= 1; }
    if down(163) { m |= 2; }
    if (m & 3) == 0 && down(17) { m |= 1; }
    if down(91) { m |= 4; }
    if down(92) { m |= 8; }
    m
}
fn live_mods() -> u16 {
    let down = |vk: i32| unsafe { GetAsyncKeyState(vk) < 0 };
    let mut m = 0u16;
    if down(18) || down(164) || down(165) { m |= 1; }
    if down(17) || down(162) || down(163) { m |= 2; }
    if down(16) || down(160) || down(161) { m |= 4; }
    if down(91) || down(92) { m |= 8; }
    m
}

impl Custom {
    fn sync_mods(&mut self, real: u16) {
        self.mods &= real;
        if self.mods == 0 && self.pending & 255 == 0 { self.pending = 0; self.blocked = false; self.swallowed = false; }
    }
    fn update(&mut self, k: u16, down: bool, binding: u16) -> (bool, u16) {
        let (bit, rec, cand) = (modifier(k), binding == 0, k | (self.mods << 8));
        let (mut res, mut eat) = (0, false);
        if down {
            if bit != 0 {
                if self.mods & bit == 0 {
                    if self.pending != 0 { self.blocked = true; }
                    if self.mods == 0 && matches!(k, 163|165) && (rec || binding == k) { self.pending = k; }
                    self.mods |= bit;
                    if self.mods.count_ones() > 1 && (rec || binding == self.mods << 8) { self.pending = self.mods << 8; self.blocked = false; }
                }
            } else if self.pending & 255 == k { eat = self.swallowed; }
            else {
                if self.pending != 0 { self.blocked = true; }
                if rec || (binding == cand && allowed(cand) && !self.blocked) { self.pending = cand; self.blocked = false; self.swallowed = true; eat = true; }
            }
        } else {
            self.mods &= !bit;
            if self.pending & 255 == k || (bit != 0 && self.pending != 0 && self.pending & 255 == 0 && self.mods == 0) {
                eat = self.swallowed;
                if !self.blocked { res = self.pending; }
                self.pending = 0; self.swallowed = false;
            }
            if self.mods == 0 { self.blocked = false; }
        }
        (eat, res)
    }
}

unsafe extern "system" fn editor(h: HWND, m: u32, w: WPARAM, l: LPARAM) -> isize {
    unsafe {
        match m {
            WM_INITDIALOG => {
                set(child(h, 2), bi("Cancel", "Отмена"));
                if l.0 == 1 {
                    set(child(h, 10), bi("Press a key or shortcut. Esc cancels.", "Нажмите клавишу или сочетание. Esc — отмена."));
                    let _ = EnableWindow(child(h, 1), false); let _ = EnableWindow(child(h, 11), false);
                    RECORD.store(h.0 as isize, Ordering::Release);
                } else {
                    set(child(h, 10), bi("Control word or phrase", "Кодовое слово или фраза"));
                    set(child(h, 11), crate::settings::audio().control_word_display());
                }
                1
            }
            KEY_READY => {
                let key = w.0 as u16;
                if key & 255 == 27 { let _ = EndDialog(h, 0); }
                else if allowed(key) { set(child(h, 11), &key_name(key)); let _ = EnableWindow(child(h, 1), true); }
                else { set(child(h, 11), bi("Use a modifier", "Добавьте модификатор")); let _ = EnableWindow(child(h, 1), false); }
                let _ = SetWindowLongPtrW(h, GWLP_USERDATA, key as isize);
                1
            }
            WM_COMMAND if w.0 & 65535 == 1 => {
                let key = GetWindowLongPtrW(h, GWLP_USERDATA) as u16;
                if RECORD.load(Ordering::Acquire) != 0 { if allowed(key) { let _ = EndDialog(h, key as isize); } }
                else {
                    let word = text(child(h, 11));
                    if crate::settings::valid_word(word.trim()) { WORD.replace(word); let _ = EndDialog(h, 1); }
                    else { set(child(h, 10), bi("Use 3 to 48 letters or digits", "Введите от 3 до 48 букв или цифр")); }
                }
                1
            }
            WM_ACTIVATE if w.0 & 65535 == 0 && RECORD.load(Ordering::Acquire) != 0 => { RECORD.store(0, Ordering::Release); let _ = EndDialog(h, 0); 1 }
            WM_CLOSE | WM_COMMAND if m == WM_CLOSE || w.0 & 65535 == 2 => { let _ = EndDialog(h, 0); 1 }
            _ => 0,
        }
    }
}

fn edit(hwnd: HWND, keys: bool) {
    let old = ACTIVE.get();
    if keys {
        detach(hwnd, old); ACTIVE.set(Choice::Off);
        if let Err(e) = apply(hwnd, Choice::CtrlWin, false) { let _ = apply(hwnd, old, false); return status(hwnd, e, true); }
    }
    let value = unsafe { DialogBoxParamW(GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0)), PCWSTR(301 as *const u16), Some(hwnd), Some(editor), LPARAM(keys as isize)) };
    RECORD.store(0, Ordering::Release);
    if !keys { if value == 1 { apply_ui_setting(hwnd, Setting::ControlWord(WORD.take())); } return; }
    detach(hwnd, Choice::CtrlWin); ACTIVE.set(Choice::Off);
    if value == 0xa00 { return show_setting_result(hwnd, save_setting(hwnd, Choice::CtrlWin)); }
    if value > 0 && allowed(value as u16) {
        let mut p = crate::settings::audio();
        let before = p.custom_key;
        p.custom_key = value as u16;
        if crate::settings::save_audio(&p).is_ok() {
            let result = save_setting(hwnd, Choice::Custom);
            if result.is_ok() { return show_setting_result(hwnd, result); }
            p.custom_key = before; let _ = crate::settings::save_audio(&p);
        }
        status(hwnd, save_error(), true);
    }
    if let Err(e) = apply(hwnd, old, false) { status(hwnd, e, true); }
}

unsafe extern "system" fn keyboard(code: i32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    if code == HC_ACTION as i32 && HOOK_ACTIVE.load(Ordering::Acquire) {
        let event = unsafe { &*(lp.0 as *const KBDLLHOOKSTRUCT) };
        let mut chord = CHORD.get();
        let down = matches!(wp.0 as u32, WM_KEYDOWN | WM_SYSKEYDOWN);
        let (dialog, binding) = (RECORD.load(Ordering::Acquire), BINDING.load(Ordering::Acquire));
        let (fire, mask) = if dialog != 0 || binding != 0 {
            if event.dwExtraInfo == crate::platform::keys::EXTRA_INFO || event.flags.contains(LLKHF_INJECTED) {
                return unsafe { CallNextHookEx(None, code, wp, lp) };
            }
            let mut state = CUSTOM.get();
            if down { state.sync_mods(live_mods()); }
            let (eat, key) = state.update(event.vkCode as u16, down, binding);
            CUSTOM.set(state);
            if key != 0 {
                let (dest, msg) = if dialog != 0 { (dialog, KEY_READY) } else { (HOOK_OWNER.load(Ordering::Acquire), TOGGLE) };
                let _ = unsafe { PostMessageW(Some(HWND(dest as *mut _)), msg, WPARAM(key as usize), LPARAM(0)) };
            }
            if eat { return LRESULT(1); }
            (false, None)
        } else {
            if down { chord.sync_mods(live_ctrl_win()); }
            chord.transition(event.vkCode, down, event.dwExtraInfo)
        };
        CHORD.set(chord);
        let replaced = mask.is_some_and(|win| replace_win_up(win, |inputs| unsafe { SendInput(inputs, size_of::<INPUT>() as i32) }));
        if fire {
            let owner = HOOK_OWNER.load(Ordering::Acquire);
            if owner != 0 { let _ = unsafe { PostMessageW(Some(HWND(owner as *mut _)), TOGGLE, WPARAM(0), LPARAM(0)) }; }
        }
        if replaced { return LRESULT(1); }
    }
    unsafe { CallNextHookEx(None, code, wp, lp) }
}

fn profile() -> io::Result<PathBuf> {
    std::env::var_os("LOCALAPPDATA").map(PathBuf::from).filter(|p| p.is_absolute())
        .map(|p| p.join(r"WinDive\dictation-hotkey")).ok_or(io::ErrorKind::NotFound.into())
}
fn load_choice() -> io::Result<(Choice, bool)> {
    match fs::read(profile()?) {
        Ok(bytes) if bytes.len() == 1 && (1..=4).contains(&bytes[0]) => Ok((Choice::decode(bytes[0]), false)),
        Ok(bytes) => {
            let label = std::str::from_utf8(&bytes).unwrap_or_default().trim_start_matches('\u{feff}').trim();
            let c = [Choice::CtrlWin, Choice::CtrlAltD, Choice::Off].into_iter()
                .find(|k| k.label().eq_ignore_ascii_case(label))
                .or_else(|| matches!(label, "Off" | "Выкл.").then_some(Choice::Off))
                .ok_or(io::ErrorKind::InvalidData)?;
            Ok((c, true))
        }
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
    let res = file.write_all(&[choice as u8]).and_then(|_| file.sync_all()).and_then(|_| { drop(file); fs::rename(&tmp, path) });
    if res.is_err() { let _ = fs::remove_file(tmp); }
    res
}

fn start_hook_thread() -> Result<HookThread, &'static str> {
    let err = bi("Cannot enable Ctrl+Win. Try Ctrl+Alt+D.", "Не удалось включить Ctrl+Win. Выберите Ctrl+Alt+D.");
    let (tx, rx) = mpsc::sync_channel(0);
    let worker = thread::Builder::new().name("WinDive-Hotkey".into()).spawn(move || unsafe {
        let _ = SetThreadPriority(GetCurrentThread(), THREAD_PRIORITY_ABOVE_NORMAL);
        let module = GetModuleHandleW(None).ok().map(|m| HINSTANCE(m.0));
        let Ok(hook) = SetWindowsHookExW(WH_KEYBOARD_LL, Some(keyboard), module, 0) else { return };
        struct HookGuard(HHOOK);
        impl Drop for HookGuard { fn drop(&mut self) { unsafe { let _ = UnhookWindowsHookEx(self.0); } } }
        let _guard = HookGuard(hook);
        let mut m = MSG::default();
        let _ = PeekMessageW(&mut m, None, 0, 0, PM_NOREMOVE);
        if tx.send(GetCurrentThreadId()).is_err() { return; }
        while GetMessageW(&mut m, None, 0, 0).0 > 0 { let _ = TranslateMessage(&m); DispatchMessageW(&m); }
    }).map_err(|_| err)?;
    let id = rx.recv_timeout(Duration::from_secs(2)).map_err(|_| err)?;
    Ok(HookThread { id, worker: Some(worker) })
}

fn detach(hwnd: HWND, choice: Choice) {
    unsafe {
        match choice {
            Choice::CtrlWin | Choice::Custom => { HOOK_ACTIVE.store(false, Ordering::Release); HOOK.with_borrow_mut(|s| { s.take(); }); }
            Choice::CtrlAltD => { let _ = UnregisterHotKey(Some(hwnd), ALT_ID); }
            Choice::Off => {}
        }
    }
    CHORD.set(Chord::default()); CUSTOM.set(Custom::default());
}

fn apply(hwnd: HWND, next: Choice, persist: bool) -> Result<(), &'static str> {
    let old = ACTIVE.get();
    if next == old && persist { return save_choice(next).map_err(|_| save_error()); }
    HOOK_OWNER.store(hwnd.0 as isize, Ordering::Release);
    let binding = if next == Choice::Custom { let k = crate::settings::audio().custom_key; if !allowed(k) { return Err(save_error()); } k } else { 0 };
    let shared = matches!(old, Choice::CtrlWin | Choice::Custom) && matches!(next, Choice::CtrlWin | Choice::Custom);
    unsafe {
        match next {
            _ if shared => {}
            Choice::CtrlWin | Choice::Custom => {
                HOOK_ACTIVE.store(true, Ordering::Release);
                let ht = start_hook_thread().inspect_err(|_| HOOK_ACTIVE.store(old == Choice::CtrlWin, Ordering::Release))?;
                HOOK.with_borrow_mut(|s| { *s = Some(ht); });
            }
            Choice::CtrlAltD => RegisterHotKey(Some(hwnd), ALT_ID, MOD_CONTROL | MOD_ALT | MOD_NOREPEAT, VK_D.0.into())
                .map_err(|_| bi("Ctrl+Alt+D is unavailable. Try Ctrl+Win.", "Ctrl+Alt+D недоступно. Выберите Ctrl+Win."))?,
            Choice::Off => {}
        }
    }
    if persist && save_choice(next).is_err() { if !shared { detach(hwnd, next); } return Err(save_error()); }
    if old != next && !shared { detach(hwnd, old); }
    BINDING.store(binding, Ordering::Release); CUSTOM.set(Custom::default()); ACTIVE.set(next);
    HOOK_ACTIVE.store(matches!(next, Choice::CtrlWin | Choice::Custom), Ordering::Release);
    crate::platform::win::monitor::dictation_alt_shortcut(next == Choice::CtrlAltD);
    crate::platform::win::monitor::dictation_custom_shortcut(binding);
    Ok(())
}

fn save_error() -> &'static str { bi("Cannot save the shortcut.", "Не удалось сохранить сочетание клавиш.") }
pub(super) fn shortcut() -> Option<String> {
    match ACTIVE.get() { Choice::Off => None, Choice::Custom => Some(key_name(BINDING.load(Ordering::Acquire))), k => Some(k.label().into()) }
}
pub(super) fn hint() -> String {
    match ACTIVE.get() {
        Choice::Off => bi("Dictate now. Say «Стоп диктовка» or click the square to finish.", "Говорите. Для завершения скажите «Стоп диктовка» или нажмите квадрат.").into(),
        _ => format!("{}  ·  {}", shortcut().unwrap_or_default(), bi("Press again or say «Стоп диктовка» to finish.", "Для завершения нажмите ещё раз или скажите «Стоп диктовка».")),
    }
}
pub(super) fn caption() -> String { bi("Sound and shortcuts ▾", "Звук и клавиши ▾").to_owned() }

pub(super) fn install(hwnd: HWND) {
    if !OWNER.get().is_invalid() { return; }
    OWNER.set(hwnd);
    let res = load_choice().map_err(|_| bi("Cannot read the dictation shortcut.", "Не удалось прочитать сочетание клавиш диктовки."))
        .and_then(|(choice, legacy)| {
            let eff = if choice == Choice::Custom && !allowed(crate::settings::audio().custom_key) { Choice::CtrlWin } else { choice };
            apply(hwnd, eff, false)?;
            if legacy || eff != choice { save_choice(eff).map_err(|_| save_error())?; }
            Ok(())
        });
    set(child(hwnd, PREF_MODE), &caption());
    if let Err(e) = res { status(hwnd, e, true); }
}

pub(super) fn remove(hwnd: HWND) {
    if OWNER.get() == hwnd { detach(hwnd, ACTIVE.replace(Choice::Off)); OWNER.set(HWND::default()); HOOK_OWNER.store(0, Ordering::Release); }
}

pub(super) fn choose(hwnd: HWND) {
    let choice = unsafe {
        let Ok(menu) = CreatePopupMenu() else { return status(hwnd, bi("Cannot show the shortcuts.", "Не удалось открыть список сочетаний."), true); };
        let pref = crate::settings::audio();
        let mics = crate::voice::microphones();
        let item = |id, checked, title: &str| { let _ = AppendMenuW(menu, if checked { MF_STRING | MF_CHECKED } else { MF_STRING }, id, PCWSTR(wide(title).as_ptr())); };
        let div = || { let _ = AppendMenuW(menu, MF_SEPARATOR, 0, PCWSTR::null()); };
        item(14, pref.google_speech, bi("Google cloud · send microphone audio and spoken replies", "Облако Google · передавать звук микрофона и текст озвучки"));
        if !crate::STORE {
            item(15, crate::voice::tiny::ready(), if crate::voice::tiny::ready() { bi("TinyASR · local backup", "TinyASR · локальный резерв") } else { bi("Enable TinyASR · offline dictation (34 MB)", "Включить TinyASR · диктовка офлайн (34 МБ)") });
            item(16, crate::ocr::ready(), if crate::ocr::ready() { bi("WinOCR · local Cyrillic OCR", "WinOCR · кириллический OCR") } else { bi("Enable WinOCR · Cyrillic OCR (20 MB)", "Включить WinOCR · кириллический OCR (20 МБ)") });
        }
        item(10, pref.spoken, bi("Spoken replies", "Голосовые ответы"));
        item(17, pref.earcons, bi("Earcons · tactile feedback chimes", "Звуки-отклики (Earcons)"));
        item(18, pref.narrate_delta, bi("Narrate screen delta (with spoken replies)", "Озвучивать дельту экрана"));
        if !crate::STORE { item(19, pref.always_on_kws, bi("Always-On wake word (offline, TinyASR)", "Always-On прослушка кодового слова (офлайн)")); }
        item(13, crate::settings::autostart_enabled(), bi("Start with Windows", "Запускать с Windows"));
        div();
        item(11, pref.mic.is_empty(), bi("Microphone · system default", "Микрофон · как в Windows"));
        for (i, (id, label)) in mics.iter().enumerate() { item(100 + i, id == &pref.mic, &label.replace('&', "&&")); }
        item(12, false, bi("Microphone privacy…", "Доступ к микрофону…"));
        div();
        let cw = pref.control_word_display().to_owned();
        item(21, pref.hotkey_mode == 1, &format!("{} («{cw}» → {})", bi("Start dictation directly", "Сразу диктовка"), bi("control", "управление")));
        item(22, pref.hotkey_mode == 2, bi("Start voice control directly", "Сразу управление"));
        item(20, pref.hotkey_mode == 0, bi("Ask: Control or dictation?", "Спрашивать: Управление или диктовка?"));
        div();
        item(30, cw.eq_ignore_ascii_case(crate::settings::DEFAULT_CONTROL_WORD), bi("«Ракомакафо» (default)", "Сбросить на «Ракомакафо»"));
        item(31, cw.to_lowercase() == "управление", bi("«Управление»", "«Управление»"));
        item(32, false, bi("Edit control word…", "Изменить кодовое слово…"));
        div();
        for c in [Choice::CtrlWin, Choice::CtrlAltD, Choice::Off] { item(c as usize, c == ACTIVE.get(), c.label()); }
        if allowed(pref.custom_key) { item(4, ACTIVE.get() == Choice::Custom, &key_name(pref.custom_key)); }
        item(33, false, bi("Record shortcut…", "Задать свою клавишу…"));
        let mut rect = RECT::default();
        let _ = GetWindowRect(child(hwnd, PREF_MODE), &mut rect);
        let result = TrackPopupMenu(menu, TPM_RETURNCMD | TPM_NONOTIFY, rect.left, rect.bottom, None, hwnd, None).0;
        let _ = DestroyMenu(menu);
        if result == 0 { return; }
        match result {
            15 => {
                if MODE.get() != Mode::Idle { return status(hwnd, bi("Stop the session first.", "Сначала остановите сеанс."), true); }
                if !crate::voice::tiny::ready() { return start(hwnd, Mode::Download, "::tiny".into()); }
                let mut a = crate::settings::audio(); a.tiny_speech = false;
                if let Err(e) = crate::settings::save_audio(&a) { return status(hwnd, &e, true); }
                setup::labels(hwnd); return status(hwnd, bi("TinyASR disabled", "TinyASR отключён"), false);
            }
            16 => {
                if MODE.get() != Mode::Idle { return status(hwnd, bi("Stop the session first.", "Сначала остановите сеанс."), true); }
                if !crate::ocr::ready() { return start(hwnd, Mode::Download, "::winocr".into()); }
                let mut a = crate::settings::audio(); a.win_ocr = false;
                if let Err(e) = crate::settings::save_audio(&a) { return status(hwnd, &e, true); }
                return status(hwnd, bi("WinOCR disabled", "WinOCR отключён"), false);
            }
            14 => {
                if MODE.get() != Mode::Idle { return status(hwnd, bi("Stop the session first.", "Сначала остановите сеанс."), true); }
                if !pref.google_speech { setup::authorize(hwnd); return; }
                let mut a = crate::settings::audio(); a.google_speech = false;
                if let Err(e) = crate::settings::save_audio(&a) { return status(hwnd, &e, true); }
                crate::feedback::quiet(); setup::labels(hwnd);
                return status(hwnd, bi("Cloud speech disabled", "Передача речи отключена"), false);
            }
            17 | 18 | 19 => {
                if result == 19 && !crate::voice::tiny::ready() && !pref.always_on_kws {
                    return status(hwnd, bi("Enable TinyASR first for offline Always-On wake word.", "Сначала включите TinyASR для офлайн-прослушки Always-On."), true);
                }
                let mut a = crate::settings::audio();
                if result == 17 { a.earcons = !a.earcons; } else if result == 18 { a.narrate_delta = !a.narrate_delta; } else { a.always_on_kws = !a.always_on_kws; }
                if let Err(e) = crate::settings::save_audio(&a) { return status(hwnd, &e, true); }
                if result == 17 && a.earcons { crate::feedback::earcon(crate::feedback::Earcon::Start); }
                if result == 19 { super::sync_kws(hwnd); }
                return status(hwnd, bi("Preference updated.", "Настройка обновлена."), false);
            }
            33 => return edit(hwnd, true),
            12 => return setup::privacy(hwnd),
            13 => {
                let next = !crate::settings::autostart_enabled();
                return match crate::settings::set_autostart(next) {
                    Ok(()) => status(hwnd, if next { bi("Autostart enabled.", "Автозапуск с Windows включён.") } else { bi("Autostart disabled.", "Автозапуск с Windows выключен.") }, false),
                    Err(e) => status(hwnd, &e, true),
                };
            }
            20..=22 => {
                let mut p = crate::settings::audio();
                p.hotkey_mode = (result - 20) as u8; p.hotkey_mode_set = true;
                if let Err(e) = crate::settings::save_audio(&p) { return status(hwnd, &e, true); }
                return status(hwnd, bi("Shortcut action saved.", "Действие клавиши сохранено."), false);
            }
            30 => return apply_ui_setting(hwnd, Setting::ControlWord(crate::settings::DEFAULT_CONTROL_WORD.into())),
            31 => return apply_ui_setting(hwnd, Setting::ControlWord("Управление".into())),
            32 => return edit(hwnd, false),
            10 => return apply_ui_setting(hwnd, Setting::Spoken(!pref.spoken)),
            11 => return apply_ui_setting(hwnd, Setting::MicrophoneDevice(String::new())),
            id if id >= 100 => {
                if let Some((dev, _)) = mics.get((id - 100) as usize) { apply_ui_setting(hwnd, Setting::MicrophoneDevice(dev.clone())); }
                return;
            }
            _ => Choice::decode(result as u8),
        }
    };
    show_setting_result(hwnd, save_setting(hwnd, choice));
}

pub(super) fn select_setting(hwnd: HWND, shortcut: crate::settings_cmd::Shortcut) -> Result<String, String> {
    use crate::settings_cmd::Shortcut::{CtrlWin, CtrlAltD, Off};
    save_setting(hwnd, match shortcut { CtrlWin => Choice::CtrlWin, CtrlAltD => Choice::CtrlAltD, Off => Choice::Off })
}
fn save_setting(hwnd: HWND, choice: Choice) -> Result<String, String> {
    apply(hwnd, choice, true)?;
    set(child(hwnd, PREF_MODE), &caption());
    let msg = if choice == Choice::Off { bi("Dictation shortcut off.", "Горячая клавиша диктовки выключена.") }
        else { bi("Press once to start dictating, again to stop.", "Нажмите один раз для диктовки, ещё раз для остановки.") };
    crate::settings_cmd::confirm(msg, crate::settings::audio().spoken)
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn chord_sync_and_custom_bindings_are_exact() {
        for k in [27, 0x41, 0x35, 0x21b, 0x4041] { assert!(!allowed(k)); }
        for k in [112, 135, 163, 165, 145, 19, 45, 20, 0x120, 0x644, 0x85a] { assert!(allowed(k)); }
        let mut s = Custom::default();
        for k in [162, 160, 68, 68] { assert_eq!(s.update(k, true, 0x644).1, 0); }
        assert_eq!(s.update(68, false, 0x644), (true, 0x644));
        let mut c = Chord::default();
        assert_eq!(c.transition(VK_LCONTROL.0.into(), true, 0), (false, None));
        assert_eq!(c.transition(VK_D.0.into(), true, 0), (false, None));
        c.sync_mods(0);
        assert_eq!(c.transition(VK_LWIN.0.into(), true, 0), (false, None));
        assert_eq!(c.transition(VK_LWIN.0.into(), false, 0), (false, None));
        assert_eq!(c.transition(VK_LCONTROL.0.into(), true, 0), (false, None));
        assert_eq!(c.transition(VK_LWIN.0.into(), true, 0), (false, None));
        assert_eq!(c.transition(VK_LCONTROL.0.into(), false, 0), (false, None));
        assert_eq!(c.transition(VK_LWIN.0.into(), false, 0), (true, Some(VK_LWIN)));
    }
}
