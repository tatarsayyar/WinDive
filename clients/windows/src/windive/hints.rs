//! Short-lived, local GDI overlays. The target keeps both keyboard and mouse input.
//! Coordinates are physical screen edges (also valid left of the primary display).
use std::{
    cell::{Cell, OnceCell},
    sync::{
        Arc, Mutex, OnceLock,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    thread,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{COLORREF, HWND, LPARAM, LRESULT, RECT, WPARAM},
        Graphics::{Dwm::DwmFlush, Gdi::*},
        System::LibraryLoader::GetModuleHandleW,
        UI::{
            Accessibility::{HWINEVENTHOOK, SetWinEventHook, UnhookWinEvent},
            HiDpi::GetDpiForWindow,
            WindowsAndMessaging::*,
        },
    },
    core::w,
};

type BoxPx = [i32; 4];
const KEY: COLORREF = COLORREF(0x00010001);
const RED: COLORREF = COLORREF(0x00302ae8);
const INK: COLORREF = COLORREF(0x00151212);
const MAX_HINTS: usize = 99;
const LIFETIME: Duration = Duration::from_secs(12);
const LOST: &str = "Окно изменилось. Покажите подсказки заново.";

struct Layer {
    origin: BoxPx,
    items: Vec<(usize, BoxPx)>,
    numbered: bool,
    grid: bool,
}

impl Layer {
    fn layout(rects: &[BoxPx], screen: BoxPx, numbered: bool, grid: bool) -> Result<Self, String> {
        if rects.is_empty() || rects.len() > MAX_HINTS || (grid && rects.len() != 9) {
            return Err("Для подсказок нужны видимые элементы, для сетки — девять ячеек.".into());
        }
        let [l, t, r, b] = screen;
        let mut origin = [r, b, l, t];
        let mut items = Vec::new();
        for (i, &[left, top, right, bottom]) in rects.iter().enumerate() {
            let (x, y, end, base) = (left.max(l), top.max(t), right.min(r), bottom.min(b));
            if x >= end || y >= base {
                continue;
            }
            origin[0] = origin[0].min(x.saturating_sub(36).max(l));
            origin[1] = origin[1].min(y.saturating_sub(28).max(t));
            origin[2] = origin[2].max(end.saturating_add(36).min(r));
            origin[3] = origin[3].max(base.saturating_add(28).min(b));
            // A clipped/off-screen sibling must not renumber a subsequent command.
            items.push((i + 1, [x, y, end, base]));
        }
        let width = i64::from(origin[2]) - i64::from(origin[0]);
        let height = i64::from(origin[3]) - i64::from(origin[1]);
        if items.is_empty() || width.saturating_mul(height) > 40_000_000 {
            return Err("Нет видимой области. Выберите одно окно.".into());
        }
        Ok(Self {
            origin,
            items,
            numbered: numbered || grid,
            grid,
        })
    }

    // A zoomed grid can have cells smaller than the system's normal badge at
    // 150–400% scaling. Scale the numeral too, keeping its centre in the cell.
    fn label_size(&self, dpi: i32) -> (i32, i32, i32) {
        let px = |v: i32| (v * dpi + 48) / 96;
        if !self.grid {
            return (px(26), px(21), px(14));
        }
        let (w, h) = self.items.iter().fold((px(34), px(30)), |(w, h), (_, [l, t, r, b])| {
            (w.min(r - l), h.min(b - t))
        });
        (w, h, px(19).min((h - 2).max(1)).min(w))
    }

