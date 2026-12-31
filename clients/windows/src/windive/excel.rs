//! Named navigation and independent read-back in the foreground desktop Excel.
//! Additional allowlisted object operations live in objects; no macro or formula dispatch.
pub(crate) mod objects;
mod retry;
use crate::platform::win::{monitor::user_input_count, probe};
use windows::Win32::{
    Foundation::{HWND, LPARAM},
    System::{
        Com::{DISPATCH_FLAGS, DISPATCH_METHOD, DISPATCH_PROPERTYGET, DISPPARAMS, IDispatch},
        Variant::VARIANT,
    },
    UI::{Accessibility::AccessibleObjectFromWindow, WindowsAndMessaging::*},
};
use windows::core::{BSTR, GUID, Interface, PCWSTR};
type R<T> = Result<T, String>;
const CHANGED: &str = "Книга, лист или фокус изменились";
fn call(o: &IDispatch, key: &str, flags: DISPATCH_FLAGS, arg: Option<&str>) -> R<VARIANT> {
    let mut param = DISPPARAMS::default();
    let mut v = arg.map(VARIANT::from);
    if let Some(v) = v.as_mut() {
        param.cArgs = 1;
        param.rgvarg = v;
    }
    retry::member(o, key, flags, &param, None)
        .map_err(|e| format!("Excel {key}: {:08x}", e.code().0))
}
fn prop(o: &IDispatch, name: &str) -> R<IDispatch> {
    IDispatch::try_from(&call(o, name, DISPATCH_PROPERTYGET, None)?).map_err(|_| format!("Excel · {name} недоступен"))
}
fn string(o: &IDispatch, name: &str) -> R<String> {
    BSTR::try_from(&call(o, name, DISPATCH_PROPERTYGET, None)?)
        .map(|v| v.to_string())
        .map_err(|_| format!("Excel · {name} недоступно"))
}
fn range(sheet: &IDispatch, address: &str) -> R<IDispatch> {
    IDispatch::try_from(&call(sheet, "Range", DISPATCH_PROPERTYGET, Some(address))?).map_err(|_| "Нет ячейки".into())
}
fn class(h: HWND) -> String {
    let mut b = [0u16; 64];
    let n = unsafe { GetClassNameW(h, &mut b) };
    String::from_utf16_lossy(&b[..n.max(0) as usize])
}
unsafe extern "system" fn sheet_child(h: HWND, p: LPARAM) -> windows::core::BOOL {
    if class(h) == "EXCEL7" && unsafe { IsWindowVisible(h).as_bool() } {
        unsafe {
            *(p.0 as *mut HWND) = h;
        }
        return false.into();
    }
    true.into()
}
pub fn foreground() -> bool {
    let top = unsafe { GetForegroundWindow() };
    class(top) == "XLMAIN"
        && probe::image_path(probe::pid_of(top)).is_some_and(|v| v.to_lowercase().ends_with("\\excel.exe"))
}
struct Book {
    top: HWND,
    pid: u32,
    window: IDispatch,
    sheet: IDispatch,
    book: IDispatch,
}
impl Book {
    fn bind() -> R<Self> {
        if !foreground() {
            return Err("Перейдите в окно Microsoft Excel".into());
        }
        let top = unsafe { GetForegroundWindow() };
        let b=Self::from_window(top)?;
        if !b.same(){return Err(CHANGED.into())}
        Ok(b)
    }
    fn from_window(top:HWND)->R<Self>{
        let pid = probe::pid_of(top);
        if class(top)!="XLMAIN" || !probe::image_path(pid).is_some_and(|s|s.to_lowercase().ends_with(r"\excel.exe")){return Err(CHANGED.into())}
        let mut grid = HWND::default();
        // SAFETY: EnumChildWindows is synchronous. NativeOM returns an owned dispatch
        // for this particular visible EXCEL7 window, not an arbitrary running instance.
        unsafe {
            let _ = EnumChildWindows(Some(top), Some(sheet_child), LPARAM((&mut grid as *mut HWND) as isize));
            if grid.is_invalid() || probe::pid_of(grid) != pid {
                return Err("Лист Excel не найден".into());
            }
            let ptr = retry::read(|| {
                let mut ptr = std::ptr::null_mut();
                AccessibleObjectFromWindow(grid, OBJID_NATIVEOM.0 as u32, &IDispatch::IID, &mut ptr)?;
                Ok(ptr)
            }, || probe::pid_of(top) == pid && probe::pid_of(grid) == pid)
            .map_err(|e| format!("Excel занят · {:08x}", e.code().0))?;
            if ptr.is_null() {
                return Err("Книга недоступна".into());
            }
            let window = IDispatch::from_raw(ptr);
            let sheet = prop(&window, "ActiveSheet")?;
            let book = prop(&sheet, "Parent")?;
            let b = Self {
                top,
                pid,
                window,
                sheet,
                book,
            };
            if probe::pid_of(top)!=pid {
                return Err(CHANGED.into());
            }
            Ok(b)
        }
    }
    fn same(&self) -> bool {
        unsafe { GetForegroundWindow() == self.top && probe::pid_of(self.top) == self.pid }
    }
    fn address(&self) -> R<String> {
        let addr = string(&prop(&self.window, "ActiveCell")?, "Address")?;
        Ok(addr.replace('$', "").to_ascii_uppercase())
    }
    fn select(&self, name: &str, valid: impl Fn() -> bool) -> R<()> {
        let cell = range(&self.sheet, name)?;
        let active = prop(&self.window, "ActiveSheet")?;
        if string(&active, "Name")? != string(&self.sheet, "Name")? || !self.same() || !valid() {
            return Err(CHANGED.into());
        }
        call(&cell, "Select", DISPATCH_METHOD, None)?;
        if !self.same() || self.address()? != name {
            return Err("Переход не подтверждён".into());
        }
        Ok(())
    }
}
// Read-only positioning evidence for the planner. No workbook names, cell
// contents, formulas or COM objects cross the foreground observation boundary.
pub(crate) fn active_address() -> Option<String> {
    let book=Book::bind().ok()?;
    let cell=book.address().ok()?;
    (address(&cell).as_deref()==Some(cell.as_str()) && book.same()).then_some(cell)
}
fn column(mut n: u32) -> Option<String> {
    if !(1..=16384).contains(&n) {
        return None;
    }
    let mut out = String::new();
    while n > 0 {
        n -= 1;
        out.insert(0, (b'A' + (n % 26) as u8) as char);
        n /= 26
    }
    Some(out)
}
fn address(raw: &str) -> Option<String> {
    let mut s = raw.trim().trim_end_matches(['.', ',', '!', '?']).trim().to_lowercase();
    if let Some((row, col)) = s.strip_prefix("строку ").and_then(|v| v.split_once("столбец ")) {
        let c = column(col.trim().parse().ok()?)?;
        let row = row.trim_end_matches([' ', ',']);
        s = format!("{c}{row}")
    }
    let pos = s.find(|c: char| c.is_ascii_digit())?;
    let first = s[..pos].trim_end_matches([' ', ',', '-']);
    let c = match first {
        "эй" | "а" => "A",
        "би" | "б" => "B",
        "си" | "с" => "C",
        "ди" | "д" => "D",
        "и" | "е" => "E",
        "эф" => "F",
        "джи" | "жи" => "G",
        "эйч" | "эйдж" | "аш" | "н" => "H",
        "ай" => "I",
        "джей" => "J",
        _ => first,
    }
    .to_ascii_uppercase();
    if c.is_empty() || c.len() > 3 || !c.chars().all(|v| v.is_ascii_uppercase()) || c.len() == 3 && c.as_str() > "XFD" {
        return None;
    }
    let digits = s[pos..].replace(' ', "");
    if digits.len() > 7 || digits.starts_with('0') || !digits.bytes().all(|b| b.is_ascii_digit()) {
        return None;
    }
    let n = digits.parse::<u32>().ok()?;
    (1..=1048576).contains(&n).then(|| format!("{c}{n}"))
}
/// A single explicit numeric edit in the foreground worksheet. No formulas,
/// ranges, saves or selection changes are dispatched by this operation.
pub(crate) fn number_edit(task: &str) -> Option<(String, f64)> {
    let request = task.trim().trim_end_matches(['.','!']).to_lowercase();
    let tail = ["замени значение в ячейке ", "замени ячейку ", "установи значение в ячейке ", "set cell "]
        .iter().find_map(|prefix| request.strip_prefix(prefix))?;
    let (cell, raw) = tail.split_once(" на ").or_else(|| tail.split_once(" to "))?;
    let cell = address(cell)?;
    let raw = raw.trim().replace(',', ".");
    if raw.len()>24 || !raw.bytes().all(|b| b.is_ascii_digit() || b==b'.' || b==b'-') {
        return None;
    }
    let number: f64 = raw.parse().ok()?;
    number.is_finite().then_some((cell, number))
}

