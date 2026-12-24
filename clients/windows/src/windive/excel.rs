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

#[cfg(feature = "desktop-lab")]
fn exercise_value(book: &Book, addr: &str) -> R<String> {
    let v = call(&range(&book.sheet, addr)?, "Value2", DISPATCH_PROPERTYGET, None)?;
    BSTR::try_from(&v)
        .map(|v| v.to_string())
        .map_err(|_| format!("Не удалось прочесть {addr}"))
}
/// Dedicated end-to-end exercise. Work on a new file and bind to the process we launched.
/// The UI driver receives only preflighted commands, never arbitrary input from a WAV.
#[cfg(feature = "desktop-lab")]
pub fn exercise(src: &std::path::Path, clips: &[std::ffi::OsString]) -> R<()> {
    use super::{drive, load, voice};
    use std::{
        sync::{Arc, atomic::AtomicBool},
        thread::sleep,
        time::{Duration, Instant},
    };
    if !src.is_absolute()
        || src.file_name().and_then(|s| s.to_str()) != Some("WinDive-Orders.xlsx")
        || !matches!(clips.len(), 0 | 10)
    {
        return Err("Укажите тестовую книгу и десять WAV для команд либо только книгу".into());
    }
    let data = std::fs::read(src).map_err(|e| e.to_string())?;
    if !super::sha256(&data)?.eq_ignore_ascii_case("04424AEB49A2BCA0B3B909D0F245150F8FE447C82235AC63C9F9137BEC39AAD7") {
        return Err("Контрольная сумма учебной книги не совпала".into());
    }
    let cfg = load();
    let pack = if clips.is_empty() {
        None
    } else {
        let model = super::lab::speech_pack(&cfg)?;
        voice::warm(&model);
        Some(model)
    };
    let output = src.with_file_name(format!("WinDive-Run-{}.xlsx", std::process::id()));
    {
        use std::io::Write;
        std::fs::File::create_new(&output)
            .and_then(|mut f| f.write_all(&data))
            .map_err(|e| e.to_string())?;
    }
    println!("copy={}", output.display());
    let mut child = std::process::Command::new(r"C:\Program Files\Microsoft Office\root\Office16\EXCEL.EXE")
        .arg("/x")
        .arg(&output)
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .stdin(std::process::Stdio::null())
        .spawn()
        .map_err(|e| e.to_string())?;
    let launched = Instant::now();
    let mut activated = false;
    let mut last = "Ожидание Excel".to_owned();
    let mut book = loop {
        if foreground() && probe::pid_of(unsafe { GetForegroundWindow() }) == child.id() {
            match Book::bind() {
                Ok(b)
                    if string(&b.book, "FullName").is_ok_and(|s| s.eq_ignore_ascii_case(&output.to_string_lossy())) =>
                {
                    break b;
                }
                Ok(_) => last = "Ожидание книги".into(),
                Err(e) => last = e,
            }
        } else if !activated {
            for w in probe::raw_windows().into_iter().filter(|w| w.visible && !w.tool) {
                let h = probe::hwnd(w.hwnd);
                if probe::pid_of(h) == child.id() && class(h) == "XLMAIN" {
                    crate::platform::win::input::activate_window(h);
                    activated = true;
                    break;
                }
            }
        }
        if launched.elapsed() > Duration::from_secs(24) || child.try_wait().ok().flatten().is_some() {
            return Err(format!(
                "Excel не готов · {last} · класс окна {}",
                class(unsafe { GetForegroundWindow() })
            ));
        }
        sleep(Duration::from_millis(180))
    };
    if string(&book.sheet, "Name")? != "Заказы" && book.same() {
        let sheets = prop(&book.book, "Worksheets")?;
        let target = IDispatch::try_from(&call(&sheets, "Item", DISPATCH_PROPERTYGET, Some("Заказы"))?)
            .map_err(|_| "Нет листа")?;
        call(&target, "Activate", DISPATCH_METHOD, None)?;
        book = Book::bind()?;
    }
    let stop = Arc::new(AtomicBool::new(false));
    let mut engine = drive::Drive::new(stop.clone())?;
    engine.local_only = true;
    let physical = user_input_count();
    let ready = || -> R<()> {
        if !book.same() || probe::pid_of(book.top) != child.id() {
            return Err("Excel потерял фокус".into());
        }
        if physical == u64::MAX || physical != user_input_count() {
            return Err("Обнаружено вмешательство или потеря контроля ввода".into());
        }
        Ok(())
    };
    let valid = |sheet: &str| -> R<()> {
        ready()?;
        if !string(&book.book, "FullName")?.eq_ignore_ascii_case(&output.to_string_lossy()) {
            return Err("Открыта другая книга".into());
        }
        if string(&prop(&book.window, "ActiveSheet")?, "Name")? != sheet {
            return Err("Активен другой лист".into());
        }
        Ok(())
    };
    valid("Заказы")?;
    for (addr, want) in [
        ("A7421", "WD-007421"),
        ("G7421", "Новый"),
        ("H7421", "3"),
        ("I7421", "1250"),
        ("J7421", "3750"),
    ] {
        let got = exercise_value(&book, addr)?;
        if got != want {
            return Err(format!("Неверные исходные данные {addr} · {got}"));
        }
    }
    println!("excel_ms={} rows=10000 initial=3750", launched.elapsed().as_millis());
    // Validate the decoded action against a fixed, harmless sequence. Execute the
    // actual transcript, never a fallback when speech doesn't match.
    let plan = [
        "выбери ячейку G7421",
        "напечатай слово Готово",
        "подтверди ввод",
        "выбери ячейку H7421",
        "напечатай 8",
        "подтверди ввод",
        "открой лист Сводка",
        "выбери ячейку E11",
        "открой лист Заказы",
        "сохрани",
    ];
    let mut i = 0;
    let mut apply = |file: usize, cmd: &str, end: Instant, origin: Option<voice::Origin>| -> R<()> {
        let expected = plan.get(i).ok_or("Лишняя команда")?;
        let matches = if let Some(nav) = parse(expected) {
            parse(cmd).transpose()? == Some(nav?)
        } else {
            drive::local(expected).is_some()
                && drive::local(cmd) == drive::local(expected)
                && super::commands::parse(cmd).is_none()
                && parse(cmd).is_none()
        };
        if !matches || file != i {
            return Err(format!("Шаг {}. Ожидалось «{expected}». Получено «{cmd}»", i + 1));
        }
        let before = if i == 7 || i == 8 {
            "Сводка"
        } else {
            "Заказы"
        };
        if matches!(i, 2 | 5) {
            // Excel may refuse COM reads while a value is still in the edit line.
            ready()?;
        } else {
            valid(before)?;
            if i == 1 && book.address()? != "G7421" || i == 4 && book.address()? != "H7421" {
                return Err("Изменилось выделение перед вводом".into());
            }
        }
        let heard = end.elapsed().as_millis();
        engine.origin = origin;
        engine.execute_task(&cfg, cmd, &mut |_| {})?;
        engine.origin = None;
        ready()?;
        let dispatched = end.elapsed().as_millis();
        if i == 1 || i == 4 {
            println!(
                "step={} heard_ms={heard} sent_ms={dispatched} pending_enter=true",
                i + 1
            );
            sleep(Duration::from_millis(60));
        } else {
            let check = || -> R<bool> {
                ready()?;
                Ok(match i {
                    0 => book.address()? == "G7421",
                    2 => exercise_value(&book, "G7421")? == "Готово",
                    3 => book.address()? == "H7421",
                    5 => exercise_value(&book, "H7421")? == "8" && exercise_value(&book, "J7421")? == "10000",
                    6 => string(&prop(&book.window, "ActiveSheet")?, "Name")? == "Сводка",
                    7 => book.address()? == "E11" && exercise_value(&Book::bind()?, "E11")? == "62495960",
                    8 => string(&prop(&book.window, "ActiveSheet")?, "Name")? == "Заказы",
                    9 => bool::try_from(&call(&book.book, "Saved", DISPATCH_PROPERTYGET, None)?).unwrap_or(false),
                    _ => false,
                })
            };
            let wait = Instant::now();
            while !check().unwrap_or(false) {
                ready()?;
                if wait.elapsed() > Duration::from_millis(if i == 9 { 7500 } else { 1300 }) {
                    return Err(format!("Excel не подтвердил шаг {}", i + 1));
                }
                sleep(Duration::from_millis(25));
            }
            valid(if i == 6 || i == 7 {
                "Сводка"
            } else {
                "Заказы"
            })?;
            println!(
                "step={} heard_ms={heard} sent_ms={dispatched} confirmed_ms={}",
                i + 1,
                end.elapsed().as_millis()
            );
        }
        i += 1;
        Ok(())
    };
    if let Some(pack) = pack {
        voice::replay_mode(&pack, clips, &stop, true, |file, s, end, origin| {
            if !origin.as_ref().is_some_and(voice::Origin::valid) {
                return Err("Окно или ввод изменились во время речи".into());
            }
            let task =
                super::addressed::command(s, true).ok_or_else(|| format!("Нет обращения в файле {}", file + 1))?;
            apply(file, &task, end, origin)
        })?;
    } else {
        for (file, task) in plan.iter().enumerate() {
            apply(file, task, Instant::now(), None)?
        }
    }
    if i != plan.len() {
        return Err("Маршрут не завершён".into());
    }
    println!("G7421=Готово H7421=8 J7421=10000 E11=62495960 saved=true");
    Ok(())
}
/// Only switch existing tabs of an already open exercise workbook. Never write or save.
#[cfg(feature = "desktop-lab")]
pub fn ribbon(src: &std::path::Path, clips: &[std::ffi::OsString]) -> R<()> {
    use super::{commands, drive, load, voice};
    use crate::platform::{uia::control, win::ax::LiveTree};
    use std::{
        sync::{Arc, atomic::AtomicBool},
        thread::sleep,
        time::{Duration, Instant},
    };
    use windows::Win32::UI::HiDpi::{DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2, SetThreadDpiAwarenessContext};
    let stem = src.file_stem().and_then(|v| v.to_str()).ok_or("Путь")?;
    if !src.is_absolute()
        || src.extension().and_then(|v| v.to_str()) != Some("xlsx")
        || stem
            .strip_prefix("WinDive-Run-")
            .and_then(|v| v.parse::<u32>().ok())
            .is_none()
        || clips.len() > 8
    {
        return Err("Только копия учебной книги".into());
    }
    unsafe {
        let _ = SetThreadDpiAwarenessContext(DPI_AWARENESS_CONTEXT_PER_MONITOR_AWARE_V2);
    }
    let h = probe::raw_windows()
        .into_iter()
        .filter(|w| w.visible && !w.cloaked && !w.tool && w.class == "XLMAIN")
        .map(|w| probe::hwnd(w.hwnd))
        .find(|&h| {
            let mut b = [0u16; 260];
            let size = unsafe { GetWindowTextW(h, &mut b) };
            let title = String::from_utf16_lossy(&b[..size.max(0) as usize]);
            title
                .strip_prefix(stem)
                .is_some_and(|v| v.starts_with(".xlsx") || v.starts_with(' '))
                && probe::image_path(probe::pid_of(h)).is_some_and(|p| p.to_lowercase().ends_with("\\excel.exe"))
        })
        .ok_or("Учебное окно Excel не найдено")?;
    if unsafe { GetForegroundWindow() } != h {
        crate::platform::win::input::activate_window(h);
        sleep(Duration::from_millis(360))
    }
    let book = Book::bind()?;
    let cfg = load();
    let stop = Arc::new(AtomicBool::new(false));
    let mut engine = drive::Drive::new(stop.clone())?;
    engine.local_only = true;
    let input = user_input_count();
    let valid = || -> R<()> {
        if input == u64::MAX || input != user_input_count() {
            return Err("Изменился счётчик ввода".into());
        }
        if h != book.top || !book.same() {
            return Err("Excel потерял фокус".into());
        }
        if !string(&book.book, "FullName")?.eq_ignore_ascii_case(&src.to_string_lossy())
            || string(&prop(&book.window, "ActiveSheet")?, "Name")? != "Заказы"
        {
            return Err(CHANGED.into());
        }
        Ok(())
    };
    valid()?;
    if exercise_value(&book, "A7421")? != "WD-007421" || exercise_value(&book, "J7421")? != "10000" {
        return Err("Не та книга".into());
    }
    let mut tree = LiveTree::new()?;
    let start = Instant::now();
    let nodes = tree.snapshot(h.0 as isize)?;
    let tabs: Vec<_> = nodes
        .iter()
        .filter(|n| n.kind == control::TAB_ITEM)
        .map(|n| (&n.name, n.selected))
        .collect();
    println!(
        "nodes={} read_ms={} tabs={tabs:?}",
        nodes.len(),
        start.elapsed().as_millis()
    );
    if clips.is_empty() {
        return Ok(());
    }
    engine.nav.start();
    let pack = super::lab::speech_pack(&cfg)?;
    let mut count = 0;
    voice::replay_mode(&pack, clips, &stop, true, |file, s, end, origin| {
        valid()?;
        let cmd = super::addressed::command(s, true).ok_or("Нет обращения")?;
        let Some(commands::Intent::Press(q)) = commands::parse(&cmd) else {
            return Err("Только переключение вкладок".into());
        };
        if file != count
            || !matches!(
                q.as_str(),
                "вкладку данные"
                    | "вкладку формулы"
                    | "вкладку вид"
                    | "вкладку главная"
                    | "вкладку вставка"
                    | "вкладку главное"
                    | "вкладку главные"
            )
            || !origin.as_ref().is_some_and(voice::Origin::valid)
        {
            return Err("Проверьте команду и активное окно".into());
        }
        let candidates = commands::matches(&nodes, &q, false);
        if candidates.len() != 1 || commands::score(&candidates[0], &q) < 6 {
            return Err(format!("Цель не найдена однозначно · {q}"));
        }
        engine.origin = origin;
        let heard = end.elapsed().as_millis();
        engine.execute_task(&cfg, &cmd, &mut |_| {})?;
        engine.origin = None;
        println!(
            "tab={q} heard_ms={heard} sent_ms={} result={:?}",
            end.elapsed().as_millis(),
            engine.result
        );
        valid()?;
        for _ in 0..6 {
            let observed = tree.snapshot(h.0 as isize)?;
            if observed
                .iter()
                .any(|n| n.selected == Some(true) && commands::score(n, &q) >= 6)
            {
                println!("tab={q} confirmed_ms={}", end.elapsed().as_millis());
                count += 1;
                return Ok(());
            }
            sleep(Duration::from_millis(30))
        }
        Err("Не удалось подтвердить вкладку".into())
    })?;
    valid()?;
    if count != clips.len() {
        return Err("Пропуск команды".into());
    }
    println!("verified_tabs={count}");
    Ok(())
}
