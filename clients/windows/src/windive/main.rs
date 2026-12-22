#![windows_subsystem = "windows"]

mod brain;
mod config;
mod desktop;
mod hotkey;
mod memory;
mod overlay;
mod speech;
mod ui;

use std::{path::PathBuf, sync::atomic::AtomicBool};
pub type R<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;
pub const VERSION: &str = env!("CARGO_PKG_VERSION");
pub static CANCEL: AtomicBool = AtomicBool::new(false);
pub fn wide(s: &str) -> Vec<u16> {
    s.encode_utf16().chain([0]).collect()
}
pub fn root() -> PathBuf {
    PathBuf::from(std::env::var_os("LOCALAPPDATA").expect("LOCALAPPDATA")).join("WinDive")
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Trigger {
    Press,
    Release,
    Dictate,
    Stop,
}

fn main() {
    if std::env::args().nth(1).as_deref() == Some("--version") {
        println!("WinDive {VERSION}");
    }
}

#[cfg(test)]
mod tests {
    #[test]
    fn unicode_terminated() {
        assert_eq!(super::wide("Я🦀"), [1071, 55358, 56704, 0]);
    }
}
