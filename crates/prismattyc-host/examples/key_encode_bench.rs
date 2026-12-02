// SPDX-License-Identifier: MIT
//! Time the desktop app's key encoder and fingerprint everything it writes.
//!
//! Run with `cargo run --release -p prismattyc-host --example key_encode_bench`.
//!
//! It prints the cost per key for a typing mix and for a sweep of keys,
//! modifiers and keyboard modes, and a digest of every byte the sweep
//! encodes. The same digest from two builds means they send the same bytes
//! for every swept event.

#![allow(dead_code)]

#[path = "../src/keys.rs"]
mod keys;

use std::hint::black_box;
use std::time::Instant;

use keys::{encode_key_event_with_modes, KeyModes};
use winit::keyboard::{
    Key, KeyCode, ModifiersState, NamedKey, NativeKey, NativeKeyCode, PhysicalKey,
};

const BATCHES: usize = 201;
const MIX_ROUNDS: usize = 2_000;
const SWEEP_BATCHES: usize = 11;

struct Case<'a> {
    logical: &'a Key,
    physical: PhysicalKey,
    text: Option<&'a str>,
    modifiers: ModifiersState,
    modes: KeyModes,
}

fn encode(case: &Case<'_>) -> Option<Vec<u8>> {
    encode_key_event_with_modes(
        black_box(case.logical),
        black_box(case.physical),
        black_box(case.text),
        black_box(case.modifiers),
        black_box(case.modes),
    )
}

fn main() {
    let mut digest = Fnv::new();
    let (mut events, mut sent) = (0u64, 0u64);
    sweep(|case| {
        digest.write(&events.to_le_bytes());
        events += 1;
        match encode(case) {
            Some(bytes) => {
                sent += 1;
                digest.write(&(bytes.len() as u64).to_le_bytes());
                digest.write(&bytes);
            }
            None => digest.write(&u64::MAX.to_le_bytes()),
        }
    });
    println!(
        "sweep: {events} events, {sent} sent bytes, digest {:016x}",
        digest.finish()
    );

    let mix = typing_mix();
    let cases: Vec<Case<'_>> = mix
        .iter()
        .map(|(logical, physical, text, modifiers, modes)| Case {
            logical,
            physical: *physical,
            text: text.as_deref(),
            modifiers: *modifiers,
            modes: *modes,
        })
        .collect();
    for _ in 0..MIX_ROUNDS {
        for case in &cases {
            black_box(encode(case));
        }
    }
    let mut per_key = Vec::with_capacity(BATCHES);
    for _ in 0..BATCHES {
        let start = Instant::now();
        for _ in 0..MIX_ROUNDS {
            for case in &cases {
                black_box(encode(case));
            }
        }
        per_key.push(start.elapsed().as_nanos() as f64 / (MIX_ROUNDS * cases.len()) as f64);
    }
    print_line("typing mix", cases.len() as u64, &mut per_key);

    let mut per_key = Vec::with_capacity(SWEEP_BATCHES);
    for _ in 0..SWEEP_BATCHES {
        let start = Instant::now();
        let mut n = 0u64;
        sweep(|case| {
            n += 1;
            black_box(encode(case));
        });
        per_key.push(start.elapsed().as_nanos() as f64 / n as f64);
    }
    print_line("full sweep", events, &mut per_key);
}

fn print_line(label: &str, events: u64, per_key: &mut [f64]) {
    per_key.sort_by(f64::total_cmp);
    let n = per_key.len();
    println!(
        "{label}: {events} events, {n} batches; ns per key p50 {:.1}, p95 {:.1}, min {:.1}",
        per_key[n / 2],
        per_key[(n * 95 / 100).min(n - 1)],
        per_key[0]
    );
}

fn mods(shift: bool, alt: bool, ctrl: bool, super_key: bool) -> ModifiersState {
    let mut m = ModifiersState::empty();
    m.set(ModifiersState::SHIFT, shift);
    m.set(ModifiersState::ALT, alt);
    m.set(ModifiersState::CONTROL, ctrl);
    m.set(ModifiersState::SUPER, super_key);
    m
}

