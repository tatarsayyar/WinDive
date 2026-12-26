//! Closed set of document operations. No member, method or formula from a planner.
use super::*;
const UNKNOWN: &str = "Не удалось подтвердить объект документа. Проверьте выделение.";
fn int(o: &IDispatch, key: &str) -> R<i32> {
    i32::try_from(&call(o, key, DISPATCH_PROPERTYGET, None)?).map_err(|_| UNKNOWN.into())
}
fn count(o: &IDispatch) -> R<i32> {
    int(o, "Count")
}
fn selected(book: &Book) -> R<IDispatch> {
    let selected = prop(&book.window, "RangeSelection")?;
    if count(&prop(&selected, "Areas")?)? != 1 || !(1..=512).contains(&count(&selected)?) {
        return Err(UNKNOWN.into());
    }
    Ok(selected)
}
#[derive(Clone, PartialEq)]
pub(crate) struct Table {
    owner: isize,
    pid: u32,
    birth: u64,
    revision: [u8; 32],
    pub numbers: Vec<f64>,
    pub label: Option<String>,
}

// One cross-process Value2 call per observation. Excel returns a two-dimensional
// SAFEARRAY of VARIANTs, or a scalar for the one-cell case.
fn matrix(value: &VARIANT, rows: i32, cols: i32) -> R<Vec<String>> {
    use windows::Win32::System::{
        Ole::{SafeArrayGetDim, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound},
        Variant::{VT_ARRAY, VT_BSTR, VT_EMPTY, VT_I4, VT_R8, VT_VARIANT},
    };
    let text = |v: &VARIANT| -> R<String> {
        match unsafe { v.Anonymous.Anonymous.vt } {
            VT_EMPTY => Ok(String::new()),
            VT_BSTR | VT_R8 | VT_I4 => BSTR::try_from(v).map(|s| s.to_string()).map_err(|_| UNKNOWN.into()),
            _ => Err(UNKNOWN.into()),
        }
    };
    if rows == 1 && cols == 1 {
        return Ok(vec![text(value)?]);
    }
    if rows < 1 || cols < 1 || rows.saturating_mul(cols) > 512 {
        return Err(UNKNOWN.into());
    }
    let mut out = Vec::with_capacity((rows * cols) as usize);
    // SAFETY: keep the containing VARIANT alive; each element is copied into
    // a fresh owned VARIANT. No assumptions about SAFEARRAY memory stride.
    unsafe {
        let raw = &value.Anonymous.Anonymous;
        if raw.vt != (VT_ARRAY | VT_VARIANT) {
            return Err(UNKNOWN.into());
        }
        let array = raw.Anonymous.parray;
        if array.is_null() || SafeArrayGetDim(array) != 2 {
            return Err(UNKNOWN.into());
        }
        for (i, len) in [(1, rows), (2, cols)] {
            if SafeArrayGetLBound(array, i).map_err(|_| UNKNOWN)? != 1
                || SafeArrayGetUBound(array, i).map_err(|_| UNKNOWN)? != len
            {
                return Err(UNKNOWN.into());
            }
        }
        for row in 1..=rows {
            for col in 1..=cols {
                let mut cell = VARIANT::default();
                SafeArrayGetElement(array, [row, col].as_ptr(), (&raw mut cell).cast()).map_err(|_| UNKNOWN)?;
                out.push(text(&cell)?);
            }
        }
    }
    Ok(out)
}
fn table(book: &Book) -> R<Table> {
    let cells = selected(book)?;
    let rows = count(&prop(&cells, "Rows")?)?;
    let cols = count(&prop(&cells, "Columns")?)?;
    let mut numbers = Vec::new();
    let data = matrix(&call(&cells, "Value2", DISPATCH_PROPERTYGET, None)?, rows, cols)?;
    let mut numeric_column = None;
    let mut label = None;
    for (i, s) in data.iter().enumerate() {
        let col = i % cols as usize;
        if s.len() > 256 || crate::drive::private_text(s) {
            return Err(UNKNOWN.into());
        }
        if let Ok(n) = s.replace(',', ".").parse::<f64>() {
            if !n.is_finite() || n.abs() >= 100_000_000. || numeric_column.is_some_and(|c| c != col) {
                return Err(UNKNOWN.into());
            }
            numeric_column = Some(col);
            numbers.push(n);
        } else if label.is_none() && !s.trim().is_empty() {
            label = Some(s.trim().to_owned());
        }
    }
    let identity = (
        string(&book.book, "FullName")?,
        string(&book.sheet, "Name")?,
        string(&cells, "Address")?,
        data,
    );
    Ok(Table {
        owner: book.top.0 as isize,
        pid: book.pid,
        birth: probe::start_time(book.pid).ok_or(CHANGED)?,
        revision: crate::settings::digest(&serde_json::to_vec(&identity).map_err(|_| UNKNOWN)?)?,
        numbers,
        label,
    })
}
pub(crate) fn read() -> R<Table> {
    let b = Book::bind()?;
    let t = table(&b)?;
    if !b.same() {
        return Err(CHANGED.into());
    }
    Ok(t)
}
impl Table {
    pub fn current(&self) -> bool {
        let hwnd = probe::hwnd(self.owner);
        // Text labels are dropped after extraction. The digest still covers
        // every cell and the workbook, worksheet and selection identities.
        probe::pid_of(hwnd) == self.pid
            && probe::start_time(self.pid) == Some(self.birth)
            && Book::from_window(hwnd).and_then(|b| table(&b)).is_ok_and(|now| {
                now.owner == self.owner
                    && now.pid == self.pid
                    && now.birth == self.birth
                    && now.revision == self.revision
            })
    }
}
#[cfg(test)]
pub(crate) fn local_document(path: &std::path::Path, ext: &str) -> bool {
    use std::path::{Component, Prefix};
    let mut parts = path.components();
    matches!(parts.next(),Some(Component::Prefix(p)) if matches!(p.kind(),Prefix::Disk(_)))
        && parts.next() == Some(Component::RootDir)
        && parts.all(|c| matches!(c,Component::Normal(v) if !v.to_string_lossy().contains([':', '\0'])))
        && path.extension().is_some_and(|e| e.eq_ignore_ascii_case(ext))
}

#[test]
fn save_only_existing_local_document_formats() {
    use std::path::Path;
    assert!(local_document(Path::new(r"C:\work\deck.PPTX"), "pptx"));
    for p in [
        r"\\server\share\deck.pptx",
        r"C:\work\..\deck.pptx",
        r"C:\deck.pptm",
        r"C:\deck:stream.pptx",
        "deck.pptx",
    ] {
        assert!(!local_document(Path::new(p), "pptx"));
    }
}
