//! Keyboard, paste and mouse input encoding for the terminal modes.

use alacritty_terminal::term::TermMode;

use crate::types::{KeyInput, MouseInput, Platform};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum KeyName {
    Enter,
    Escape,
    Tab,
    Backspace,
    Space,
    Up,
    Down,
    Left,
    Right,
    Home,
    End,
    PageUp,
    PageDown,
    Insert,
    Delete,
    F(u8),
    Char(char),
    Unknown,
}

fn classify_key(key: &str) -> KeyName {
    let lower = key.to_ascii_lowercase();
    match lower.as_str() {
        "enter" | "return" => return KeyName::Enter,
        "escape" | "esc" => return KeyName::Escape,
        "tab" => return KeyName::Tab,
        "backspace" | "back_space" => return KeyName::Backspace,
        "space" => return KeyName::Space,
        "up" | "arrowup" => return KeyName::Up,
        "down" | "arrowdown" => return KeyName::Down,
        "left" | "arrowleft" => return KeyName::Left,
        "right" | "arrowright" => return KeyName::Right,
        "home" => return KeyName::Home,
        "end" => return KeyName::End,
        "pageup" | "page_up" | "pgup" => return KeyName::PageUp,
        "pagedown" | "page_down" | "pgdn" => return KeyName::PageDown,
        "insert" | "ins" => return KeyName::Insert,
        "delete" | "del" => return KeyName::Delete,
        _ => {}
    }
    if let Some(rest) = lower.strip_prefix('f')
        && !rest.is_empty()
        && rest.chars().all(|c| c.is_ascii_digit())
        && let Ok(n) = rest.parse::<u8>()
        && (1..=12).contains(&n)
    {
        return KeyName::F(n);
    }
    let mut chars = key.chars();
    match (chars.next(), chars.next()) {
        (Some(c), None) => {
            if c == ' ' {
                KeyName::Space
            } else {
                KeyName::Char(c)
            }
        }
        _ => KeyName::Unknown,
    }
}

pub(crate) fn kitty_flags(mode: TermMode) -> u8 {
    let mut flags = 0u8;
    if mode.contains(TermMode::DISAMBIGUATE_ESC_CODES) {
        flags |= 1;
    }
    if mode.contains(TermMode::REPORT_EVENT_TYPES) {
        flags |= 2;
    }
    if mode.contains(TermMode::REPORT_ALTERNATE_KEYS) {
        flags |= 4;
    }
    if mode.contains(TermMode::REPORT_ALL_KEYS_AS_ESC) {
        flags |= 8;
    }
    if mode.contains(TermMode::REPORT_ASSOCIATED_TEXT) {
        flags |= 16;
    }
    flags
}

fn modifier_parameter(key: &KeyInput) -> u8 {
    1 + u8::from(key.shift)
        + 2 * u8::from(key.alt)
        + 4 * u8::from(key.ctrl)
        + 8 * u8::from(key.meta)
}

fn format_kitty(code: u32, modifier: u8) -> Vec<u8> {
    if modifier == 1 {
        format!("\x1b[{code}u").into_bytes()
    } else {
        format!("\x1b[{code};{modifier}u").into_bytes()
    }
}

fn kitty_codepoint(key: &KeyInput, class: KeyName) -> Option<u32> {
    match class {
        KeyName::Char(c) => {
            let c = if c.is_ascii_alphabetic() {
                c.to_ascii_lowercase()
            } else if c.is_alphabetic() {
                c.to_lowercase().next().unwrap_or(c)
            } else {
                c
            };
            Some(c as u32)
        }
        KeyName::Space => Some(32),
        _ => key
            .text
            .as_deref()
            .and_then(|text| text.chars().next())
            .map(|c| c as u32),
    }
}

