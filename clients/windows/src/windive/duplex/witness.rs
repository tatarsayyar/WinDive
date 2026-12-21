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
const LIMIT: Duration = Duration::from_millis(220);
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
pub(super) fn writable_selection(el: &IUIAutomationElement) -> bool {
    use windows::Win32::UI::Accessibility::UIA_IsReadOnlyAttributeId;
    // Check only the Boolean attribute. Do not read the selected text.
    pattern(el).and_then(|p| selection(&p)).and_then(|range| unsafe {
        range.GetAttributeValue(UIA_IsReadOnlyAttributeId).ok()
    }).is_some_and(|v| explicit_writable(&v))
}
fn explicit_writable(value: &windows::Win32::System::Variant::VARIANT) -> bool {
    value.vt() == windows::Win32::System::Variant::VT_BOOL && bool::try_from(value).ok() == Some(false)
}
#[test]
fn rich_editor_requires_explicit_false_readonly_attribute() {
    use windows::Win32::System::Variant::VARIANT;
    assert!(explicit_writable(&VARIANT::from(false)));
    assert!(!explicit_writable(&VARIANT::from(true)));
    assert!(!explicit_writable(&VARIANT::default()));
    assert!(!explicit_writable(&VARIANT::from(0i32)));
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
    assert_eq!(append_prefix(12,18), Some(6));
    assert_eq!(append_prefix(12,12), Some(0));
    assert_eq!(append_prefix(12,10), None);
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

enum Expectation {
    Native(Range),
    Automation(Place),
    Address,
    Unsupported,
}

fn batch_proof(hotkey: bool, continuous: bool, has_range: bool) -> bool {
    has_range || (hotkey && continuous)
}

#[test]
fn missing_range_only_allows_packets_in_a_bound_hotkey_editor() {
    assert!(batch_proof(true, true, false));
    assert!(!batch_proof(false, true, false));
    assert!(!batch_proof(true, false, false));
    assert!(batch_proof(false, false, true));
}

pub(crate) struct TextWitness {
    focus: addressed::Focus,
    lease: Option<Instant>,
    pid: u32,
    birth: u64,
    field: Field,
    expected: Expectation,
    hotkey: bool,
}

impl TextWitness {
    // Emitted exclusively before dispatch. A failed postcondition must never
    // prompt the planner to insert the same URL again.
    pub(crate) const ADDRESS_BUSY: &'static str = "Адресная строка занята. Адрес не введён.";
    pub(super) fn bound(r: &super::Recipient) -> Self {
        let expected = match &r.field {
            Field::Automation(_, el, true) => place(el).map(Expectation::Automation),
            _ => None,
        }.unwrap_or(Expectation::Unsupported);
        Self {
            focus: r.focus, lease: Some(r.stream.idle), pid: r.pid, birth: r.birth,
            field: r.field.clone(), expected, hotkey: true,
        }
    }
    pub fn begin(text: &str, address: bool) -> Result<Self, String> {
        let start = Instant::now();
        let focus = addressed::focus();
        let lease = dictation::insert_lease().map_err(|_| "Состояние микрофона изменилось. Повторите диктовку.")?;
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
        // The same HWND, physical input generation and audio lease are required
        // before and after binding, and again immediately before dispatch.
        let url = (text.starts_with("https://") || text.starts_with("http://"))
            && !text.chars().any(char::is_whitespace);
        if address && !url {return Err(BLOCKED.into());}
        let mut candidate = url.then(|| Field::browser_address(pid)).flatten();
        if address || candidate.is_some() {
            // During Ctrl+A Chrome can destroy the accessibility proxy. A
            // stale COM pointer never becomes valid by polling it. Re-bind
            // before ANY input, with the original HWND, user epoch, PID,
            // birth time, lease, exact address label and writable edit proof.
            // After dispatch confirmed() uses only the original element.
            loop {
                if !addressed::valid_focus(focus, addressed::focus())
                    || dictation::insert_lease() != Ok(lease)
                    || probe::start_time(pid) != Some(birth) {
                    return Err(BLOCKED.into());
                }
                if let Some(field)=candidate.take(){
                    let witness=Self{focus,lease,pid,birth,field,expected:Expectation::Address,hotkey:false};
                    if witness.valid() && start.elapsed()<=Duration::from_millis(1250){return Ok(witness)}
                }
                if !address || start.elapsed()>=Duration::from_millis(850){
                    return Err(if address{Self::ADDRESS_BUSY}else{BLOCKED}.into());
                }
                std::thread::sleep(Duration::from_millis(18));
                candidate=Field::browser_address(pid);
            }
        }
        let field = Field::bind(pid, false).ok_or(BLOCKED)?;
        let expected = match &field {
            Field::Native(h) => Range::native(*h).and_then(|v| v.after(text)).map(Expectation::Native),
            Field::Automation(_, el, _) => place(el).map(Expectation::Automation),
        }
        .unwrap_or(Expectation::Unsupported);
        if start.elapsed() > Duration::from_millis(300) || !addressed::valid_focus(focus, addressed::focus()) {
            return Err(BLOCKED.into());
        }
        Ok(Self {
            focus,
            lease,
            pid,
            birth,
            field,
            expected,
            hotkey: false,
        })
    }

    /// Drafting may insert at a caret but must never replace a selection.
    pub(crate) fn draft_caret(&self) -> bool {
        self.valid() && match &self.field {
            Field::Native(h) => Range::native(*h).is_some_and(|r| r.start == r.end),
            Field::Automation(_, el, _) => pattern(el)
                .and_then(|p| selection(&p))
                .is_some_and(|r| unsafe { r.CompareEndpoints(START, &r, END).ok() == Some(0) }),
        }
    }

    pub(crate) fn batch_draft(&self) -> bool {
        match &self.field {
            Field::Native(h) => probe::class_name(probe::hwnd(*h)).eq_ignore_ascii_case("edit"),
            Field::Automation(..) => self.can_batch(),
        }
    }

    pub fn can_batch(&self) -> bool {
        let Field::Automation(_, el, continuous) = &self.field else { return false; };
        // Contenteditable fields can expose a writable ValuePattern without
        // a TextPattern range. This allows short packets, never a fake receipt.
        if !batch_proof(self.hotkey, *continuous, matches!(self.expected, Expectation::Automation(_))) {
            return false;
        }
        // The caller must still revalidate focus and the audio lease before sending.
        unsafe {
            el.CurrentControlType().ok() == Some(super::UIA_EditControlTypeId)
                && el
                    .CurrentClassName()
                    .is_ok_and(|s| !s.to_string().to_ascii_lowercase().contains("richedit"))
                && el
                    .GetCurrentPatternAs::<super::IUIAutomationValuePattern>(super::UIA_ValuePatternId)
                    .and_then(|v| v.CurrentIsReadOnly())
                    .is_ok_and(|ro| !ro.as_bool())
        }
    }

    pub fn valid(&self) -> bool {
        let same = || addressed::valid_focus(self.focus, crate::voice::speech_focus(self.hotkey));
        same()
            && probe::start_time(self.pid) == Some(self.birth)
            && self.field.current(self.pid)
            && dictation::insert_lease() == Ok(self.lease)
            && same()
    }

    /// Re-query only. An unavailable proof must never cause a second insertion.
    pub fn confirmed(&self, text: &str) -> bool {
        if matches!(self.expected, Expectation::Address) {
            // The omnibox value may trail the key events by a UIA update.
            // Re-read only the original field without sending any further input.
            let until = Instant::now() + LIMIT;
            loop {
                if !self.valid() { return false; }
                if self.field.equals(text) { return self.valid(); }
                if Instant::now() >= until { return false; }
                std::thread::sleep(Duration::from_millis(12));
            }
        }
        if matches!(self.expected, Expectation::Unsupported) {
            return false;
        }
        let until = Instant::now() + LIMIT;
        while Instant::now() < until && self.valid() {
            if Instant::now() >= until {
                return false;
            }
            let ok = match (&self.field, &self.expected) {
                (Field::Native(h), Expectation::Native(want)) => Range::native(*h).map(|now| now == *want),
                // UIA can temporarily return no range or no match while Chrome
                // publishes a new accessibility tree. Retry the query only.
                (Field::Automation(_, el, _), Expectation::Automation(pos)) => {
                    Some(inserted(el, *pos, text, until).unwrap_or(false))
                }
                _ => None,
            };
            match ok {
                Some(true) => return Instant::now() < until && self.valid() && Instant::now() < until,
                Some(false) => std::thread::sleep(Duration::from_millis(6)),
                None => return false,
            }
        }
        false
    }
}
