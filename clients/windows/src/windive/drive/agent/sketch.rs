//! Canvas-relative pen gestures. Recover the drawing surface and the pitch of
//! the classic two-column Paint toolbox from current pixels, never a saved DPI.
use super::*;

#[derive(Clone, Copy)]
pub(super) struct Tools {
    owner: isize,
    bounds: [f64; 4],
    origin: Point,
    width: i32,
    height: i32,
    pitch: f64,
    first: i32,
    ribbon: Option<Ribbon>,
}
#[derive(Clone, Copy, PartialEq)]
struct Ribbon {
    shapes: [Point; 3],
    palette: Point,
    pitch: i32,
}
impl Tools {
    // In a ribbon editor the last shape floats until a DIFFERENT tool is
    // selected. Re-selecting the same tool can move that shape on the next drag.
    pub fn settle(&self, ax: &Targets, stroke: &Value) -> Option<Value> {
        let r = self.ribbon?;
        let (x, y) = r.shapes[usize::from(stroke["value"] == "line")];
        let [x, y] = ax.coords((x, y));
        Some(json!({"action":"click","x":x,"y":y,"value":""}))
    }
    pub fn visible(&self, scene: &panorama::Scene, ax: &Targets, a: &Value) -> bool {
        let Some(l) = scene.lightness() else { return false };
        let (Ok((x, y)), Ok((u, v))) = (ax.point(a, false), ax.point(a, true)) else {
            return false;
        };
        let outline = |i: i32| {
            let t = (i as f64 + 0.5) / 40.;
            let (fx, fy) = match a["value"].as_str() {
                Some("ellipse" | "circle") => {
                    let (s, c) = (std::f64::consts::TAU * t).sin_cos();
                    (0.5 + c * 0.5, 0.5 + s * 0.5)
                }
                Some("line") => (t, t),
                _ => match i / 10 {
                    0 => (4. * t, 0.),
                    1 => (1., 4. * t - 1.),
                    2 => (4. * t - 2., 1.),
                    _ => (0., 4. * t - 3.),
                },
            };
            let px = x + (fx * (u - x) as f64).round() as i32;
            let py = y + (fy * (v - y) as f64).round() as i32;
            (px - 3..=px + 3).any(|i| (py - 3..=py + 3).any(|j| l(i, j) < 215))
        };
        (0..40).filter(|&i| outline(i)).count() >= 29
    }
    pub fn native_palette(&self) -> bool {
        self.ribbon.is_some()
    }
    // A document surface is a capability, not a title match. Validate the viewport,
    // paper edges, swatch sequence AND the shape glyphs at the measured scale.
    fn native(scene: &panorama::Scene, ax: &Targets) -> Option<Self> {
        use windows::Win32::{
            Foundation::RECT,
            UI::WindowsAndMessaging::{FindWindowExW, GetWindowRect},
        };
        let h = probe::hwnd(ax.window);
        if !probe::image_path(probe::pid_of(h))?
            .to_lowercase()
            .ends_with(r"\mspaint.exe")
        {
            return None;
        }
        let mut r = RECT::default();
        unsafe {
            let child = FindWindowExW(Some(h), None, windows::core::w!("MSPaintView"), None).ok()?;
            GetWindowRect(child, &mut r).ok()?;
        }
        let l = scene.lightness()?;
        let x = (r.left..r.left + 32).find(|&i| l(i, r.top + 14) > 245)?;
        let y = (r.top..r.top + 32).find(|&j| l(x + 14, j) > 245)?;
        let w = (x..r.right).take_while(|&i| l(i, y + 2) > 234).count() as i32;
        let height = (y..r.bottom).take_while(|&j| l(x + 2, j) > 234).count() as i32;
        if w < 180 || height < 180 || w + x >= r.right || y + height >= r.bottom {
            return None;
        }
        let [left, top, _, _] = ax.bounds;
        // Measure the square black swatch using axial runs. Check both rows.
        for v in (top as i32..r.top).step_by(4) {
            for u in (left as i32..r.right - 160).step_by(4) {
                if l(u, v) > 20 {
                    continue;
                }
                let edge = |a, b| (0..50).take_while(|i| l(u + i * a, v + i * b) < 40).count() as i32;
                let (dx, dy) = (edge(-1, 0), edge(0, -1));
                let len = edge(1, 0) + dx - 1;
                if !(13..=43).contains(&len) || (edge(0, 1) + dy - 1 - len).abs() > 2 {
                    continue;
                }
                let (cx, cy) = (u - dx + 1 + len / 2, v - dy + 1 + len / 2);
                let pitch = (len..=len * 3 / 2).find(|i| {
                    let a = |n: i32| l(cx + n * i, cy);
                    (95..165).contains(&a(1))
                        && a(2) < 85
                        && (65..141).contains(&a(3))
                        && a(4) > 110
                        && a(5) > 153
                        && a(6) < 180
                        && a(8) < 165
                        && l(cx, cy + i) > 230
                });
                let Some(estimate) = pitch else { continue };
                // Clamp pitch to the middle of the two distant swatches.
                let last = cx + 8 * estimate;
                let mut lo = last;
                let mut hi = last;
                while lo > last - len && l(lo - 1, cy) < 155 {
                    lo -= 1
                }
                while hi < last + len && l(hi + 1, cy) < 155 {
                    hi += 1
                }
                let p = (((hi + lo) / 2 - cx) as f64 / 8.).round() as i32;
                if !(17..=54).contains(&p) || (p - estimate).abs() > 1 {
                    continue;
                }
                let q = |n: f64| (n * p as f64).round() as i32;
                let shape_y = cy + q(0.04);
                let shapes = [-16.55, -13.89, -14.78].map(|n| (cx + q(n), shape_y));
                if !shapes.iter().all(|&(sx, sy)| {
                    let d = q(0.41);
                    (sx - d..=sx + d)
                        .filter(|&i| (sy - d..=sy + d).any(|j| l(i, j) < 180))
                        .count() as i32
                        >= q(0.45)
                }) {
                    continue;
                }
                return Some(Self {
                    owner: ax.window,
                    bounds: ax.bounds,
                    origin: (x, y),
                    width: w,
                    height,
                    pitch: p as f64,
                    first: cy,
                    ribbon: Some(Ribbon {
                        shapes,
                        palette: (cx, cy),
                        pitch: p,
                    }),
                });
            }
        }
        None
    }

