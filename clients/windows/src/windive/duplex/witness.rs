//! Read-only proof of an edit. Compare only the inserted range in memory.
//! Never request WM_GETTEXT, the clipboard, or IUIAutomationValuePattern::CurrentValue.
use super::{Field, addressed, dictation, probe};
use std::time::{Duration, Instant};
use windows::{
    Win32::{
        Foundation::{LPARAM, WPARAM},
        UI::{
            Accessibility::{
                IUIAutomationElement, IUIAutomationTextPattern, IUIAutomationTextRange,
                TextPatternRangeEndpoint_End as END, TextPatternRangeEndpoint_Start as START, TextUnit_Character,
                UIA_TextPatternId,
            },
            WindowsAndMessaging::{SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_GETTEXTLENGTH},
        },
    },
    core::BSTR,
};

const BLOCKED: &str = "Не подтверждено безопасное поле ввода. Установите курсор в доступное поле.";
const LIMIT: Duration = Duration::from_millis(120);
const EM_GETSEL: u32 = 0xb0;
const EM_GETPASSWORDCHAR: u32 = 0xd2;

pub(super) fn unmasked(h: isize) -> bool {
    // Password masking can be set by EM_SETPASSWORDCHAR even without ES_PASSWORD.
    query(h, EM_GETPASSWORDCHAR, 0, 0) == Some(0)
}

