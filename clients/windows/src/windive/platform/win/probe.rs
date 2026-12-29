//! Window inventory with no reads of window text or credentials.
use windows::{
    Win32::{Foundation::*, Graphics::Dwm::*, System::Threading::*, UI::WindowsAndMessaging::*},
    core::{BOOL, PWSTR},
};
pub fn hwnd(n: isize) -> HWND {
    HWND(n as _)
}
pub fn pid_of(h: HWND) -> u32 {
    let mut id = 0;
    unsafe {
        GetWindowThreadProcessId(h, Some(&mut id));
    }
    id
}
fn query<T>(id: u32, f: impl FnOnce(HANDLE) -> Option<T>) -> Option<T> {
    unsafe {
        let p = OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, false, id).ok()?;
        let result = f(p);
        let _ = CloseHandle(p);
        result
    }
}
pub fn image_path(id: u32) -> Option<String> {
    query(id, |p| unsafe {
        let mut stack = [0u16; 512];
        let mut n = stack.len() as u32;
        if QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(stack.as_mut_ptr()), &mut n).is_ok() {
            return String::from_utf16(&stack[..n as usize]).ok();
        }
        let mut buf = vec![0u16; 32768];
        let mut n = buf.len() as u32;
        QueryFullProcessImageNameW(p, PROCESS_NAME_WIN32, PWSTR(buf.as_mut_ptr()), &mut n).ok()?;
        String::from_utf16(&buf[..n as usize]).ok()
    })
}
pub fn start_time(id: u32) -> Option<u64> {
    query(id, |p| unsafe {
        let mut start = FILETIME::default();
        GetProcessTimes(
            p,
            &mut start,
            &mut FILETIME::default(),
            &mut FILETIME::default(),
            &mut FILETIME::default(),
        )
        .ok()?;
        Some(u64::from(start.dwHighDateTime) << 32 | u64::from(start.dwLowDateTime))
    })
}
pub fn class_name(h: HWND) -> String {
    let mut buf = [0; 256];
    let count = unsafe { GetClassNameW(h, &mut buf) };
    String::from_utf16_lossy(&buf[..count.max(0) as usize])
}
pub struct Window {
    pub hwnd: isize,
    pub pid: u32,
    pub class: String,
    pub visible: bool,
    pub iconic: bool,
    pub tool: bool,
    pub cloaked: bool,
    pub bounds: [i32; 4],
}
impl Window {
    pub fn on_screen(&self) -> bool {
        let [x, y, r, b] = self.bounds;
        self.visible && !self.cloaked && !self.iconic && !self.tool && r > x && b > y
    }
}
unsafe extern "system" fn append(h: HWND, param: LPARAM) -> BOOL {
    unsafe { (*(param.0 as *mut Vec<HWND>)).push(h) };
    BOOL(1)
}
pub fn owner_of(h: HWND) -> (u32, isize) {
    let outer = pid_of(h);
    if class_name(h) == "ApplicationFrameWindow"
        && image_path(outer).is_some_and(|p| p.to_ascii_lowercase().ends_with(r"\applicationframehost.exe"))
    {
        let mut list = Vec::<HWND>::new();
        unsafe {
            let _ = EnumChildWindows(Some(h), Some(append), LPARAM((&mut list as *mut Vec<HWND>) as _));
        }
        let mut cores = list.into_iter().filter(|&c| {
            class_name(c) == "Windows.UI.Core.CoreWindow"
                && pid_of(c) != outer
                && unsafe { IsWindowVisible(c).as_bool() }
        });
        if let Some(child) = cores.next()
            && cores.next().is_none()
        {
            return (pid_of(child), child.0 as _);
        }
    }
    (outer, h.0 as _)
}
pub fn raw_windows() -> Vec<Window> {
    let mut list = Vec::<HWND>::new();
    unsafe {
        let _ = EnumWindows(Some(append), LPARAM((&mut list as *mut Vec<HWND>) as _));
        list.into_iter()
            .map(|h| {
                let visible = IsWindowVisible(h).as_bool();
                if !visible {
                    return Window {
                        hwnd: h.0 as _,
                        pid: pid_of(h),
                        class: String::new(),
                        visible: false,
                        iconic: false,
                        tool: false,
                        cloaked: false,
                        bounds: [0; 4],
                    };
                }
                let mut cloak = 0u32;
                let mut r = RECT::default();
                let _ = DwmGetWindowAttribute(h, DWMWA_CLOAKED, (&mut cloak as *mut u32).cast(), 4);
                if DwmGetWindowAttribute(
                    h,
                    DWMWA_EXTENDED_FRAME_BOUNDS,
                    (&mut r as *mut RECT).cast(),
                    size_of::<RECT>() as _,
                )
                .is_err()
                {
                    let _ = GetWindowRect(h, &mut r);
                }
                Window {
                    hwnd: h.0 as _,
                    pid: pid_of(h),
                    class: class_name(h),
                    visible: true,
                    iconic: IsIconic(h).as_bool(),
                    tool: GetWindowLongW(h, GWL_EXSTYLE) as u32 & WS_EX_TOOLWINDOW.0 != 0,
                    cloaked: cloak != 0,
                    bounds: [r.left, r.top, r.right, r.bottom],
                }
            })
            .collect()
    }
}
#[test]
fn local_process() {
    let id = std::process::id();
    assert!(start_time(id).is_some());
    assert!(image_path(id).is_some());
    assert_eq!(start_time(id), start_time(id));
}
