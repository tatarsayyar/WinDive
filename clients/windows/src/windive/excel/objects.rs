//! Closed set of document operations. No member, method or formula from a planner.
use super::*;
use windows::Win32::System::Com::DISPATCH_PROPERTYPUT;
const DISPID_PROPERTYPUT: i32 = -3;
use windows::Win32::System::Ole::GetActiveObject;
use windows::core::IUnknown;
const UNKNOWN: &str = "Не удалось подтвердить объект документа. Проверьте выделение.";
const CONFLICT: &str = "Документ изменился. Повторная запись остановлена.";
fn invoke(o: &IDispatch, key: &'static str, flags: DISPATCH_FLAGS, args: &mut [VARIANT]) -> R<VARIANT> {
    let name: Vec<_> = key.encode_utf16().chain([0]).collect();
    let mut id = 0;
    let mut put = DISPID_PROPERTYPUT;
    let mut params = DISPPARAMS {
        rgvarg: args.as_mut_ptr(),
        cArgs: args.len() as u32,
        ..Default::default()
    };
    if flags == DISPATCH_PROPERTYPUT {
        params.rgdispidNamedArgs = &mut put;
        params.cNamedArgs = 1;
    }
    let mut value = VARIANT::default();
    // SAFETY: the caller owns the COM apartment. COM arguments use reversed order.
    unsafe {
        o.GetIDsOfNames(&GUID::zeroed(), &PCWSTR(name.as_ptr()), 1, 0x409, &mut id)
            .map_err(|_| UNKNOWN)?;
        o.Invoke(id, &GUID::zeroed(), 0x409, flags, &params, Some(&mut value), None, None)
            .map_err(|_| UNKNOWN)?;
    }
    Ok(value)
}
fn dispatch(v: &VARIANT) -> R<IDispatch> {
    IDispatch::try_from(v).map_err(|_| UNKNOWN.into())
}
fn item(o: &IDispatch, i: i32) -> R<IDispatch> {
    dispatch(&invoke(
        o,
        "Item",
        DISPATCH_PROPERTYGET | DISPATCH_METHOD,
        &mut [i.into()],
    )?)
}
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
fn charts(b: &Book) -> R<IDispatch> {
    dispatch(&invoke(
        &b.sheet,
        "ChartObjects",
        DISPATCH_METHOD | DISPATCH_PROPERTYGET,
        &mut [],
    )?)
}
pub(crate) fn chart(save: bool, guard: impl Fn() -> bool) -> R<Table> {
    let book = Book::bind()?;
    let before = table(&book)?;
    if before.numbers.is_empty() {
        return Err(UNKNOWN.into());
    }
    let file = save.then(|| Destination::read(&book.book, "xlsx")).transpose()?;
    let objects = charts(&book)?;
    if count(&objects)? != 0 {
        return Err("На листе уже есть диаграмма. Уточните, какую изменить.".into());
    }
    let range = selected(&book)?;
    if !guard() || !book.same() || before != table(&book)? || !guard() {
        return Err(CONFLICT.into());
    }
    let obj = dispatch(&invoke(
        &objects,
        "Add",
        DISPATCH_METHOD,
        &mut [260f64.into(), 410f64.into(), 20f64.into(), 250f64.into()],
    )?)?;
    let chart = prop(&obj, "Chart")?;
    if !guard() || !book.same() {
        return Err(CONFLICT.into());
    }
    invoke(&chart, "ChartType", DISPATCH_PROPERTYPUT, &mut [51i32.into()])?;
    if !guard() || !book.same() {
        return Err(CONFLICT.into());
    }
    invoke(&chart, "SetSourceData", DISPATCH_METHOD, &mut [range.into()])?;
    let fresh = charts(&book)?;
    if count(&fresh)? != 1 || !guard() || !book.same() {
        return Err(UNKNOWN.into());
    }
    let chart = prop(&item(&fresh, 1)?, "Chart")?;
    let series = dispatch(&invoke(
        &chart,
        "SeriesCollection",
        DISPATCH_METHOD | DISPATCH_PROPERTYGET,
        &mut [],
    )?)?;
    if count(&series)? != 1 || int(&chart, "ChartType")? != 51 {
        return Err(UNKNOWN.into());
    }
    let values = call(&item(&series, 1)?, "Values", DISPATCH_PROPERTYGET, None)?;
    verify_values(&values, &before.numbers)?;
    if let Some(file) = file {
        if !guard() || !book.same() || !before.current() || count(&charts(&book)?)? != 1 {
            return Err(CONFLICT.into());
        }
        file.save(&book.book, || guard() && book.same())?;
    }
    Ok(before)
}
fn verify_values(v: &VARIANT, expected: &[f64]) -> R<()> {
    use windows::Win32::System::{
        Ole::{SafeArrayGetDim, SafeArrayGetElement, SafeArrayGetLBound, SafeArrayGetUBound},
        Variant::{VT_ARRAY, VT_R8, VT_VARIANT},
    };
    // SAFETY: borrow a one-dimensional SAFEARRAY while the VARIANT is alive.
    unsafe {
        let inner = &v.Anonymous.Anonymous;
        if inner.vt != (VT_ARRAY | VT_VARIANT) && inner.vt != (VT_ARRAY | VT_R8) {
            return Err(UNKNOWN.into());
        }
        let array = inner.Anonymous.parray;
        if array.is_null() || SafeArrayGetDim(array) != 1 {
            return Err(UNKNOWN.into());
        }
        let start = SafeArrayGetLBound(array, 1).map_err(|_| UNKNOWN)?;
        let end = SafeArrayGetUBound(array, 1).map_err(|_| UNKNOWN)?;
        if end as i64 - start as i64 + 1 != expected.len() as i64 {
            return Err(UNKNOWN.into());
        }
        for (i, n) in (start..=end).zip(expected) {
            let mut value = 0f64;
            if inner.vt == (VT_ARRAY | VT_VARIANT) {
                let mut cell = VARIANT::default();
                SafeArrayGetElement(array, &i, (&raw mut cell).cast()).map_err(|_| UNKNOWN)?;
                value = f64::try_from(&cell).map_err(|_| UNKNOWN)?;
            } else {
                SafeArrayGetElement(array, &i, (&raw mut value).cast()).map_err(|_| UNKNOWN)?;
            }
            if value != *n {
                return Err(UNKNOWN.into());
            }
        }
    }
    Ok(())
}
fn slide_text(owner: isize) -> R<(IDispatch, [u8; 32], IDispatch)> {
    // PowerPoint.Application. Never create a new server. Bind only the foreground window.
    let mut app: Option<IUnknown> = None;
    let cls = GUID::from_u128(0x91493441_5a91_11cf_8700_00aa0060263b);
    unsafe { GetActiveObject(&cls, None, &mut app) }.map_err(|_| UNKNOWN)?;
    let app: IDispatch = app.ok_or(UNKNOWN)?.cast().map_err(|_| UNKNOWN)?;
    let window = prop(&app, "ActiveWindow")?;
    let pres = prop(&window, "Presentation")?;
    let hwnd = probe::hwnd(owner);
    if crate::scene::window() != owner
        || !probe::image_path(probe::pid_of(hwnd)).is_some_and(|p| p.to_lowercase().ends_with(r"\powerpnt.exe"))
    {
        return Err(CONFLICT.into());
    }
    // HWND can be exposed as VT_INT, not VT_I4, on different Office builds.
    let handle = |obj: &IDispatch| -> Option<isize> {
        let v = call(obj, "HWND", DISPATCH_PROPERTYGET, None).ok()?;
        let raw = unsafe { &v.Anonymous.Anonymous };
        match raw.vt {
            windows::Win32::System::Variant::VT_INT => Some(unsafe { raw.Anonymous.intVal } as isize),
            _ => i32::try_from(&v).ok().map(|i| i as isize),
        }
    };
    if let Some(top) = handle(&window).or_else(|| handle(&app)) {
        if top != owner {
            return Err(CONFLICT.into());
        }
    } else {
        // Restrict the ROT fallback to a single unambiguous top-level document.
        let docs: Vec<_> = probe::raw_windows()
            .into_iter()
            .filter(|w| w.visible && !w.tool && !w.cloaked && class(probe::hwnd(w.hwnd)) == "PPTFrameClass")
            .collect();
        if docs.len() != 1 || docs[0].hwnd != owner || count(&prop(&app, "Windows")?)? != 1 {
            return Err(CONFLICT.into());
        }
        let name = string(&pres, "Name")?;
        let mut title = [0u16; 512];
        let n = unsafe { GetWindowTextW(hwnd, &mut title) };
        let title = String::from_utf16_lossy(&title[..n as usize]);
        let stem = name.strip_suffix(".pptx").unwrap_or(&name);
        if stem.is_empty()
            || !title.starts_with(stem)
            || !(title.starts_with(&format!("{name} - ")) || title.starts_with(&format!("{stem} - ")))
        {
            return Err(CONFLICT.into());
        }
    }
    let slide = prop(&prop(&window, "View")?, "Slide")?;
    let list = prop(&prop(&slide, "Shapes")?, "Placeholders")?;
    for i in 1..=count(&list)?.min(64) {
        let shape = item(&list, i)?;
        if int(&prop(&shape, "PlaceholderFormat")?, "Type")? != 4 {
            continue;
        }
        let text = prop(&prop(&shape, "TextFrame")?, "TextRange")?;
        let id = crate::settings::digest(
            format!(
                "{}:{}:{}",
                string(&pres, "FullName")?,
                int(&slide, "SlideID")?,
                int(&shape, "Id")?
            )
            .as_bytes(),
        )?;
        return Ok((text, id, pres));
    }
    Err(UNKNOWN.into())
}
pub(crate) fn subtitle(
    owner: isize,
    value: &str,
    previous: Option<([u8; 32], [u8; 32])>,
    save: bool,
    valid: impl Fn() -> bool,
) -> R<([u8; 32], [u8; 32])> {
    let (text, id, pres) = slide_text(owner)?;
    let file = save.then(|| Destination::read(&pres, "pptx")).transpose()?;
    let old = string(&text, "Text")?;
    if old != value {
        if (!old.is_empty() || previous.is_some()) && previous != Some((id, crate::settings::digest(old.as_bytes())?)) {
            return Err(CONFLICT.into());
        }
        if !valid() || crate::scene::window() != owner || string(&text, "Text")? != old || !valid() {
            return Err(CONFLICT.into());
        }
        invoke(
            &text,
            "Text",
            DISPATCH_PROPERTYPUT,
            &mut [VARIANT::from(BSTR::from(value))],
        )?;
    }
    let (check, now, doc) = slide_text(owner)?;
    if now != id || !valid() || string(&check, "Text")? != value {
        return Err(UNKNOWN.into());
    }
    if let Some(file) = file {
        file.save(&doc, &valid)?;
        let (fresh, current, _) = slide_text(owner)?;
        if current != id || string(&fresh, "Text")? != value || !valid() {
            return Err(CONFLICT.into());
        }
    }
    Ok((id, crate::settings::digest(value.as_bytes())?))
}

