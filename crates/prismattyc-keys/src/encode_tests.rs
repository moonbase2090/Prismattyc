use super::*;

const PLAIN: Mods = Mods::NONE;
const CTRL: Mods = Mods {
    ctrl: true,
    shift: false,
    alt: false,
    super_key: false,
};
const SHIFT: Mods = Mods {
    ctrl: false,
    shift: true,
    alt: false,
    super_key: false,
};
const ALT: Mods = Mods {
    ctrl: false,
    shift: false,
    alt: true,
    super_key: false,
};
const SUPER: Mods = Mods {
    ctrl: false,
    shift: false,
    alt: false,
    super_key: true,
};

/// A browser key event: its `key` and `code` values, no attached text.
fn browser(key: &str, code: &str, mods: Mods, modes: Modes) -> Option<Vec<u8>> {
    encode(
        Key::from_key_value(key),
        Code::from_name(code),
        None,
        mods,
        modes,
    )
}

#[test]
fn browser_key_values_choose_the_encoders_keys() {
    for (value, expected) in [
        ("a", Key::Character("a")),
        ("A", Key::Character("A")),
        ("é", Key::Character("é")),
        ("😀", Key::Character("😀")),
        ("👍🏽", Key::Character("👍🏽")),
        (" ", Key::Named(Named::Space)),
        ("Enter", Key::Named(Named::Enter)),
        ("Escape", Key::Named(Named::Escape)),
        ("Cancel", Key::Named(Named::Escape)),
        ("ArrowLeft", Key::Named(Named::ArrowLeft)),
        ("Clear", Key::Named(Named::Clear)),
        ("F1", Key::Named(Named::F(1))),
        ("F12", Key::Named(Named::F(12))),
        ("F20", Key::Named(Named::F(20))),
        ("F21", Key::Ignored),
        ("Unidentified", Key::Unidentified),
        ("", Key::Unidentified),
        ("Dead", Key::Ignored),
        ("Process", Key::Ignored),
        ("Shift", Key::Ignored),
        ("Meta", Key::Ignored),
        ("CapsLock", Key::Ignored),
        ("AudioVolumeUp", Key::Ignored),
        ("Fn", Key::Ignored),
        ("F0", Key::Ignored),
        ("F01", Key::Ignored),
        ("F100", Key::Ignored),
    ] {
        assert_eq!(Key::from_key_value(value), expected, "{value:?}");
    }
}

#[test]
fn code_names_round_trip_and_unknown_codes_are_none() {
    for code in Code::ALL {
        assert_eq!(Code::from_name(code.name()), Some(code), "{code:?}");
        assert_eq!(code.name(), format!("{code:?}"));
    }
    for name in ["IntlRo", "ShiftLeft", "F13", "NumpadEqual", "keya", ""] {
        assert_eq!(Code::from_name(name), None, "{name:?}");
    }
}

#[test]
fn browser_keys_send_the_desktop_apps_bytes() {
    let normal = Modes::default();
    let decckm = Modes {
        cursor_keys_app: true,
        ..Modes::default()
    };
    let report_all = Modes {
        kitty_flags: KITTY_REPORT_ALL,
        ..Modes::default()
    };
    for (key, code, mods, modes, expected) in [
        ("l", "KeyL", PLAIN, normal, Some(&b"l"[..])),
        ("c", "KeyC", CTRL, normal, Some(&[0x03][..])),
        (
            "C",
            "KeyC",
            Mods {
                shift: true,
                ..CTRL
            },
            normal,
            Some(&[0x03][..]),
        ),
        ("b", "KeyB", ALT, normal, Some(&b"\x1bb"[..])),
        // Space is named: Ctrl+Space is NUL and Alt+Space has no ESC.
        (" ", "Space", CTRL, normal, Some(&[0x00][..])),
        (" ", "Space", ALT, normal, Some(&b" "[..])),
        // Backspace ignores modifiers.
        ("Backspace", "Backspace", CTRL, normal, Some(&[0x7f][..])),
        ("Tab", "Tab", SHIFT, normal, Some(&b"\x1b[Z"[..])),
        ("ArrowUp", "ArrowUp", PLAIN, normal, Some(&b"\x1b[A"[..])),
        ("ArrowUp", "ArrowUp", PLAIN, decckm, Some(&b"\x1bOA"[..])),
        (
            "ArrowLeft",
            "ArrowLeft",
            SUPER,
            decckm,
            Some(&b"\x1b[1;9D"[..]),
        ),
        ("Home", "Home", SHIFT, decckm, Some(&b"\x1b[1;2H"[..])),
        ("Enter", "Enter", PLAIN, normal, Some(&b"\r"[..])),
        (
            "Enter",
            "NumpadEnter",
            CTRL,
            normal,
            Some(&b"\x1b[27;5;13~"[..]),
        ),
        ("Enter", "Enter", CTRL, report_all, Some(&b"\x1b[13;5u"[..])),
        ("F1", "F1", PLAIN, normal, Some(&b"\x1bOP"[..])),
        ("F1", "F1", CTRL, normal, Some(&b"\x1b[1;5P"[..])),
        ("F20", "", SHIFT, normal, Some(&b"\x1b[34;2~"[..])),
        ("F21", "", PLAIN, normal, None),
        ("Delete", "Delete", ALT, normal, Some(&b"\x1b[3;3~"[..])),
        // An unbound Command chord never types its letter.
        ("c", "KeyC", SUPER, normal, None),
        ("Shift", "ShiftLeft", SHIFT, normal, None),
        ("Dead", "Quote", PLAIN, normal, None),
        // No logical key: the physical key on a US layout.
        ("Unidentified", "KeyB", SHIFT, normal, Some(&b"B"[..])),
        ("Unidentified", "Numpad7", SHIFT, normal, Some(&b"7"[..])),
        ("Unidentified", "Slash", SHIFT, normal, Some(&b"?"[..])),
        ("Unidentified", "IntlRo", PLAIN, normal, None),
    ] {
        assert_eq!(
            browser(key, code, mods, modes).as_deref(),
            expected,
            "{key:?} {code:?} {mods:?} {modes:?}"
        );
    }
}

#[test]
fn attached_text_is_used_only_without_a_logical_key() {
    let normal = Modes::default();
    let code = Some(Code::KeyA);
    // A logical character wins over the text.
    assert_eq!(
        encode(Key::Character("q"), code, Some("x"), PLAIN, normal),
        Some(b"q".to_vec())
    );
    // Text from an input method, then control text, then the physical key.
    assert_eq!(
        encode(Key::Unidentified, code, Some("ж"), PLAIN, normal),
        Some("ж".as_bytes().to_vec())
    );
    assert_eq!(
        encode(Key::Unidentified, code, Some("\n"), PLAIN, normal),
        Some(b"\r".to_vec())
    );
    assert_eq!(
        encode(Key::Unidentified, code, Some("\u{8}"), PLAIN, normal),
        Some(vec![0x7f])
    );
    assert_eq!(
        encode(Key::Unidentified, code, Some(""), PLAIN, normal),
        Some(b"a".to_vec())
    );
    // Command skips the text and falls back to the physical key.
    assert_eq!(
        encode(Key::Unidentified, code, Some("x"), SUPER, normal),
        Some(b"a".to_vec())
    );
    // An ignored key writes nothing, whatever text came with it.
    assert_eq!(encode(Key::Ignored, code, Some("x"), PLAIN, normal), None);
    assert_eq!(encode(Key::Unidentified, None, None, PLAIN, normal), None);
}
