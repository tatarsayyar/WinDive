//! Test-only scratch space and exact libtest subprocesses.
use std::{
    env, fs, io,
    path::{Path, PathBuf},
    process::Command,
};
use windows::{Win32::System::Com::CoCreateGuid, core::w};

pub(crate) struct Scratch(PathBuf);
impl Scratch {
    pub(crate) fn new() -> Self {
        let id = unsafe { CoCreateGuid().unwrap() };
        let path = std::path::absolute(env::temp_dir())
            .unwrap()
            .join(format!("WinDive-test-{id:?}"));
        fs::create_dir(&path).unwrap();
        Self(path)
    }

    pub(crate) fn path(&self) -> &Path {
        &self.0
    }
}
impl Drop for Scratch {
    fn drop(&mut self) {
        let cleaned = fs::remove_dir_all(&self.0);
        if !std::thread::panicking() {
            cleaned.expect("remove test scratch directory");
        }
    }
}

// Only the outer invocation owns the scratch and may publish its artifacts.
// The inner invocation runs the original assertions and exposes failures via libtest.
pub(crate) fn run(name: &str, exercise: impl FnOnce(&Path)) -> Option<Scratch> {
    const CHILD: &str = "WINDIVE_TEST_CHILD_SCRATCH";
    const PASSED: &str = "passed";
    let args = ["--exact", name, "--nocapture", "--test-threads=1"];
    if env::args_os().skip(1).eq(args)
        && let Some(root) = env::var_os(CHILD)
    {
        let root = Path::new(&root);
        assert!(root.is_absolute());
        let profile = root.join("empty");
        assert_eq!(env::var_os("LOCALAPPDATA").unwrap(), profile);
        assert_eq!(
            fs::symlink_metadata(&profile).unwrap_err().kind(),
            io::ErrorKind::NotFound
        );
        exercise(root);
        fs::File::create_new(root.join(PASSED)).unwrap();
        return None;
    }

    let scratch = Scratch::new();
    let output = Command::new(env::current_exe().unwrap())
        .args(args)
        .env(CHILD, scratch.path())
        .env("LOCALAPPDATA", scratch.path().join("empty"))
        .output()
        .expect("launch isolated test executable");
    assert!(
        output.status.success() && scratch.path().join(PASSED).is_file(),
        "{name} did not pass in its subprocess ({}):\n{}{}",
        output.status,
        String::from_utf8_lossy(&output.stdout),
        String::from_utf8_lossy(&output.stderr)
    );
    Some(scratch)
}

type Handle = *mut std::ffi::c_void;
#[link(name = "user32")]
unsafe extern "system" {
    fn CreateWindowStationW(name: *const u16, flags: u32, access: u32, attr: Handle) -> Handle;
    fn GetProcessWindowStation() -> Handle;
    fn SetProcessWindowStation(station: Handle) -> i32;
    fn CreateDesktopW(name: *const u16, dev: Handle, mode: Handle, flags: u32, access: u32, attr: Handle) -> Handle;
    fn SetThreadDesktop(desk: Handle) -> i32;
}

// Run native UIA on the process station, but never on its input desktop.
pub(crate) fn enter_private_desktop() {
    let id = unsafe { CoCreateGuid().unwrap() };
    let name: Vec<_> = format!("WinDive.Test.{id:?}").encode_utf16().chain([0]).collect();
    unsafe {
        let nil = std::ptr::null_mut();
        let desk = CreateDesktopW(name.as_ptr(), nil, nil, 0, 0x000F01FF, nil);
        assert!(!desk.is_null(), "create private UI desktop");
        assert_ne!(SetThreadDesktop(desk), 0, "attach to private UI desktop");
    }
}

pub(crate) struct PrivateStation(Handle);
impl PrivateStation {
    // Call only from an exact-test subprocess, before creating windows or using
    // the clipboard. Win32 reclaims the station and desktop handles at exit.
    pub(crate) fn enter() -> Self {
        unsafe {
            let old = GetProcessWindowStation();
            let id = CoCreateGuid().unwrap();
            let name: Vec<_> = format!("WinDive.Test.{id:?}").encode_utf16().chain([0]).collect();
            let nil = std::ptr::null_mut();
            // CWF_CREATE_ONLY: never open an existing station.
            let station = CreateWindowStationW(name.as_ptr(), 1, 0x000F037F, nil);
            assert!(!station.is_null() && station != old, "create a private window station");
            assert_ne!(SetProcessWindowStation(station), 0, "attach to private station");
            let desk = CreateDesktopW(w!("Test").as_ptr(), nil, nil, 0, 0x000F01FF, nil);
            assert!(!desk.is_null(), "create a private desktop");
            assert_ne!(SetThreadDesktop(desk), 0, "attach to private desktop");
            Self(station)
        }
    }

    pub(crate) fn assert_attached(&self) {
        assert_eq!(unsafe { GetProcessWindowStation() }, self.0);
    }
}