fn encode_kitty_key(key: &KeyInput, class: KeyName, flags: u8) -> Option<Vec<u8>> {
    let modifier = modifier_parameter(key);
    let report_all = flags & 8 != 0;
    let modified = key.ctrl || key.alt || key.meta;

    match class {
        KeyName::Escape => Some(format_kitty(27, modifier)),
        KeyName::Enter => {
            if modifier != 1 || report_all {
                Some(format_kitty(13, modifier))
            } else {
                None
            }
        }
        KeyName::Tab => {
            if modifier != 1 || report_all {
                Some(format_kitty(9, modifier))
            } else {
                None
            }
        }
        KeyName::Backspace => {
            if modifier != 1 || report_all {
                Some(format_kitty(127, modifier))
            } else {
                None
            }
        }
        KeyName::Space => {
            if modified || report_all {
                Some(format_kitty(32, modifier))
            } else {
                None
            }
        }
        KeyName::Char(_) => {
            if modified || report_all {
                let code = kitty_codepoint(key, class)?;
                Some(format_kitty(code, modifier))
            } else {
                None
            }
        }
        _ => None,
    }
}

fn named_legacy_key(
    class: KeyName,
    modifier: u8,
    app_cursor: bool,
    kitty_active: bool,
) -> Option<Vec<u8>> {
    let modified = modifier > 1;
    let letter = |final_byte: char, ss3: bool| -> Vec<u8> {
        if modified {
            format!("\x1b[1;{modifier}{final_byte}").into_bytes()
        } else if ss3 {
            format!("\x1bO{final_byte}").into_bytes()
        } else {
            format!("\x1b[{final_byte}").into_bytes()
        }
    };
    let tilde = |number: u8| -> Vec<u8> {
        if modified {
            format!("\x1b[{number};{modifier}~").into_bytes()
        } else {
            format!("\x1b[{number}~").into_bytes()
        }
    };
    match class {
        KeyName::Up => Some(letter('A', app_cursor)),
        KeyName::Down => Some(letter('B', app_cursor)),
        KeyName::Right => Some(letter('C', app_cursor)),
        KeyName::Left => Some(letter('D', app_cursor)),
        KeyName::Home => Some(letter('H', app_cursor)),
        KeyName::End => Some(letter('F', app_cursor)),
        KeyName::Insert => Some(tilde(2)),
        KeyName::Delete => Some(tilde(3)),
        KeyName::PageUp => Some(tilde(5)),
        KeyName::PageDown => Some(tilde(6)),
        KeyName::F(1) => Some(letter('P', true)),
        KeyName::F(2) => Some(letter('Q', true)),
        KeyName::F(3) if kitty_active && modified => Some(tilde(13)),
        KeyName::F(3) => Some(letter('R', true)),
        KeyName::F(4) => Some(letter('S', true)),
        KeyName::F(5) => Some(tilde(15)),
        KeyName::F(6) => Some(tilde(17)),
        KeyName::F(7) => Some(tilde(18)),
        KeyName::F(8) => Some(tilde(19)),
        KeyName::F(9) => Some(tilde(20)),
        KeyName::F(10) => Some(tilde(21)),
        KeyName::F(11) => Some(tilde(23)),
        KeyName::F(12) => Some(tilde(24)),
        _ => None,
    }
}

fn control_byte(c: char) -> Option<u8> {
    let lower = c.to_ascii_lowercase();
    match lower {
        'a'..='z' => Some(lower as u8 - b'a' + 1),
        ' ' | '@' => Some(0x00),
        '[' => Some(0x1b),
        '\\' => Some(0x1c),
        ']' => Some(0x1d),
        '^' => Some(0x1e),
        '_' => Some(0x1f),
        '/' => Some(0x1f),
        '?' => Some(0x7f),
        _ => None,
    }
}

fn push_alt_prefix(sequence: &mut Vec<u8>, alt: bool) {
    if alt {
        sequence.insert(0, 0x1b);
    }
}