fn query(h: isize, id: u32, w: usize, l: isize) -> Option<usize> {
    let mut out = 0;
    // SAFETY: only native Edit messages below WM_USER, marshalled by Windows.
    // The only pointers used are to caller-owned u32 selection indices.
    let ok = unsafe {
        SendMessageTimeoutW(
            probe::hwnd(h),
            id,
            WPARAM(w),
            LPARAM(l),
            SMTO_ABORTIFHUNG,
            25,
            Some(&mut out),
        )
    };
    (ok.0 != 0).then_some(out)
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Range {
    length: usize,
    start: usize,
    end: usize,
}
impl Range {
    fn native(h: isize) -> Option<Self> {
        let mut a = u32::MAX;
        let mut b = u32::MAX;
        query(
            h,
            EM_GETSEL,
            (&mut a as *mut u32) as usize,
            (&mut b as *mut u32) as isize,
        )?;
        let length = query(h, WM_GETTEXTLENGTH, 0, 0)?;
        (a <= b && b as usize <= length && b != u32::MAX).then_some(Self {
            length,
            start: a as usize,
            end: b as usize,
        })
    }
    fn after(self, text: &str) -> Option<Self> {
        if self.start > self.end || self.end > self.length || text.is_empty() || text.chars().any(char::is_control) {
            return None;
        }
        let n = text.encode_utf16().count();
        let caret = self.start.checked_add(n)?;
        let length = (self.length - (self.end - self.start)).checked_add(n)?;
        Some(Self {
            length,
            start: caret,
            end: caret,
        })
    }
}

#[test]
fn verify_classic_length_and_caret() {
    let after = |(length, start, end), text: &str| {
        Range { length, start, end }
            .after(text)
            .map(|r| (r.length, r.start, r.end))
    };
    assert_eq!(after((8, 2, 7), "я😀"), Some((6, 5, 5)));
    assert_eq!(after((8, 8, 8), "ветер"), Some((13, 13, 13)));
    assert_eq!(after((3, 0, 3), "кот"), Some((3, 3, 3)));
    assert_eq!(after((3, 0, 4), "нет"), None);
}

// UIA can expose text ranges even when no native Edit HWND exists. FindText
// receives the insertion itself as a plain string and never returns the field text.
fn pattern(el: &IUIAutomationElement) -> Option<IUIAutomationTextPattern> {
    // SAFETY: all COM objects live on the same executor apartment.
    unsafe {
        el.GetCurrentPatternAs::<IUIAutomationTextPattern>(UIA_TextPatternId)
            .ok()
    }
}
fn selection(p: &IUIAutomationTextPattern) -> Option<IUIAutomationTextRange> {
    unsafe {
        let ranges = p.GetSelection().ok()?;
        if ranges.Length().ok()? != 1 {
            return None;
        }
        ranges.GetElement(0).ok()
    }
}
pub(super) fn read_only_selection(el: &IUIAutomationElement) -> bool {
    use windows::Win32::UI::Accessibility::UIA_IsReadOnlyAttributeId;
    pattern(el)
        .and_then(|p| selection(&p))
        .and_then(|range| unsafe { range.GetAttributeValue(UIA_IsReadOnlyAttributeId).ok() })
        .is_some_and(|v| explicit_read_only(&v))
}

fn explicit_read_only(value: &windows::Win32::System::Variant::VARIANT) -> bool {
    value.vt() == windows::Win32::System::Variant::VT_BOOL && bool::try_from(value).ok() == Some(true)
}

#[test]
fn omitted_readonly_attribute_is_not_a_denial() {
    use windows::Win32::System::Variant::VARIANT;
    assert!(!explicit_read_only(&VARIANT::from(false)));
    assert!(explicit_read_only(&VARIANT::from(true)));
    assert!(!explicit_read_only(&VARIANT::default()));
    assert!(!explicit_read_only(&VARIANT::from(0i32)));
}
fn offset(range: &IUIAutomationTextRange) -> Option<i32> {
    // Bounded count. Changing a clone never selects anything on screen.
    const CAP: i32 = 32768;
    unsafe {
        let c = range.Clone().ok()?;
        let moved = c.MoveEndpointByUnit(START, TextUnit_Character, -CAP).ok()?;
        (moved <= 0 && moved > -CAP).then(|| -moved)
    }
}
#[derive(Clone, Copy)]
enum Place {
    Append(i32),
    Caret(i32),
}
fn append_prefix(start: i32, caret: i32) -> Option<i32> {
    caret.checked_sub(start).filter(|n| *n >= 0)
}
#[test]
fn chromium_offsets_are_relative_to_the_editor() {
    assert_eq!(append_prefix(12, 18), Some(6));
    assert_eq!(append_prefix(12, 12), Some(0));
    assert_eq!(append_prefix(12, 10), None);
}
fn place(el: &IUIAutomationElement) -> Option<Place> {
    let p = pattern(el)?;
    // Chrome can return no selection in an empty edit, or update the
    // selection later than the text. At end of field we can use the range
    // itself as proof, without requiring a second caret notification.
    unsafe {
        let doc = p.DocumentRange().ok();
        if doc
            .as_ref()
            .is_some_and(|d| d.CompareEndpoints(START, d, END).ok() == Some(0))
        {
            return Some(Place::Append(0));
        }
        let r = selection(&p)?;
        let pos = offset(&r)?;
        if let Some(d) = doc {
            // Chromium offsets may include the entire page before this
            // editable. At an inline boundary the caret and the preceding
            // text end can compare unequal despite the same character offset.
            let end = d.Clone().ok()?;
            end.MoveEndpointByRange(START, &d, END).ok()?;
            if d.CompareEndpoints(END, &r, START).ok() == Some(0) || offset(&end) == Some(pos) {
                return append_prefix(offset(&d)?, pos).map(Place::Append);
            }
        }
        Some(Place::Caret(pos))
    }
}
// UIA performs the search inside the focused provider. No clipboard or logged readback.
pub(crate) fn select_unique(owner:isize, text:&str, mut allowed:impl FnMut()->bool) -> Result<bool, ()> {
    let mut current=|| allowed() && crate::scene::window()==owner;
    if text.trim().is_empty() || !current() { return Ok(false); }
    let mut attempted=false;
    (|| -> Option<bool> {
        let pid=probe::owner_of(probe::hwnd(owner)).0;
        let field=Field::bind(pid,false)?;
        let uia_el = match &field {
            Field::Automation(_, el, _) => Some(el.clone()),
            Field::Native(h) => super::focus_api().and_then(|api| unsafe { api.ElementFromHandle(probe::hwnd(*h)).ok() }),
            Field::Window(_) => None,
        };
        if let Some(el) = uia_el.as_ref()
            && let Some(p) = pattern(el)
        {
            let needle=BSTR::from(text);
            // SAFETY: all UIA calls stay in the executor apartment. Compare the
            // first and last occurrence before making the only selection change.
            unsafe {
                let doc=p.DocumentRange().ok()?;
                let first=doc.FindText(&needle,false,false).ok()?;
                if first.CompareEndpoints(START,&first,END).ok()? >= 0 {return None;}
                // Forward search past `first` works across all UIA TextPattern providers (including Word).
                let tail=doc.Clone().ok()?;
                tail.MoveEndpointByRange(START,&first,END).ok()?;
                if tail.FindText(&needle,false,false).is_ok() || !field.current(pid) || !current() {return None;}
                let same=|r:&IUIAutomationTextRange| {
                    first.CompareEndpoints(START,r,START).ok()==Some(0)
                        && first.CompareEndpoints(END,r,END).ok()==Some(0)
                };
                attempted=true;
                first.Select().ok()?;
                let until=Instant::now()+Duration::from_millis(160);
                loop {
                    if !field.current(pid) || !current() {return Some(false);}
                    if selection(&p).is_some_and(|r| same(&r)) {return Some(true);}
                    if Instant::now()>=until {return Some(false);}
                    std::thread::sleep(Duration::from_millis(12));
                }
            }
        }
        // Fallback for classic Win32 Edit controls (which lack UIA TextPattern).
        // `Field::Native` is already verified non-password (`ES_PASSWORD == 0`, `unmasked`).
        let Field::Native(h) = field else { return None };
        if !unmasked(h) || !field.current(pid) || !current() { return None; }
        let len = query(h, WM_GETTEXTLENGTH, 0, 0)?;
        if len == 0 || len > 65536 { return None; }
        let needle: Vec<u16> = text.encode_utf16().collect();
        if needle.is_empty() || needle.len() > len { return None; }
        let mut buf = vec![0u16; len + 1];
        const WM_GETTEXT: u32 = 0x000D;
        const EM_SETSEL: u32 = 0x00B1;
        const EM_SCROLLCARET: u32 = 0x00B7;
        let read = query(h, WM_GETTEXT, buf.len(), buf.as_mut_ptr() as isize)?;
        let hay = &buf[..read.min(len)];
        let mut found: Option<(usize, usize)> = None;
        let mut i = 0;
        while i + needle.len() <= hay.len() {
            if &hay[i..i + needle.len()] == needle.as_slice() {
                if found.is_some() {
                    buf.fill(0);
                    return None;
                }
                found = Some((i, i + needle.len()));
                i += needle.len();
            } else {
                i += 1;
            }
        }
        buf.fill(0);
        let (start, end) = found?;
        if !field.current(pid) || !current() { return None; }
        attempted = true;
        query(h, EM_SETSEL, start, end as isize)?;
        let _ = query(h, EM_SCROLLCARET, 0, 0);
        let until = Instant::now() + Duration::from_millis(120);
        loop {
            if !field.current(pid) || !current() { return Some(false); }
            if let Some(r) = Range::native(h) && r.start == start && r.end == end {
                return Some(true);
            }
            if Instant::now() >= until { return Some(false); }
            std::thread::sleep(Duration::from_millis(10));
        }
    })().filter(|ok| *ok).map(Ok).unwrap_or(if attempted { Err(()) } else { Ok(false) })
}

// A local observation, never a grant to select or replace anything. No text readback.
pub(crate) fn selection_state(owner:isize) -> Option<&'static str> {
    let focus=addressed::focus();
    if focus.0!=owner || !addressed::valid_focus(focus,focus) {return None;}
    let pid=probe::owner_of(probe::hwnd(owner)).0;
    let field=Field::bind(pid,false)?;
    if !field.current(pid) {return None;}
    let (empty,caret,all)=match &field {
        Field::Native(h)=>{
            let r=Range::native(*h)?;
            (r.length==0,r.start==r.end,r.start==0 && r.end==r.length)
        }
        Field::Automation(_,el,_)=>unsafe {
            let p=pattern(el)?;
            let d=p.DocumentRange().ok()?;
            let r=selection(&p)?;
            (d.CompareEndpoints(START,&d,END).ok()?==0,
             r.CompareEndpoints(START,&r,END).ok()?==0,
             r.CompareEndpoints(START,&d,START).ok()?==0 && r.CompareEndpoints(END,&d,END).ok()?==0)
        },
        Field::Window(_)=>return None,
    };
    let state=if empty {"empty"} else if caret {"caret"} else if all {"all_selected"} else {"partial_selection"};
    (field.current(pid) && addressed::valid_focus(focus,addressed::focus())).then_some(state)
}

