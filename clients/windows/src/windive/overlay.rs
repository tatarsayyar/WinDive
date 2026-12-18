//! A click-through indicator on its own window thread. If capture exclusion
//! or the active window cannot be verified, never present the layer.
use freefall_windows::win::{monitor::user_input_count, probe};
use std::{
    cell::RefCell,
    sync::{OnceLock, mpsc},
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::Gdi::*,
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            HiDpi::GetDpiForWindow,
            Input::KeyboardAndMouse::{GetAsyncKeyState, VK_ESCAPE},
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

const KEY: COLORREF = COLORREF(0x00010001);
type BoxPx = [i32; 4];
struct Status {
    owner: isize,
    physical: u64,
    label: String,
    target: Option<BoxPx>,
    at: Instant,
    done: bool,
}
enum Event {
    Show(Status),
    Clear,
}
static CHANNEL: OnceLock<Option<mpsc::Sender<Event>>> = OnceLock::new();
thread_local! {static PAINT:RefCell<Option<(String,Option<BoxPx>)>>=const{RefCell::new(None)};}

pub fn hide() {
    if let Some(Some(tx)) = CHANNEL.get() {
        let _ = tx.send(Event::Clear);
    }
}
pub fn show(owner: isize, label: impl Into<String>, target: Option<BoxPx>) {
    post(owner, label.into(), target, false);
}
pub fn finish(owner: isize, start: Instant) {
    post(
        owner,
        format!("{:.1} с", start.elapsed().as_secs_f64()).replace('.', ","),
        None,
        true,
    );
}
fn post(owner: isize, label: String, target: Option<BoxPx>, done: bool) {
    if owner == 0 || owner != crate::scene::window() {
        return;
    }
    let status = Status {
        owner,
        physical: user_input_count(),
        label,
        target,
        at: Instant::now(),
        done,
    };
    if let Some(tx) = CHANNEL.get_or_init(|| {
        let (tx, rx) = mpsc::channel();
        thread::Builder::new()
            .name("WinDive overlay".into())
            .spawn(move || {
                let _ = run(rx);
            })
            .ok()?;
        Some(tx)
    }) {
        let _ = tx.send(Event::Show(status));
    }
}
pub fn point((x, y): (i32, i32)) -> BoxPx {
    [x - 13, y - 13, x + 14, y + 14]
}
pub fn target(owner: isize, name: &str, bounds: BoxPx, focus: bool) {
    let verb = if focus {
        "Выбираю поле"
    } else {
        "Нажимаю"
    };
    let name: String = name.chars().filter(|c| !c.is_control()).take(22).collect();
    let label = if name.is_empty() {
        format!("{verb}…")
    } else {
        format!("{verb} «{name}»…")
    };
    show(owner, label, Some(bounds));
}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: all paint state and GDI handles are owned by this window thread.
    unsafe {
        match msg {
            WM_NCHITTEST => LRESULT(-1),
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut ps = PAINTSTRUCT::default();
                let dc = BeginPaint(h, &mut ps);
                let mut area = RECT::default();
                let _ = GetClientRect(h, &mut area);
                let bg = CreateSolidBrush(KEY);
                FillRect(dc, &area, bg);
                let _ = DeleteObject(bg.into());
                PAINT.with_borrow(|p| {
                    if let Some((text, rect)) = p {
                        draw(h, dc, area, text, *rect);
                    }
                });
                let _ = EndPaint(h, &ps);
                LRESULT(0)
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }
}
fn draw(hwnd: HWND, dc: HDC, area: RECT, label: &str, rect: Option<BoxPx>) {
    // SAFETY: the DC is borrowed from BeginPaint. Restore selected objects.
    unsafe {
        let black = HBRUSH(GetStockObject(BLACK_BRUSH).0);
        let white = HBRUSH(GetStockObject(WHITE_BRUSH).0);
        let scale = GetDpiForWindow(hwnd).clamp(96, 384) as i32;
        let px = |v: i32| v * scale / 96;
        if let Some([left, top, right, bottom]) = rect {
            let mut r = RECT {
                left,
                top,
                right,
                bottom,
            };
            FrameRect(dc, &r, black);
            if right - left > 3 && bottom - top > 3 {
                r.left += 1;
                r.top += 1;
                r.right -= 1;
                r.bottom -= 1;
                FrameRect(dc, &r, white);
            }
        }
        let font = CreateFontW(
            -px(14),
            0,
            0,
            0,
            600,
            0,
            0,
            0,
            DEFAULT_CHARSET,
            OUT_DEFAULT_PRECIS,
            CLIP_DEFAULT_PRECIS,
            ANTIALIASED_QUALITY,
            0,
            w!("Segoe UI"),
        );
        let old = SelectObject(dc, font.into());
        let mut txt: Vec<u16> = format!("{label}    ·    Esc × 2  Стоп").encode_utf16().collect();
        let mut measured = RECT::default();
        DrawTextW(dc, &mut txt, &mut measured, DT_CALCRECT | DT_SINGLELINE | DT_NOPREFIX);
        let w = (measured.right + px(32)).min(area.right - 8);
        let l = (area.right - w) / 2;
        let y = px(9);
        let h = px(32);
        let brush = SelectObject(dc, black.into());
        let pen = SelectObject(dc, GetStockObject(WHITE_PEN));
        let _ = RoundRect(dc, l, y, l + w, y + h, h, h);
        let _ = SetTextColor(dc, COLORREF(0x00ffffff));
        let _ = SetBkMode(dc, TRANSPARENT);
        let mut bounds = RECT {
            left: l + px(9),
            top: y,
            right: l + w - px(9),
            bottom: y + h,
        };
        DrawTextW(
            dc,
            &mut txt,
            &mut bounds,
            DT_CENTER | DT_SINGLELINE | DT_VCENTER | DT_NOPREFIX | DT_END_ELLIPSIS,
        );
        SelectObject(dc, pen);
        SelectObject(dc, brush);
        SelectObject(dc, old);
        let _ = DeleteObject(font.into());
    }
}

struct Popup(HWND);
impl Drop for Popup {
    fn drop(&mut self) {
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}
pub fn excluded(h: HWND) -> bool {
    let mut value = 0;
    unsafe { GetWindowDisplayAffinity(h, &mut value).is_ok() && value == WDA_EXCLUDEFROMCAPTURE.0 }
}
fn run(rx: mpsc::Receiver<Event>) -> Option<()> {
    // SAFETY: ownerless popup created hidden, only this thread can show it.
    unsafe {
        let class = w!("WinDive.ActionOverlay");
        let instance = GetModuleHandleW(None).ok()?;
        if RegisterClassW(&WNDCLASSW {
            lpfnWndProc: Some(proc),
            hInstance: instance.into(),
            lpszClassName: class,
            ..Default::default()
        }) == 0
        {
            return None;
        }
        let popup = Popup(
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_TOPMOST | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW,
                class,
                w!("WinDive"),
                WS_POPUP,
                0,
                0,
                1,
                1,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .ok()?,
        );
        let h = popup.0;
        SetWindowDisplayAffinity(h, WDA_EXCLUDEFROMCAPTURE).ok()?;
        if !excluded(h) {
            return None;
        }
        let mut active: Option<Status> = None;
        let mut last = RECT::default();
        loop {
            let mut msg = MSG::default();
            while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                if msg.message == WM_QUIT {
                    return None;
                }
                let _ = DispatchMessageW(&msg);
            }
            let mut repaint = false;
            match rx.recv_timeout(Duration::from_millis(if active.is_some() { 12 } else { 80 })) {
                Ok(Event::Clear) => {
                    let _ = ShowWindow(h, SW_HIDE);
                    active = None;
                }
                Ok(Event::Show(mut s)) => {
                    if s.done
                        && let Some(previous) = active
                            .as_ref()
                            .filter(|p| p.owner == s.owner && p.physical == s.physical)
                    {
                        s.target = previous.target;
                    }
                    active = Some(s);
                    repaint = true;
                }
                Err(mpsc::RecvTimeoutError::Disconnected) => return None,
                Err(_) => (),
            }
            let Some(s) = &active else { continue };
            let age = s.at.elapsed().as_millis();
            let mut r = RECT::default();
            if s.owner != crate::scene::window()
                || s.physical != user_input_count()
                || GetAsyncKeyState(VK_ESCAPE.0 as i32) < 0
                || age >= if s.done { 1200 } else { 16000 }
                || GetWindowRect(probe::hwnd(s.owner), &mut r).is_err()
                || r.right - r.left < 190
                || r.bottom - r.top < 70
                || (r.right - r.left) as i64 * (r.bottom - r.top) as i64 > 40_000_000
                || (!repaint && r != last)
            {
                let _ = ShowWindow(h, SW_HIDE);
                active = None;
                continue;
            }
            if !repaint && (!s.done || age < 960) {
                continue;
            }
            let alpha = if s.done && age >= 960 {
                ((1200 - age) * 255 / 240) as u8
            } else {
                255
            };
            SetLayeredWindowAttributes(h, KEY, alpha, LWA_COLORKEY | LWA_ALPHA).ok()?;
            if repaint {
                if !excluded(h) {
                    return None;
                }
                last = r;
                let [x, y] = [r.left, r.top];
                PAINT.set(Some((
                    s.label.clone(),
                    s.target.map(|[l, t, b, c]| [l - x, t - y, b - x, c - y]),
                )));
                SetWindowPos(
                    h,
                    Some(HWND_TOPMOST),
                    x,
                    y,
                    r.right - x,
                    r.bottom - y,
                    SWP_NOACTIVATE | SWP_SHOWWINDOW,
                )
                .ok()?;
                let _ = InvalidateRect(Some(h), None, false);
                let _ = UpdateWindow(h);
            }
        }
    }
}
