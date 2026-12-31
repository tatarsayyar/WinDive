//! Clipboard fallback for utterances outside editable controls. Never keeps history.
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
        unsafe {
            let data = Self(GlobalAlloc(2, bytes.len()));
            if data.0.is_null() { return Err(()); }
            let ptr = GlobalLock(data.0).cast::<u8>();
            if ptr.is_null() { return Err(()); }
            ptr.copy_from_nonoverlapping(bytes.as_ptr(), bytes.len());
            GlobalUnlock(data.0);
            Ok(data)
        }
    }
    fn publish(mut self, fmt: u32) -> Result<(), ()> {
        if unsafe { SetClipboardData(fmt, self.0) }.is_null() { return Err(()); }
        self.0 = null_mut();
        Ok(())
    }
}
impl Drop for Block { fn drop(&mut self) { if !self.0.is_null() { unsafe { GlobalFree(self.0); } } } }
struct Open;
impl Drop for Open { fn drop(&mut self) { unsafe { CloseClipboard(); } } }

fn write(text: &str) -> Result<(), ()> {
    use windows::{Win32::UI::WindowsAndMessaging::*, core::w};
    unsafe {
        let owner = CreateWindowExW(Default::default(), w!("STATIC"), None, WS_CHILD, 0, 0, 0, 0, Some(HWND_MESSAGE), None, None, None).map_err(|_| ())?;
        let res = write_to(owner, text);
        let _ = DestroyWindow(owner);
        res
    }
}
fn write_to(owner: windows::Win32::Foundation::HWND, text: &str) -> Result<(), ()> {
    use windows::{Win32::UI::WindowsAndMessaging::GetWindowThreadProcessId, core::w};
    let mut bytes: Vec<u8> = text.encode_utf16().chain(Some(0)).flat_map(u16::to_le_bytes).collect();
    let content = Block::allocate(&bytes);
    bytes.fill(0);
    let (content, marker) = (content?, Block::allocate(&0u32.to_ne_bytes())?);
    unsafe {
        let mut pid = 0;
        GetWindowThreadProcessId(owner, Some(&mut pid));
        if pid != std::process::id() { return Err(()); }
        let exclude = RegisterClipboardFormatW(w!("ExcludeClipboardContentFromMonitorProcessing").as_ptr());
        if exclude == 0 { return Err(()); }
        for attempt in 0..10 {
            if OpenClipboard(owner.0) != 0 {
                let _open = Open;
                if EmptyClipboard() == 0 { return Err(()); }
                marker.publish(exclude)?;
                return content.publish(13);
            }
            if attempt != 9 { std::thread::sleep(std::time::Duration::from_millis(12)); }
        }
    }
    Err(())
}

pub(crate) fn copy_text(text: &str) -> Result<(), String> {
    if text.trim().is_empty() { return Err("Empty text.".into()); }
    write(text).map_err(|_| crate::i18n::bi("Could not copy to clipboard. Clipboard unavailable.", "Не удалось скопировать. Буфер обмена недоступен.").into())
}

#[derive(Default)]
pub(super) struct Pending(String);
impl Pending {
    pub fn active(&self) -> bool { !self.0.is_empty() }
    pub fn append(&mut self, phrase: &str) -> Result<(), String> {
        let phrase = phrase.trim();
        if phrase.is_empty() || phrase.chars().any(char::is_control) { return Err("Фраза не помещена в буфер.".into()); }
        let space = self.active() && !phrase.starts_with([',', '.', ':', ';', '?', '!', ')', '»']);
        let old = self.0.len();
        if phrase.len() > 262144usize.saturating_sub(old + usize::from(space)) { return Err("Фраза не помещена в буфер.".into()); }
        if space { self.0.push(' '); }
        self.0.push_str(phrase);
        if crate::drive::private_text(&self.0) { self.0.truncate(old); return Err("Конфиденциальный текст не копируется.".into()); }
        Ok(())
    }
    pub fn publish(&self) -> Result<(), String> {
        if !self.active() { return Ok(()); }
        write(&self.0).map_err(|_| crate::i18n::bi("Could not copy dictation. Clipboard unavailable.", "Не удалось скопировать диктовку. Буфер обмена недоступен.").into())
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