// Inspect endpoints only. Never copy a document or read a password.
pub(crate) fn editor_boundary(owner:isize, key:&str) -> bool {
    fn matches(owner:isize,key:&str)->Option<bool>{
        let pid=probe::owner_of(probe::hwnd(owner)).0;
        let field=Field::bind(pid,false)?;
        if !field.current(pid) {return None;}
        let Field::Automation(_,el,_)=&field else {return None};
        let p=pattern(el)?;
        let r=selection(&p)?;
        unsafe {
            let d=p.DocumentRange().ok()?;
            let first=r.CompareEndpoints(START,&d,START).ok()?==0;
            let mut last=r.CompareEndpoints(END,&d,END).ok()?==0;
            // Rich editors like Word keep an immutable trailing paragraph break (\r) at DocumentRange::END.
            if !last && key=="ctrl+end" && let Ok(tail)=d.Clone()
                && tail.MoveEndpointByRange(START,&d,END).is_ok()
                && tail.MoveEndpointByUnit(START,TextUnit_Character,-1).ok()==Some(-1)
                && tail.GetText(2).ok().is_some_and(|s| matches!(s.to_string().as_str(),"\r"|"\n"))
            {
                last=r.CompareEndpoints(END,&tail,START).ok()==Some(0);
            }
            let empty=r.CompareEndpoints(START,&r,END).ok()?==0;
            Some(field.current(pid) && match key {
                "ctrl+a"=>first && last && !empty,
                "ctrl+home"=>first && empty,
                "ctrl+end"=>last && empty,
                _=>false,
            })
        }
    }
    matches(owner,key)==Some(true)
}