    fn paint(&self, h: HWND, dc: HDC, area: RECT) {
        // SAFETY: all GDI objects are used only within the current WM_PAINT.
        unsafe {
            let blank = CreateSolidBrush(KEY);
            let red = CreateSolidBrush(RED);
            let dark = CreateSolidBrush(INK);
            let mut success = !dark.is_invalid() && !red.is_invalid() && !blank.is_invalid();
            let mut probe = None;
            FillRect(dc, &area, blank);
            let dpi = GetDpiForWindow(h).clamp(96, 384) as i32;
            let px = |v: i32| (v * dpi + 48) / 96;
            let [x, y, right, bottom] = self.origin;
            let local = |[l, t, r, b]: BoxPx| RECT {
                left: l - x,
                top: t - y,
                right: r - x,
                bottom: b - y,
            };
            // Draw all outlines first so that overlapping parents can't cover a badge.
            for &(_, bounds) in &self.items {
                let mut rect = local(bounds);
                for i in 0..=px(if self.grid { 1 } else { 3 }) {
                    if rect.right <= rect.left || rect.bottom <= rect.top {
                        break;
                    }
                    success &= FrameRect(dc, &rect, if i == 0 { dark } else { red }) != 0;
                    if i == 1 {
                        // Dark outside stroke, red inner stroke.
                        probe = Some((x + rect.left - 1, y + rect.top));
                    }
                    rect.left += 1;
                    rect.top += 1;
                    rect.right -= 1;
                    rect.bottom -= 1;
                }
            }
            if self.numbered {
                let (w, h, text_height) = self.label_size(dpi);
                let font = CreateFontW(
                    -text_height,
                    0,
                    0,
                    0,
                    700,
                    0,
                    0,
                    0,
                    DEFAULT_CHARSET,
                    OUT_DEFAULT_PRECIS,
                    CLIP_DEFAULT_PRECIS,
                    CLEARTYPE_QUALITY,
                    0,
                    w!("Segoe UI"),
                );
                let old = SelectObject(dc, font.into());
                SetTextColor(dc, COLORREF(0x00ffffff));
                SetBkMode(dc, TRANSPARENT);
                for &(n, bounds) in &self.items {
                    let rect = local(bounds);
                    let (a, b) = if self.grid {
                        ((rect.left + rect.right - w) / 2, (rect.top + rect.bottom - h) / 2)
                    } else {
                        (rect.left, rect.top)
                    };
                    let left = a.clamp(0, (right - x - w).max(0));
                    let top = b.clamp(0, (bottom - y - h).max(0));
                    let mut badge = RECT {
                        left,
                        top,
                        right: left + w,
                        bottom: top + h,
                    };
                    FillRect(dc, &badge, dark);
                    success &= FrameRect(dc, &badge, red) != 0;
                    // Dark badge fill, red right border.
                    probe = Some((x + badge.right - 2, y + badge.top + 1));
                    let mut num: Vec<_> = n.to_string().encode_utf16().collect();
                    success &= DrawTextW(
                        dc,
                        &mut num,
                        &mut badge,
                        DT_CENTER | DT_VCENTER | DT_SINGLELINE | DT_NOPREFIX,
                    ) > 0;
                }
                SelectObject(dc, old);
                let _ = DeleteObject(font.into());
            }
            for brush in [blank, dark, red] {
                let _ = DeleteObject(brush.into());
            }
            if success {
                PAINTED.set(probe);
            }
        }
    }
}

thread_local! {
    static LAYER: OnceCell<Layer> = const { OnceCell::new() };
    static PAINTED: Cell<Option<(i32,i32)>> = const { Cell::new(None) };
    static STALE: Cell<bool> = const { Cell::new(false) };
    static LIVE: OnceCell<Arc<AtomicBool>> = const { OnceCell::new() };
    static PRESENTED: Cell<Option<(isize, Instant)>> = const { Cell::new(None) };
}

/// Only confirmed presentations count, never the queued request or window creation.
pub fn presented_after(end: Instant) -> Option<Duration> {
    let (window, at) = PRESENTED.get()?;
    let slot = ACTIVE.lock().ok()?;
    let active = slot.as_ref()?;
    if !active.valid(window) || active.shown != Some(at) {
        return None;
    }
    at.checked_duration_since(end)
}

fn near(color: COLORREF, expected: COLORREF) -> bool {
    // Allow reduced colour depth in a remote session. CLR_INVALID cannot pass.
    color.0 <= 0xffffff
        && [0, 8, 16]
            .into_iter()
            .all(|s| ((color.0 >> s) & 255u32).abs_diff((expected.0 >> s) & 255u32) <= 12)
}

fn border_pattern(left: COLORREF, right: COLORREF) -> bool {
    near(left, INK) && near(right, RED)
}

fn composited(x: i32, y: i32) -> bool {
    // SAFETY: read two adjacent border pixels only. Include layered windows. The
    // transient 2x1 bitmap is never encoded, retained, logged or transmitted.
    unsafe {
        let screen = GetDC(None);
        if screen.is_invalid() {
            return false;
        }
        let dc = CreateCompatibleDC(Some(screen));
        let pixel = CreateCompatibleBitmap(screen, 2, 1);
        let result = if !dc.is_invalid() && !pixel.is_invalid() {
            let old = SelectObject(dc, pixel.into());
            let ok = BitBlt(dc, 0, 0, 2, 1, Some(screen), x, y, SRCCOPY | CAPTUREBLT).is_ok()
                && border_pattern(GetPixel(dc, 0, 0), GetPixel(dc, 1, 0));
            SelectObject(dc, old);
            ok
        } else {
            false
        };
        let _ = DeleteObject(pixel.into());
        let _ = DeleteDC(dc);
        ReleaseDC(None, screen);
        result
    }
}

