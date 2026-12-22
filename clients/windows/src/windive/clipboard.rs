//! A fallback for an utterance that started outside an editable control.
//! The normal input path never touches the clipboard. Do not keep a history.
use std::{ffi::c_void, ptr::null_mut};
type Handle = *mut c_void;
#[link(name = "user32")]
unsafe extern "system" {
    fn OpenClipboard(hwnd: Handle) -> i32;
    fn CloseClipboard() -> i32;
    fn EmptyClipboard() -> i32;
    fn SetClipboardData(format: u32, memory: Handle) -> Handle;
    fn RegisterClipboardFormatW(name: *const u16) -> u32;
}
#[link(name = "kernel32")]
unsafe extern "system" {
    fn GlobalAlloc(flags: u32, size: usize) -> Handle;
    fn GlobalLock(memory: Handle) -> Handle;
    fn GlobalUnlock(memory: Handle) -> i32;
    fn GlobalFree(memory: Handle) -> Handle;
}
struct Block(Handle);
impl Block {
    fn allocate(bytes: &[u8]) -> Result<Self, ()> {
        // GMEM_MOVEABLE. Ownership changes only on successful SetClipboardData.
        unsafe {
            let data = Self(GlobalAlloc(2, bytes.len()));
            if data.0.is_null() {
                return Err(());
            }
            let ptr = GlobalLock(data.0).cast::<u8>();
            if ptr.is_null() {
                return Err(());
            }
            ptr.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
            GlobalUnlock(data.0);
            Ok(data)
        }
    }
    fn publish(mut self, fmt: u32) -> Result<(), ()> {
        if unsafe { SetClipboardData(fmt, self.0) }.is_null() {
            return Err(());
        }
        self.0 = null_mut();
        Ok(())
    }
}
impl Drop for Block {
    fn drop(&mut self) {
        if !self.0.is_null() {
            unsafe {
                GlobalFree(self.0);
            }
        }
    }
}
struct Open;
impl Drop for Open {
    fn drop(&mut self) {
        unsafe {
            CloseClipboard();
        }
    }
}
fn write(text: &str) -> Result<(), ()> {
    use windows::{Win32::UI::WindowsAndMessaging::*, core::w};
    // Clipboard ownership belongs to the publishing thread, even during
    // Explorer restart or before a tray icon has been registered.
    unsafe {
        let owner = CreateWindowExW(
            Default::default(),
            w!("STATIC"),
            None,
            WS_CHILD,
            0,
            0,
            0,
            0,
            Some(HWND_MESSAGE),
            None,
            None,
            None,
        )
        .map_err(|_| ())?;
        let result = write_to(owner, text);
        let _ = DestroyWindow(owner);
        result
    }
}
fn write_to(owner: windows::Win32::Foundation::HWND, text: &str) -> Result<(), ()> {
    use windows::{Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId, core::w};
    let mut bytes: Vec<u8> = text.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect();
    let content = Block::allocate(&bytes);
    bytes.fill(0);
    let content = content?;
    let marker = Block::allocate(&0u32.to_ne_bytes())?;
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(owner, Some(&mut pid));
        if pid != std::process::id() {
            return Err(());
        }
        let exclude = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing").as_ptr());
        if exclude == 0 {
            return Err(());
        }
        for attempt in 0..10 {
            if OpenClipboard(owner.0) != 0 {
                let _open = Open;
                if EmptyClipboard() == 0 {
                    return Err(());
                }
                marker.publish(exclude)?;
                return content.publish(13); // CF_UNICODETEXT
            }
            if attempt != 9 {
                std::thread::sleep(std::time::Duration::from_millis(12));
            }
        }
    }
    Err(())
}