fn encode_legacy_key(
    key: &KeyInput,
    class: KeyName,
    mode: TermMode,
    backspace_ctrl_h: bool,
    kitty_active: bool,
) -> Option<Vec<u8>> {
    // Super/Command-only combinations are application shortcuts, not terminal input.
    if key.meta && !key.ctrl && !key.alt && key.platform != Platform::Mac {
        return None;
    }
    if key.meta && key.platform == Platform::Mac && !key.ctrl && !key.alt {
        return None;
    }

    let modifier = 1 + u8::from(key.shift) + 2 * u8::from(key.alt) + 4 * u8::from(key.ctrl);
    let app_cursor = mode.contains(TermMode::APP_CURSOR);

    if let Some(sequence) = named_legacy_key(class, modifier, app_cursor, kitty_active) {
        return Some(sequence);
    }

    match class {
        KeyName::Escape => {
            let mut seq = vec![0x1b];
            push_alt_prefix(&mut seq, key.alt);
            Some(seq)
        }
        KeyName::Enter => {
            let mut seq = vec![b'\r'];
            push_alt_prefix(&mut seq, key.alt);
            Some(seq)
        }
        KeyName::Tab => {
            if key.shift {
                let mut seq = b"\x1b[Z".to_vec();
                if key.alt {
                    seq.insert(0, 0x1b);
                }
                Some(seq)
            } else {
                let mut seq = vec![b'\t'];
                push_alt_prefix(&mut seq, key.alt);
                Some(seq)
            }
        }
        KeyName::Backspace => {
            let byte = if key.ctrl {
                if backspace_ctrl_h { 0x7f } else { 0x08 }
            } else if backspace_ctrl_h {
                0x08
            } else {
                0x7f
            };
            let mut seq = vec![byte];
            push_alt_prefix(&mut seq, key.alt);
            Some(seq)
        }
        KeyName::Space => {
            if key.ctrl {
                let byte = control_byte(' ')?;
                let mut seq = vec![byte];
                if key.alt {
                    seq.insert(0, 0x1b);
                }
                return Some(seq);
            }
            if key.meta && key.platform == Platform::Mac && !key.alt {
                return None;
            }
            let mut seq = vec![b' '];
            push_alt_prefix(&mut seq, key.alt);
            Some(seq)
        }
        KeyName::Char(c) => {
            if key.ctrl {
                let control = control_byte(c)?;
                let mut seq = vec![control];
                if key.alt {
                    seq.insert(0, 0x1b);
                }
                return Some(seq);
            }
            let mut sequence = Vec::new();
            if key.alt {
                sequence.push(0x1b);
            }
            if let Some(text) = key.text.as_deref()
                && !text.is_empty()
            {
                sequence.extend_from_slice(text.as_bytes());
                return Some(sequence);
            }
            let c = if key.shift && c.is_ascii_alphabetic() {
                c.to_ascii_uppercase()
            } else {
                c
            };
            let mut buffer = [0u8; 4];
            sequence.extend_from_slice(c.encode_utf8(&mut buffer).as_bytes());
            Some(sequence)
        }
        KeyName::Unknown => {
            // Fall back to explicit text for non-Latin / IME input.
            if key.ctrl || key.meta {
                return None;
            }
            let text = key.text.as_deref()?;
            if text.is_empty() {
                return None;
            }
            let mut sequence = Vec::with_capacity(text.len() + 1);
            if key.alt {
                sequence.push(0x1b);
            }
            sequence.extend_from_slice(text.as_bytes());
            Some(sequence)
        }
        _ => {
            // Named keys handled above.
            None
        }
    }
}

pub(crate) fn encode_key_impl(
    key: &KeyInput,
    mode: TermMode,
    backspace_ctrl_h: bool,
) -> Option<Vec<u8>> {
    let class = classify_key(&key.key);
    let flags = kitty_flags(mode);
    if flags != 0
        && let Some(sequence) = encode_kitty_key(key, class, flags)
    {
        return Some(sequence);
    }
    encode_legacy_key(key, class, mode, backspace_ctrl_h, flags != 0)
}

pub(crate) fn encode_paste_impl(text: &str, mode: TermMode) -> Vec<u8> {
    let mut normalized = String::with_capacity(text.len());
    let mut chars = text.chars().peekable();
    while let Some(c) = chars.next() {
        match c {
            '\0' => {}
            '\r' => {
                if chars.peek() == Some(&'\n') {
                    chars.next();
                }
                normalized.push('\r');
            }
            '\n' => normalized.push('\r'),
            _ => normalized.push(c),
        }
    }

    if mode.contains(TermMode::BRACKETED_PASTE) {
        let mut out = Vec::with_capacity(normalized.len() + 12);
        out.extend_from_slice(b"\x1b[200~");
        out.extend_from_slice(normalized.as_bytes());
        out.extend_from_slice(b"\x1b[201~");
        out
    } else {
        normalized.into_bytes()
    }
}