unsafe extern "system" fn invalidate(_: HWINEVENTHOOK, event: u32, _: HWND, object: i32, _: i32, _: u32, _: u32) {
    if object != OBJID_CARET.0
        && matches!(
            event,
            EVENT_OBJECT_HIDE
                | EVENT_OBJECT_DESTROY
                | EVENT_OBJECT_REORDER
                | EVENT_OBJECT_FOCUS
                | EVENT_OBJECT_LOCATIONCHANGE
                | EVENT_OBJECT_SELECTION
                | EVENT_OBJECT_STATECHANGE
                | EVENT_OBJECT_VALUECHANGE
        )
    {
        revoke();
    }
}

fn revoke() {
    STALE.set(true);
    LIVE.with(|cell| {
        if let Some(live) = cell.get() {
            live.store(false, Ordering::Release)
        }
    });
}

unsafe extern "system" fn proc(h: HWND, msg: u32, wp: WPARAM, lp: LPARAM) -> LRESULT {
    // SAFETY: the creating thread owns the popup, paint data and message queue.
    unsafe {
        match msg {
            WM_DESTROY => {
                revoke();
                DefWindowProcW(h, msg, wp, lp)
            }
            WM_NCHITTEST => LRESULT(-1), // HTTRANSPARENT
            WM_MOUSEACTIVATE => LRESULT(MA_NOACTIVATE as isize),
            WM_ERASEBKGND => LRESULT(1),
            WM_PAINT => {
                let mut paint = PAINTSTRUCT::default();
                let dc = BeginPaint(h, &mut paint);
                LAYER.with(|slot| {
                    if let Some(layer) = slot.get() {
                        layer.paint(h, dc, paint.rcPaint);
                    }
                });
                let _ = EndPaint(h, &paint);
                LRESULT(0)
            }
            _ => DefWindowProcW(h, msg, wp, lp),
        }
    }
}

struct Popup(HWND);
impl Drop for Popup {
    fn drop(&mut self) {
        // SAFETY: destructor runs on the creating thread, before its message queue dies.
        unsafe {
            let _ = DestroyWindow(self.0);
        }
    }
}

fn create(source: isize, rects: &[BoxPx], numbered: bool, grid: bool) -> Result<Popup, String> {
    static REGISTERED: OnceLock<bool> = OnceLock::new();
    // SAFETY: the popup has no owner and never activates. WS_EX_TRANSPARENT with
    // WS_EX_LAYERED passes input through *painted* pixels too, across processes.
    unsafe {
        let class = w!("WinDive.Live.Hints");
        let instance = GetModuleHandleW(None).map_err(|e| e.to_string())?;
        if !*REGISTERED.get_or_init(|| {
            RegisterClassW(&WNDCLASSW {
                lpfnWndProc: Some(proc),
                hInstance: instance.into(),
                lpszClassName: class,
                ..Default::default()
            }) != 0
        }) {
            return Err("Не удалось зарегистрировать слой подсказок.".into());
        }
        let x = GetSystemMetrics(SM_XVIRTUALSCREEN);
        let y = GetSystemMetrics(SM_YVIRTUALSCREEN);
        let screen = [
            x,
            y,
            x + GetSystemMetrics(SM_CXVIRTUALSCREEN),
            y + GetSystemMetrics(SM_CYVIRTUALSCREEN),
        ];
        let layer = Layer::layout(rects, screen, numbered, grid)?;
        let [l, t, r, b] = layer.origin;
        LAYER.with(|slot| slot.set(layer)).map_err(|_| LOST)?;
        let popup = Popup(
            CreateWindowExW(
                WS_EX_LAYERED | WS_EX_TRANSPARENT | WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW | WS_EX_TOPMOST,
                class,
                w!("WinDive"),
                WS_POPUP,
                l,
                t,
                r - l,
                b - t,
                None,
                None,
                Some(instance.into()),
                None,
            )
            .map_err(|e| e.to_string())?,
        );
        SetLayeredWindowAttributes(popup.0, KEY, 255, LWA_COLORKEY).map_err(|e| e.to_string())?;
        if source == 0 || GetForegroundWindow().0 as isize != source {
            return Err(LOST.into());
        }
        let _ = ShowWindow(popup.0, SW_SHOWNOACTIVATE);
        let _ = UpdateWindow(popup.0);
        let verify = "Показ подсказки на экране не подтверждён.";
        let (x, y) = PAINTED.get().ok_or(verify)?;
        for _ in 0..3 {
            let _ = DwmFlush();
            if GetForegroundWindow().0 as isize != source {
                return Err(LOST.into());
            }
            if IsWindowVisible(popup.0).as_bool() && composited(x, y) {
                return Ok(popup);
            }
        }
        Err(verify.into())
    }
}

