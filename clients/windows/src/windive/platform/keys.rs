use super::{lines::Button, plan::PlannedEvent as E};
use windows::Win32::UI::Input::KeyboardAndMouse::*;

// Mouse hooks can truncate SendInput's marker to a DWORD, even on x64.
pub const EXTRA_INFO: usize = 0x455f_494e;

// Button flags in [up, down] order, shared with release recovery.
const BUTTON_FLAGS: [[MOUSE_EVENT_FLAGS; 2]; 2] = [
    [MOUSEEVENTF_LEFTUP, MOUSEEVENTF_LEFTDOWN],
    [MOUSEEVENTF_RIGHTUP, MOUSEEVENTF_RIGHTDOWN],
];
const MOVE_FLAGS: u32 =
    MOUSEEVENTF_ABSOLUTE.0 | MOUSEEVENTF_VIRTUALDESK.0 | MOUSEEVENTF_MOVE.0 | MOUSEEVENTF_MOVE_NOCOALESCE.0;
// Drive uses lines (three per wheel notch), positive up or left.
const WHEEL_UNITS_PER_LINE: i64 = 120 / 3;

pub fn forbidden_system_chord(codes: &[u16]) -> bool {
    [VK_LWIN, VK_RWIN].iter().any(|vk| codes.contains(&vk.0)) && [VK_R, VK_L].iter().any(|vk| codes.contains(&vk.0))
}