pub(crate) fn write_number(name: &str, number: f64, valid: impl Fn() -> bool) -> R<()> {
    let book = Book::bind()?;
    let range = range(&book.sheet, name)?;
    let flag = |object: &IDispatch, property| -> R<bool> {
        bool::try_from(&call(object, property, DISPATCH_PROPERTYGET, None)?)
            .map_err(|_| CHANGED.into())
    };
    if flag(&book.sheet, "ProtectContents")? || flag(&range, "MergeCells")?
        || flag(&range, "HasArray")? || flag(&range, "HasFormula")? {
        return Err("Для записи нужна отдельная ячейка без формулы на доступном листе.".into());
    }
    let before = call(&range, "Value2", DISPATCH_PROPERTYGET, None)?;
    if matches!(before.vt(), windows::Win32::System::Variant::VT_EMPTY | windows::Win32::System::Variant::VT_NULL) {
        return Err("Существующее значение ячейки не найдено.".into());
    }
    if !valid() || !book.same() || !same_dispatch(&book.sheet, &prop(&book.window, "ActiveSheet")?) {
        return Err(CHANGED.into());
    }

    let mut value = VARIANT::from(number);
    let mut named = -3; // DISPID_PROPERTYPUT
    let params = DISPPARAMS { rgvarg:&mut value, rgdispidNamedArgs:&mut named, cArgs:1, cNamedArgs:1 };
    retry::member(&range, "Value2", windows::Win32::System::Com::DISPATCH_PROPERTYPUT, &params, None)
        .map_err(|_| "Excel отклонил запись ячейки".to_owned())?;
    if !valid() || !book.same() || f64::try_from(&call(&range, "Value2", DISPATCH_PROPERTYGET, None)?).ok() != Some(number) {
        return Err("Excel не подтвердил новое значение ячейки. Проверьте лист.".into());
    }
    Ok(())
}

