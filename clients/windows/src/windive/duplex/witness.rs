//! Read-only evidence for a bound edit. Classic controls expose metadata only;
//! UIA uses provider equality, an exact insertion range, or a guarded Edit digest.
//! No clipboard, WM_GETTEXT, or retained surrounding text.
use super::{Field, Recipient, addressed, dictation, probe};
use crate::settings::digest;
use std::{
    ops::Range,
    thread::sleep,
    time::{Duration, Instant},
};
use windows::{
    Win32::{
        Foundation::{LPARAM, WPARAM},
        System::Variant::{VARIANT, VT_BOOL},
        UI::{
            Accessibility::{
                IUIAutomationElement as Element, IUIAutomationTextPattern as TextPattern,
                IUIAutomationTextRange as TextRange, IUIAutomationValuePattern as ValuePattern,
                TextPatternRangeEndpoint as Endpoint, TextPatternRangeEndpoint_End as END,
                TextPatternRangeEndpoint_Start as START, TextUnit_Character, UIA_EditControlTypeId,
                UIA_IsReadOnlyAttributeId, UIA_TextPatternId, UIA_ValuePatternId,
            },
            WindowsAndMessaging::{SMTO_ABORTIFHUNG, SendMessageTimeoutW, WM_GETTEXTLENGTH},
        },
    },
    core::BSTR,
};

const BLOCKED: &str = "Не подтверждено безопасное поле ввода. Установите курсор в доступное поле.";
const VALUE_LIMIT: i32 = 2048;
type Digest = [u8; 32];

// Password masking can be set by EM_SETPASSWORDCHAR even without ES_PASSWORD.
pub(super) fn unmasked(h: isize) -> bool {
    EditQuery::Mask.send(h) == Some(0)
}

enum EditQuery<'a> {
    Mask,
    Selection(&'a mut u32, &'a mut u32),
    Length,
}
impl EditQuery<'_> {
    fn send(self, h: isize) -> Option<usize> {
        let (msg, w, l) = match self {
            Self::Mask => (0xd2, WPARAM(0), LPARAM(0)), // EM_GETPASSWORDCHAR
            Self::Selection(a, b) => (0xb0, WPARAM(a as *mut u32 as usize), LPARAM(b as *mut u32 as isize)), // EM_GETSEL
            Self::Length => (WM_GETTEXTLENGTH, WPARAM(0), LPARAM(0)),
        };
        let mut out = 0;
        // SAFETY: Windows marshals these system Edit messages; selection outputs
        // point only to the caller's live u32 indices.
        let ok = unsafe { SendMessageTimeoutW(probe::hwnd(h), msg, w, l, SMTO_ABORTIFHUNG, 25, Some(&mut out)) };
        (ok.0 != 0).then_some(out)
    }
}

#[derive(Debug, PartialEq, Eq)]
struct Classic {
    length: usize,
    selection: Range<usize>,
}
impl Classic {
    fn read(h: isize) -> Option<Self> {
        let (mut a, mut b) = (u32::MAX, u32::MAX);
        EditQuery::Selection(&mut a, &mut b).send(h)?;
        let length = EditQuery::Length.send(h)?;
        let selection = a as usize..b as usize;
        (a <= b && selection.end <= length && b != u32::MAX).then_some(Self { length, selection })
    }

    fn after(self, text: &str) -> Option<Self> {
        let Range { start, end } = self.selection;
        if start > end || end > self.length || !plain(text) {
            return None;
        }
        let units = text.encode_utf16().count();
        let caret = start.checked_add(units)?;
        let length = (self.length - (end - start)).checked_add(units)?;
        Some(Self {
            length,
            selection: caret..caret,
        })
    }
}

fn plain(text: &str) -> bool {
    !text.is_empty() && !text.chars().any(char::is_control)
}

// COM calls and transient ranges stay on the executor apartment. Moving an
// endpoint never changes the screen selection.
fn pattern(el: &Element) -> Option<TextPattern> {
    unsafe { el.GetCurrentPatternAs::<TextPattern>(UIA_TextPatternId).ok() }
}