#[derive(Default)]
pub(super) struct Pending(String);
impl Pending {
    pub fn active(&self) -> bool {
        !self.0.is_empty()
    }
    pub fn append(&mut self, phrase: &str) -> Result<(), String> {
        let phrase = phrase.trim();
        if phrase.is_empty() || phrase.chars().any(char::is_control) {
            return Err("Фраза не помещена в буфер.".into());
        }
        let space = self.active() && !phrase.starts_with([',', '.', ':', ';', '?', '!', ')', '»']);
        let old = self.0.len();
        if phrase.len() > 262144usize.saturating_sub(old + usize::from(space)) {
            return Err("Фраза не помещена в буфер.".into());
        }
        if space {
            self.0.push(' ');
        }
        self.0.push_str(phrase);
        if crate::drive::private_text(&self.0) {
            self.0.truncate(old);
            return Err("Конфиденциальный текст не копируется.".into());
        }
        Ok(())
    }
    pub fn publish(&self) -> Result<(), String> {
        if !self.active() {
            return Ok(());
        }
        write(&self.0).map_err(|_| {
            crate::i18n::bi(
                "Could not copy dictation. Clipboard unavailable.",
                "Не удалось скопировать диктовку. Буфер обмена недоступен.",
            )
            .into()
        })
    }
}
#[test]
fn combine_only_pending_phrases_and_reject_secrets() {
    let mut s = Pending::default();
    assert!(!s.active());
    s.append("Первая фраза.").unwrap();
    s.append("Вторая фраза").unwrap();
    s.append("!").unwrap();
    assert!(s.append("мой пароль").is_err());
    assert_eq!(s.0, "Первая фраза. Вторая фраза!");
}

#[cfg(test)]
#[path = "test_isolation.rs"]
pub(crate) mod test_isolation;

#[test]
fn private_station_paste() {
    test_isolation::run("clipboard::private_station_paste", |_| exercise_private_station_paste());
}

// Clipboard operations are confined to a private, non-interactive station.
#[cfg(test)]
fn exercise_private_station_paste() {
    use windows::{
        Win32::UI::WindowsAndMessaging::*,
        core::{PCWSTR, w},
    };
    #[link(name = "user32")]
    unsafe extern "system" {
        fn GetClipboardSequenceNumber() -> u32;
        fn IsClipboardFormatAvailable(format: u32) -> i32;
    }
    let station = test_isolation::PrivateStation::enter();
    unsafe {
        let edit = CreateWindowExW(
            WINDOW_EX_STYLE(0),
            w!("EDIT"),
            PCWSTR::null(),
            WS_POPUP,
            0,
            0,
            320,
            25,
            None,
            None,
            None,
            None,
        )
        .unwrap();
        station.assert_attached();
        let mut p = Pending::default();
        p.append("Проверка").unwrap();
        p.append("двух фраз.").unwrap();
        p.publish().unwrap();
        let exclude = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing").as_ptr());
        assert_ne!(exclude, 0);
        assert_ne!(IsClipboardFormatAvailable(exclude), 0);
        // Neither cancellation nor an empty publish may replace foreign data.
        let sequence = GetClipboardSequenceNumber();
        let mut session = crate::duplex::Session::default();
        session.clipboard.append("Открой блокнот и напиши стоп.").unwrap();
        session.cancel();
        session.clipboard.publish().unwrap();
        assert_eq!(GetClipboardSequenceNumber(), sequence);
        SendMessageW(edit, WM_PASTE, None, None);
        let mut text = [0u16; 64];
        let n = GetWindowTextW(edit, &mut text);
        assert!(String::from_utf16_lossy(&text[..n as usize]) == "Проверка двух фраз.");
        DestroyWindow(edit).unwrap();
    }
}

#[test]
#[ignore = "requires an explicitly bound non-editable window and a synthetic Russian WAV"]
fn recognized_speech_without_caret() {
    use std::{
        sync::{Arc, atomic::AtomicBool},
        time::Instant,
    };
    use windows::Win32::UI::WindowsAndMessaging::GetForegroundWindow;
    let target = std::env::var("WD_NONEDIT").unwrap().parse::<isize>().unwrap();
    let assert_bound = || assert!(target != 0 && unsafe { GetForegroundWindow() }.0 as isize == target);
    assert_bound();
    let path = std::env::var_os("WD_NONEDIT_WAV").unwrap();
    let pack = crate::settings::load().speech;
    let stop = Arc::new(AtomicBool::new(false));
    let mut engine = crate::drive::Drive::new(stop.clone()).unwrap();
    engine.local_only = true;
    let mut session = crate::duplex::Session::default();
    let begin = Instant::now();
    crate::voice::replay_dictation(std::path::Path::new(&pack), &[path], &stop, |_, text, end, origin| {
        assert_bound();
        assert!(text == "Подсказки скрыты.");
        let mut origin = origin.unwrap();
        origin.hotkey = true;
        assert!(origin.valid());
        engine.origin = Some(origin);
        session.dictate(&mut engine, text, end, begin)
    })
    .unwrap();
    assert!(session.clipboard.0 == "Подсказки скрыты." && !engine.sent_text);
    session.cancel();
    assert!(!session.clipboard.active());
}