const UNSAVED: &str = "Сохранение не подтверждено. Нужен существующий локальный документ без макросов.";
#[derive(PartialEq)]
struct Destination {
    path: std::path::PathBuf,
    ext: &'static str,
    modified: std::time::SystemTime,
    size: u64,
}
impl Destination {
    fn read(doc: &IDispatch, ext: &'static str) -> R<Self> {
        let path = std::path::PathBuf::from(string(doc, "FullName")?);
        if !local_document(&path, ext) || int(doc, "ReadOnly")? != 0 {
            return Err(UNSAVED.into());
        }
        let meta = path.symlink_metadata().map_err(|_| UNSAVED)?;
        if !meta.is_file() || meta.permissions().readonly() {
            return Err(UNSAVED.into());
        }
        Ok(Self {
            path,
            ext,
            modified: meta.modified().map_err(|_| UNSAVED)?,
            size: meta.len(),
        })
    }
    fn save(&self, doc: &IDispatch, valid: impl Fn() -> bool) -> R<()> {
        use std::io::Read;
        if !valid() || &Self::read(doc, self.ext)? != self || !valid() {
            return Err(CONFLICT.into());
        }
        let clean = int(doc, "Saved")? == -1;
        if !clean {
            if !valid() {
                return Err(CONFLICT.into());
            }
            invoke(doc, "Save", DISPATCH_METHOD, &mut []).map_err(|_| UNSAVED)?;
        }
        let now = Self::read(doc, self.ext)?;
        if !valid() || int(doc, "Saved")? != -1 || now.path != self.path || (!clean && now == *self) {
            return Err(UNSAVED.into());
        }
        let mut magic = [0; 4];
        std::fs::File::open(&self.path)
            .and_then(|mut f| f.read_exact(&mut magic))
            .map_err(|_| UNSAVED)?;
        if magic != *b"PK\x03\x04" || !valid() {
            return Err(UNSAVED.into());
        }
        Ok(())
    }
}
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