fn selection(p: &TextPattern) -> Option<TextRange> {
    unsafe {
        let ranges = p.GetSelection().ok()?;
        (ranges.Length().ok()? == 1).then_some(())?;
        ranges.GetElement(0).ok()
    }
}

pub(super) fn read_only_selection(el: &Element) -> bool {
    pattern(el)
        .and_then(|p| selection(&p))
        .and_then(|r| unsafe { r.GetAttributeValue(UIA_IsReadOnlyAttributeId).ok() })
        .is_some_and(|v| explicit_read_only(&v))
}

fn explicit_read_only(value: &VARIANT) -> bool {
    value.vt() == VT_BOOL && bool::try_from(value).ok() == Some(true)
}

fn collapse(r: &TextRange, to: Endpoint) -> Option<TextRange> {
    let opposite = if to == START { END } else { START };
    unsafe {
        let clone = r.Clone().ok()?;
        clone.MoveEndpointByRange(opposite, r, to).ok()?;
        Some(clone)
    }
}

fn moved(r: &TextRange, endpoint: Endpoint, count: i32) -> Option<i32> {
    unsafe { r.MoveEndpointByUnit(endpoint, TextUnit_Character, count).ok() }
}

fn offset(range: &TextRange) -> Option<i32> {
    const CAP: i32 = 32768;
    let moved = moved(&unsafe { range.Clone().ok()? }, START, -CAP)?;
    (-CAP < moved && moved <= 0).then(|| -moved)
}

fn same_endpoint(r: &TextRange, a: Endpoint, other: &TextRange, b: Endpoint) -> Option<bool> {
    unsafe { Some(r.CompareEndpoints(a, other, b).ok()? == 0) }
}

fn empty(r: &TextRange) -> Option<bool> {
    same_endpoint(r, START, r, END)
}

fn relative(base: i32, at: i32) -> Option<i32> {
    at.checked_sub(base).filter(|n| *n >= 0)
}

fn focused_unmasked(el: &Element) -> Option<bool> {
    unsafe { Some(!el.CurrentIsPassword().ok()?.as_bool() && el.CurrentHasKeyboardFocus().ok()?.as_bool()) }
}

#[derive(Clone, Copy)]
enum Place {
    Append(i32),
    Caret(i32),
}
impl Place {
    fn capture(el: &Element) -> Option<Self> {
        let p = pattern(el)?;
        unsafe {
            let doc = p.DocumentRange().ok();
            // Chrome may omit an empty selection or report it later than the text.
            if doc.as_ref().and_then(empty) == Some(true) {
                return Some(Self::Append(0));
            }
            let r = selection(&p)?;
            let pos = offset(&r)?;
            if let Some(d) = doc {
                // At Chromium inline boundaries, equal character offsets can
                // have unequal endpoints. Offsets can include page text.
                let end = collapse(&d, END)?;
                if same_endpoint(&d, END, &r, START) == Some(true) || offset(&end) == Some(pos) {
                    return relative(offset(&d)?, pos).map(Self::Append);
                }
            }
            Some(Self::Caret(pos))
        }
    }

    fn observe(self, el: &Element, text: &str, until: Instant) -> Option<bool> {
        plain(text).then_some(())?;
        let count = i32::try_from(text.chars().count()).ok()?;
        let p = pattern(el)?;
        let expired = || Instant::now() >= until;
        let (r, shift) = match self {
            Self::Append(prefix) => (unsafe { p.DocumentRange().ok()? }, prefix.max(0)),
            Self::Caret(pos) => {
                let r = selection(&p)?;
                if expired() || !empty(&r)? || offset(&r)? != pos.checked_add(count)? || expired() {
                    return Some(false);
                }
                (r, -count)
            }
        };
        if (shift != 0 && moved(&r, START, shift)? != shift) || expired() {
            return Some(false);
        }
        unsafe {
            // Only an exact provider match, not an earlier occurrence or substring.
            if let Ok(found) = r.FindText(&BSTR::from(text), false, false)
                && same_endpoint(&r, START, &found, START) == Some(true)
                && same_endpoint(&r, END, &found, END) == Some(true)
            {
                return Some(true);
            }
            // If FindText is unavailable or inconclusive, fetch only the exact
            // insertion-sized range, never surrounding text.
            if expired() || count > 96 || !focused_unmasked(el)? {
                return Some(false);
            }
            let bounded = collapse(&r, START)?;
            if moved(&bounded, END, count)? != count || !same_endpoint(&bounded, END, &r, END)? {
                return Some(false);
            }
            let size = i32::try_from(text.encode_utf16().count()).ok()?;
            Some(bounded.GetText(size + 1).ok()? == text)
        }
    }
}

