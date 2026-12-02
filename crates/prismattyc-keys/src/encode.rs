//! The bytes a key press writes to a terminal's child program.
//!
//! The desktop app and the browser page share this encoder, so a key sends
//! the same bytes in both. Each platform converts its own key event into a
//! [`Key`], a [`Code`] and [`Mods`], and passes the focused terminal's
//! keyboard [`Modes`].
//!
//! Lookup order: a named key, then the logical character, then the text the
//! platform attached, then the physical key. Enter follows the Kitty and
//! xterm modifyOtherKeys modes; Home, End and the arrows follow DECCKM.

use crate::Mods;

/// Kitty keyboard flag: disambiguate escape codes.
pub const KITTY_DISAMBIGUATE: u16 = 0b1;
/// Kitty keyboard flag: report all keys as escape codes.
pub const KITTY_REPORT_ALL: u16 = 0b1000;

/// The logical key of a key event.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Key<'a> {
    /// A named key the terminal encodes.
    Named(Named),
    /// The character (or grapheme cluster) the layout produced.
    Character(&'a str),
    /// A key that never writes to the terminal: a modifier on its own, a
    /// media key, a browser key, an editing command.
    Ignored,
    /// No logical value; the encoder falls back to text, then the
    /// physical key.
    Unidentified,
}

/// Named keys the terminal encodes.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Named {
    Enter,
    Tab,
    Space,
    Backspace,
    Escape,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Home,
    End,
    PageUp,
    PageDown,
    Delete,
    Insert,
    Clear,
    /// F1 to F20. Other numbers encode nothing.
    F(u8),
}

impl Key<'_> {
    /// The key for a UI Events `key` value (a browser's `KeyboardEvent.key`).
    pub fn from_key_value(value: &str) -> Key<'_> {
        let mut chars = value.chars();
        match (chars.next(), chars.next()) {
            (None, _) => return Key::Unidentified,
            // The desktop app gets Space as a named key, so Alt+Space
            // sends a plain space there too.
            (Some(' '), None) => return Key::Named(Named::Space),
            (Some(_), None) => return Key::Character(value),
            _ => {}
        }
        let named = match value {
            "Enter" => Named::Enter,
            "Tab" => Named::Tab,
            "Backspace" => Named::Backspace,
            "Escape" | "Cancel" => Named::Escape,
            "ArrowUp" => Named::ArrowUp,
            "ArrowDown" => Named::ArrowDown,
            "ArrowLeft" => Named::ArrowLeft,
            "ArrowRight" => Named::ArrowRight,
            "Home" => Named::Home,
            "End" => Named::End,
            "PageUp" => Named::PageUp,
            "PageDown" => Named::PageDown,
            "Delete" => Named::Delete,
            "Insert" => Named::Insert,
            "Clear" => Named::Clear,
            "Unidentified" => return Key::Unidentified,
            // A dead key or an input method's composition: the composed
            // text arrives in a later event.
            "Dead" | "Process" => return Key::Ignored,
            _ => match function_number(value) {
                Some(n) => Named::F(n),
                // A cluster of more than one character with no key name
                // is text, such as an emoji with a modifier.
                None if !value.chars().all(|c| c.is_ascii_alphanumeric()) => {
                    return Key::Character(value)
                }
                None => return Key::Ignored,
            },
        };
        Key::Named(named)
    }
}

fn function_number(value: &str) -> Option<u8> {
    let digits = value.strip_prefix('F')?;
    if digits.is_empty() || digits.len() > 2 || digits.starts_with('0') {
        return None;
    }
    digits.parse().ok().filter(|n| (1..=20).contains(n))
}

