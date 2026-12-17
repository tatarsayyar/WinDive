//! Use the icon frame matching each Win32 surface, including fractional scales.
use super::*;

struct Icon(HICON);
impl Drop for Icon {
    fn drop(&mut self) {
        // No LR_SHARED. This module owns every handle returned by LoadImageW.
        unsafe {
            let _ = DestroyIcon(self.0);
        }
    }
}
struct Set {
    small: Icon,
    large: Icon,
    header: Icon,
}
struct Pair {
    normal: Set,
    live: Set,
}

thread_local! {
    static HANDLES: RefCell<Option<Pair>> = const { RefCell::new(None) };
}

fn load(id: usize, size: i32) -> windows::core::Result<Icon> {
    unsafe {
        let instance = GetModuleHandleW(None)?;
        let h = LoadImageW(
            Some(instance.into()),
            PCWSTR(std::ptr::without_provenance(id)),
            IMAGE_ICON,
            size,
            size,
            IMAGE_FLAGS(0),
        )?;
        Ok(Icon(HICON(h.0)))
    }
}
impl Set {
    fn new(id: usize, dpi: u32) -> windows::core::Result<Self> {
        Ok(Self {
            small: load(id, unsafe { GetSystemMetricsForDpi(SM_CXSMICON, dpi) }.max(16))?,
            large: load(id, unsafe { GetSystemMetricsForDpi(SM_CXICON, dpi) }.max(32))?,
            header: load(id, px(40))?,
        })
    }
}

pub(super) fn reload(hwnd: HWND) {
    let dpi = unsafe { GetDpiForWindow(hwnd) }.max(96);
    if let (Ok(normal), Ok(live)) = (Set::new(1, dpi), Set::new(2, dpi)) {
        let old = HANDLES.replace(Some(Pair { normal, live }));
        apply(hwnd);
        drop(old);
    }
}
pub(super) fn apply(hwnd: HWND) {
    let icons = HANDLES.with_borrow(|p| {
        p.as_ref().map(|pair| {
            let set = if MODE.get() == Mode::Live {
                &pair.live
            } else {
                &pair.normal
            };
            (set.small.0, set.large.0)
        })
    });
    if let Some((small, large)) = icons {
        unsafe {
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_SMALL as usize)),
                Some(LPARAM(small.0 as isize)),
            );
            SendMessageW(
                hwnd,
                WM_SETICON,
                Some(WPARAM(ICON_BIG as usize)),
                Some(LPARAM(large.0 as isize)),
            );
        }
        tray::set_icon(small);
    }
}
pub(super) fn header() -> Option<HICON> {
    HANDLES.with_borrow(|p| {
        p.as_ref().map(|pair| {
            if MODE.get() == Mode::Live {
                pair.live.header.0
            } else {
                pair.normal.header.0
            }
        })
    })
}
pub(super) fn release() {
    HANDLES.replace(None);
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn embedded_frames_match_native_sizes() {
        for id in 1..=2 {
            for size in [16, 20, 24, 28, 32, 40, 48, 50, 56, 60, 64, 80, 96] {
                let icon = load(id, size).unwrap();
                unsafe {
                    let mut info = ICONINFO::default();
                    GetIconInfo(icon.0, &mut info).unwrap();
                    let mut bitmap = BITMAP::default();
                    let count = GetObjectW(
                        info.hbmColor.into(),
                        size_of::<BITMAP>() as i32,
                        Some((&mut bitmap as *mut BITMAP).cast()),
                    );
                    let _ = DeleteObject(info.hbmMask.into());
                    let _ = DeleteObject(info.hbmColor.into());
                    assert!(count > 0);
                    assert_eq!((bitmap.bmWidth, bitmap.bmHeight), (size, size));
                }
            }
        }
    }
}