fn projected_value(original: &str, start: usize, end: usize, text: &str) -> Option<String> {
    if end < start || start == end && text.is_empty() {
        return None;
    }
    let mut bytes = original.char_indices().map(|(i, _)| i).chain([original.len()]);
    let (low, high) = (bytes.clone().nth(start)?, bytes.nth(end)?);
    Some(format!("{}{text}{}", &original[..low], &original[high..]))
}

// Browser Edit providers can rebase ranges after a replacement. Only a small,
// focused, unmasked Edit may supply a value; only its expected digest survives.
fn edit_digest(el: &Element, insertion: Option<&str>) -> Option<Digest> {
    let original = unsafe {
        (focused_unmasked(el)? && el.CurrentControlType().ok()? == UIA_EditControlTypeId).then_some(())?;
        let values = el.GetCurrentPatternAs::<ValuePattern>(UIA_ValuePatternId).ok()?;
        let value = values.CurrentValue().ok()?;
        (value.len() <= VALUE_LIMIT as usize).then(|| value.to_string())?
    };
    let Some(text) = insertion else {
        return digest(original.as_bytes()).ok();
    };
    let p = pattern(el)?;
    unsafe {
        let doc = p.DocumentRange().ok()?;
        let selected = selection(&p)?;
        // Project only when TextPattern and ValuePattern agree on the before image.
        let full = doc.GetText(VALUE_LIMIT + 1).ok()?.to_string();
        if full != original && full.strip_suffix('\n') != Some(&original) {
            return None;
        }
        let base = offset(&doc)?;
        let start = relative(base, offset(&selected)?)? as usize;
        let end = relative(base, offset(&collapse(&selected, END)?)?)? as usize;
        digest(projected_value(&original, start, end, text)?.as_bytes()).ok()
    }
}

enum Evidence {
    Classic(isize, Classic),
    Automation(Element, Option<Place>, Option<Digest>),
    // Provider-side equality, only for the bound browser address or an empty Edit.
    Equal,
}
impl Evidence {
    fn capture(field: &Field, text: &str) -> Option<Self> {
        match field {
            Field::Native(h) => Some(Self::Classic(*h, Classic::read(*h)?.after(text)?)),
            Field::Automation(..) if field.equals("") => Some(Self::Equal),
            Field::Automation(_, el, _) => {
                let (place, digest) = (Place::capture(el), edit_digest(el, Some(text)));
                (place.is_some() || digest.is_some()).then(|| Self::Automation(el.clone(), place, digest))
            }
        }
    }

    fn observe(&self, field: &Field, text: &str, until: Instant) -> Option<bool> {
        match self {
            Self::Classic(h, want) => Classic::read(*h).map(|now| now == *want),
            Self::Automation(el, place, value) => {
                if value.is_some_and(|want| edit_digest(el, None) == Some(want)) {
                    return Some(true);
                }
                place.and_then(|p| p.observe(el, text, until))
            }
            Self::Equal => Some(field.equals(text)),
        }
    }
}

pub(crate) struct TextWitness {
    focus: addressed::Focus,
    lease: Option<Instant>,
    pid: u32,
    birth: u64,
    field: Field,
    evidence: Option<Evidence>,
}
impl TextWitness {
    // A failed postcondition must never prompt a second insertion.
    pub(crate) const ADDRESS_BUSY: &'static str = "Адресная строка занята. Адрес не введён.";