/// The physical key of a key event, by its UI Events `code` name.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Code {
    KeyA,
    KeyB,
    KeyC,
    KeyD,
    KeyE,
    KeyF,
    KeyG,
    KeyH,
    KeyI,
    KeyJ,
    KeyK,
    KeyL,
    KeyM,
    KeyN,
    KeyO,
    KeyP,
    KeyQ,
    KeyR,
    KeyS,
    KeyT,
    KeyU,
    KeyV,
    KeyW,
    KeyX,
    KeyY,
    KeyZ,
    Digit0,
    Digit1,
    Digit2,
    Digit3,
    Digit4,
    Digit5,
    Digit6,
    Digit7,
    Digit8,
    Digit9,
    Numpad0,
    Numpad1,
    Numpad2,
    Numpad3,
    Numpad4,
    Numpad5,
    Numpad6,
    Numpad7,
    Numpad8,
    Numpad9,
    NumpadAdd,
    NumpadSubtract,
    NumpadMultiply,
    NumpadDivide,
    NumpadDecimal,
    NumpadEnter,
    Minus,
    Equal,
    BracketLeft,
    BracketRight,
    Backslash,
    Semicolon,
    Quote,
    Backquote,
    Comma,
    Period,
    Slash,
    Space,
    Enter,
    Tab,
    Backspace,
    Escape,
    ArrowUp,
    ArrowDown,
    ArrowLeft,
    ArrowRight,
    Home,
    End,
    PageUp,
    PageDown,
    Delete,
    Insert,
    F1,
    F2,
    F3,
    F4,
    F5,
    F6,
    F7,
    F8,
    F9,
    F10,
    F11,
    F12,
}

impl Code {
    /// Every code, in declaration order.
    pub const ALL: [Code; 90] = [
        Code::KeyA,
        Code::KeyB,
        Code::KeyC,
        Code::KeyD,
        Code::KeyE,
        Code::KeyF,
        Code::KeyG,
        Code::KeyH,
        Code::KeyI,
        Code::KeyJ,
        Code::KeyK,
        Code::KeyL,
        Code::KeyM,
        Code::KeyN,
        Code::KeyO,
        Code::KeyP,
        Code::KeyQ,
        Code::KeyR,
        Code::KeyS,
        Code::KeyT,
        Code::KeyU,
        Code::KeyV,
        Code::KeyW,
        Code::KeyX,
        Code::KeyY,
        Code::KeyZ,
        Code::Digit0,
        Code::Digit1,
        Code::Digit2,
        Code::Digit3,
        Code::Digit4,
        Code::Digit5,
        Code::Digit6,
        Code::Digit7,
        Code::Digit8,
        Code::Digit9,
        Code::Numpad0,
        Code::Numpad1,
        Code::Numpad2,
        Code::Numpad3,
        Code::Numpad4,
        Code::Numpad5,
        Code::Numpad6,
        Code::Numpad7,
        Code::Numpad8,
        Code::Numpad9,
        Code::NumpadAdd,
        Code::NumpadSubtract,
        Code::NumpadMultiply,
        Code::NumpadDivide,
        Code::NumpadDecimal,
        Code::NumpadEnter,
        Code::Minus,
        Code::Equal,
        Code::BracketLeft,
        Code::BracketRight,
        Code::Backslash,
        Code::Semicolon,
        Code::Quote,
        Code::Backquote,
        Code::Comma,
        Code::Period,
        Code::Slash,
        Code::Space,
        Code::Enter,
        Code::Tab,
        Code::Backspace,
        Code::Escape,
        Code::ArrowUp,
        Code::ArrowDown,
        Code::ArrowLeft,
        Code::ArrowRight,
        Code::Home,
        Code::End,
        Code::PageUp,
        Code::PageDown,
        Code::Delete,
        Code::Insert,
        Code::F1,
        Code::F2,
        Code::F3,
        Code::F4,
        Code::F5,
        Code::F6,
        Code::F7,
        Code::F8,
        Code::F9,
        Code::F10,
        Code::F11,
        Code::F12,
    ];