fn inserted(el: &IUIAutomationElement, before: Place, text: &str, until: Instant) -> Option<bool> {
    if text.is_empty() || text.chars().any(char::is_control) {
        return None;
    }
    let count = i32::try_from(text.chars().count()).ok()?;
    let p = pattern(el)?;
    // SAFETY: only transient provider ranges are modified. Selection is never changed.
    unsafe {
        let r = match before {
            Place::Append(prefix) => {
                let doc = p.DocumentRange().ok()?;
                if prefix > 0 && doc.MoveEndpointByUnit(START, TextUnit_Character, prefix).ok()? != prefix {
                    return Some(false);
                }
                doc
            }
            Place::Caret(pos) => {
                let r = selection(&p)?;
                if Instant::now() >= until
                    || r.CompareEndpoints(START, &r, END).ok()? != 0
                    || offset(&r)? != pos.checked_add(count)?
                    || Instant::now() >= until
                    || r.MoveEndpointByUnit(START, TextUnit_Character, -count).ok()? != -count
                {
                    return Some(false);
                }
                r
            }
        };
        if Instant::now() >= until {
            return Some(false);
        }
        // A substring is insufficient, including a complete earlier occurrence.
        if let Ok(found) = r.FindText(&BSTR::from(text), false, false)
            && r.CompareEndpoints(START, &found, START).ok() == Some(0)
            && r.CompareEndpoints(END, &found, END).ok() == Some(0)
        {
            return Some(true);
        }
        // Providers can support ranges but lack FindText. Check that the range is
        // exactly the expected size before comparing it. No surrounding content,
        // no document-wide ValuePattern and no string retained in the session.
        if Instant::now() >= until
            || count > 96
            || el.CurrentIsPassword().ok()?.as_bool()
            || !el.CurrentHasKeyboardFocus().ok()?.as_bool()
        {
            return Some(false);
        }
        let length = r.Clone().ok()?;
        length.MoveEndpointByRange(END, &r, START).ok()?;
        if length.MoveEndpointByUnit(END, TextUnit_Character, count).ok()? != count
            || length.CompareEndpoints(END, &r, END).ok()? != 0
        {
            return Some(false);
        }
        let size = i32::try_from(text.encode_utf16().count()).ok()?;
        let actual = length.GetText(size + 1).ok()?;
        Some(actual == BSTR::from(text))
    }
}