    pub(super) fn bound(r: &Recipient, text: &str) -> Self {
        Self {
            focus: r.focus,
            lease: Some(r.stream.idle),
            pid: r.pid,
            birth: r.birth,
            field: r.field.clone(),
            evidence: Evidence::capture(&r.field, text),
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
        let bind = |field, evidence| Self {
            focus,
            lease: None,
            pid,
            birth,
            field,
            evidence,
        };
        let url =
            (text.starts_with("https://") || text.starts_with("http://")) && !text.chars().any(char::is_whitespace);
        if address && !url {
            return Err(BLOCKED.into());
        }
        let mut candidate = url.then(|| Field::browser_address(pid)).flatten();
        let same = || addressed::valid_focus(focus, addressed::focus());
        if !address && candidate.is_none() {
            let field = Field::bind(pid, false).ok_or(BLOCKED)?;
            let evidence = Evidence::capture(&field, text);
            return same().then(|| bind(field, evidence)).ok_or_else(|| BLOCKED.into());
        }

        // Ctrl+A can destroy Chromium's proxy. Rebind only before dispatch,
        // within the original focus/physical-input epoch and process lifetime.
        loop {
            if !same() || probe::start_time(pid) != Some(birth) {
                return Err(BLOCKED.into());
            }
            if let Some(witness) = candidate
                .map(|field| bind(field, Some(Evidence::Equal)))
                .filter(|w| w.valid() && start.elapsed() <= Duration::from_millis(1250))
            {
                return Ok(witness);
            }
            if !address || start.elapsed() >= Duration::from_millis(850) {
                return Err(if address { Self::ADDRESS_BUSY } else { BLOCKED }.into());
            }
            sleep(Duration::from_millis(18));
            candidate = Field::browser_address(pid);
        }
    }

    pub fn can_batch(&self) -> bool {
        // Readback support is independent of the right to insert text.
        match &self.field {
            Field::Native(h) => probe::class_name(probe::hwnd(*h)).eq_ignore_ascii_case("edit"),
            Field::Automation(_, el, _) => unsafe {
                el.CurrentClassName()
                    .is_ok_and(|s| !s.to_string().to_ascii_lowercase().contains("richedit"))
            },
        }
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

    /// No readback is different from a confirmed mismatch. Neither permits a retry.
    pub fn verify(&self, text: &str) -> Option<bool> {
        let evidence = self.evidence.as_ref()?;
        let until = Instant::now() + Duration::from_millis(220);
        poll(
            || self.valid(),
            || evidence.observe(&self.field, text, until),
            || Instant::now() >= until,
            || sleep(Duration::from_millis(10)),
        )
    }
}

fn poll(
    mut valid: impl FnMut() -> bool,
    mut observe: impl FnMut() -> Option<bool>,
    mut expired: impl FnMut() -> bool,
    mut wait: impl FnMut(),
) -> Option<bool> {
    while valid() {
        let observed = observe();
        if observed == Some(true) || expired() {
            return valid().then_some(observed).flatten();
        }
        wait();
    }
    None
}

#[test]
fn verify_classic_length_and_caret() {
    let after = |(length, start, end), text: &str| {
        Classic {
            length,
            selection: start..end,
        }
        .after(text)
        .map(|r| (r.length, r.selection.start, r.selection.end))
    };
    assert_eq!(after((8, 2, 7), "я😀"), Some((6, 5, 5)));
    assert_eq!(after((8, 8, 8), "ветер"), Some((13, 13, 13)));
    assert_eq!(after((3, 0, 3), "кот"), Some((3, 3, 3)));
    assert_eq!(after((3, 0, 4), "нет"), None);
}

#[test]
fn omitted_readonly_attribute_is_not_a_denial() {
    assert!(!explicit_read_only(&VARIANT::from(false)));
    assert!(explicit_read_only(&VARIANT::from(true)));
    assert!(!explicit_read_only(&VARIANT::default()));
    assert!(!explicit_read_only(&VARIANT::from(0i32)));
}

#[test]
fn chromium_offsets_are_relative_to_the_editor() {
    assert_eq!(relative(12, 18), Some(6));
    assert_eq!(relative(12, 12), Some(0));
    assert_eq!(relative(12, 10), None);
    assert_eq!(relative(i32::MIN, i32::MAX), None);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn classic_evidence_matches_utf16_splice() {
        for length in 0..=8 {
            for start in 0..=length + 1 {
                for end in 0..=length + 1 {
                    for text in ["", "\n", "a\u{7f}", "x", "я😀", "a\u{301}"] {
                        let actual = Classic {
                            length,
                            selection: start..end,
                        }
                        .after(text);
                        let expected = if start <= end && end <= length && !matches!(text, "" | "\n" | "a\u{7f}") {
                            let mut edit = vec![None; length];
                            edit.splice(start..end, text.encode_utf16().map(Some));
                            let caret = edit.iter().rposition(Option::is_some).unwrap() + 1;
                            Some(Classic {
                                length: edit.len(),
                                selection: caret..caret,
                            })
                        } else {
                            None
                        };
                        assert_eq!(actual, expected, "{length}:{start}..{end}, {text:?}");
                    }
                }
            }
        }
        for (start, end) in [(0, 0), (usize::MAX, usize::MAX)] {
            assert_eq!(
                Classic {
                    length: usize::MAX,
                    selection: start..end
                }
                .after("x"),
                None
            );
        }
    }

    #[test]
    fn value_projection_matches_scalar_splice() {
        for original in ["", "abc", "Aя😀e\u{301}", "line\n"] {
            let scalars: Vec<_> = original.chars().collect();
            for start in 0..=scalars.len() + 1 {
                for end in 0..=scalars.len() + 1 {
                    for text in ["", "é", "い😀", "\n"] {
                        let expected = if scalars.get(start..end).is_some() && (start != end || !text.is_empty()) {
                            let mut edit = scalars.clone();
                            edit.splice(start..end, text.chars());
                            Some(edit.into_iter().collect::<String>())
                        } else {
                            None
                        };
                        assert_eq!(projected_value(original, start, end, text), expected);
                    }
                }
            }
        }
    }

    #[test]
    fn polling_matches_guarded_trace_model() {
        use std::cell::{Cell, RefCell};
        let readings = [None, Some(false), Some(true)];
        // Fixed synthetic traces: before and after any attempt, focus may fail.
        for first in readings {
            for last in readings {
                for deadline in 0..=1 {
                    for invalid_at in 0..=3 {
                        let trace = RefCell::new(Vec::new());
                        let reads = Cell::new(0);
                        let checks = Cell::new(0);
                        let observed = [first, last];
                        let actual = poll(
                            || {
                                trace.borrow_mut().push('g');
                                let index = checks.get();
                                checks.set(index + 1);
                                index != invalid_at
                            },
                            || {
                                trace.borrow_mut().push('r');
                                let index = reads.get();
                                reads.set(index + 1);
                                observed[index]
                            },
                            || {
                                trace.borrow_mut().push('t');
                                reads.get() > deadline
                            },
                            || trace.borrow_mut().push('w'),
                        );
                        let mut model = String::from(if first == Some(true) {
                            "grg"
                        } else if deadline == 0 {
                            "grtg"
                        } else if last == Some(true) {
                            "grtwgrg"
                        } else {
                            "grtwgrtg"
                        });
                        let expected = if let Some((index, _)) = model.match_indices('g').nth(invalid_at) {
                            model.truncate(index + 1);
                            None
                        } else if deadline == 0 || first == Some(true) {
                            first
                        } else {
                            last
                        };
                        assert_eq!(actual, expected);
                        assert_eq!(trace.into_inner().into_iter().collect::<String>(), model);
                    }
                }
            }
        }
    }
}