    /// The UI Events `code` name (a browser's `KeyboardEvent.code`).
    pub fn name(self) -> &'static str {
        match self {
            Code::KeyA => "KeyA",
            Code::KeyB => "KeyB",
            Code::KeyC => "KeyC",
            Code::KeyD => "KeyD",
            Code::KeyE => "KeyE",
            Code::KeyF => "KeyF",
            Code::KeyG => "KeyG",
            Code::KeyH => "KeyH",
            Code::KeyI => "KeyI",
            Code::KeyJ => "KeyJ",
            Code::KeyK => "KeyK",
            Code::KeyL => "KeyL",
            Code::KeyM => "KeyM",
            Code::KeyN => "KeyN",
            Code::KeyO => "KeyO",
            Code::KeyP => "KeyP",
            Code::KeyQ => "KeyQ",
            Code::KeyR => "KeyR",
            Code::KeyS => "KeyS",
            Code::KeyT => "KeyT",
            Code::KeyU => "KeyU",
            Code::KeyV => "KeyV",
            Code::KeyW => "KeyW",
            Code::KeyX => "KeyX",
            Code::KeyY => "KeyY",
            Code::KeyZ => "KeyZ",
            Code::Digit0 => "Digit0",
            Code::Digit1 => "Digit1",
            Code::Digit2 => "Digit2",
            Code::Digit3 => "Digit3",
            Code::Digit4 => "Digit4",
            Code::Digit5 => "Digit5",
            Code::Digit6 => "Digit6",
            Code::Digit7 => "Digit7",
            Code::Digit8 => "Digit8",
            Code::Digit9 => "Digit9",
            Code::Numpad0 => "Numpad0",
            Code::Numpad1 => "Numpad1",
            Code::Numpad2 => "Numpad2",
            Code::Numpad3 => "Numpad3",
            Code::Numpad4 => "Numpad4",
            Code::Numpad5 => "Numpad5",
            Code::Numpad6 => "Numpad6",
            Code::Numpad7 => "Numpad7",
            Code::Numpad8 => "Numpad8",
            Code::Numpad9 => "Numpad9",
            Code::NumpadAdd => "NumpadAdd",
            Code::NumpadSubtract => "NumpadSubtract",
            Code::NumpadMultiply => "NumpadMultiply",
            Code::NumpadDivide => "NumpadDivide",
            Code::NumpadDecimal => "NumpadDecimal",
            Code::NumpadEnter => "NumpadEnter",
            Code::Minus => "Minus",
            Code::Equal => "Equal",
            Code::BracketLeft => "BracketLeft",
            Code::BracketRight => "BracketRight",
            Code::Backslash => "Backslash",
            Code::Semicolon => "Semicolon",
            Code::Quote => "Quote",
            Code::Backquote => "Backquote",
            Code::Comma => "Comma",
            Code::Period => "Period",
            Code::Slash => "Slash",
            Code::Space => "Space",
            Code::Enter => "Enter",
            Code::Tab => "Tab",
            Code::Backspace => "Backspace",
            Code::Escape => "Escape",
            Code::ArrowUp => "ArrowUp",
            Code::ArrowDown => "ArrowDown",
            Code::ArrowLeft => "ArrowLeft",
            Code::ArrowRight => "ArrowRight",
            Code::Home => "Home",
            Code::End => "End",
            Code::PageUp => "PageUp",
            Code::PageDown => "PageDown",
            Code::Delete => "Delete",
            Code::Insert => "Insert",
            Code::F1 => "F1",
            Code::F2 => "F2",
            Code::F3 => "F3",
            Code::F4 => "F4",
            Code::F5 => "F5",
            Code::F6 => "F6",
            Code::F7 => "F7",
            Code::F8 => "F8",
            Code::F9 => "F9",
            Code::F10 => "F10",
            Code::F11 => "F11",
            Code::F12 => "F12",
        }
    }

    /// The code for a UI Events `code` name, if the encoder uses it.
    pub fn from_name(name: &str) -> Option<Code> {
        Code::ALL.iter().copied().find(|code| code.name() == name)
    }
}

/// Keyboard modes the focused terminal has set.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct Modes {
    /// Kitty keyboard protocol flags.
    pub kitty_flags: u16,
    /// xterm modifyOtherKeys level.
    pub modify_other_keys: u8,
    /// DECCKM (`CSI ? 1 h`). Unmodified Home, End and arrows use SS3.
    pub cursor_keys_app: bool,
}

/// Encode a key event for the child program.
///
/// `None` means the key writes nothing: a modifier on its own, a media key,
/// Command (Super) with a character, or a key with nothing to fall back on.
///
/// Kitty `REPORT_ALL` takes precedence over xterm modifyOtherKeys. Kitty's
/// disambiguate-only mode keeps legacy Enter bytes so a shell can recover
/// after a child exits without resetting terminal modes.
#[inline]
pub fn encode(
    key: Key<'_>,
    code: Option<Code>,
    text: Option<&str>,
    mods: Mods,
    modes: Modes,
) -> Option<Vec<u8>> {
    let Mods {
        ctrl,
        shift,
        alt,
        super_key,
    } = mods;
    let mod_param = xterm_mod_param(shift, alt, ctrl, super_key);

    match key {
        // Named keys come before `text`, so Enter is always CR and not
        // whatever the platform attached.
        Key::Named(named) => return encode_named(named, mod_param, shift, ctrl, alt, modes),
        Key::Ignored => return None,
        // Command (Super) plus a character is an app chord, never terminal
        // input. When no app action claimed it, dropping it beats typing the
        // letter.
        Key::Character(_) if super_key => return None,
        Key::Character(s) => return encode_character_str(s, ctrl, alt),
        Key::Unidentified => {}
    }

    // Composed, IME and some compositors only fill `text`.
    if let Some(t) = text {
        if !t.is_empty() && !super_key {
            return encode_text_fallback(t, ctrl, alt);
        }
    }

    // The physical key when nothing else is known (rare, but real).
    encode_code(code?, mod_param, shift, ctrl, alt, modes)
}