// ValuePattern is a second proof for browser Edit controls when TextPattern
// exposes a selection but rebases its positions after replacement. Keep only
// a digest of the expected value. Surrounding text never leaves this stack.
fn edit_value(el: &IUIAutomationElement) -> Option<String> {
    use windows::Win32::UI::Accessibility::{IUIAutomationValuePattern, UIA_EditControlTypeId, UIA_ValuePatternId};
    unsafe {
        if el.CurrentIsPassword().ok()?.as_bool() || !el.CurrentHasKeyboardFocus().ok()?.as_bool()
            || el.CurrentControlType().ok()? != UIA_EditControlTypeId {
            return None;
        }
        let value = el.GetCurrentPatternAs::<IUIAutomationValuePattern>(UIA_ValuePatternId).ok()?.CurrentValue().ok()?;
        (value.len() <= 2048).then(|| value.to_string())
    }
}

fn value_projection(el: &IUIAutomationElement, text: &str) -> Option<[u8;32]> {
    let original = edit_value(el)?;
    let p = pattern(el)?;
    unsafe {
        let doc = p.DocumentRange().ok()?;
        let selected = selection(&p)?;
        // A Value and TextPattern pair can have different representations.
        // Only project a range for which they agree on the before image.
        let full = doc.GetText(2049).ok()?;
        let full = full.to_string();
        if full != original && full.strip_suffix('\n') != Some(&original) {
            return None;
        }
        let base = offset(&doc)?;
        let start = usize::try_from(offset(&selected)?.checked_sub(base)?).ok()?;
        let end = selected.Clone().ok()?;
        end.MoveEndpointByRange(START, &selected, END).ok()?;
        let end = usize::try_from(offset(&end)?.checked_sub(base)?).ok()?;
        let index = |n| original.char_indices().nth(n).map(|p|p.0)
            .or_else(||(original.chars().count()==n).then_some(original.len()));
        let low = index(start)?;
        let high = index(end)?;
        if high < low || low == high && text.is_empty() {return None;}
        crate::settings::digest(format!("{}{text}{}", &original[..low], &original[high..]).as_bytes()).ok()
    }
}

enum Expectation {
    Native(Range),
    Automation(Option<Place>, Option<[u8;32]>),
    Address,
    Number(f64),
    EmptyEdit,
    Unsupported,
}

impl Expectation {
    fn new(field: &Field, text: &str) -> Self {
        match field {
            Field::Native(h) => Range::native(*h).and_then(|v| v.after(text)).map(Self::Native),
            // Chromium search suggestions can rebase the document range.
            // Verify the entire value only when this same Edit was empty.
            // equals performs a provider-side comparison, without fetching text.
            Field::Automation(..) if field.equals("") => Some(Self::EmptyEdit),
            Field::Automation(_, el, _) => {
                let (position, value) = (place(el), value_projection(el,text));
                (position.is_some() || value.is_some()).then_some(Self::Automation(position,value))
            }
            Field::Window(_) => None,
        }
        .unwrap_or(Self::Unsupported)
    }
}