fn all_mods() -> Vec<ModifiersState> {
    (0..16u8)
        .map(|bits| mods(bits & 1 != 0, bits & 2 != 0, bits & 4 != 0, bits & 8 != 0))
        .collect()
}

fn all_modes() -> Vec<KeyModes> {
    let mut out = Vec::new();
    for kitty_flags in [0u16, 0b1, 0b1000, 0b1_1111] {
        for modify_other_keys in [0u8, 1, 2, 3] {
            for cursor_keys_app in [false, true] {
                out.push(KeyModes {
                    kitty_flags,
                    modify_other_keys,
                    cursor_keys_app,
                });
            }
        }
    }
    out
}

const NAMED: &[NamedKey] = &[
    NamedKey::Enter,
    NamedKey::Tab,
    NamedKey::Space,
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
    NamedKey::Cut,
    NamedKey::Paste,
    NamedKey::Undo,
    NamedKey::Redo,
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
    NamedKey::F13,
    NamedKey::F14,
    NamedKey::F15,
    NamedKey::F16,
    NamedKey::F17,
    NamedKey::F18,
    NamedKey::F19,
    NamedKey::F20,
    NamedKey::F21,
    NamedKey::F24,
    NamedKey::F35,
    NamedKey::Shift,
    NamedKey::Control,
    NamedKey::Alt,
    NamedKey::AltGraph,
    NamedKey::Super,
    NamedKey::Meta,
    NamedKey::Hyper,
    NamedKey::CapsLock,
    NamedKey::NumLock,
    NamedKey::ScrollLock,
    NamedKey::Fn,
    NamedKey::FnLock,
    NamedKey::Symbol,
    NamedKey::SymbolLock,
    NamedKey::ContextMenu,
    NamedKey::PrintScreen,
    NamedKey::Pause,
    NamedKey::Help,
    NamedKey::Find,
    NamedKey::Select,
    NamedKey::AudioVolumeUp,
    NamedKey::BrowserBack,
    NamedKey::MediaPlayPause,
];

const CODES: &[KeyCode] = &[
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
    KeyCode::F20,
    KeyCode::F24,
    KeyCode::ShiftLeft,
    KeyCode::ControlRight,
    KeyCode::SuperLeft,
    KeyCode::CapsLock,
    KeyCode::ContextMenu,
    KeyCode::Paste,
    KeyCode::IntlRo,
    KeyCode::Lang1,
    KeyCode::AudioVolumeUp,
];

fn characters() -> Vec<String> {
    let mut out: Vec<String> = (0x20u8..0x7f).map(|b| (b as char).to_string()).collect();
    for extra in [
        "\u{1b}", "\r", "\t", "\u{7f}", "é", "ß", "€", "ü", "😀", "e\u{301}", "ab",
    ] {
        out.push(extra.to_string());
    }
    out
}

const TEXTS: &[Option<&str>] = &[
    None,
    Some(""),
    Some("x"),
    Some(" "),
    Some("\r"),
    Some("\n"),
    Some("\t"),
    Some("\u{1b}"),
    Some("\u{7f}"),
    Some("\u{8}"),
    Some("😀"),
];

fn unidentified() -> PhysicalKey {
    PhysicalKey::Unidentified(NativeKeyCode::Unidentified)
}

