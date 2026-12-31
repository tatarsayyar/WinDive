//! Read-only proof by exact range or a bounded Edit digest. No clipboard or WM_GETTEXT.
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
    // Chromium can publish the new text before its selection.
    unsafe {
        let doc = p.DocumentRange().ok();
        if doc.as_ref().is_some_and(|d| d.CompareEndpoints(START, d, END).ok() == Some(0)) {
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
        // Without FindText compare just the exact inserted range, even for long speech.
        if Instant::now() >= until
            || count > 4096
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
        // Derive both sides from the editor, never from page-wide character
        // offsets (which also disagree with UTF-16 at emoji boundaries).
        if doc.CompareEndpoints(START, &selected, START).ok()? > 0
            || doc.CompareEndpoints(END, &selected, END).ok()? < 0 { return None; }
        let left = doc.Clone().ok()?;
        left.MoveEndpointByRange(END, &selected, START).ok()?;
        let prefix = left.GetText(2049).ok()?.to_string();
        let replaced = selected.GetText(2049).ok()?.to_string();
        let rest = original.strip_prefix(&prefix)?.strip_prefix(&replaced)?;
        if text == replaced { return None; }
        crate::settings::digest(format!("{prefix}{text}{rest}").as_bytes()).ok()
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
            // Chromium can rebase the document range after suggestions.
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

pub(super) fn field_pace(field: &Field) -> crate::platform::win::input::TypingMode {
    use crate::platform::win::input::TypingMode;
    match field {
        Field::Native(h) => {
            let cls = probe::class_name(probe::hwnd(*h)).to_ascii_lowercase();
            if cls == "edit" {
                TypingMode::VerifiedEdit
            } else if cls.contains("richedit") {
                TypingMode::RichEdit
            } else {
                TypingMode::Paced
            }
        }
        Field::Automation(_, el, _) => unsafe {
            match el.CurrentClassName() {
                Ok(s) if s.to_string().to_ascii_lowercase().contains("richedit") => TypingMode::RichEdit,
                Ok(_) => TypingMode::VerifiedEdit,
                Err(_) => TypingMode::Paced,
            }
        },
        Field::Window(_) => TypingMode::VerifiedEdit,
    }
}

pub(crate) struct TextWitness {
    focus: addressed::Focus,
    lease: Option<Instant>,
    pid: u32,
    birth: u64,
    pace: crate::platform::win::input::TypingMode,
    birth_ok: bool,
    field: Field,
    expected: Expectation,
}

impl TextWitness {
    // Emitted exclusively before dispatch. A failed postcondition must never
    // prompt the planner to insert the same URL again.
    pub(crate) const ADDRESS_BUSY: &'static str = "Адресная строка занята. Адрес не введён.";
    pub(super) fn bound(r: &super::Recipient, text: &str, prefix: &mut Option<(String, &'static str)>) -> Self {
        let mut expected = if r.hotkey && !matches!(r.field, Field::Native(_)) {
            Expectation::Unsupported
        } else {
            Expectation::new(&r.field, text)
        };
        if prefix.is_some() {
            // A real selection takes precedence over an assumed append. Otherwise
            // the caller alone verifies the known whole prefix twice after dispatch.
            if matches!(expected, Expectation::Automation(Some(Place::Caret(_)), _)) {
                *prefix = None;
            } else {
                expected = Expectation::Unsupported;
            }
        }
        Self {
            focus: r.focus,
            lease: Some(r.stream.idle),
            pid: r.pid,
            birth: r.birth,
            pace: r.pace,
            birth_ok: probe::start_time(r.pid) == Some(r.birth),
            field: r.field.clone(),
            expected,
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
                    let pace = field_pace(&field);
                    let witness = Self {
                        focus,
                        lease: None,
                        pid,
                        birth,
                        pace,
                        birth_ok: true,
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
        let pace = field_pace(&field);
        Ok(Self {
            focus,
            lease: None,
            pid,
            birth,
            pace,
            birth_ok: true,
            field,
            expected,
        })
    }

    pub fn dictation_mode(&self) -> crate::platform::win::input::TypingMode {
        self.pace
    }

    pub fn can_batch(&self) -> bool {
        matches!(self.pace, crate::platform::win::input::TypingMode::VerifiedEdit)
    }

    /// Fast, zero-RPC check used between typing packets of a single already-verified
    /// dictation phrase. Reuses the per-utterance process birth proof to avoid repeated
    /// OpenProcess syscalls per packet while preserving window, PID, EM_GETPASSWORDCHAR,
    /// and Esc/lease guards on every packet.
    pub fn fast_valid(&self) -> bool {
        let same_window = self.focus.0 != 0 && crate::scene::window() == self.focus.0;
        let native_ok = match &self.field {
            Field::Native(h) => super::native_edit(self.pid) == Ok(Some(*h)),
            _ => super::native_edit(self.pid).is_ok(),
        };
        self.birth_ok
            && same_window
            && native_ok
            && probe::owner_of(probe::hwnd(self.focus.0)).0 == self.pid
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
        // On streaming hotkey dictation into UIA/Electron/Chromium fields, skip the 250ms
        // post-type UIA spin-wait (fast_valid already guarded every SendInput packet).
        // Native Win32 Edit/RichEdit readback (EM_GETSEL) is < 0.1ms and stays verified.
        if self.lease.is_some() && !matches!(self.field, Field::Native(_)) {
            return false;
        }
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
        let until = Instant::now() + if self.lease.is_some() { Duration::from_millis(250) } else { LIMIT };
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
