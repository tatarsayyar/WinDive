//! Physical monitor binding. No D3D device, screenshot, focus change or activation
//! is needed for local UI Automation, numbered labels or the pointer grid.
use super::{Anchor, NO_SCREEN, anchor, select};
use freefall_client_core::protocol::DisplayInfo;
use freefall_windows::win::{ax::LiveControl, probe};
use windows::Win32::{
    Foundation::{LPARAM, RECT},
    Graphics::Gdi::{EnumDisplayMonitors, GetMonitorInfoW, HDC, HMONITOR, MONITORINFO},
    UI::WindowsAndMessaging::MONITORINFOF_PRIMARY,
};
use windows::core::BOOL;

type Rect = [i32; 4];
const UNPLUGGED: &str = "Состав или положение экранов изменилось. Выберите экран заново.";
const OUTSIDE: &str = "Активное окно вне выбранного экрана. Перенесите окно или скажите «Экран авто».";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Display {
    handle: isize,
    rect: Rect,
    primary: bool,
}

impl Display {
    fn bounds(self) -> [f64; 4] {
        let [l, t, r, b] = self.rect.map(f64::from);
        [l, t, r - l, b - t]
    }
}

unsafe extern "system" fn collect(m: HMONITOR, _: HDC, _: *mut RECT, param: LPARAM) -> BOOL {
    // SAFETY: EnumDisplayMonitors is synchronous. Its lparam is the exclusive
    // pointer to the list in layout(). The MONITORINFO buffer is initialized.
    let monitors = unsafe { &mut *(param.0 as *mut Vec<Display>) };
    let mut info = MONITORINFO {
        cbSize: std::mem::size_of::<MONITORINFO>() as u32,
        ..Default::default()
    };
    if !unsafe { GetMonitorInfoW(m, &mut info) }.as_bool() {
        // Enumerating a partial list can silently turn display 3 into display 2.
        monitors.clear();
        return BOOL(0);
    }
    let r = info.rcMonitor;
    monitors.push(Display {
        handle: m.0 as isize,
        rect: [r.left, r.top, r.right, r.bottom],
        primary: info.dwFlags & MONITORINFOF_PRIMARY != 0,
    });
    BOOL(1)
}

fn sort_displays(ds: &mut [Display]) {
    // Match clients/windows/src/win/capture.rs::monitors exactly, including ties.
    ds.sort_by_key(|d| (!d.primary, d.rect[0], d.rect[1]));
}

fn layout() -> Result<Vec<Display>, String> {
    let mut ds = Vec::<Display>::new();
    let param = LPARAM(std::ptr::from_mut(&mut ds) as isize);
    // SAFETY: ds outlives this enumeration; the callback never retains the pointer.
    if !unsafe { EnumDisplayMonitors(None, None, Some(collect), param) }.as_bool()
        || ds.is_empty()
        || ds.iter().filter(|d| d.primary).count() != 1
        || ds
            .iter()
            .any(|d| d.handle == 0 || d.rect[0] >= d.rect[2] || d.rect[1] >= d.rect[3])
    {
        return Err(NO_SCREEN.into());
    }
    #[cfg(feature = "desktop-lab")]
    if crate::lab::SPLIT.load(std::sync::atomic::Ordering::Relaxed) {
        // This fixture partitions only the local selector. No display settings
        // change, and screen coordinates always stay in the real desktop.
        if ds.len() != 1 {
            return Err("Проверка половин рассчитана на один дисплей.".into());
        }
        let mut right = ds[0];
        let mid = right.rect[0].midpoint(right.rect[2]);
        ds[0].rect[2] = mid;
        right.rect[0] = mid;
        right.primary = false;
        right.handle = !right.handle;
        ds.push(right);
    }
    sort_displays(&mut ds);
    Ok(ds)
}