fn same_dispatch(a: &IDispatch, b: &IDispatch) -> bool {
    use windows::core::IUnknown;
    matches!((a.cast::<IUnknown>(), b.cast::<IUnknown>()), (Ok(a), Ok(b)) if a.as_raw() == b.as_raw())
}

#[test]
fn simple_cell_write_uses_one_numeric_value() {
    assert_eq!(number_edit("Замени значение в ячейке B2 на 145."), Some(("B2".into(),145.0)));
    assert_eq!(number_edit("set cell B2:B3 to 145"), None);
    assert_eq!(number_edit("set cell B2 to =145"), None);
    assert_eq!(number_edit("set cell B2 to 145 then save"), None);
}

#[derive(Debug, PartialEq, Eq)]
pub enum Target {
    Cell(String),
    Sheet(String),
}
pub fn parse(s: &str) -> Option<R<Target>> {
    let l = s.trim().to_lowercase();
    if let Some(name) = ["открой лист ", "выбери лист ", "перейди на лист "]
        .iter()
        .find_map(|p| l.strip_prefix(p))
    {
        let name = name
            .trim_end_matches(['.', '!', '?'])
            .trim_matches([' ', '«', '»', '"']);
        if name.is_empty()
            || name.encode_utf16().count() > 31
            || name.contains([':', '\\', '/', '?', '*', '[', ']'])
            || name.chars().any(char::is_control)
        {
            return Some(Err("Укажите название одного листа в текущей книге".into()));
        }
        return Some(Ok(Target::Sheet(name.to_owned())));
    }
    let a = [
        "выбери ячейку ",
        "перейди в ячейку ",
        "перейди к ячейке ",
        "ячейка ",
        "выдели ячейку ",
    ]
    .iter()
    .find_map(|p| l.strip_prefix(p))
    .or_else(|| {
        l.strip_prefix("выбери ")
            .filter(|s| s.starts_with("строку ") && s.contains("столбец "))
    })?;
    Some(
        address(a)
            .map(Target::Cell)
            .ok_or("Укажите одну ячейку, например G7421".into()),
    )
}
pub fn navigate(target: &Target, valid: impl Fn() -> bool) -> R<String> {
    let count = user_input_count();
    let book = Book::bind()?;
    let safe = || count != u64::MAX && count == user_input_count() && valid();
    match target {
        Target::Cell(addr) => {
            book.select(addr, safe)?;
            Ok(format!("Excel · выбрана ячейка {addr}"))
        }
        Target::Sheet(name) => {
            let sheets = prop(&book.book, "Worksheets")?;
            let sheet = IDispatch::try_from(
                &call(&sheets, "Item", DISPATCH_PROPERTYGET, Some(name)).map_err(|_| "Лист не найден в этой книге")?,
            )
            .map_err(|_| "Нет листа")?;
            let found = string(&sheet, "Name")?;
            if found.to_lowercase() != *name
                || !book.same()
                || string(&prop(&book.window, "ActiveSheet")?, "Name")? != string(&book.sheet, "Name")?
                || !safe()
            {
                return Err(CHANGED.into());
            }
            retry::member(&sheet, "Activate", DISPATCH_METHOD, &DISPPARAMS::default(), Some(&|| book.same() && safe()))
                .map_err(|e| format!("Excel Activate: {:08x}", e.code().0))?;
            if !book.same() || string(&prop(&book.window, "ActiveSheet")?, "Name")? != found {
                return Err("Не удалось подтвердить выбор листа".into());
            }
            Ok(format!("Excel · выбран лист {found}"))
        }
    }
}