fn encode_named(
    named: Named,
    mod_param: u8,
    shift: bool,
    ctrl: bool,
    alt: bool,
    modes: Modes,
) -> Option<Vec<u8>> {
    Some(match named {
        Named::Enter => encode_enter(mod_param, alt, modes),
        Named::Tab if shift => b"\x1b[Z".to_vec(),
        Named::Tab => vec![b'\t'],
        Named::Space if ctrl => vec![0x00],
        Named::Space => vec![b' '],
        Named::Backspace => vec![0x7f],
        Named::Escape => vec![0x1b],

        Named::ArrowUp => encode_cursor_key(b'A', mod_param, modes),
        Named::ArrowDown => encode_cursor_key(b'B', mod_param, modes),
        Named::ArrowRight => encode_cursor_key(b'C', mod_param, modes),
        Named::ArrowLeft => encode_cursor_key(b'D', mod_param, modes),
        Named::Home => encode_cursor_key(b'H', mod_param, modes),
        Named::End => encode_cursor_key(b'F', mod_param, modes),
        Named::PageUp => csi_mod("5", b'~', mod_param),
        Named::PageDown => csi_mod("6", b'~', mod_param),
        Named::Delete => csi_mod("3", b'~', mod_param),
        Named::Insert => csi_mod("2", b'~', mod_param),

        // Uncommon; best effort.
        Named::Clear => b"\x1b[3;5~".to_vec(),

        Named::F(1) => plain_or_mod_f(b"\x1bOP", b'P', mod_param),
        Named::F(2) => plain_or_mod_f(b"\x1bOQ", b'Q', mod_param),
        Named::F(3) => plain_or_mod_f(b"\x1bOR", b'R', mod_param),
        Named::F(4) => plain_or_mod_f(b"\x1bOS", b'S', mod_param),
        Named::F(n) => csi_mod(function_key_number(n)?, b'~', mod_param),
    })
}

/// xterm's `CSI n ~` numbers for F5 to F20.
fn function_key_number(n: u8) -> Option<&'static str> {
    Some(match n {
        5 => "15",
        6 => "17",
        7 => "18",
        8 => "19",
        9 => "20",
        10 => "21",
        11 => "23",
        12 => "24",
        13 => "25",
        14 => "26",
        15 => "28",
        16 => "29",
        17 => "31",
        18 => "32",
        19 => "33",
        20 => "34",
        _ => return None,
    })
}

fn encode_enter(mod_param: u8, alt: bool, modes: Modes) -> Vec<u8> {
    if modes.kitty_flags & KITTY_REPORT_ALL != 0 {
        return if mod_param == 1 {
            b"\x1b[13u".to_vec()
        } else {
            format!("\x1b[13;{mod_param}u").into_bytes()
        };
    }

    // Kitty deliberately keeps Enter legacy in disambiguate-only mode. Alt
    // keeps its legacy ESC prefix; Ctrl and Shift stay CR for shell recovery.
    if modes.kitty_flags & KITTY_DISAMBIGUATE != 0 {
        return if alt { b"\x1b\r".to_vec() } else { vec![b'\r'] };
    }

    let has_non_legacy_modifier = mod_param != 1;
    let encode_modified = match modes.modify_other_keys {
        // The legacy encoding already distinguishes modified Enter using
        // xterm's CSI 27 form.
        0 => has_non_legacy_modifier,
        // xterm level 1 encodes Alt/Meta combinations; Ctrl and Shift keep
        // their traditional behavior.
        1 => alt || (mod_param & 8 != 0),
        // Level 2 encodes modified keys, and level 3 also encodes plain keys.
        2 => has_non_legacy_modifier,
        3 => true,
        _ => false,
    };
    if encode_modified {
        format!("\x1b[27;{mod_param};13~").into_bytes()
    } else if alt {
        b"\x1b\r".to_vec()
    } else {
        vec![b'\r']
    }
}