struct Active {
    window: isize,
    visible: Arc<AtomicBool>,
    shown: Option<Instant>,
    cancel: mpsc::Sender<()>,
    closed: mpsc::Receiver<()>,
}
impl Active {
    fn valid(&self, window: isize) -> bool {
        self.window == window
            && window != 0
            && self.visible.load(Ordering::Acquire)
            && self.shown.is_some_and(|t| t.elapsed() < LIFETIME)
    }
}
static ACTIVE: Mutex<Option<Active>> = Mutex::new(None);

/// Fail closed on an in-flight replacement. No window calls or waits under lock.
pub fn visible_for(window: isize) -> bool {
    ACTIVE
        .try_lock()
        .is_ok_and(|state| state.as_ref().is_some_and(|v| v.valid(window)))
}
fn dismiss(current: Option<Active>) {
    if let Some(active) = current {
        active.visible.store(false, Ordering::Release);
        let _ = active.cancel.send(());
        let _ = active.closed.recv_timeout(Duration::from_millis(80));
    }
}

pub fn hide() {
    let old = ACTIVE.lock().unwrap_or_else(|e| e.into_inner()).take();
    dismiss(old);
}

pub fn show(window: isize, rects: Vec<BoxPx>, numbered: bool, grid: bool) -> Result<(), String> {
    let (cancel, stop) = mpsc::channel();
    let (started, ready) = mpsc::channel();
    let (done, closed) = mpsc::channel();
    let token = Arc::new(AtomicBool::new(false));
    let old = {
        let mut slot = ACTIVE.lock().map_err(|_| LOST)?;
        PRESENTED.set(None);
        slot.replace(Active {
            window,
            visible: token.clone(),
            shown: None,
            cancel,
            closed,
        })
    };
    dismiss(old);
    let live = token.clone();
    let spawn = thread::Builder::new()
        .name("WinDive hints".into())
        .spawn(move || {
            let _ = LIVE.with(|cell| cell.set(live.clone()));
            if stop.try_recv().is_ok() {
                return;
            }
            let popup = match create(window, &rects, numbered, grid) {
                Ok(value) => value,
                Err(error) => {
                    let _ = started.send(Err(error));
                    return;
                }
            };
            live.store(true, Ordering::Release);
            if started.send(Ok(Instant::now())).is_err() {
                return;
            }
            let start = Instant::now();
            // SAFETY: dispatch only our worker's messages. Close when the target moves
            // or focus changes, instead of leaving old coordinates over another app.
            unsafe {
                let source = HWND(window as *mut _);
                let mut bounds = RECT::default();
                let mut next = RECT::default();
                let mut msg = MSG::default();
                let owner = freefall_windows::win::probe::owner_of(source).0;
                let hook = (owner != 0).then(|| {
                    SetWinEventHook(
                        EVENT_OBJECT_DESTROY,
                        EVENT_OBJECT_VALUECHANGE,
                        None,
                        Some(invalidate),
                        owner,
                        0,
                        WINEVENT_OUTOFCONTEXT | WINEVENT_SKIPOWNPROCESS,
                    )
                });
                if GetWindowRect(source, &mut bounds).is_ok() {
                    while !STALE.get()
                        && start.elapsed() < LIFETIME
                        && GetForegroundWindow() == source
                        && GetWindowRect(source, &mut next).is_ok()
                        && next == bounds
                    {
                        while PeekMessageW(&mut msg, None, 0, 0, PM_REMOVE).as_bool() {
                            let _ = DispatchMessageW(&msg);
                        }
                        if !matches!(
                            stop.recv_timeout(Duration::from_millis(24)),
                            Err(mpsc::RecvTimeoutError::Timeout)
                        ) {
                            break;
                        }
                    }
                }
                if let Some(hook) = hook.filter(|h| !h.is_invalid()) {
                    let _ = UnhookWinEvent(hook);
                }
            }
            revoke();
            drop(popup);
            let _ = done.send(());
        })
        .map_err(|e| e.to_string());
    let result = spawn.and_then(|_| {
        ready
            .recv_timeout(Duration::from_millis(420))
            .unwrap_or_else(|_| Err("Подсказки не успели открыться.".into()))
    });
    let mut slot = ACTIVE.lock().map_err(|_| LOST)?;
    let Some(active) = slot.as_mut().filter(|v| Arc::ptr_eq(&v.visible, &token)) else {
        return Err(LOST.into());
    };
    match result {
        Ok(at) => {
            active.shown = Some(at);
            if !active.valid(window) {
                return Err(LOST.into());
            }
            // Only the owner may publish proof. A late DWM response from an
            // abandoned popup must never count towards the next command.
            PRESENTED.set(Some((window, at)));
            Ok(())
        }
        Err(e) => {
            let failed = slot.take();
            drop(slot);
            dismiss(failed);
            Err(e)
        }
    }
}