fn intersection(a: Rect, b: Rect) -> Option<Rect> {
    let l = a[0].max(b[0]);
    let t = a[1].max(b[1]);
    let r = a[2].min(b[2]);
    let bottom = a[3].min(b[3]);
    (l < r && t < bottom).then_some([l, t, r, bottom])
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Pinned {
    id: u32,
    device: Display,
}
impl Pinned {
    fn matches(self, displays: &[Display]) -> bool {
        self.id.checked_sub(1).and_then(|i| displays.get(i as usize)) == Some(&self.device)
    }
}

/// The selected monitor is pinned by identity and geometry, not just ordinal.
/// Automatic mode starts afresh at each new command.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Selection(Option<Pinned>);

impl Selection {
    pub fn choose(n: usize) -> Result<Self, String> {
        if n == 0 {
            return Ok(Self::default());
        }
        let displays = layout()?;
        Self::pin(&displays, n)
    }
    fn pin(displays: &[Display], n: usize) -> Result<Self, String> {
        let device = n
            .checked_sub(1)
            .and_then(|i| displays.get(i))
            .copied()
            .ok_or_else(|| format!("Подключено экранов — {}. Укажите доступный номер.", displays.len()))?;
        Ok(Self(Some(Pinned {
            id: u32::try_from(n).map_err(|_| NO_SCREEN)?,
            device,
        })))
    }
    pub fn description(self) -> String {
        match self.0 {
            None => "Автовыбор экрана по активному окну".into(),
            Some(pin) => format!("Выбран экран {}. Управление в пределах активного окна.", pin.id),
        }
    }
    pub fn number(self) -> Result<u32, String> {
        match self.0 {
            None => Ok(0),
            Some(pin) if pin.matches(&layout()?) => Ok(pin.id),
            Some(_) => Err(UNPLUGGED.into()),
        }
    }
    pub(super) fn matches_capture(self, bounds: [f64; 4]) -> bool {
        self.0.is_some_and(|p| p.device.bounds() == bounds)
    }
    pub fn bind(self, window: isize) -> Result<View, String> {
        let owner = anchor(probe::hwnd(window))?;
        let displays = layout()?;
        self.bind_to(window, owner, &displays)
    }
    fn bind_to(self, window: isize, owner: Anchor, displays: &[Display]) -> Result<View, String> {
        let pin = if let Some(pin) = self.0 {
            if !pin.matches(displays) {
                return Err(UNPLUGGED.into());
            }
            pin
        } else {
            let list = displays
                .iter()
                .enumerate()
                .map(|(i, d)| {
                    let [x, y, w, h] = d.bounds();
                    DisplayInfo {
                        id: (i + 1) as u32,
                        origin: [x, y],
                        width_pt: w,
                        height_pt: h,
                        scale: 1.,
                    }
                })
                .collect::<Vec<_>>();
            let id = select(&list, owner.rect, 0).ok_or(OUTSIDE)?;
            Pinned {
                id,
                device: displays[(id - 1) as usize],
            }
        };
        let bounds = intersection(owner.rect, pin.device.rect).ok_or(OUTSIDE)?;
        Ok(View {
            window,
            owner,
            pin,
            automatic: self.0.is_none(),
            bounds,
        })
    }
}

/// A single command or numbered context retains this exact window/monitor pair.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct View {
    window: isize,
    owner: Anchor,
    pin: Pinned,
    automatic: bool,
    pub bounds: Rect,
}

impl View {
    fn same_layout(&self, ds: &[Display]) -> bool {
        if !self.pin.matches(ds) {
            return false;
        }
        // A new monitor can make a previously off-desktop portion of a
        // spanning window visible, changing the winner without moving it.
        if self.automatic && self.bounds != self.owner.rect {
            return Selection::default()
                .bind_to(self.window, self.owner, ds)
                .is_ok_and(|view| view == *self);
        }
        true
    }
    pub fn valid(&self) -> bool {
        layout().is_ok_and(|ds| self.same_layout(&ds))
            && anchor(probe::hwnd(self.window)).is_ok_and(|owner| owner == self.owner)
    }
    pub fn contains(&self, (x, y): (i32, i32)) -> bool {
        let [l, t, r, b] = self.bounds;
        (l..r).contains(&x) && (t..b).contains(&y)
    }
    pub fn clip(&self, rect: Rect) -> Option<Rect> {
        intersection(self.bounds, rect)
    }
    pub fn filter(&self, nodes: &mut Vec<LiveControl>) {
        // Leave each original UIA identity and rectangle intact for live rechecks.
        // Clip only the display hint. Never retarget an off-view center.
        nodes.retain(|n| self.contains(n.center()) && self.clip(n.rect).is_some());
    }
}
