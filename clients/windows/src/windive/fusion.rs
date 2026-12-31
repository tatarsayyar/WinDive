//! UI Fusion Graph: merges UIA + CDP + WinOCR bounding boxes by IoU >= 0.45 into
//! unified deterministic `#1..#60` targets for `windive_see` and `windive_act(target="#N")`.
use serde_json::{Value, json};
use std::sync::Mutex;

const MAX_ELEMENTS: usize = 60;
const IOU_MERGE: f64 = 0.45;

#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct Element {
    pub id: String,
    pub source: &'static str,
    pub role: String,
    pub name: String,
    pub rect: [i32; 4], // [x, y, w, h] in desktop pixels
    pub center: [i32; 2],
}

impl Element {
    pub(crate) fn json(&self) -> Value {
        json!({
            "id": self.id,
            "source": self.source,
            "role": self.role,
            "name": self.name,
            "rect": self.rect,
            "center": self.center,
        })
    }
}

static LAST_FUSION: Mutex<(isize, Vec<Element>)> = Mutex::new((0, Vec::new()));

fn iou(a: [i32; 4], b: [i32; 4]) -> f64 {
    let (ax1, ay1, ax2, ay2) = (a[0], a[1], a[0].saturating_add(a[2]), a[1].saturating_add(a[3]));
    let (bx1, by1, bx2, by2) = (b[0], b[1], b[0].saturating_add(b[2]), b[1].saturating_add(b[3]));
    let ix = (ax2.min(bx2) - ax1.max(bx1)).max(0) as f64;
    let iy = (ay2.min(by2) - ay1.max(by1)).max(0) as f64;
    let inter = ix * iy;
    if inter <= 0.0 {
        return 0.0;
    }
    let area_a = (a[2].max(0) as f64) * (a[3].max(0) as f64);
    let area_b = (b[2].max(0) as f64) * (b[3].max(0) as f64);
    let union = area_a + area_b - inter;
    if union <= 0.0 { 0.0 } else { inter / union }
}

fn rect_wh(raw: [i32; 4], ltrb: bool) -> Option<[i32; 4]> {
    let [a, b, c, d] = raw;
    let (x, y, w, h) = if ltrb { (a, b, c.saturating_sub(a), d.saturating_sub(b)) } else { (a, b, c, d) };
    (w > 2 && h > 2 && w < 16000 && h < 16000).then_some([x, y, w, h])
}

/// Merge UIA (`rect: [l,t,r,b]`), CDP (`rect: [x,y,w,h]`), and WinOCR (`rect: [x,y,w,h]`)
/// into unified `#1..#60` elements. Priority: UIA > CDP > OCR; OCR enriches unnamed boxes.
pub(crate) fn fuse(uia: &[Value], cdp: &[Value], ocr: &[crate::ocr::Line]) -> Vec<Element> {
    let mut items: Vec<Element> = Vec::new();
    let mut add = |source: &'static str, role: &str, name: &str, rect: [i32; 4]| {
        let name = name.trim();
        if crate::drive::private_text(name) {
            return;
        }
        if let Some(hit) = items.iter_mut().find(|e| iou(e.rect, rect) >= IOU_MERGE) {
            if hit.name.is_empty() && !name.is_empty() {
                hit.name = name.chars().take(80).collect();
            }
            return;
        }
        items.push(Element {
            id: String::new(),
            source,
            role: role.to_owned(),
            name: name.chars().take(80).collect(),
            rect,
            center: [rect[0] + rect[2] / 2, rect[1] + rect[3] / 2],
        });
    };

    for n in uia {
        if let Ok(raw) = serde_json::from_value::<[i32; 4]>(n["rect"].clone())
            && let Some(r) = rect_wh(raw, true)
        {
            let name = n["name"].as_str().unwrap_or("");
            let role = n["role"].as_str().or_else(|| n["kind"].as_i64().map(|_| "uia")).unwrap_or("uia");
            add("uia", role, name, r);
        }
    }
    for n in cdp {
        if let Ok(raw) = serde_json::from_value::<[i32; 4]>(n["rect"].clone())
            && let Some(r) = rect_wh(raw, false)
        {
            let name = n["name"].as_str().or_else(|| n["text"].as_str()).unwrap_or("");
            let role = n["role"].as_str().unwrap_or("dom");
            add("cdp", role, name, r);
        }
    }
    for line in ocr {
        if let Some(r) = rect_wh(line.rect, false) {
            add("ocr", "text", &line.text, r);
        }
    }

    items.sort_by_key(|e| (e.rect[1] / 12, e.rect[0]));
    items.truncate(MAX_ELEMENTS);
    for (i, e) in items.iter_mut().enumerate() {
        e.id = format!("#{}", i + 1);
    }
    items
}

pub(crate) fn store(hwnd: isize, elements: &[Element]) {
    if let Ok(mut g) = LAST_FUSION.lock() {
        *g = (hwnd, elements.to_vec());
    }
}

/// Fail-closed resolution of `#N` target strictly bound to the current foreground `hwnd`.
pub(crate) fn resolve(hwnd: isize, target: &str) -> Option<Element> {
    if hwnd == 0 || !target.starts_with('#') {
        return None;
    }
    let g = LAST_FUSION.lock().ok()?;
    if g.0 != hwnd {
        return None;
    }
    g.1.iter().find(|e| e.id == target).cloned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fusion_merges_overlapping_uia_cdp_ocr_by_iou_and_resolves_targets() {
        let uia = vec![
            json!({"name": "", "role": "button", "rect": [100, 50, 220, 90]}),
            json!({"name": "Сохранить", "role": "button", "rect": [300, 50, 420, 90]}),
        ];
        let cdp = vec![
            json!({"name": "Отправить", "role": "button", "rect": [102, 51, 118, 39]}),
            json!({"name": "Отмена", "role": "button", "rect": [100, 140, 100, 36]}),
        ];
        let ocr = vec![
            crate::ocr::Line { text: "Сохранить".into(), rect: [302, 52, 115, 36] },
            crate::ocr::Line { text: "Печать".into(), rect: [450, 50, 90, 38] },
        ];
        let fused = fuse(&uia, &cdp, &ocr);
        // Overlapping CDP ("Отправить") enriches unnamed UIA box; overlapping OCR ("Сохранить") merges.
        assert_eq!(fused.len(), 4);
        assert_eq!(fused[0].id, "#1");
        assert_eq!(fused[0].source, "uia");
        assert_eq!(fused[0].name, "Отправить");
        assert_eq!(fused[1].name, "Сохранить");
        assert_eq!(fused[2].source, "ocr");
        assert_eq!(fused[2].name, "Печать");
        assert_eq!(fused[3].source, "cdp");
        assert_eq!(fused[3].name, "Отмена");

        store(42, &fused);
        assert_eq!(resolve(42, "#1").unwrap().center, [160, 70]);
        assert!(resolve(99, "#1").is_none(), "different hwnd must fail closed");
        assert!(resolve(42, "#99").is_none());
    }
}
