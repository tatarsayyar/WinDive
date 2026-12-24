use super::{lines::Button, plan::PlannedEvent as E};
use windows::Win32::UI::Input::KeyboardAndMouse::*;
// Mouse hooks on Windows can report only the low DWORD of a SendInput
// marker, even on x64. Use the same exact DWORD for key and mouse events.
pub const EXTRA_INFO: usize = 0x455f_494e;
#[test]
fn mouse_hook_roundtrip_preserves_our_input_marker() {
    let record = Record::Pointer(0, 0, 0, MOUSEEVENTF_LEFTDOWN.0).native();
    // SAFETY: Pointer constructs the MOUSEINPUT arm of the union.
    let seen = unsafe { record.Anonymous.mi.dwExtraInfo } as u32;
    assert_ne!(seen, 0);
    assert_eq!(seen as usize, EXTRA_INFO);
}
// Drive measures distance in lines (three per wheel notch), positive up or left.
const WHEEL_UNITS_PER_LINE: i64 = 120 / 3;

pub fn forbidden_system_chord(codes: &[u16]) -> bool {
    (codes.contains(&VK_LWIN.0) || codes.contains(&VK_RWIN.0))
        && (codes.contains(&VK_R.0) || codes.contains(&VK_L.0))
}

pub fn virtual_key(name: &str) -> Result<u16, String> {
    let value = match name {
        "ctrl" | "control" => 17,
        "alt" | "option" => 18,
        "shift" => 16,
        "cmd" | "win" | "windows" | "command" | "meta" => 91,
        "enter" | "return" => 13,
        "tab" => 9,
        "space" => 32,
        "esc" | "escape" => 27,
        "backspace" | "delete" => 8,
        "forwarddelete" | "del" => 46,
        "insert" => 45,
        "left" => 37,
        "right" => 39,
        "up" => 38,
        "down" => 40,
        "pageup" | "pgup" => 33,
        "pagedown" | "pgdn" => 34,
        "home" => 36,
        "end" => 35,
        "pause" => 19,
        "=" | "plus" | "equal" => 187,
        "-" | "minus" => 189,
        "," | "comma" => 188,
        "." | "period" => 190,
        "/" | "slash" => 191,
        "\\" | "backslash" => 220,
        ";" => 186,
        "'" => 222,
        "[" => 219,
        "]" => 221,
        "`" => 192,
        "multiply" | "*" => 106,
        "divide" => 111,
        "add" => 107,
        "subtract" => 109,
        "decimal" => 110,
        _ if name.len() == 1 && name.as_bytes()[0].is_ascii_alphanumeric() => {
            name.as_bytes()[0].to_ascii_uppercase() as u16
        }
        _ if name.starts_with('f') => {
            111 + name[1..]
                .parse::<u16>()
                .ok()
                .filter(|v| (1..=24).contains(v))
                .ok_or("Неизвестная клавиша")?
        }
        _ => return Err("Неизвестная клавиша".into()),
    };
    Ok(value)
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Record {
    Key(u16, bool),
    Character(u16, bool),
    Pointer(i32, i32, u32, u32),
}
impl Record {
    pub fn release(self) -> Option<Self> {
        match self {
            Self::Key(v, true) => Some(Self::Key(v, false)),
            Self::Character(c, true) => Some(Self::Character(c, false)),
            Self::Pointer(_, _, 0, 2) => Some(Self::Pointer(0, 0, 0, 4)),
            Self::Pointer(_, _, 0, 8) => Some(Self::Pointer(0, 0, 0, 16)),
            _ => None,
        }
    }
    pub fn native(self) -> INPUT {
        match self {
            Self::Pointer(dx, dy, data, flags) => INPUT {
                r#type: INPUT_MOUSE,
                Anonymous: INPUT_0 {
                    mi: MOUSEINPUT {
                        dx,
                        dy,
                        mouseData: data,
                        dwFlags: MOUSE_EVENT_FLAGS(flags),
                        dwExtraInfo: EXTRA_INFO,
                        ..Default::default()
                    },
                },
            },
            Self::Key(code, down) | Self::Character(code, down) => {
                let mut flags = if down { KEYBD_EVENT_FLAGS(0) } else { KEYEVENTF_KEYUP };
                let mut k = KEYBDINPUT {
                    dwExtraInfo: EXTRA_INFO,
                    ..Default::default()
                };
                if matches!(self, Self::Character(..)) {
                    flags |= KEYEVENTF_UNICODE;
                    k.wScan = code
                } else {
                    k.wVk = VIRTUAL_KEY(code);
                    if matches!(code, 33..=40 | 45 | 46 | 91 | 111) {
                        flags |= KEYEVENTF_EXTENDEDKEY
                    }
                }
                k.dwFlags = flags;
                INPUT {
                    r#type: INPUT_KEYBOARD,
                    Anonymous: INPUT_0 { ki: k },
                }
            }
        }
    }
}
pub fn modifier_guard(is_down: &dyn Fn(u16) -> bool, ours: &[u16]) -> Result<(), String> {
    if [16, 17, 18, 91, 92].iter().any(|k| !ours.contains(k) && is_down(*k)) {
        Err("Отпустите клавиши управления.".into())
    } else {
        Ok(())
    }
}
fn axis(p: f64, start: i32, size: i32) -> Result<i32, String> {
    let delta = p.round() - f64::from(start);
    if !delta.is_finite() || delta < 0.0 || delta >= size as f64 {
        return Err("Точка вне экрана".into());
    }
    Ok(((delta + 0.5) * 65536.0 / size as f64).floor().min(65535.) as i32)
}
pub fn records(batch: &[E], [left, top, w, h]: [i32; 4]) -> Result<Vec<Record>, String> {
    let mut ops = Vec::new();
    for item in batch {
        match item {
            E::Unicode { text } => {
                if text.is_empty() || text.contains('\0') || text.len() > 262144 {
                    return Err("Недопустимый текст".into());
                }
                let mut prev_cr = false;
                for c in text.encode_utf16() {
                    if c == b'\r' as u16 {
                        ops.push(Record::Key(0x0D, true));
                        ops.push(Record::Key(0x0D, false));
                        prev_cr = true;
                        continue;
                    }
                    if c == b'\n' as u16 {
                        if !prev_cr {
                            ops.push(Record::Key(0x0D, true));
                            ops.push(Record::Key(0x0D, false));
                        }
                        prev_cr = false;
                        continue;
                    }
                    if c == b'\t' as u16 {
                        ops.push(Record::Key(0x09, true));
                        ops.push(Record::Key(0x09, false));
                        prev_cr = false;
                        continue;
                    }
                    prev_cr = false;
                    ops.push(Record::Character(c, true));
                    ops.push(Record::Character(c, false));
                }
            }
            E::KeyDown { key } | E::KeyUp { key } => {
                ops.push(Record::Key(virtual_key(key)?, matches!(item, E::KeyDown { .. })))
            }
            E::MouseMove { x, y } => ops.push(Record::Pointer(
                axis(*x, left, w)?,
                axis(*y, top, h)?,
                0,
                (MOUSEEVENTF_ABSOLUTE | MOUSEEVENTF_VIRTUALDESK | MOUSEEVENTF_MOVE | MOUSEEVENTF_MOVE_NOCOALESCE).0,
            )),
            E::MouseDown { button } | E::MouseUp { button } => {
                let flag = match (button, matches!(item, E::MouseDown { .. })) {
                    (Button::Left, true) => 2,
                    (Button::Left, false) => 4,
                    (Button::Right, true) => 8,
                    (Button::Right, false) => 16,
                };
                ops.push(Record::Pointer(0, 0, 0, flag))
            }
            E::Scroll { dx, dy } => {
                for (&v, f, direction) in [(dy, MOUSEEVENTF_WHEEL, 1), (dx, MOUSEEVENTF_HWHEEL, -1)] {
                    if !(-30..=30).contains(&v) {
                        return Err("Прокрутка вне диапазона".into());
                    }
                    if v != 0 {
                        let delta = direction * WHEEL_UNITS_PER_LINE * v;
                        ops.push(Record::Pointer(0, 0, delta as u32, f.0))
                    }
                }
            }
        }
    }
    Ok(ops)
}
#[test]
fn scroll_keeps_drive_line_units_and_direction() {
    for (lines, units) in [(-30, -1200_i32), (-5, -200), (5, 200), (30, 1200)] {
        assert_eq!(
            records(&[E::Scroll { dx: lines, dy: lines }], [0; 4]).unwrap(),
            [
                Record::Pointer(0, 0, units as u32, MOUSEEVENTF_WHEEL.0),
                Record::Pointer(0, 0, (-units) as u32, MOUSEEVENTF_HWHEEL.0),
            ]
        );
    }
    for dx in [i64::MIN, -31, 31, i64::MAX] {
        assert!(records(&[E::Scroll { dx, dy: 0 }], [0; 4]).is_err());
    }
    assert!(records(&[E::Scroll { dx: 0, dy: 0 }], [0; 4]).unwrap().is_empty());
}
#[test]
fn cannot_leave_desktop() {
    assert_eq!(axis(-1920., -1920, 1920).unwrap(), 17);
    assert!(axis(0., -1920, 1920).is_err());
    assert!(axis(f64::NAN, 0, 1920).is_err());
    assert!(virtual_key("ctrl+a").is_err());
    assert!(modifier_guard(&|k| k == 18, &[]).is_err());
}