pub(crate) struct TextWitness {
    focus: addressed::Focus,
    lease: Option<Instant>,
    pid: u32,
    birth: u64,
    field: Field,
    expected: Expectation,
}

impl TextWitness {
    // Emitted exclusively before dispatch. A failed postcondition must never
    // prompt the planner to insert the same URL again.
    pub(crate) const ADDRESS_BUSY: &'static str = "Адресная строка занята. Адрес не введён.";
    pub(super) fn bound(r: &super::Recipient, text: &str) -> Self {
        Self {
            focus: r.focus,
            lease: Some(r.stream.idle),
            pid: r.pid,
            birth: r.birth,
            field: r.field.clone(),
            expected: Expectation::new(&r.field, text),
        }
    }
    pub fn begin(text: &str, address: bool) -> Result<Self, String> {
        let start = Instant::now();
        let focus = addressed::focus();
        if text.is_empty() || text.contains('\0') || !addressed::valid_focus(focus, focus) {
            return Err(BLOCKED.into());
        }
        let pid = probe::owner_of(probe::hwnd(focus.0)).0;
        if pid == 0 || pid == std::process::id() {
            return Err(BLOCKED.into());
        }
        let birth = probe::start_time(pid).ok_or(BLOCKED)?;
        // Only a full URL in the actual browser address field can use the
        // whole-value witness. Compare locally without fetching its contents.
        // The same HWND, process identity and physical input generation are required
        // before and after binding, and again immediately before dispatch.
        let url =
            (text.starts_with("https://") || text.starts_with("http://")) && !text.chars().any(char::is_whitespace);
        if address && !url {
            return Err(BLOCKED.into());
        }
        let mut candidate = url.then(|| Field::browser_address(pid)).flatten();
        if address || candidate.is_some() {
            // During Ctrl+A Chrome can destroy the accessibility proxy. A
            // stale COM pointer never becomes valid by polling it. Re-bind
            // before ANY input, with the original HWND, user epoch, PID,
            // birth time, exact address label and writable edit proof.
            // After dispatch confirmed() uses only the original element.
            loop {
                if !addressed::valid_focus(focus, addressed::focus()) || probe::start_time(pid) != Some(birth) {
                    return Err(BLOCKED.into());
                }
                if let Some(field) = candidate.take() {
                    let witness = Self {
                        focus,
                        lease: None,
                        pid,
                        birth,
                        field,
                        expected: Expectation::Address,
                    };
                    if witness.valid() && start.elapsed() <= Duration::from_millis(1250) {
                        return Ok(witness);
                    }
                }
                if !address || start.elapsed() >= Duration::from_millis(850) {
                    return Err(if address { Self::ADDRESS_BUSY } else { BLOCKED }.into());
                }
                std::thread::sleep(Duration::from_millis(18));
                candidate = Field::browser_address(pid);
            }
        }
        let (field, expected) = if let Some(field) = Field::bind(pid, false) {
            let expected = Expectation::new(&field, text);
            (field, expected)
        } else if !address
            && !url
            && !crate::drive::private_text(text)
            && !crate::drive::sensitive(text)
            && let Some(field) = Field::bind_canvas(focus.0, pid)
        {
            (field, Expectation::Unsupported)
        } else {
            return Err(BLOCKED.into());
        };
        if !addressed::valid_focus(focus, addressed::focus()) {
            return Err(BLOCKED.into());
        }
        Ok(Self {
            focus,
            lease: None,
            pid,
            birth,
            field,
            expected,
        })
    }

    pub fn can_batch(&self) -> bool {
        match &self.field {
            Field::Native(h) => probe::class_name(probe::hwnd(*h)).eq_ignore_ascii_case("edit"),
            // Validated browsers and UIA editors accept a bounded packet.
            // Readback support is independent of the right to insert text.
            Field::Automation(_, el, _) => unsafe {
                el.CurrentClassName()
                    .is_ok_and(|s| !s.to_string().to_ascii_lowercase().contains("richedit"))
            },
            // Modern Electron/Qt/WebView custom editors handle bounded Unicode bursts smoothly.
            Field::Window(_) => true,
        }
    }