    fn contains(&self, (x, y): Point) -> bool {
        let [left, top, w, h] = self.bounds;
        (left..left + w).contains(&f64::from(x)) && (top..top + h).contains(&f64::from(y))
    }
    fn button(&self, row: i32) -> Point {
        (
            self.origin.0 - (self.pitch * 1.8).round() as i32,
            self.first + ((row as f64 - 0.5) * self.pitch).round() as i32,
        )
    }
    // A selected left button inverts its lower bevel. The right half stays
    // dark. Require both edges of every shape row and a nonempty icon.
    fn shape_rows(&self, pixel: impl Fn(i32, i32) -> u8) -> bool {
        let radius = (self.pitch * 0.31).round() as i32;
        let (x, _) = self.button(5);
        let right = x + self.pitch.round() as i32;
        let edge = |i: i32| self.first + (i as f64 * self.pitch).round() as i32;
        if !self.contains((x - radius, edge(4) - 2)) || !self.contains((right + radius, edge(7) + 2)) {
            return false;
        }
        for i in 4..=7 {
            if !(edge(i) - 2..=edge(i) + 2).any(|y| {
                let mut dark = 0;
                let mut light = 0;
                let mut other = 0;
                for u in -radius..=radius {
                    let v = pixel(x + u, y);
                    dark += i32::from(v < 110);
                    light += i32::from(v > 210);
                    other += i32::from(pixel(right + u, y) < 110);
                }
                let minimum = (2 * radius + 1) * 4 / 5;
                other >= minimum && dark.max(light) >= minimum
            }) {
                return false;
            }
        }
        (5..=7).all(|row| {
            let (_, y) = self.button(row);
            let mut ink = 0;
            let mut background = 0;
            for v in y - radius..=y + radius {
                for u in x - radius..=x + radius {
                    let shade = pixel(u, v);
                    ink += i32::from(shade < 115);
                    background += i32::from(shade > 160);
                }
            }
            ink >= radius && background >= radius * 2
        })
    }
    // Pressed tools invert one of the bevels. Retain the measured grid only
    // while its remaining dividers and paper margins are still present.
    pub fn current(&self, scene: &panorama::Scene, ax: &Targets) -> bool {
        if ax.window != self.owner || ax.bounds != self.bounds {
            return false;
        }
        if self.ribbon.is_some() {
            return Self::native(scene, ax).is_some_and(|p| {
                let near = |a: Point, b: Point| a.0.abs_diff(b.0) <= 2 && a.1.abs_diff(b.1) <= 2;
                near(p.origin, self.origin)
                    && p.width.abs_diff(self.width) <= 4
                    && p.height.abs_diff(self.height) <= 4
                    && self
                        .ribbon
                        .zip(p.ribbon)
                        .is_some_and(|(a, b)| a.pitch == b.pitch && near(a.palette, b.palette))
            });
        }
        if !title_matches(probe::hwnd(ax.window), " - Paint") {
            return false;
        }
        let Some(sample) = scene.lightness() else {
            return false;
        };
        let (x, y) = self.origin;
        self.shape_rows(&sample)
            && [10, self.width / 2, self.width - 10]
                .iter()
                .all(|u| sample(x + u, y + 5) > 230)
    }
    pub fn detect(scene: &panorama::Scene, ax: &Targets) -> Option<Self> {
        if let Some(p) = Self::native(scene, ax) {
            return Some(p);
        }
        if !title_matches(probe::hwnd(ax.window), " - Paint") {
            return None;
        }
        Self::measure(ax, scene.lightness()?)
    }
    fn measure(ax: &Targets, grey: impl Fn(i32, i32) -> u8) -> Option<Self> {
        let [ox, oy, w, h] = ax.bounds;
        let (w, h) = (w as i32, h as i32);
        let (left, top) = (ox as i32, oy as i32);
        let pixel = |x: i32, y: i32| grey(left + x, top + y);
        // A nearly white, straight top edge and a matching left edge.
        let mut page = None;
        for y in (h / 14..h / 2).step_by(2) {
            let Some(x) = (0..w / 3).find(|&x| pixel(x, y) > 245 && pixel(x + 4, y) > 245 && pixel(x + 9, y) > 245)
            else {
                continue;
            };
            if x < 35 || x > 190 {
                continue;
            }
            let len = (x..w).take_while(|&u| pixel(u, y) > 240).count() as i32;
            if len < w / 6 {
                continue;
            }
            let rows = (y..h).take_while(|&v| pixel(x + 5, v) > 240).count() as i32;
            if rows < h / 8 {
                continue;
            }
            let dividers: Vec<_> = (y..(y + x * 4).min(h))
                .filter(|&v| (0..x).filter(|&u| pixel(u, v) < 82).count() as i32 > x * 2 / 3)
                .collect();
            // When the ellipse is selected the last full-width dark divider
            // is one row earlier. Validate the predicted bottom independently.
            for &first in &dividers {
                for &last in &dividers {
                    for span in [7., 6.] {
                        let pitch = (last - first) as f64 / span;
                        if !(16.0..=85.0).contains(&pitch)
                            || (pitch * 2. - x as f64).abs() > pitch * 0.65
                            || ((first - y) as f64 - pitch).abs() > pitch / 3.
                        {
                            continue;
                        }
                        let hits = |i: i32| {
                            dividers
                                .iter()
                                .any(|v| ((v - first) as f64 - pitch * i as f64).abs() < 2.5)
                        };
                        if (0..8).filter(|&i| hits(i)).count() < 6 {
                            continue;
                        }
                        let tools = Self {
                            owner: ax.window,
                            bounds: ax.bounds,
                            origin: (left + x, top + y),
                            width: len,
                            height: rows,
                            pitch,
                            ribbon: None,
                            first: top + first,
                        };
                        if !tools.shape_rows(&grey) {
                            continue;
                        }
                        page = Some(tools);
                        break;
                    }
                    if page.is_some() {
                        break;
                    }
                }
                if page.is_some() {
                    break;
                }
            }
            if page.is_some() {
                break;
            }
        }
        page
    }
    pub fn expand(&self, ax: &Targets, steps: &[Value]) -> Option<Vec<Value>> {
        if ax.window != self.owner || ax.bounds != self.bounds {
            return None;
        }
        let a = steps.last()?;
        if a["action"] != "drag" || steps.len() > 2 || (steps.len() == 2 && steps[0]["action"] != "click") {
            return None;
        }
        let row = match a["value"].as_str()? {
            "line" => 5,
            "rectangle" | "square" => 6,
            "ellipse" | "circle" => 7,
            _ => return None,
        };
        let side = self.width.min(self.height) - 12;
        if side < 64 {
            return None;
        }
        let at = |k: &str| {
            a[k].as_u64()
                .filter(|v| *v <= 1000)
                .map(|v| (v as f64 * f64::from(side) / 1000.).round() as i32)
        };
        let (x, y) = (at("x")?, at("y")?);
        let (mut u, mut v) = (at("x2")?, at("y2")?);
        if matches!(a["value"].as_str(), Some("circle" | "square")) {
            let d = (u - x).abs().min((v - y).abs());
            u = x + (u - x).signum() * d;
            v = y + (v - y).signum() * d;
        }
        if (u - x).abs().max((v - y).abs()) < 3 {
            return None;
        }
        let dx = self.origin.0 + (self.width - side) / 2;
        let dy = self.origin.1 + (self.height - side) / 2;
        let button = self
            .ribbon
            .map_or_else(|| self.button(row), |r| r.shapes[(row - 5) as usize]);
        if ![button, (dx + x, dy + y), (dx + u, dy + v)]
            .into_iter()
            .all(|p| self.contains(p))
        {
            return None;
        }
        let [i, j] = ax.coords(button);
        let [x1, y1] = ax.coords((dx + x, dy + y));
        let [x2, y2] = ax.coords((dx + u, dy + v));
        let mut out = vec![json!({"action":"click","x":i,"y":j,"value":""})];
        if let Some(r) = self.ribbon {
            let color = match a["ink"].as_str().unwrap_or("black") {
                "gray" => 1,
                "red" => 3,
                "orange" => 4,
                "yellow" => 5,
                "green" => 6,
                "cyan" => 7,
                "blue" => 8,
                "purple" => 9,
                _ => 0,
            };
            let point = (r.palette.0 + color * r.pitch, r.palette.1);
            if !self.contains(point) {
                return None;
            }
            let [i, j] = ax.coords(point);
            out.push(json!({"action":"click","x":i,"y":j,"value":""}));
        }
        out.push(json!({"action":"drag","value":a["value"],"x":x1,"y":y1,"x2":x2,"y2":y2,
                "part":a["part"],"ink":a["ink"],"paper":[a["x"],a["y"],a["x2"],a["y2"]]}));
        Some(out)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets() -> Targets {
        Targets {
            window: 1,
            nodes: vec![],
            bounds: [0., 0., 1920., 1200.],
        }
    }

    // Synthetic classic Paint geometry. Simulate a depressed button without
    // shipping any screen captures or depending on an interactive desktop.
    fn toolbar(x: i32, y: i32, selected: i32) -> u8 {
        if (78..930).contains(&x) && (157..638).contains(&y) {
            return 255;
        }
        if (5..68).contains(&x) && (0..8).any(|i| y == 179 + i * 31) {
            return if x < 36 && y == 179 + selected * 31 { 255 } else { 0 };
        }
        if (17..25).contains(&x) && (5i32..=7).any(|i| (y - (179 + i * 31 - 15)).abs() < 5) {
            return 20;
        }
        192
    }

    #[test]
    fn selected_shape_keeps_all_three_tool_buttons_accessible() {
        let ax = targets();
        for selected in [5, 6, 7] {
            let tools = Tools::measure(&ax, |x, y| toolbar(x, y, selected)).unwrap();
            for (i, name) in ["line", "rectangle", "ellipse"].iter().enumerate() {
                let drag = json!({"action":"drag","value":name,"x":100,"y":200,"x2":450,"y2":560});
                let actions = tools.expand(&ax, &[drag]).unwrap();
                let (x, y) = ax.point(&actions[0], false).unwrap();
                assert!((5..36).contains(&x) && (y - (319 + i as i32 * 31)).abs() <= 2);
            }
        }
    }

    #[test]
    fn missing_icon_missing_border_and_clipped_tool_cannot_authorize_a_click() {
        let ax = targets();
        let tools = Tools::measure(&ax, |x, y| toolbar(x, y, 7)).unwrap();
        assert!(!tools.shape_rows(|x, y| if y == 334 { 192 } else { toolbar(x, y, 7) }));
        assert!(!tools.shape_rows(|x, y| if (340..363).contains(&y) { 192 } else { toolbar(x, y, 7) }));
        let drag = json!({"action":"drag","value":"line","x":50,"y":50,"x2":350,"y2":400});
        let clipped = Tools {
            origin: (48, 157),
            ..tools
        };
        assert!(clipped.expand(&ax, std::slice::from_ref(&drag)).is_none());
        let other = Targets { window: 2, ..targets() };
        assert!(tools.expand(&other, &[drag]).is_none());
    }
}