fn mouse_button_code(button: crate::types::MouseButton) -> u32 {
    use crate::types::MouseButton;
    match button {
        MouseButton::Left => 0,
        MouseButton::Middle => 1,
        MouseButton::Right => 2,
        MouseButton::WheelUp => 64,
        MouseButton::WheelDown => 65,
    }
}

fn mouse_modifiers(modifiers: crate::types::Modifiers) -> u32 {
    4 * u32::from(modifiers.shift) + 8 * u32::from(modifiers.alt) + 16 * u32::from(modifiers.ctrl)
}

pub(crate) fn encode_mouse_impl(mouse: &MouseInput, mode: TermMode) -> Option<Vec<u8>> {
    if (mode & TermMode::MOUSE_MODE).is_empty() {
        return None;
    }

    enum Kind {
        Press,
        Release,
        Motion,
    }

    let (row, col, button_code, modifiers, kind, motion) = match *mouse {
        MouseInput::Down {
            row,
            col,
            button,
            modifiers,
        } => (
            row,
            col,
            mouse_button_code(button),
            mouse_modifiers(modifiers),
            Kind::Press,
            0,
        ),
        MouseInput::Up {
            row,
            col,
            button,
            modifiers,
        } => (
            row,
            col,
            mouse_button_code(button),
            mouse_modifiers(modifiers),
            Kind::Release,
            0,
        ),
        MouseInput::Move {
            row,
            col,
            button,
            modifiers,
        } => match button {
            Some(button) => {
                if !mode.intersects(TermMode::MOUSE_DRAG | TermMode::MOUSE_MOTION) {
                    return None;
                }
                (
                    row,
                    col,
                    mouse_button_code(button),
                    mouse_modifiers(modifiers),
                    Kind::Motion,
                    32,
                )
            }
            None => {
                if !mode.contains(TermMode::MOUSE_MOTION) {
                    return None;
                }
                (row, col, 3, mouse_modifiers(modifiers), Kind::Motion, 32)
            }
        },
        MouseInput::Wheel {
            row,
            col,
            up,
            modifiers,
        } => {
            let button = if up {
                crate::types::MouseButton::WheelUp
            } else {
                crate::types::MouseButton::WheelDown
            };
            (
                row,
                col,
                mouse_button_code(button),
                mouse_modifiers(modifiers),
                Kind::Press,
                0,
            )
        }
    };

    let column = (col as u32).saturating_add(1);
    let line = (row as u32).saturating_add(1);

    if mode.contains(TermMode::SGR_MOUSE) {
        let code = button_code + modifiers + motion;
        let end = match kind {
            Kind::Release => 'm',
            Kind::Press | Kind::Motion => 'M',
        };
        return Some(format!("\x1b[<{code};{column};{line}{end}").into_bytes());
    }

    let code = if matches!(kind, Kind::Release) {
        3 + modifiers
    } else {
        button_code + modifiers + motion
    };

    let mut out = b"\x1b[M".to_vec();
    let value = 32u32.checked_add(code)?;
    if mode.contains(TermMode::UTF8_MOUSE) {
        let code_char = char::from_u32(value).filter(|_| value < 0x800)?;
        let mut buffer = [0u8; 4];
        out.extend_from_slice(code_char.encode_utf8(&mut buffer).as_bytes());
        for coordinate in [column, line] {
            let value = 32u32.checked_add(coordinate)?;
            let character = char::from_u32(value).filter(|_| value < 0x800)?;
            out.extend_from_slice(character.encode_utf8(&mut buffer).as_bytes());
        }
    } else {
        out.push(u8::try_from(value).ok()?);
        for coordinate in [column, line] {
            let value = 32u32.checked_add(coordinate)?;
            out.push(u8::try_from(value).ok()?);
        }
    }
    Some(out)
}

pub(crate) fn encode_focus_impl(focused: bool, mode: TermMode) -> Option<Vec<u8>> {
    if !mode.contains(TermMode::FOCUS_IN_OUT) {
        return None;
    }
    Some(if focused {
        b"\x1b[I".to_vec()
    } else {
        b"\x1b[O".to_vec()
    })
}