fn encode_text_fallback(t: &str, ctrl: bool, alt: bool) -> Option<Vec<u8>> {
    match t {
        "\r" | "\n" => Some(vec![b'\r']),
        "\t" => Some(vec![b'\t']),
        "\u{1b}" => Some(vec![0x1b]),
        "\u{7f}" | "\u{08}" => Some(vec![0x7f]),
        _ => encode_character_str(t, ctrl, alt),
    }
}

fn encode_character_str(s: &str, ctrl: bool, alt: bool) -> Option<Vec<u8>> {
    let mut chars = s.chars();
    let c = chars.next()?;
    if chars.next().is_some() {
        // A cluster of several code points (emoji and the like): UTF-8 as is.
        return Some(s.as_bytes().to_vec());
    }
    encode_char(c, ctrl, alt)
}

fn encode_char(c: char, ctrl: bool, alt: bool) -> Option<Vec<u8>> {
    if ctrl {
        if let Some(b) = ctrl_byte(c) {
            return Some(vec![b]);
        }
    }

    let mut out = Vec::new();
    if alt {
        out.push(0x1b);
    }
    let mut buf = [0u8; 4];
    out.extend_from_slice(c.encode_utf8(&mut buf).as_bytes());
    Some(out)
}

/// ASCII control byte for Ctrl plus a character (the common xterm set).
fn ctrl_byte(c: char) -> Option<u8> {
    let lower = c.to_ascii_lowercase();
    if lower.is_ascii_lowercase() {
        return Some((lower as u8) - b'a' + 1);
    }
    Some(match c {
        '@' | ' ' | '2' => 0x00,       // NUL (Ctrl+Space / Ctrl+2 / Ctrl+@)
        '[' | '3' => 0x1b,             // ESC
        '\\' | '4' => 0x1c,            // FS
        ']' | '5' => 0x1d,             // GS
        '^' | '6' | '~' => 0x1e,       // RS
        '_' | '7' | '?' | '/' => 0x1f, // US
        '8' => 0x7f,                   // DEL
        // Digits 0 and 1 and other punctuation have no Ctrl byte.
        _ => return None,
    })
}

fn encode_code(
    code: Code,
    mod_param: u8,
    shift: bool,
    ctrl: bool,
    alt: bool,
    modes: Modes,
) -> Option<Vec<u8>> {
    if let Some(named) = code_named(code) {
        return encode_named(named, mod_param, shift, ctrl, alt, modes);
    }
    encode_char(code_character(code, shift)?, ctrl, alt)
}

/// Unmodified Home, End and arrows use SS3 under DECCKM unless Kitty
/// disambiguate is on. Any modifier keeps the CSI `1 ; mod letter` form.
fn encode_cursor_key(letter: u8, mod_param: u8, modes: Modes) -> Vec<u8> {
    if mod_param == 1 && modes.cursor_keys_app && (modes.kitty_flags & KITTY_DISAMBIGUATE) == 0 {
        vec![0x1b, b'O', letter]
    } else {
        csi_mod("1", letter, mod_param)
    }
}

fn code_named(code: Code) -> Option<Named> {
    Some(match code {
        Code::Space => Named::Space,
        Code::Enter | Code::NumpadEnter => Named::Enter,
        Code::Tab => Named::Tab,
        Code::Backspace => Named::Backspace,
        Code::Escape => Named::Escape,
        Code::ArrowUp => Named::ArrowUp,
        Code::ArrowDown => Named::ArrowDown,
        Code::ArrowRight => Named::ArrowRight,
        Code::ArrowLeft => Named::ArrowLeft,
        Code::Home => Named::Home,
        Code::End => Named::End,
        Code::PageUp => Named::PageUp,
        Code::PageDown => Named::PageDown,
        Code::Delete => Named::Delete,
        Code::Insert => Named::Insert,
        Code::F1 => Named::F(1),
        Code::F2 => Named::F(2),
        Code::F3 => Named::F(3),
        Code::F4 => Named::F(4),
        Code::F5 => Named::F(5),
        Code::F6 => Named::F(6),
        Code::F7 => Named::F(7),
        Code::F8 => Named::F(8),
        Code::F9 => Named::F(9),
        Code::F10 => Named::F(10),
        Code::F11 => Named::F(11),
        Code::F12 => Named::F(12),
        _ => return None,
    })
}

