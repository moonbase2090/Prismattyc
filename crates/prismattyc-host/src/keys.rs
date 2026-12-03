//! The desktop app's side of the shared key encoder.
//!
//! `prismattyc_keys::encode` turns a key event into the bytes the child
//! program reads; the browser page uses the same encoder. This module
//! converts winit's key event into its types.
//!
//! winit delivers keys as [`Key::Named`], [`Key::Character`], and optional
//! `text` / physical [`KeyCode`]. Terminal hosts must handle **all three** —
//! Space was dropped because it arrives as `NamedKey::Space`, not `" "`.

use prismattyc_keys::encode::{self, Code, Named};
use prismattyc_keys::Mods;
use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};

/// Keyboard modes that change how a key is written to the child PTY.
///
/// `cursor_keys_app` is DECCKM. A matching host chord never reaches the
/// encoder, nor do the macOS line-edit keys (the keymap's terminal context
/// sends their bytes).
pub(crate) type KeyModes = encode::Modes;

/// Encode a winit key event for the child PTY.
///
/// `None` = ignore (pure modifiers, media keys, unknown).
#[cfg(test)]
pub fn encode_key_event(
    logical: &Key,
    physical: PhysicalKey,
    text: Option<&str>,
    modifiers: ModifiersState,
) -> Option<Vec<u8>> {
    encode_key_event_with_modes(logical, physical, text, modifiers, KeyModes::default())
}

/// Encode a host key event with the focused child's terminal keyboard modes.
pub fn encode_key_event_with_modes(
    logical: &Key,
    physical: PhysicalKey,
    text: Option<&str>,
    modifiers: ModifiersState,
    modes: KeyModes,
) -> Option<Vec<u8>> {
    encode::encode(
        logical_key(logical),
        physical_code(physical),
        text,
        Mods {
            ctrl: modifiers.control_key(),
            shift: modifiers.shift_key(),
            alt: modifiers.alt_key(),
            super_key: modifiers.super_key(),
        },
        modes,
    )
}

/// Back-compat helper used by unit tests.
#[cfg(test)]
pub fn encode_key(key: &Key, modifiers: ModifiersState) -> Option<Vec<u8>> {
    encode_key_event(
        key,
        PhysicalKey::Unidentified(winit::keyboard::NativeKeyCode::Unidentified),
        None,
        modifiers,
    )
}

fn logical_key(key: &Key) -> encode::Key<'_> {
    match key {
        Key::Named(named) => named_key(*named).map_or(encode::Key::Ignored, encode::Key::Named),
        Key::Character(text) => encode::Key::Character(text.as_str()),
        Key::Unidentified(_) | Key::Dead(_) => encode::Key::Unidentified,
    }
}

/// The encoder's name for a winit named key. Every other named key
/// (modifiers, media, browser and editing keys) writes nothing.
fn named_key(named: NamedKey) -> Option<Named> {
    Some(match named {
        NamedKey::Enter => Named::Enter,
        NamedKey::Tab => Named::Tab,
        NamedKey::Space => Named::Space,
        NamedKey::Backspace => Named::Backspace,
        NamedKey::Escape | NamedKey::Cancel => Named::Escape,
        NamedKey::ArrowUp => Named::ArrowUp,
        NamedKey::ArrowDown => Named::ArrowDown,
        NamedKey::ArrowLeft => Named::ArrowLeft,
        NamedKey::ArrowRight => Named::ArrowRight,
        NamedKey::Home => Named::Home,
        NamedKey::End => Named::End,
        NamedKey::PageUp => Named::PageUp,
        NamedKey::PageDown => Named::PageDown,
        NamedKey::Delete => Named::Delete,
        NamedKey::Insert => Named::Insert,
        NamedKey::Clear => Named::Clear,
        NamedKey::F1 => Named::F(1),
        NamedKey::F2 => Named::F(2),
        NamedKey::F3 => Named::F(3),
        NamedKey::F4 => Named::F(4),
        NamedKey::F5 => Named::F(5),
        NamedKey::F6 => Named::F(6),
        NamedKey::F7 => Named::F(7),
        NamedKey::F8 => Named::F(8),
        NamedKey::F9 => Named::F(9),
        NamedKey::F10 => Named::F(10),
        NamedKey::F11 => Named::F(11),
        NamedKey::F12 => Named::F(12),
        NamedKey::F13 => Named::F(13),
        NamedKey::F14 => Named::F(14),
        NamedKey::F15 => Named::F(15),
        NamedKey::F16 => Named::F(16),
        NamedKey::F17 => Named::F(17),
        NamedKey::F18 => Named::F(18),
        NamedKey::F19 => Named::F(19),
        NamedKey::F20 => Named::F(20),
        _ => return None,
    })
}

pub(crate) fn is_modifier_only(named: NamedKey) -> bool {
    matches!(
        named,
        NamedKey::Shift
            | NamedKey::Control
            | NamedKey::Alt
            | NamedKey::AltGraph
            | NamedKey::Super
            | NamedKey::Meta
            | NamedKey::Hyper
            | NamedKey::CapsLock
            | NamedKey::NumLock
            | NamedKey::ScrollLock
            | NamedKey::Fn
            | NamedKey::FnLock
            | NamedKey::Symbol
            | NamedKey::SymbolLock
    )
}