pub fn virtual_key(name: &str) -> Result<u16, String> {
    // A row spans consecutive Win32 codes, with one whitespace-separated alias list per code.
    const KEYS: &[(VIRTUAL_KEY, &[&str])] = &[
        (VK_BACK, &["backspace delete", "tab"]),
        (VK_RETURN, &["enter return"]),
        (VK_SHIFT, &["shift", "ctrl control", "alt option", "pause"]),
        (VK_ESCAPE, &["esc escape"]),
        (VK_SPACE, &["space", "pageup pgup", "pagedown pgdn", "end", "home"]),
        (VK_LEFT, &["left", "up", "right", "down"]),
        (VK_INSERT, &["insert", "forwarddelete del"]),
        (VK_LWIN, &["cmd win windows command meta"]),
        (VK_MULTIPLY, &["multiply *", "add"]),
        (VK_SUBTRACT, &["subtract", "decimal", "divide"]),
        (VK_OEM_1, &[";", "= plus equal", ", comma", "- minus"]),
        (VK_OEM_PERIOD, &[". period", "/ slash", "`"]),
        (VK_OEM_4, &["[", "\\ backslash", "]", "'"]),
    ];
    if let [c] = name.as_bytes()
        && c.is_ascii_alphanumeric()
    {
        return Ok(c.to_ascii_uppercase().into());
    }
    if let Some(n @ 1..=24) = name.strip_prefix('f').and_then(|s| s.parse::<u16>().ok()) {
        return Ok(VK_F1.0 + n - 1);
    }
    let matches = |names: &&str| names.split_ascii_whitespace().any(|alias| alias == name);
    KEYS.iter()
        .find_map(|(base, row)| Some(base.0 + row.iter().position(matches)? as u16))
        .ok_or_else(|| "Неизвестная клавиша".into())
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Record {
    Key(u16, bool),
    Character(u16, bool),
    Pointer(i32, i32, u32, u32),
}

impl Record {
    fn mouse(data: u32, flags: MOUSE_EVENT_FLAGS) -> Self {
        Self::Pointer(0, 0, data, flags.0)
    }

    pub fn release(self) -> Option<Self> {
        match self {
            Self::Key(vk, true) => Some(Self::Key(vk, false)),
            Self::Character(unit, true) => Some(Self::Character(unit, false)),
            Self::Pointer(_, _, 0, flags) => BUTTON_FLAGS
                .iter()
                .find_map(|&[up, down]| (flags == down.0).then_some(Self::mouse(0, up))),
            _ => None,
        }
    }

    pub fn native(self) -> INPUT {
        let (kind, payload) = match self {
            Self::Pointer(dx, dy, data, flags) => {
                let mi = MOUSEINPUT {
                    dx,
                    dy,
                    mouseData: data,
                    dwFlags: MOUSE_EVENT_FLAGS(flags),
                    time: 0,
                    dwExtraInfo: EXTRA_INFO,
                };
                (INPUT_MOUSE, INPUT_0 { mi })
            }
            Self::Key(code, down) | Self::Character(code, down) => {
                let (vk, scan, flags) = match self {
                    Self::Character(..) => (0, code, KEYEVENTF_UNICODE),
                    _ if matches!(code, 33..=40 | 45 | 46 | 91 | 111) => (code, 0, KEYEVENTF_EXTENDEDKEY),
                    _ => (code, 0, KEYBD_EVENT_FLAGS(0)),
                };
                let ki = KEYBDINPUT {
                    wVk: VIRTUAL_KEY(vk),
                    wScan: scan,
                    dwFlags: if down { flags } else { flags | KEYEVENTF_KEYUP },
                    time: 0,
                    dwExtraInfo: EXTRA_INFO,
                };
                (INPUT_KEYBOARD, INPUT_0 { ki })
            }
        };
        INPUT {
            r#type: kind,
            Anonymous: payload,
        }
    }
}

pub fn modifier_guard(is_down: &dyn Fn(u16) -> bool, ours: &[u16]) -> Result<(), String> {
    [VK_SHIFT, VK_CONTROL, VK_MENU, VK_LWIN, VK_RWIN]
        .into_iter()
        .all(|VIRTUAL_KEY(vk)| ours.contains(&vk) || !is_down(vk))
        .then_some(())
        .ok_or_else(|| "Отпустите клавиши управления.".into())
}

fn axis(p: f64, start: i32, size: i32) -> Result<i32, String> {
    let pixel = p.round() - f64::from(start);
    let size = f64::from(size);
    if !(0.0..size).contains(&pixel) {
        return Err("Точка вне экрана".into());
    }
    Ok(((pixel + 0.5) * 65536.0 / size).floor().min(65535.0) as i32)
}

pub fn records(batch: &[E], [left, top, width, height]: [i32; 4]) -> Result<Vec<Record>, String> {
    use Record::{Character, Key, Pointer};
    let mut out = Vec::new();
    for event in batch {
        let down = matches!(event, E::KeyDown { .. } | E::MouseDown { .. });
        match event {
            E::KeyDown { key } | E::KeyUp { key } => out.push(Key(virtual_key(key)?, down)),
            E::MouseMove { x, y } => out.push(Pointer(axis(*x, left, width)?, axis(*y, top, height)?, 0, MOVE_FLAGS)),
            E::MouseDown { button } | E::MouseUp { button } => {
                let row = match button {
                    Button::Left => 0,
                    Button::Right => 1,
                };
                out.push(Record::mouse(0, BUTTON_FLAGS[row][usize::from(down)]));
            }
            E::Unicode { text } if text.is_empty() || text.len() > 262_144 || text.contains('\0') => {
                return Err("Недопустимый текст".into());
            }
            E::Unicode { text } => out.extend(
                text.encode_utf16()
                    .flat_map(|c| [Character(c, true), Character(c, false)]),
            ),
            E::Scroll { dx, dy } if ![dx, dy].into_iter().all(|v| (-30..=30).contains(v)) => {
                return Err("Прокрутка вне диапазона".into());
            }
            E::Scroll { dx, dy } => {
                for (lines, flag) in [(*dy, MOUSEEVENTF_WHEEL), (-dx, MOUSEEVENTF_HWHEEL)] {
                    if lines != 0 {
                        out.push(Record::mouse((lines * WHEEL_UNITS_PER_LINE) as u32, flag));
                    }
                }
            }
        }
    }
    Ok(out)
}

#[test]
fn mouse_hook_roundtrip_preserves_our_input_marker() {
    let record = Record::Pointer(0, 0, 0, MOUSEEVENTF_LEFTDOWN.0).native();
    // SAFETY: Pointer constructs the MOUSEINPUT arm of the union.
    let seen = unsafe { record.Anonymous.mi.dwExtraInfo } as u32;
    assert_ne!(seen, 0);
    assert_eq!(seen as usize, EXTRA_INFO);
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

#[cfg(test)]
mod compatibility {
    use super::*;

    #[test]
    fn all_vk_spellings_and_unknown_keys() {
        // Numeric VK fixtures from the original interface, including nonstandard aliases.
        let aliases = [
            (8, "backspace delete"),
            (9, "tab"),
            (13, "enter return"),
            (16, "shift"),
            (17, "ctrl control"),
            (18, "alt option"),
            (19, "pause"),
            (27, "esc escape"),
            (32, "space"),
            (33, "pageup pgup"),
            (34, "pagedown pgdn"),
            (35, "end"),
            (36, "home"),
            (37, "left"),
            (38, "up"),
            (39, "right"),
            (40, "down"),
            (45, "insert"),
            (46, "forwarddelete del"),
            (91, "cmd win windows command meta"),
            (106, "multiply *"),
            (107, "add"),
            (109, "subtract"),
            (110, "decimal"),
            (111, "divide"),
            (186, ";"),
            (187, "= plus equal"),
            (188, ", comma"),
            (189, "- minus"),
            (190, ". period"),
            (191, "/ slash"),
            (192, "`"),
            (219, "["),
            (220, "\\ backslash"),
            (221, "]"),
            (222, "'"),
        ];
        let unknown = || Err("Неизвестная клавиша".into());
        for (vk, names) in aliases {
            for name in names.split_ascii_whitespace() {
                assert_eq!(virtual_key(name), Ok(vk), "{name}");
            }
        }
        for ascii in 0..=127_u8 {
            let name = char::from(ascii).to_string();
            let expected = if ascii.is_ascii_alphanumeric() {
                Ok(u16::from(ascii.to_ascii_uppercase()))
            } else {
                aliases
                    .iter()
                    .find_map(|&(vk, names)| names.split_ascii_whitespace().any(|alias| alias == name).then_some(vk))
                    .ok_or_else(|| "Неизвестная клавиша".to_string())
            };
            assert_eq!(virtual_key(&name), expected, "{ascii:#x}");
        }
        for n in 1..=24 {
            for name in [format!("f{n}"), format!("f+{n:04}")] {
                assert_eq!(virtual_key(&name), Ok(111 + n));
            }
        }
        for name in [
            "", "F1", "f0", "f25", "f65537", "f-1", "f+", "f1 ", "f１", "É", "я", "😀", "CTRL", "ctrl+a", " left",
        ] {
            assert_eq!(virtual_key(name), unknown(), "{name}");
        }
    }

    #[test]
    fn native_keyboard_fields_and_releases_for_every_code() {
        let extended = [33, 34, 35, 36, 37, 38, 39, 40, 45, 46, 91, 111];
        for code in 0..=u16::MAX {
            for down in [true, false] {
                for (record, vk, scan, flags, up) in [
                    (
                        Record::Key(code, down),
                        code,
                        0,
                        u32::from(extended.contains(&code)),
                        Record::Key(code, false),
                    ),
                    (
                        Record::Character(code, down),
                        0,
                        code,
                        4,
                        Record::Character(code, false),
                    ),
                ] {
                    let native = record.native();
                    assert_eq!(native.r#type, INPUT_KEYBOARD);
                    // SAFETY: Key and Character initialize the keyboard member.
                    let k = unsafe { native.Anonymous.ki };
                    assert_eq!(
                        (k.wVk.0, k.wScan, k.dwFlags.0),
                        (vk, scan, flags | if down { 0 } else { 2 })
                    );
                    assert_eq!((k.time, k.dwExtraInfo), (0, 0x455f_494e));
                    assert_eq!(record.release(), down.then_some(up));
                }
            }
        }
    }

    #[test]
    fn mixed_plan_preserves_native_mouse_fields_unicode_and_chord_order() {
        let batch = [
            E::MouseMove { x: -9.5, y: 10. },
            E::KeyDown { key: "control".into() },
            E::KeyDown { key: "left".into() },
            E::KeyUp { key: "left".into() },
            E::KeyUp { key: "ctrl".into() },
            E::Unicode { text: "я😀".into() },
            E::MouseDown { button: Button::Left },
            E::MouseUp { button: Button::Left },
            E::MouseDown { button: Button::Right },
            E::MouseUp { button: Button::Right },
            E::Scroll { dx: 5, dy: -3 },
        ];
        let actual = records(&batch, [-10, 10, 4, 2]).unwrap();
        assert_eq!(
            actual,
            [
                Record::Pointer(8192, 16384, 0, 0xe001),
                Record::Key(17, true),
                Record::Key(37, true),
                Record::Key(37, false),
                Record::Key(17, false),
                Record::Character(0x044f, true),
                Record::Character(0x044f, false),
                Record::Character(0xd83d, true),
                Record::Character(0xd83d, false),
                Record::Character(0xde00, true),
                Record::Character(0xde00, false),
                Record::Pointer(0, 0, 0, 2),
                Record::Pointer(0, 0, 0, 4),
                Record::Pointer(0, 0, 0, 8),
                Record::Pointer(0, 0, 0, 16),
                Record::Pointer(0, 0, (-120_i32) as u32, 0x800),
                Record::Pointer(0, 0, (-200_i32) as u32, 0x1000),
            ]
        );
        for record in actual
            .into_iter()
            .chain([Record::Pointer(i32::MIN, i32::MAX, 1, u32::MAX)])
        {
            if let Record::Pointer(dx, dy, data, flags) = record {
                let native = record.native();
                assert_eq!(native.r#type, INPUT_MOUSE);
                // SAFETY: Pointer initializes the mouse member.
                let m = unsafe { native.Anonymous.mi };
                assert_eq!((m.dx, m.dy, m.mouseData, m.dwFlags.0), (dx, dy, data, flags));
                assert_eq!((m.time, m.dwExtraInfo), (0, 0x455f_494e));
            }
        }
        for (flags, release) in [
            (0, None),
            (2, Some(4)),
            (4, None),
            (8, Some(16)),
            (16, None),
            (3, None),
            (10, None),
        ] {
            assert_eq!(
                Record::Pointer(10, 20, 0, flags).release(),
                release.map(|f| Record::Pointer(0, 0, 0, f))
            );
            assert_eq!(Record::Pointer(10, 20, 1, flags).release(), None);
        }
    }

    #[test]
    fn validation_boundaries_and_guard_exemptions() {
        for text in [String::new(), "x\0y".into(), "я".repeat(131_073)] {
            assert_eq!(
                records(&[E::Unicode { text }], [0; 4]),
                Err("Недопустимый текст".into())
            );
        }
        let text = "я".repeat(131_072);
        assert_eq!(records(&[E::Unicode { text }], [0; 4]).unwrap().len(), 262_144);
        for dy in [i64::MIN, -31, 31, i64::MAX] {
            assert_eq!(
                records(&[E::Scroll { dx: 1, dy }], [0; 4]),
                Err("Прокрутка вне диапазона".into())
            );
        }
        for (p, start, size) in [
            (f64::INFINITY, 0, 1),
            (f64::NEG_INFINITY, 0, 1),
            (-0.5, 0, 1),
            (0.5, 0, 1),
            (0., 0, 0),
            (0., 0, -1),
        ] {
            assert_eq!(axis(p, start, size), Err("Точка вне экрана".into()));
        }
        assert_eq!(axis(0.49, 0, 1), Ok(32768));
        assert_eq!(axis(f64::from(i32::MAX) - 1., 0, i32::MAX), Ok(65535));
        for win in [91, 92] {
            for letter in [76, 82] {
                assert!(forbidden_system_chord(&[17, letter, win]));
            }
            assert!(!forbidden_system_chord(&[win, 73]));
        }
        assert!(!forbidden_system_chord(&[17, 76, 82]));
        for vk in [16, 17, 18, 91, 92] {
            assert_eq!(
                modifier_guard(&|k| k == vk, &[]),
                Err("Отпустите клавиши управления.".into())
            );
            assert_eq!(modifier_guard(&|k| k == vk, &[vk]), Ok(()));
        }
        assert_eq!(modifier_guard(&|k| k == 65, &[]), Ok(()));
    }
}