    /// Fast, zero-RPC check used between typing packets of a single already-verified
    /// dictation phrase. Ignores incidental mouse moves/scrolls/caret nudges inside
    /// the same window while immediately stopping on window switch, Esc, or password focus.
    pub fn fast_valid(&self) -> bool {
        let same_window = self.focus.0 != 0 && crate::scene::window() == self.focus.0;
        let native_ok = match &self.field {
            Field::Native(h) => super::native_edit(self.pid) == Ok(Some(*h)),
            _ => super::native_edit(self.pid).is_ok(),
        };
        same_window
            && native_ok
            && probe::start_time(self.pid) == Some(self.birth)
            && self
                .lease
                .is_none_or(|expected| dictation::idle_since() == Some(expected))
            && crate::scene::window() == self.focus.0
    }

    pub fn valid(&self) -> bool {
        let same = || addressed::valid_focus(self.focus, crate::voice::speech_focus(self.lease.is_some()));
        same()
            && probe::start_time(self.pid) == Some(self.birth)
            && self.field.current(self.pid)
            && self
                .lease
                .is_none_or(|expected| dictation::idle_since() == Some(expected))
            && same()
    }

    pub fn confirmed(&self, text: &str) -> bool {
        self.verify(text) == Some(true)
    }

    pub(crate) fn address(&self) -> bool {
        matches!(self.expected, Expectation::Address)
    }

    pub(crate) fn visual_edit(&self) -> bool {
        !self.address() && !matches!(&self.field, Field::Native(_))
    }

    /// No readback is different from a confirmed mismatch. Neither permits a retry.
    // A spin control represents one scalar. Never select a whole document or
    // an ordinary numeric-looking edit on the basis of the incoming text.
    pub(crate) fn scalar_target(&mut self, text: &str) -> bool {
        use windows::Win32::UI::Accessibility::UIA_SpinnerControlTypeId;
        let Field::Automation(_, el, _) = &self.field else { return false };
        let Ok(value) = text.replace(',', ".").parse::<f64>() else { return false };
        if !value.is_finite() || unsafe { el.CurrentControlType() }.ok() != Some(UIA_SpinnerControlTypeId)
            || !self.valid() { return false; }
        self.expected = Expectation::Number(value);
        true
    }

    pub fn verify(&self, text: &str) -> Option<bool> {
        if matches!(self.expected, Expectation::Unsupported) {
            return None;
        }
        let until = Instant::now() + LIMIT;
        loop {
            if !self.valid() {
                return None;
            }
            let observed = match (&self.field, &self.expected) {
                (Field::Native(h), Expectation::Native(want)) => Range::native(*h).map(|now| now == *want),
                (Field::Automation(_, el, _), Expectation::Automation(pos, value)) => {
                    if let Some(expected) = value
                        && let Some(actual) = edit_value(el).and_then(|v| crate::settings::digest(v.as_bytes()).ok()) {
                        // A correct substring cannot overrule a different whole field.
                        Some(actual == *expected)
                    } else {
                        pos.and_then(|position| inserted(el, position, text, until))
                    }
                }
                (Field::Automation(_, el, _), Expectation::Number(want)) => unsafe {
                    use windows::Win32::UI::Accessibility::{IUIAutomationRangeValuePattern, UIA_RangeValuePatternId};
                    el.GetCurrentPatternAs::<IUIAutomationRangeValuePattern>(UIA_RangeValuePatternId)
                        .and_then(|p| p.CurrentValue()).ok().map(|actual| actual == *want)
                },
                (_, Expectation::Address | Expectation::EmptyEdit) => Some(self.field.equals(text)),
                _ => None,
            };
            if observed == Some(true) || Instant::now() >= until {
                return self.valid().then_some(observed).flatten();
            }
            std::thread::sleep(Duration::from_millis(10));
        }
    }
}