/// The encoder's code for a winit physical key, when it uses that key.
fn physical_code(physical: PhysicalKey) -> Option<Code> {
    let PhysicalKey::Code(code) = physical else {
        return None;
    };
    Some(match code {
        KeyCode::KeyA => Code::KeyA,
        KeyCode::KeyB => Code::KeyB,
        KeyCode::KeyC => Code::KeyC,
        KeyCode::KeyD => Code::KeyD,
        KeyCode::KeyE => Code::KeyE,
        KeyCode::KeyF => Code::KeyF,
        KeyCode::KeyG => Code::KeyG,
        KeyCode::KeyH => Code::KeyH,
        KeyCode::KeyI => Code::KeyI,
        KeyCode::KeyJ => Code::KeyJ,
        KeyCode::KeyK => Code::KeyK,
        KeyCode::KeyL => Code::KeyL,
        KeyCode::KeyM => Code::KeyM,
        KeyCode::KeyN => Code::KeyN,
        KeyCode::KeyO => Code::KeyO,
        KeyCode::KeyP => Code::KeyP,
        KeyCode::KeyQ => Code::KeyQ,
        KeyCode::KeyR => Code::KeyR,
        KeyCode::KeyS => Code::KeyS,
        KeyCode::KeyT => Code::KeyT,
        KeyCode::KeyU => Code::KeyU,
        KeyCode::KeyV => Code::KeyV,
        KeyCode::KeyW => Code::KeyW,
        KeyCode::KeyX => Code::KeyX,
        KeyCode::KeyY => Code::KeyY,
        KeyCode::KeyZ => Code::KeyZ,
        KeyCode::Digit0 => Code::Digit0,
        KeyCode::Digit1 => Code::Digit1,
        KeyCode::Digit2 => Code::Digit2,
        KeyCode::Digit3 => Code::Digit3,
        KeyCode::Digit4 => Code::Digit4,
        KeyCode::Digit5 => Code::Digit5,
        KeyCode::Digit6 => Code::Digit6,
        KeyCode::Digit7 => Code::Digit7,
        KeyCode::Digit8 => Code::Digit8,
        KeyCode::Digit9 => Code::Digit9,
        KeyCode::Numpad0 => Code::Numpad0,
        KeyCode::Numpad1 => Code::Numpad1,
        KeyCode::Numpad2 => Code::Numpad2,
        KeyCode::Numpad3 => Code::Numpad3,
        KeyCode::Numpad4 => Code::Numpad4,
        KeyCode::Numpad5 => Code::Numpad5,
        KeyCode::Numpad6 => Code::Numpad6,
        KeyCode::Numpad7 => Code::Numpad7,
        KeyCode::Numpad8 => Code::Numpad8,
        KeyCode::Numpad9 => Code::Numpad9,
        KeyCode::NumpadAdd => Code::NumpadAdd,
        KeyCode::NumpadSubtract => Code::NumpadSubtract,
        KeyCode::NumpadMultiply => Code::NumpadMultiply,
        KeyCode::NumpadDivide => Code::NumpadDivide,
        KeyCode::NumpadDecimal => Code::NumpadDecimal,
        KeyCode::NumpadEnter => Code::NumpadEnter,
        KeyCode::Minus => Code::Minus,
        KeyCode::Equal => Code::Equal,
        KeyCode::BracketLeft => Code::BracketLeft,
        KeyCode::BracketRight => Code::BracketRight,
        KeyCode::Backslash => Code::Backslash,
        KeyCode::Semicolon => Code::Semicolon,
        KeyCode::Quote => Code::Quote,
        KeyCode::Backquote => Code::Backquote,
        KeyCode::Comma => Code::Comma,
        KeyCode::Period => Code::Period,
        KeyCode::Slash => Code::Slash,
        KeyCode::Space => Code::Space,
        KeyCode::Enter => Code::Enter,
        KeyCode::Tab => Code::Tab,
        KeyCode::Backspace => Code::Backspace,
        KeyCode::Escape => Code::Escape,
        KeyCode::ArrowUp => Code::ArrowUp,
        KeyCode::ArrowDown => Code::ArrowDown,
        KeyCode::ArrowLeft => Code::ArrowLeft,
        KeyCode::ArrowRight => Code::ArrowRight,
        KeyCode::Home => Code::Home,
        KeyCode::End => Code::End,
        KeyCode::PageUp => Code::PageUp,
        KeyCode::PageDown => Code::PageDown,
        KeyCode::Delete => Code::Delete,
        KeyCode::Insert => Code::Insert,
        KeyCode::F1 => Code::F1,
        KeyCode::F2 => Code::F2,
        KeyCode::F3 => Code::F3,
        KeyCode::F4 => Code::F4,
        KeyCode::F5 => Code::F5,
        KeyCode::F6 => Code::F6,
        KeyCode::F7 => Code::F7,
        KeyCode::F8 => Code::F8,
        KeyCode::F9 => Code::F9,
        KeyCode::F10 => Code::F10,
        KeyCode::F11 => Code::F11,
        KeyCode::F12 => Code::F12,
        _ => return None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use winit::keyboard::Key;

    /// Modifier state for an xterm modifier parameter (1 + Shift + 2 Alt +
    /// 4 Ctrl + 8 Super).
    fn mods_for(mod_param: u8) -> ModifiersState {
        let bits = mod_param - 1;
        let mut m = ModifiersState::empty();
        m.set(ModifiersState::SHIFT, bits & 1 != 0);
        m.set(ModifiersState::ALT, bits & 2 != 0);
        m.set(ModifiersState::CONTROL, bits & 4 != 0);
        m.set(ModifiersState::SUPER, bits & 8 != 0);
        m
    }

    /// A named key through the whole winit path.
    fn encode_named(named: NamedKey, mod_param: u8, shift: bool, ctrl: bool) -> Option<Vec<u8>> {
        let modifiers = mods_for(mod_param);
        assert_eq!(
            (modifiers.shift_key(), modifiers.control_key()),
            (shift, ctrl)
        );
        encode_key_event_with_modes(
            &Key::Named(named),
            PhysicalKey::Unidentified(winit::keyboard::NativeKeyCode::Unidentified),
            None,
            modifiers,
            KeyModes::default(),
        )
    }

    /// A physical key with no logical value or text, through the whole
    /// winit path.
    fn encode_keycode_with_modes(
        code: KeyCode,
        mod_param: u8,
        shift: bool,
        ctrl: bool,
        alt: bool,
        modes: KeyModes,
    ) -> Option<Vec<u8>> {
        let modifiers = mods_for(mod_param);
        assert_eq!(
            (
                modifiers.shift_key(),
                modifiers.control_key(),
                modifiers.alt_key()
            ),
            (shift, ctrl, alt)
        );
        encode_key_event_with_modes(
            &Key::Unidentified(winit::keyboard::NativeKey::Unidentified),
            PhysicalKey::Code(code),
            None,
            modifiers,
            modes,
        )
    }

    fn encode_keycode(
        code: KeyCode,
        mod_param: u8,
        shift: bool,
        ctrl: bool,
        alt: bool,
    ) -> Option<Vec<u8>> {
        encode_keycode_with_modes(code, mod_param, shift, ctrl, alt, KeyModes::default())
    }

    /// The encoder keeps its own copy of the Kitty flags it reads; they must
    /// stay the emulator's values.
    #[test]
    fn the_encoder_reads_the_emulators_kitty_flags() {
        assert_eq!(
            encode::KITTY_DISAMBIGUATE,
            prismattyc_emulator::KITTY_DISAMBIGUATE
        );
        assert_eq!(
            encode::KITTY_REPORT_ALL,
            prismattyc_emulator::KITTY_REPORT_ALL
        );
    }

    /// The page reads browser key values; the desktop app reads winit's
    /// named keys, whose names are the same values. Both must choose the
    /// same encoder key.
    #[test]
    fn winit_named_keys_and_browser_key_values_agree() {
        let keys = [
            NamedKey::Enter,
            NamedKey::Tab,
            NamedKey::Backspace,
            NamedKey::Escape,
            NamedKey::Cancel,
            NamedKey::ArrowUp,
            NamedKey::ArrowDown,
            NamedKey::ArrowLeft,
            NamedKey::ArrowRight,
            NamedKey::Home,
            NamedKey::End,
            NamedKey::PageUp,
            NamedKey::PageDown,
            NamedKey::Delete,
            NamedKey::Insert,
            NamedKey::Clear,
            NamedKey::Copy,
            NamedKey::Paste,
            NamedKey::Shift,
            NamedKey::Control,
            NamedKey::Alt,
            NamedKey::Meta,
            NamedKey::Super,
            NamedKey::CapsLock,
            NamedKey::NumLock,
            NamedKey::ContextMenu,
            NamedKey::AudioVolumeUp,
            NamedKey::BrowserBack,
            NamedKey::F1,
            NamedKey::F9,
            NamedKey::F12,
            NamedKey::F13,
            NamedKey::F20,
            NamedKey::F21,
            NamedKey::F35,
        ];
        for named in keys {
            let value = format!("{named:?}");
            assert_eq!(
                logical_key(&Key::Named(named)),
                encode::Key::from_key_value(&value),
                "{named:?}"
            );
        }
        // The browser spells Space as the character; both are Space.
        assert_eq!(
            logical_key(&Key::Named(NamedKey::Space)),
            encode::Key::from_key_value(" ")
        );
        // Every modifier on its own writes nothing.
        for named in keys.into_iter().filter(|n| is_modifier_only(*n)) {
            assert_eq!(logical_key(&Key::Named(named)), encode::Key::Ignored);
        }
    }

    /// Each winit key code reaches the encoder as the code of the same name,
    /// and every code the encoder knows has a winit key.
    #[test]
    fn winit_key_codes_map_to_the_code_of_the_same_name() {
        let mut seen = Vec::new();
        for raw in WINIT_CODES {
            let ours = physical_code(PhysicalKey::Code(*raw));
            assert_eq!(ours, Code::from_name(&format!("{raw:?}")), "{raw:?}");
            seen.extend(ours);
        }
        for code in Code::ALL {
            assert!(seen.contains(&code), "{code:?} has no winit key");
        }
        assert_eq!(
            physical_code(PhysicalKey::Unidentified(
                winit::keyboard::NativeKeyCode::Unidentified
            )),
            None
        );
    }

    const WINIT_CODES: &[KeyCode] = &[
        KeyCode::KeyA,
        KeyCode::KeyB,
        KeyCode::KeyC,
        KeyCode::KeyD,
        KeyCode::KeyE,
        KeyCode::KeyF,
        KeyCode::KeyG,
        KeyCode::KeyH,
        KeyCode::KeyI,
        KeyCode::KeyJ,
        KeyCode::KeyK,
        KeyCode::KeyL,
        KeyCode::KeyM,
        KeyCode::KeyN,
        KeyCode::KeyO,
        KeyCode::KeyP,
        KeyCode::KeyQ,
        KeyCode::KeyR,
        KeyCode::KeyS,
        KeyCode::KeyT,
        KeyCode::KeyU,
        KeyCode::KeyV,
        KeyCode::KeyW,
        KeyCode::KeyX,
        KeyCode::KeyY,
        KeyCode::KeyZ,
        KeyCode::Digit0,
        KeyCode::Digit1,
        KeyCode::Digit2,
        KeyCode::Digit3,
        KeyCode::Digit4,
        KeyCode::Digit5,
        KeyCode::Digit6,
        KeyCode::Digit7,
        KeyCode::Digit8,
        KeyCode::Digit9,
        KeyCode::Numpad0,
        KeyCode::Numpad1,
        KeyCode::Numpad2,
        KeyCode::Numpad3,
        KeyCode::Numpad4,
        KeyCode::Numpad5,
        KeyCode::Numpad6,
        KeyCode::Numpad7,
        KeyCode::Numpad8,
        KeyCode::Numpad9,
        KeyCode::NumpadAdd,
        KeyCode::NumpadSubtract,
        KeyCode::NumpadMultiply,
        KeyCode::NumpadDivide,
        KeyCode::NumpadDecimal,
        KeyCode::NumpadEnter,
        KeyCode::NumpadEqual,
        KeyCode::NumpadComma,
        KeyCode::Minus,
        KeyCode::Equal,
        KeyCode::BracketLeft,
        KeyCode::BracketRight,
        KeyCode::Backslash,
        KeyCode::IntlBackslash,
        KeyCode::Semicolon,
        KeyCode::Quote,
        KeyCode::Backquote,
        KeyCode::Comma,
        KeyCode::Period,
        KeyCode::Slash,
        KeyCode::Space,
        KeyCode::Enter,
        KeyCode::Tab,
        KeyCode::Backspace,
        KeyCode::Escape,
        KeyCode::ArrowUp,
        KeyCode::ArrowDown,
        KeyCode::ArrowLeft,
        KeyCode::ArrowRight,
        KeyCode::Home,
        KeyCode::End,
        KeyCode::PageUp,
        KeyCode::PageDown,
        KeyCode::Delete,
        KeyCode::Insert,
        KeyCode::F1,
        KeyCode::F2,
        KeyCode::F3,
        KeyCode::F4,
        KeyCode::F5,
        KeyCode::F6,
        KeyCode::F7,
        KeyCode::F8,
        KeyCode::F9,
        KeyCode::F10,
        KeyCode::F11,
        KeyCode::F12,
        KeyCode::F13,
        KeyCode::F24,
        KeyCode::ShiftLeft,
        KeyCode::SuperRight,
        KeyCode::CapsLock,
        KeyCode::ContextMenu,
        KeyCode::Paste,
        KeyCode::IntlRo,
        KeyCode::AudioVolumeUp,
    ];

    fn named(n: NamedKey) -> Key {
        Key::Named(n)
    }

    fn mods_ctrl() -> ModifiersState {
        let mut m = ModifiersState::empty();
        m.set(ModifiersState::CONTROL, true);
        m
    }

    fn mods_shift() -> ModifiersState {
        let mut m = ModifiersState::empty();
        m.set(ModifiersState::SHIFT, true);
        m
    }

    fn mods_alt() -> ModifiersState {
        let mut m = ModifiersState::empty();
        m.set(ModifiersState::ALT, true);
        m
    }

    fn mods_ctrl_alt() -> ModifiersState {
        let mut m = mods_ctrl();
        m.set(ModifiersState::ALT, true);
        m
    }

    fn encode_enter_with_modes(modifiers: ModifiersState, kitty_flags: u16, modify: u8) -> Vec<u8> {
        encode_key_event_with_modes(
            &named(NamedKey::Enter),
            PhysicalKey::Unidentified(winit::keyboard::NativeKeyCode::Unidentified),
            None,
            modifiers,
            KeyModes {
                kitty_flags,
                modify_other_keys: modify,
                ..KeyModes::default()
            },
        )
        .expect("Enter is encoded")
    }

    /// Issue #395: an unbound Command+letter must not reach the pane as text.
    #[test]
    fn command_plus_character_is_not_sent_as_text() {
        let c = Key::Character("c".into());
        let modes = KeyModes {
            kitty_flags: 0,
            modify_other_keys: 0,
            cursor_keys_app: false,
        };
        for text in [Some("c"), None] {
            let bytes = encode_key_event_with_modes(
                &c,
                PhysicalKey::Code(winit::keyboard::KeyCode::KeyC),
                text,
                mods_super(),
                modes,
            );
            assert_eq!(bytes, None, "Command+c typed text {text:?}");
        }
    }

    fn mods_super() -> ModifiersState {
        let mut m = ModifiersState::empty();
        m.set(ModifiersState::SUPER, true);
        m
    }

    fn mods_super_shift() -> ModifiersState {
        let mut m = mods_super();
        m.set(ModifiersState::SHIFT, true);
        m
    }

    fn encode_modes(
        key: NamedKey,
        modifiers: ModifiersState,
        cursor_app: bool,
        kitty_flags: u16,
    ) -> Option<Vec<u8>> {
        encode_key_event_with_modes(
            &named(key),
            PhysicalKey::Unidentified(winit::keyboard::NativeKeyCode::Unidentified),
            None,
            modifiers,
            KeyModes {
                kitty_flags,
                cursor_keys_app: cursor_app,
                ..KeyModes::default()
            },
        )
    }

    #[test]
    fn ctrl_c_is_etx() {
        let key = Key::Character("c".into());
        assert_eq!(encode_key(&key, mods_ctrl()), Some(vec![0x03]));
    }

    #[test]
    fn plain_arrow_up_is_csi_a() {
        assert_eq!(
            encode_key(&named(NamedKey::ArrowUp), ModifiersState::empty()),
            Some(b"\x1b[A".to_vec())
        );
    }

    #[test]
    fn enter_is_cr() {
        assert_eq!(
            encode_key(&named(NamedKey::Enter), ModifiersState::empty()),
            Some(vec![b'\r'])
        );
    }

    #[test]
    fn modified_enter_uses_xterm_modify_other_keys_levels() {
        assert_eq!(encode_enter_with_modes(mods_ctrl(), 0, 0), b"\x1b[27;5;13~");
        assert_eq!(
            encode_enter_with_modes(mods_shift(), 0, 0),
            b"\x1b[27;2;13~"
        );
        assert_eq!(encode_enter_with_modes(mods_alt(), 0, 0), b"\x1b[27;3;13~");

        // Level 1 distinguishes Alt/Meta; Ctrl and Shift preserve their
        // traditional Enter behavior.
        assert_eq!(encode_enter_with_modes(mods_ctrl(), 0, 1), b"\r");
        assert_eq!(encode_enter_with_modes(mods_shift(), 0, 1), b"\r");
        assert_eq!(encode_enter_with_modes(mods_alt(), 0, 1), b"\x1b[27;3;13~");

        // Level 2 reports every modified Enter, including Ctrl and Shift.
        assert_eq!(encode_enter_with_modes(mods_ctrl(), 0, 2), b"\x1b[27;5;13~");
        assert_eq!(
            encode_enter_with_modes(mods_shift(), 0, 2),
            b"\x1b[27;2;13~"
        );
        assert_eq!(
            encode_enter_with_modes(mods_ctrl_alt(), 0, 2),
            b"\x1b[27;7;13~"
        );

        // Level 3 also reports the unmodified key.
        assert_eq!(
            encode_enter_with_modes(ModifiersState::empty(), 0, 3),
            b"\x1b[27;1;13~"
        );
    }

    #[test]
    fn kitty_enter_modes_follow_protocol_exceptions_and_report_all() {
        use prismattyc_emulator::{KITTY_DISAMBIGUATE, KITTY_REPORT_ALL};

        // Disambiguate-only keeps Enter recoverable in a shell; Alt retains
        // the legacy ESC prefix. It takes precedence over xterm level 3.
        assert_eq!(
            encode_enter_with_modes(mods_ctrl(), KITTY_DISAMBIGUATE, 3),
            b"\r"
        );
        assert_eq!(
            encode_enter_with_modes(mods_shift(), KITTY_DISAMBIGUATE, 3),
            b"\r"
        );
        assert_eq!(
            encode_enter_with_modes(mods_alt(), KITTY_DISAMBIGUATE, 3),
            b"\x1b\r"
        );

        // Report-all represents Enter as CSI-u, including its modifiers.
        assert_eq!(
            encode_enter_with_modes(mods_ctrl(), KITTY_REPORT_ALL, 0),
            b"\x1b[13;5u"
        );
        assert_eq!(
            encode_enter_with_modes(mods_shift(), KITTY_REPORT_ALL, 0),
            b"\x1b[13;2u"
        );
        assert_eq!(
            encode_enter_with_modes(mods_alt(), KITTY_REPORT_ALL, 0),
            b"\x1b[13;3u"
        );
    }

    #[test]
    fn physical_numpad_enter_uses_the_same_mode_encoding() {
        let bytes = encode_key_event_with_modes(
            &Key::Unidentified(winit::keyboard::NativeKey::Unidentified),
            PhysicalKey::Code(KeyCode::NumpadEnter),
            None,
            mods_ctrl(),
            KeyModes {
                modify_other_keys: 2,
                ..KeyModes::default()
            },
        );
        assert_eq!(bytes, Some(b"\x1b[27;5;13~".to_vec()));
    }

    #[test]
    fn decckm_home_end_and_arrows_use_ss3_until_a_modifier_or_kitty() {
        use prismattyc_emulator::KITTY_DISAMBIGUATE;

        let plain = ModifiersState::empty();
        for (key, csi, ss3) in [
            (NamedKey::ArrowUp, &b"\x1b[A"[..], &b"\x1bOA"[..]),
            (NamedKey::ArrowDown, &b"\x1b[B"[..], &b"\x1bOB"[..]),
            (NamedKey::ArrowRight, &b"\x1b[C"[..], &b"\x1bOC"[..]),
            (NamedKey::ArrowLeft, &b"\x1b[D"[..], &b"\x1bOD"[..]),
            (NamedKey::Home, &b"\x1b[H"[..], &b"\x1bOH"[..]),
            (NamedKey::End, &b"\x1b[F"[..], &b"\x1bOF"[..]),
        ] {
            assert_eq!(
                encode_modes(key, plain, false, 0).as_deref(),
                Some(csi),
                "DECCKM off {key:?}"
            );
            assert_eq!(
                encode_modes(key, plain, true, 0).as_deref(),
                Some(ss3),
                "DECCKM on {key:?}"
            );
            assert_eq!(
                encode_modes(key, plain, true, KITTY_DISAMBIGUATE).as_deref(),
                Some(csi),
                "Kitty disambiguate keeps CSI {key:?}"
            );
        }

        // Modifiers stay CSI `1 ; mod letter` with DECCKM on or off.
        assert_eq!(
            encode_modes(NamedKey::ArrowUp, mods_ctrl(), true, 0).as_deref(),
            Some(&b"\x1b[1;5A"[..])
        );
        assert_eq!(
            encode_modes(NamedKey::Home, mods_shift(), true, 0).as_deref(),
            Some(&b"\x1b[1;2H"[..])
        );
        assert_eq!(
            encode_modes(NamedKey::End, mods_shift(), false, 0).as_deref(),
            Some(&b"\x1b[1;2F"[..])
        );
        // PageUp is not a cursor key.
        assert_eq!(
            encode_modes(NamedKey::PageUp, plain, true, 0).as_deref(),
            Some(&b"\x1b[5~"[..])
        );

        let physical = encode_keycode_with_modes(
            KeyCode::Home,
            1,
            false,
            false,
            false,
            KeyModes {
                cursor_keys_app: true,
                ..KeyModes::default()
            },
        );
        assert_eq!(physical.as_deref(), Some(&b"\x1bOH"[..]));
    }

    #[test]
    fn the_encoder_sends_xterm_forms_for_super_and_alt_arrows() {
        let plain = ModifiersState::empty();
        // Super+Left is the xterm CSI form (modifier 9). Backspace ignores
        // modifiers. Alt+Left stays CSI even under DECCKM. The macOS
        // line-edit bytes come from the keymap's terminal context instead.
        assert_eq!(
            encode_modes(NamedKey::ArrowLeft, mods_super(), false, 0).as_deref(),
            Some(&b"\x1b[1;9D"[..])
        );
        assert_eq!(
            encode_modes(NamedKey::ArrowRight, mods_super(), true, 0).as_deref(),
            Some(&b"\x1b[1;9C"[..])
        );
        assert_eq!(
            encode_modes(NamedKey::Backspace, mods_super(), false, 0).as_deref(),
            Some(&[0x7f][..])
        );
        assert_eq!(
            encode_modes(NamedKey::ArrowLeft, mods_alt(), true, 0).as_deref(),
            Some(&b"\x1b[1;3D"[..])
        );
        assert_eq!(
            encode_modes(NamedKey::ArrowRight, mods_alt(), true, 0).as_deref(),
            Some(&b"\x1b[1;3C"[..])
        );

        // Extra modifiers keep the CSI form too.
        assert_eq!(
            encode_modes(NamedKey::ArrowLeft, mods_super_shift(), false, 0).as_deref(),
            Some(&b"\x1b[1;10D"[..])
        );
        assert_eq!(
            encode_modes(NamedKey::ArrowLeft, mods_ctrl_alt(), false, 0).as_deref(),
            Some(&b"\x1b[1;7D"[..])
        );
        // Unmodified arrows follow DECCKM.
        assert_eq!(
            encode_modes(NamedKey::ArrowLeft, plain, true, 0).as_deref(),
            Some(&b"\x1bOD"[..])
        );
        assert_eq!(
            encode_modes(NamedKey::Home, plain, false, 0).as_deref(),
            Some(&b"\x1b[H"[..])
        );
    }

    #[test]
    fn named_space_is_ascii_space() {
        assert_eq!(
            encode_key(&named(NamedKey::Space), ModifiersState::empty()),
            Some(vec![b' '])
        );
    }

    #[test]
    fn character_space_is_ascii_space() {
        assert_eq!(
            encode_key(&Key::Character(" ".into()), ModifiersState::empty()),
            Some(vec![b' '])
        );
    }

    #[test]
    fn ctrl_space_is_nul() {
        assert_eq!(
            encode_key(&named(NamedKey::Space), mods_ctrl()),
            Some(vec![0x00])
        );
    }

    #[test]
    fn shift_tab_is_csi_z() {
        assert_eq!(
            encode_key(&named(NamedKey::Tab), mods_shift()),
            Some(b"\x1b[Z".to_vec())
        );
    }

    #[test]
    fn backspace_is_del() {
        assert_eq!(
            encode_key(&named(NamedKey::Backspace), ModifiersState::empty()),
            Some(vec![0x7f])
        );
    }

    #[test]
    fn escape_is_esc() {
        assert_eq!(
            encode_key(&named(NamedKey::Escape), ModifiersState::empty()),
            Some(vec![0x1b])
        );
    }

    #[test]
    fn modifiers_alone_are_ignored() {
        for n in [
            NamedKey::Shift,
            NamedKey::Control,
            NamedKey::Alt,
            NamedKey::Super,
            NamedKey::CapsLock,
            NamedKey::NumLock,
        ] {
            assert_eq!(
                encode_key(&named(n), ModifiersState::empty()),
                None,
                "{n:?} should be ignored"
            );
        }
    }

    #[test]
    fn media_keys_ignored() {
        assert_eq!(
            encode_key(&named(NamedKey::AudioVolumeUp), ModifiersState::empty()),
            None
        );
        assert_eq!(
            encode_key(&named(NamedKey::BrowserBack), ModifiersState::empty()),
            None
        );
    }

    #[test]
    fn encode_named_table_covers_terminal_named_keys() {
        let cases = [
            (NamedKey::Enter, b"\r".to_vec()),
            (NamedKey::Tab, b"\t".to_vec()),
            (NamedKey::Space, b" ".to_vec()),
            (NamedKey::Backspace, vec![0x7f]),
            (NamedKey::Escape, vec![0x1b]),
            (NamedKey::Cancel, vec![0x1b]),
            (NamedKey::ArrowUp, b"\x1b[A".to_vec()),
            (NamedKey::ArrowDown, b"\x1b[B".to_vec()),
            (NamedKey::ArrowRight, b"\x1b[C".to_vec()),
            (NamedKey::ArrowLeft, b"\x1b[D".to_vec()),
            (NamedKey::Home, b"\x1b[H".to_vec()),
            (NamedKey::End, b"\x1b[F".to_vec()),
            (NamedKey::PageUp, b"\x1b[5~".to_vec()),
            (NamedKey::PageDown, b"\x1b[6~".to_vec()),
            (NamedKey::Delete, b"\x1b[3~".to_vec()),
            (NamedKey::Insert, b"\x1b[2~".to_vec()),
            (NamedKey::F1, b"\x1bOP".to_vec()),
            (NamedKey::F2, b"\x1bOQ".to_vec()),
            (NamedKey::F3, b"\x1bOR".to_vec()),
            (NamedKey::F4, b"\x1bOS".to_vec()),
            (NamedKey::F5, b"\x1b[15~".to_vec()),
            (NamedKey::F6, b"\x1b[17~".to_vec()),
            (NamedKey::F7, b"\x1b[18~".to_vec()),
            (NamedKey::F8, b"\x1b[19~".to_vec()),
            (NamedKey::F9, b"\x1b[20~".to_vec()),
            (NamedKey::F10, b"\x1b[21~".to_vec()),
            (NamedKey::F11, b"\x1b[23~".to_vec()),
            (NamedKey::F12, b"\x1b[24~".to_vec()),
            (NamedKey::F13, b"\x1b[25~".to_vec()),
            (NamedKey::F14, b"\x1b[26~".to_vec()),
            (NamedKey::F15, b"\x1b[28~".to_vec()),
            (NamedKey::F16, b"\x1b[29~".to_vec()),
            (NamedKey::F17, b"\x1b[31~".to_vec()),
            (NamedKey::F18, b"\x1b[32~".to_vec()),
            (NamedKey::F19, b"\x1b[33~".to_vec()),
            (NamedKey::F20, b"\x1b[34~".to_vec()),
            (NamedKey::Clear, b"\x1b[3;5~".to_vec()),
        ];
        for (named, expected) in cases {
            assert_eq!(
                encode_named(named, 1, false, false),
                Some(expected),
                "plain {named:?}"
            );
        }

        for (named, expected) in [
            (NamedKey::ArrowUp, b"\x1b[1;5A".to_vec()),
            (NamedKey::F1, b"\x1b[1;5P".to_vec()),
            (NamedKey::F5, b"\x1b[15;5~".to_vec()),
        ] {
            assert_eq!(
                encode_named(named, 5, false, true),
                Some(expected),
                "Ctrl+{named:?}"
            );
        }
        assert_eq!(
            encode_named(NamedKey::Tab, 2, true, false),
            Some(b"\x1b[Z".to_vec())
        );
        assert_eq!(
            encode_named(NamedKey::Space, 5, false, true),
            Some(vec![0x00])
        );
        assert_eq!(encode_named(NamedKey::AudioVolumeUp, 1, false, false), None);
    }

    #[test]
    fn encode_keycode_table_covers_physical_fallbacks() {
        let special = [
            (KeyCode::Space, b" ".to_vec()),
            (KeyCode::Enter, b"\r".to_vec()),
            (KeyCode::Tab, b"\t".to_vec()),
            (KeyCode::Backspace, vec![0x7f]),
            (KeyCode::Escape, vec![0x1b]),
            (KeyCode::ArrowUp, b"\x1b[A".to_vec()),
            (KeyCode::ArrowDown, b"\x1b[B".to_vec()),
            (KeyCode::ArrowRight, b"\x1b[C".to_vec()),
            (KeyCode::ArrowLeft, b"\x1b[D".to_vec()),
            (KeyCode::Home, b"\x1b[H".to_vec()),
            (KeyCode::End, b"\x1b[F".to_vec()),
            (KeyCode::PageUp, b"\x1b[5~".to_vec()),
            (KeyCode::PageDown, b"\x1b[6~".to_vec()),
            (KeyCode::Delete, b"\x1b[3~".to_vec()),
            (KeyCode::Insert, b"\x1b[2~".to_vec()),
            (KeyCode::F1, b"\x1bOP".to_vec()),
            (KeyCode::F2, b"\x1bOQ".to_vec()),
            (KeyCode::F3, b"\x1bOR".to_vec()),
            (KeyCode::F4, b"\x1bOS".to_vec()),
            (KeyCode::F5, b"\x1b[15~".to_vec()),
            (KeyCode::F6, b"\x1b[17~".to_vec()),
            (KeyCode::F7, b"\x1b[18~".to_vec()),
            (KeyCode::F8, b"\x1b[19~".to_vec()),
            (KeyCode::F9, b"\x1b[20~".to_vec()),
            (KeyCode::F10, b"\x1b[21~".to_vec()),
            (KeyCode::F11, b"\x1b[23~".to_vec()),
            (KeyCode::F12, b"\x1b[24~".to_vec()),
            (KeyCode::NumpadEnter, b"\r".to_vec()),
            (KeyCode::NumpadAdd, b"+".to_vec()),
            (KeyCode::NumpadSubtract, b"-".to_vec()),
            (KeyCode::NumpadMultiply, b"*".to_vec()),
            (KeyCode::NumpadDivide, b"/".to_vec()),
            (KeyCode::NumpadDecimal, b".".to_vec()),
        ];
        for (code, expected) in special {
            assert_eq!(
                encode_keycode(code, 1, false, false, false),
                Some(expected),
                "plain {code:?}"
            );
        }

        for (code, digit) in [
            (KeyCode::Numpad0, '0'),
            (KeyCode::Numpad1, '1'),
            (KeyCode::Numpad2, '2'),
            (KeyCode::Numpad3, '3'),
            (KeyCode::Numpad4, '4'),
            (KeyCode::Numpad5, '5'),
            (KeyCode::Numpad6, '6'),
            (KeyCode::Numpad7, '7'),
            (KeyCode::Numpad8, '8'),
            (KeyCode::Numpad9, '9'),
            (KeyCode::Digit0, '0'),
            (KeyCode::Digit1, '1'),
            (KeyCode::Digit2, '2'),
            (KeyCode::Digit3, '3'),
            (KeyCode::Digit4, '4'),
            (KeyCode::Digit5, '5'),
            (KeyCode::Digit6, '6'),
            (KeyCode::Digit7, '7'),
            (KeyCode::Digit8, '8'),
            (KeyCode::Digit9, '9'),
        ] {
            assert_eq!(
                encode_keycode(code, 1, false, false, false),
                Some(vec![digit as u8]),
                "plain {code:?}"
            );
        }

        for (code, lower, upper) in [
            (KeyCode::KeyA, 'a', 'A'),
            (KeyCode::KeyB, 'b', 'B'),
            (KeyCode::KeyC, 'c', 'C'),
            (KeyCode::KeyD, 'd', 'D'),
            (KeyCode::KeyE, 'e', 'E'),
            (KeyCode::KeyF, 'f', 'F'),
            (KeyCode::KeyG, 'g', 'G'),
            (KeyCode::KeyH, 'h', 'H'),
            (KeyCode::KeyI, 'i', 'I'),
            (KeyCode::KeyJ, 'j', 'J'),
            (KeyCode::KeyK, 'k', 'K'),
            (KeyCode::KeyL, 'l', 'L'),
            (KeyCode::KeyM, 'm', 'M'),
            (KeyCode::KeyN, 'n', 'N'),
            (KeyCode::KeyO, 'o', 'O'),
            (KeyCode::KeyP, 'p', 'P'),
            (KeyCode::KeyQ, 'q', 'Q'),
            (KeyCode::KeyR, 'r', 'R'),
            (KeyCode::KeyS, 's', 'S'),
            (KeyCode::KeyT, 't', 'T'),
            (KeyCode::KeyU, 'u', 'U'),
            (KeyCode::KeyV, 'v', 'V'),
            (KeyCode::KeyW, 'w', 'W'),
            (KeyCode::KeyX, 'x', 'X'),
            (KeyCode::KeyY, 'y', 'Y'),
            (KeyCode::KeyZ, 'z', 'Z'),
        ] {
            assert_eq!(
                encode_keycode(code, 1, false, false, false),
                Some(vec![lower as u8]),
                "plain {code:?}"
            );
            assert_eq!(
                encode_keycode(code, 2, true, false, false),
                Some(vec![upper as u8]),
                "Shift+{code:?}"
            );
        }

        for (code, plain, shifted) in [
            (KeyCode::Minus, '-', '_'),
            (KeyCode::Equal, '=', '+'),
            (KeyCode::BracketLeft, '[', '{'),
            (KeyCode::BracketRight, ']', '}'),
            (KeyCode::Backslash, '\\', '|'),
            (KeyCode::Semicolon, ';', ':'),
            (KeyCode::Quote, '\'', '"'),
            (KeyCode::Backquote, '`', '~'),
            (KeyCode::Comma, ',', '<'),
            (KeyCode::Period, '.', '>'),
            (KeyCode::Slash, '/', '?'),
        ] {
            assert_eq!(
                encode_keycode(code, 1, false, false, false),
                Some(vec![plain as u8]),
                "plain {code:?}"
            );
            assert_eq!(
                encode_keycode(code, 2, true, false, false),
                Some(vec![shifted as u8]),
                "Shift+{code:?}"
            );
        }

        assert_eq!(
            encode_keycode(KeyCode::Tab, 2, true, false, false),
            Some(b"\x1b[Z".to_vec())
        );
        assert_eq!(
            encode_keycode(KeyCode::Space, 5, false, true, false),
            Some(vec![0x00])
        );
        assert_eq!(
            encode_keycode(KeyCode::ArrowLeft, 5, false, true, false),
            Some(b"\x1b[1;5D".to_vec())
        );
        assert_eq!(
            encode_keycode(KeyCode::F5, 5, false, true, false),
            Some(b"\x1b[15;5~".to_vec())
        );
        assert_eq!(
            encode_keycode(KeyCode::KeyB, 7, false, true, true),
            Some(vec![0x02])
        );
    }

    #[test]
    fn all_terminal_named_keys_encode_some() {
        // Every named key we claim for shell/TUI use must produce bytes.
        let keys = [
            NamedKey::Enter,
            NamedKey::Tab,
            NamedKey::Space,
            NamedKey::Backspace,
            NamedKey::Escape,
            NamedKey::ArrowUp,
            NamedKey::ArrowDown,
            NamedKey::ArrowLeft,
            NamedKey::ArrowRight,
            NamedKey::Home,
            NamedKey::End,
            NamedKey::PageUp,
            NamedKey::PageDown,
            NamedKey::Delete,
            NamedKey::Insert,
            NamedKey::F1,
            NamedKey::F2,
            NamedKey::F3,
            NamedKey::F4,
            NamedKey::F5,
            NamedKey::F6,
            NamedKey::F7,
            NamedKey::F8,
            NamedKey::F9,
            NamedKey::F10,
            NamedKey::F11,
            NamedKey::F12,
        ];
        for n in keys {
            let out = encode_key(&named(n), ModifiersState::empty());
            assert!(out.is_some(), "{n:?} must encode");
            assert!(!out.unwrap().is_empty(), "{n:?} must be non-empty");
        }
    }

    #[test]
    fn f1_plain_is_ss3() {
        assert_eq!(
            encode_key(&named(NamedKey::F1), ModifiersState::empty()),
            Some(b"\x1bOP".to_vec())
        );
    }

    #[test]
    fn f5_plain_is_csi_15() {
        assert_eq!(
            encode_key(&named(NamedKey::F5), ModifiersState::empty()),
            Some(b"\x1b[15~".to_vec())
        );
    }

    #[test]
    fn ctrl_left_is_modified_csi() {
        assert_eq!(
            encode_key(&named(NamedKey::ArrowLeft), mods_ctrl()),
            Some(b"\x1b[1;5D".to_vec())
        );
    }

    #[test]
    fn alt_b_is_esc_b() {
        assert_eq!(
            encode_key(&Key::Character("b".into()), mods_alt()),
            Some(b"\x1bb".to_vec())
        );
    }

    #[test]
    fn printable_punctuation_characters() {
        for (s, b) in [
            ("!", b'!'),
            ("\"", b'"'),
            ("#", b'#'),
            ("$", b'$'),
            ("%", b'%'),
            ("&", b'&'),
            ("'", b'\''),
            ("(", b'('),
            (")", b')'),
            ("*", b'*'),
            ("+", b'+'),
            (",", b','),
            ("-", b'-'),
            (".", b'.'),
            ("/", b'/'),
            (":", b':'),
            (";", b';'),
            ("<", b'<'),
            ("=", b'='),
            (">", b'>'),
            ("?", b'?'),
            ("@", b'@'),
            ("[", b'['),
            ("\\", b'\\'),
            ("]", b']'),
            ("^", b'^'),
            ("_", b'_'),
            ("`", b'`'),
            ("{", b'{'),
            ("|", b'|'),
            ("}", b'}'),
            ("~", b'~'),
        ] {
            assert_eq!(
                encode_key(&Key::Character(s.into()), ModifiersState::empty()),
                Some(vec![b]),
                "char {s:?}"
            );
        }
    }

    #[test]
    fn digits_and_letters() {
        for c in '0'..='9' {
            let s = c.to_string();
            assert_eq!(
                encode_key(&Key::Character(s.as_str().into()), ModifiersState::empty()),
                Some(vec![c as u8])
            );
        }
        for c in 'a'..='z' {
            let s = c.to_string();
            assert_eq!(
                encode_key(&Key::Character(s.as_str().into()), ModifiersState::empty()),
                Some(vec![c as u8])
            );
        }
    }

    #[test]
    fn text_fallback_space() {
        let bytes = encode_key_event(
            &Key::Unidentified(winit::keyboard::NativeKey::Unidentified),
            PhysicalKey::Unidentified(winit::keyboard::NativeKeyCode::Unidentified),
            Some(" "),
            ModifiersState::empty(),
        );
        assert_eq!(bytes, Some(vec![b' ']));
    }

    #[test]
    fn physical_space_fallback() {
        let bytes = encode_key_event(
            &Key::Unidentified(winit::keyboard::NativeKey::Unidentified),
            PhysicalKey::Code(KeyCode::Space),
            None,
            ModifiersState::empty(),
        );
        assert_eq!(bytes, Some(vec![b' ']));
    }

    #[test]
    fn physical_enter_fallback() {
        let bytes = encode_key_event(
            &Key::Unidentified(winit::keyboard::NativeKey::Unidentified),
            PhysicalKey::Code(KeyCode::Enter),
            None,
            ModifiersState::empty(),
        );
        assert_eq!(bytes, Some(vec![b'\r']));
    }
}