/// The character a physical key types on a US layout.
fn code_character(code: Code, shift: bool) -> Option<char> {
    let (plain, shifted) = match code {
        Code::KeyA => ('a', 'A'),
        Code::KeyB => ('b', 'B'),
        Code::KeyC => ('c', 'C'),
        Code::KeyD => ('d', 'D'),
        Code::KeyE => ('e', 'E'),
        Code::KeyF => ('f', 'F'),
        Code::KeyG => ('g', 'G'),
        Code::KeyH => ('h', 'H'),
        Code::KeyI => ('i', 'I'),
        Code::KeyJ => ('j', 'J'),
        Code::KeyK => ('k', 'K'),
        Code::KeyL => ('l', 'L'),
        Code::KeyM => ('m', 'M'),
        Code::KeyN => ('n', 'N'),
        Code::KeyO => ('o', 'O'),
        Code::KeyP => ('p', 'P'),
        Code::KeyQ => ('q', 'Q'),
        Code::KeyR => ('r', 'R'),
        Code::KeyS => ('s', 'S'),
        Code::KeyT => ('t', 'T'),
        Code::KeyU => ('u', 'U'),
        Code::KeyV => ('v', 'V'),
        Code::KeyW => ('w', 'W'),
        Code::KeyX => ('x', 'X'),
        Code::KeyY => ('y', 'Y'),
        Code::KeyZ => ('z', 'Z'),
        // Digits and the keypad ignore Shift here.
        Code::Digit0 | Code::Numpad0 => ('0', '0'),
        Code::Digit1 | Code::Numpad1 => ('1', '1'),
        Code::Digit2 | Code::Numpad2 => ('2', '2'),
        Code::Digit3 | Code::Numpad3 => ('3', '3'),
        Code::Digit4 | Code::Numpad4 => ('4', '4'),
        Code::Digit5 | Code::Numpad5 => ('5', '5'),
        Code::Digit6 | Code::Numpad6 => ('6', '6'),
        Code::Digit7 | Code::Numpad7 => ('7', '7'),
        Code::Digit8 | Code::Numpad8 => ('8', '8'),
        Code::Digit9 | Code::Numpad9 => ('9', '9'),
        Code::NumpadAdd => ('+', '+'),
        Code::NumpadSubtract => ('-', '-'),
        Code::NumpadMultiply => ('*', '*'),
        Code::NumpadDivide => ('/', '/'),
        Code::NumpadDecimal => ('.', '.'),
        Code::Minus => ('-', '_'),
        Code::Equal => ('=', '+'),
        Code::BracketLeft => ('[', '{'),
        Code::BracketRight => (']', '}'),
        Code::Backslash => ('\\', '|'),
        Code::Semicolon => (';', ':'),
        Code::Quote => ('\'', '"'),
        Code::Backquote => ('`', '~'),
        Code::Comma => (',', '<'),
        Code::Period => ('.', '>'),
        Code::Slash => ('/', '?'),
        _ => return None,
    };
    Some(if shift { shifted } else { plain })
}

fn plain_or_mod_f(plain: &[u8], final_byte: u8, mod_param: u8) -> Vec<u8> {
    if mod_param == 1 {
        plain.to_vec()
    } else {
        csi_mod("1", final_byte, mod_param)
    }
}

fn csi_mod(intermediate: &str, final_byte: u8, mod_param: u8) -> Vec<u8> {
    if mod_param == 1 {
        if intermediate == "1" {
            return vec![0x1b, b'[', final_byte];
        }
        let mut v = format!("\x1b[{intermediate}").into_bytes();
        v.push(final_byte);
        return v;
    }
    format!(
        "\x1b[{intermediate};{mod_param}{final}",
        final = final_byte as char
    )
    .into_bytes()
}

/// xterm modifier parameter: 1 + Shift + 2 Alt + 4 Ctrl + 8 Super.
fn xterm_mod_param(shift: bool, alt: bool, ctrl: bool, super_key: bool) -> u8 {
    1 + u8::from(shift) + 2 * u8::from(alt) + 4 * u8::from(ctrl) + 8 * u8::from(super_key)
}

#[cfg(test)]
#[path = "encode_tests.rs"]
mod tests;