fn sweep(mut visit: impl FnMut(&Case<'_>)) {
    let mods = all_mods();
    let modes = all_modes();
    let mut logicals: Vec<Key> = NAMED.iter().map(|named| Key::Named(*named)).collect();
    logicals.extend(
        characters()
            .into_iter()
            .map(|c| Key::Character(c.as_str().into())),
    );
    let physicals = [
        unidentified(),
        PhysicalKey::Code(KeyCode::KeyA),
        PhysicalKey::Code(KeyCode::Enter),
    ];

    // Every logical key with every modifier set and mode, with no text or
    // the text the platform would usually attach.
    for logical in &logicals {
        let attached = match logical {
            Key::Character(c) => Some(c.as_str()),
            _ => None,
        };
        for text in [None, attached] {
            for physical in physicals {
                for &modifiers in &mods {
                    for &mode in &modes {
                        visit(&Case {
                            logical,
                            physical,
                            text,
                            modifiers,
                            modes: mode,
                        });
                    }
                }
            }
        }
    }
    // Keys with no logical value: the text fallback, then the physical code.
    let blank = [
        Key::Unidentified(NativeKey::Unidentified),
        Key::Dead(Some('`')),
        Key::Dead(None),
    ];
    for logical in &blank {
        for physical in
            std::iter::once(unidentified()).chain(CODES.iter().map(|c| PhysicalKey::Code(*c)))
        {
            for &text in TEXTS {
                for &modifiers in &mods {
                    for &mode in &modes {
                        visit(&Case {
                            logical,
                            physical,
                            text,
                            modifiers,
                            modes: mode,
                        });
                    }
                }
            }
        }
    }
}

type MixCase = (Key, PhysicalKey, Option<String>, ModifiersState, KeyModes);

fn typing_mix() -> Vec<MixCase> {
    let plain = ModifiersState::empty();
    let shift = mods(true, false, false, false);
    let ctrl = mods(false, false, true, false);
    let alt = mods(false, true, false, false);
    let normal = KeyModes::default();
    let app = KeyModes {
        cursor_keys_app: true,
        ..KeyModes::default()
    };
    let character = |c: &str, modifiers, code| -> MixCase {
        (
            Key::Character(c.into()),
            PhysicalKey::Code(code),
            Some(c.to_string()),
            modifiers,
            normal,
        )
    };
    let named = |n, modifiers, code, modes| -> MixCase {
        (
            Key::Named(n),
            PhysicalKey::Code(code),
            None,
            modifiers,
            modes,
        )
    };
    let mut out = Vec::new();
    for (c, code) in [
        ("l", KeyCode::KeyL),
        ("s", KeyCode::KeyS),
        ("g", KeyCode::KeyG),
        ("i", KeyCode::KeyI),
        ("t", KeyCode::KeyT),
        ("e", KeyCode::KeyE),
        ("c", KeyCode::KeyC),
        ("h", KeyCode::KeyH),
        ("o", KeyCode::KeyO),
        ("-", KeyCode::Minus),
        ("1", KeyCode::Digit1),
    ] {
        out.push(character(c, plain, code));
    }
    out.push(character("A", shift, KeyCode::KeyA));
    out.push(character("c", ctrl, KeyCode::KeyC));
    out.push(character("b", alt, KeyCode::KeyB));
    out.push(named(NamedKey::Space, plain, KeyCode::Space, normal));
    out.push(named(NamedKey::Enter, plain, KeyCode::Enter, normal));
    out.push(named(
        NamedKey::Backspace,
        plain,
        KeyCode::Backspace,
        normal,
    ));
    out.push(named(NamedKey::Tab, plain, KeyCode::Tab, normal));
    out.push(named(NamedKey::ArrowUp, plain, KeyCode::ArrowUp, normal));
    out.push(named(NamedKey::ArrowDown, plain, KeyCode::ArrowDown, app));
    out.push(named(NamedKey::ArrowLeft, ctrl, KeyCode::ArrowLeft, normal));
    out.push(named(NamedKey::F5, plain, KeyCode::F5, normal));
    out.push(named(NamedKey::Escape, plain, KeyCode::Escape, normal));
    out.push(named(NamedKey::Shift, shift, KeyCode::ShiftLeft, normal));
    out
}

/// FNV-1a, 64-bit.
struct Fnv(u64);

impl Fnv {
    fn new() -> Self {
        Self(0xcbf2_9ce4_8422_2325)
    }

    fn write(&mut self, bytes: &[u8]) {
        for byte in bytes {
            self.0 ^= u64::from(*byte);
            self.0 = self.0.wrapping_mul(0x0100_0000_01b3);
        }
    }

    fn finish(&self) -> u64 {
        self.0
    }
}
