//! The desktop app's side of the shared keymap.
//!
//! Actions, chords, defaults and validation live in `prismattyc-keys`, which
//! every program shares. This module converts winit key events into that
//! crate's types, so the rest of the app keeps calling `keymap.action(..)`
//! and `chord.matches(..)` with winit values.

pub use prismattyc_keys::*;

use winit::keyboard::{Key, KeyCode, ModifiersState, NamedKey, PhysicalKey};

#[cfg(test)]
use std::collections::BTreeMap;

/// Pairs of winit named keys and keymap key names.
const NAMES: &[(NamedKey, KeyName)] = &[
    (NamedKey::Enter, KeyName::Enter),
    (NamedKey::Tab, KeyName::Tab),
    (NamedKey::Backspace, KeyName::Backspace),
    (NamedKey::Delete, KeyName::Delete),
    (NamedKey::Escape, KeyName::Escape),
    (NamedKey::Space, KeyName::Space),
    (NamedKey::Insert, KeyName::Insert),
    (NamedKey::Paste, KeyName::Paste),
    (NamedKey::ContextMenu, KeyName::ContextMenu),
    (NamedKey::ArrowUp, KeyName::ArrowUp),
    (NamedKey::ArrowDown, KeyName::ArrowDown),
    (NamedKey::ArrowLeft, KeyName::ArrowLeft),
    (NamedKey::ArrowRight, KeyName::ArrowRight),
    (NamedKey::Home, KeyName::Home),
    (NamedKey::End, KeyName::End),
    (NamedKey::PageUp, KeyName::PageUp),
    (NamedKey::PageDown, KeyName::PageDown),
    (NamedKey::F1, KeyName::F1),
    (NamedKey::F2, KeyName::F2),
    (NamedKey::F3, KeyName::F3),
    (NamedKey::F4, KeyName::F4),
    (NamedKey::F5, KeyName::F5),
    (NamedKey::F6, KeyName::F6),
    (NamedKey::F7, KeyName::F7),
    (NamedKey::F8, KeyName::F8),
    (NamedKey::F9, KeyName::F9),
    (NamedKey::F10, KeyName::F10),
    (NamedKey::F11, KeyName::F11),
    (NamedKey::F12, KeyName::F12),
    (NamedKey::F13, KeyName::F13),
    (NamedKey::F14, KeyName::F14),
    (NamedKey::F15, KeyName::F15),
    (NamedKey::F16, KeyName::F16),
    (NamedKey::F17, KeyName::F17),
    (NamedKey::F18, KeyName::F18),
    (NamedKey::F19, KeyName::F19),
    (NamedKey::F20, KeyName::F20),
    (NamedKey::F21, KeyName::F21),
    (NamedKey::F22, KeyName::F22),
    (NamedKey::F23, KeyName::F23),
    (NamedKey::F24, KeyName::F24),
];

/// Pairs of winit physical key codes and keymap codes.
const CODES: &[(KeyCode, Code)] = &[
    (KeyCode::KeyA, Code::KeyA),
    (KeyCode::KeyB, Code::KeyB),
    (KeyCode::KeyC, Code::KeyC),
    (KeyCode::KeyD, Code::KeyD),
    (KeyCode::KeyE, Code::KeyE),
    (KeyCode::KeyF, Code::KeyF),
    (KeyCode::KeyG, Code::KeyG),
    (KeyCode::KeyH, Code::KeyH),
    (KeyCode::KeyI, Code::KeyI),
    (KeyCode::KeyJ, Code::KeyJ),
    (KeyCode::KeyK, Code::KeyK),
    (KeyCode::KeyL, Code::KeyL),
    (KeyCode::KeyM, Code::KeyM),
    (KeyCode::KeyN, Code::KeyN),
    (KeyCode::KeyO, Code::KeyO),
    (KeyCode::KeyP, Code::KeyP),
    (KeyCode::KeyQ, Code::KeyQ),
    (KeyCode::KeyR, Code::KeyR),
    (KeyCode::KeyS, Code::KeyS),
    (KeyCode::KeyT, Code::KeyT),
    (KeyCode::KeyU, Code::KeyU),
    (KeyCode::KeyV, Code::KeyV),
    (KeyCode::KeyW, Code::KeyW),
    (KeyCode::KeyX, Code::KeyX),
    (KeyCode::KeyY, Code::KeyY),
    (KeyCode::KeyZ, Code::KeyZ),
    (KeyCode::Digit0, Code::Digit0),
    (KeyCode::Digit1, Code::Digit1),
    (KeyCode::Digit2, Code::Digit2),
    (KeyCode::Digit3, Code::Digit3),
    (KeyCode::Digit4, Code::Digit4),
    (KeyCode::Digit5, Code::Digit5),
    (KeyCode::Digit6, Code::Digit6),
    (KeyCode::Digit7, Code::Digit7),
    (KeyCode::Digit8, Code::Digit8),
    (KeyCode::Digit9, Code::Digit9),
    (KeyCode::Backquote, Code::Backquote),
    (KeyCode::Minus, Code::Minus),
    (KeyCode::NumpadSubtract, Code::NumpadSubtract),
    (KeyCode::Equal, Code::Equal),
    (KeyCode::BracketLeft, Code::BracketLeft),
    (KeyCode::BracketRight, Code::BracketRight),
    (KeyCode::Backslash, Code::Backslash),
    (KeyCode::IntlBackslash, Code::IntlBackslash),
    (KeyCode::Semicolon, Code::Semicolon),
    (KeyCode::Quote, Code::Quote),
    (KeyCode::Comma, Code::Comma),
    (KeyCode::Period, Code::Period),
    (KeyCode::Slash, Code::Slash),
    (KeyCode::Enter, Code::Enter),
    (KeyCode::Tab, Code::Tab),
    (KeyCode::Backspace, Code::Backspace),
    (KeyCode::Delete, Code::Delete),
    (KeyCode::Escape, Code::Escape),
    (KeyCode::Space, Code::Space),
    (KeyCode::Insert, Code::Insert),
    (KeyCode::Paste, Code::Paste),
    (KeyCode::ContextMenu, Code::ContextMenu),
    (KeyCode::ArrowUp, Code::ArrowUp),
    (KeyCode::ArrowDown, Code::ArrowDown),
    (KeyCode::ArrowLeft, Code::ArrowLeft),
    (KeyCode::ArrowRight, Code::ArrowRight),
    (KeyCode::Home, Code::Home),
    (KeyCode::End, Code::End),
    (KeyCode::PageUp, Code::PageUp),
    (KeyCode::PageDown, Code::PageDown),
    (KeyCode::F1, Code::F1),
    (KeyCode::F2, Code::F2),
    (KeyCode::F3, Code::F3),
    (KeyCode::F4, Code::F4),
    (KeyCode::F5, Code::F5),
    (KeyCode::F6, Code::F6),
    (KeyCode::F7, Code::F7),
    (KeyCode::F8, Code::F8),
    (KeyCode::F9, Code::F9),
    (KeyCode::F10, Code::F10),
    (KeyCode::F11, Code::F11),
    (KeyCode::F12, Code::F12),
    (KeyCode::F13, Code::F13),
    (KeyCode::F14, Code::F14),
    (KeyCode::F15, Code::F15),
    (KeyCode::F16, Code::F16),
    (KeyCode::F17, Code::F17),
    (KeyCode::F18, Code::F18),
    (KeyCode::F19, Code::F19),
    (KeyCode::F20, Code::F20),
    (KeyCode::F21, Code::F21),
    (KeyCode::F22, Code::F22),
    (KeyCode::F23, Code::F23),
    (KeyCode::F24, Code::F24),
];

/// The keymap's name for a winit named key, when the keymap binds it.
pub fn key_name(named: NamedKey) -> Option<KeyName> {
    NAMES
        .iter()
        .find(|(winit, _)| *winit == named)
        .map(|(_, name)| *name)
}

/// The keymap's code for a winit physical key code, when the keymap knows it.
pub fn code(raw: KeyCode) -> Option<Code> {
    CODES
        .iter()
        .find(|(winit, _)| *winit == raw)
        .map(|(_, ours)| *ours)
}

/// A winit logical key as the keymap sees it. Escape delivered as its
/// control character is the Escape key, so a chord on Escape matches every
/// spelling of it.
pub fn logical(key: &Key) -> Logical {
    match key {
        Key::Character(text) if text.as_str() == "\u{1b}" => Logical::Named(KeyName::Escape),
        Key::Character(text) => Logical::Character(text.to_string()),
        Key::Named(named) => key_name(*named).map_or(Logical::Other, Logical::Named),
        _ => Logical::Other,
    }
}

/// A winit physical key as the keymap sees it.
pub fn physical(key: PhysicalKey) -> Physical {
    match key {
        PhysicalKey::Code(raw) => code(raw).map_or(Physical::Unidentified, Physical::Code),
        PhysicalKey::Unidentified(_) => Physical::Unidentified,
    }
}

/// Winit modifier state as the keymap sees it.
pub fn mods(state: ModifiersState) -> Mods {
    Mods {
        ctrl: state.control_key(),
        shift: state.shift_key(),
        alt: state.alt_key(),
        super_key: state.super_key(),
    }
}

/// The action a key event triggers in an overlay context, if any.
pub fn overlay_action(
    keymap: &KeyMap,
    context: Context,
    key: &Key,
    physical_key: PhysicalKey,
    modifiers: ModifiersState,
    facts: Facts,
) -> Option<&'static str> {
    keymap.context_action(
        context,
        &logical(key),
        physical(physical_key),
        mods(modifiers),
        facts,
    )
}

/// The pointer gesture a mouse `button` makes with `modifiers`, if any.
pub fn pointer_action(
    keymap: &KeyMap,
    button: KeyName,
    modifiers: ModifiersState,
) -> Option<&'static str> {
    keymap.context_action(
        Context::Pointer,
        &Logical::Named(button),
        Physical::Unidentified,
        mods(modifiers),
        Facts::default(),
    )
}

/// True when `modifiers` make the terminal take the mouse under `keymap`:
/// the pointer context's take_mouse, whose key does not matter.
pub fn takes_mouse(keymap: &KeyMap, modifiers: ModifiersState) -> bool {
    keymap.context_modifiers_hold(
        Context::Pointer,
        "take_mouse",
        mods(modifiers),
        Facts::default(),
    )
}

/// The default keymap, for tests that drive an overlay by key.
#[cfg(test)]
pub fn default_keymap() -> &'static KeyMap {
    static MAP: std::sync::OnceLock<KeyMap> = std::sync::OnceLock::new();
    MAP.get_or_init(|| {
        KeyMap::from_config_full(None, None, None, false, cfg!(target_os = "macos"))
            .expect("the default keymap is valid")
    })
}

/// The action `key` triggers in `context` under the default keymap.
#[cfg(test)]
pub fn default_overlay_action(
    context: Context,
    key: &Key,
    modifiers: ModifiersState,
) -> Option<&'static str> {
    default_overlay_action_with(context, key, modifiers, Facts::default())
}

/// A keymap built from `[key_contexts]` config text (tests).
#[cfg(test)]
pub fn keymap_from_contexts(text: &str) -> KeyMap {
    #[derive(serde::Deserialize)]
    struct Tables {
        key_contexts: KeyContexts,
    }
    let tables: Tables = toml::from_str(text).expect("key_contexts parse");
    KeyMap::from_config_full(None, Some(&tables.key_contexts), None, false, false)
        .expect("key_contexts are valid")
}

/// The action `key` triggers in `context` under `keymap` (tests).
#[cfg(test)]
pub fn action_in(
    keymap: &KeyMap,
    context: Context,
    key: &Key,
    modifiers: ModifiersState,
) -> Option<&'static str> {
    overlay_action(
        keymap,
        context,
        key,
        PhysicalKey::Unidentified(winit::keyboard::NativeKeyCode::Unidentified),
        modifiers,
        Facts::default(),
    )
}

/// Like [`default_overlay_action`], with facts.
#[cfg(test)]
pub fn default_overlay_action_with(
    context: Context,
    key: &Key,
    modifiers: ModifiersState,
    facts: Facts,
) -> Option<&'static str> {
    overlay_action(
        default_keymap(),
        context,
        key,
        PhysicalKey::Unidentified(winit::keyboard::NativeKeyCode::Unidentified),
        modifiers,
        facts,
    )
}

/// Keymap lookups with winit key events.
pub trait KeyMapExt {
    /// The action for a key event, if any chord matches.
    fn action(
        &self,
        key: &Key,
        physical_key: PhysicalKey,
        modifiers: ModifiersState,
    ) -> Option<Action>;

    /// The action for a key event whose binding's condition holds.
    fn action_with(
        &self,
        key: &Key,
        physical_key: PhysicalKey,
        modifiers: ModifiersState,
        facts: Facts,
    ) -> Option<Action>;
}

impl KeyMapExt for KeyMap {
    fn action(
        &self,
        key: &Key,
        physical_key: PhysicalKey,
        modifiers: ModifiersState,
    ) -> Option<Action> {
        self.action_for_key(&logical(key), physical(physical_key), mods(modifiers))
    }

    fn action_with(
        &self,
        key: &Key,
        physical_key: PhysicalKey,
        modifiers: ModifiersState,
        facts: Facts,
    ) -> Option<Action> {
        self.action_for_key_with(
            &logical(key),
            physical(physical_key),
            mods(modifiers),
            facts,
        )
    }
}

/// Chord matching with winit key events.
#[cfg(test)]
pub trait ChordExt {
    /// True when this key event is this chord.
    fn matches(&self, key: &Key, physical_key: PhysicalKey, modifiers: ModifiersState) -> bool;
}

#[cfg(test)]
impl ChordExt for Chord {
    fn matches(&self, key: &Key, physical_key: PhysicalKey, modifiers: ModifiersState) -> bool {
        self.matches_key(&logical(key), physical(physical_key), mods(modifiers))
    }
}

#[cfg(test)]
mod tests {
    /// take_mouse counts only its modifiers, whichever button its chord
    /// names: the wheel, drags and every button follow it.
    #[test]
    fn take_mouse_follows_its_modifiers_whatever_button_it_names() {
        use winit::keyboard::ModifiersState as M;
        let defaults = super::default_keymap();
        assert!(super::takes_mouse(defaults, M::SHIFT));
        assert!(super::takes_mouse(defaults, M::SHIFT | M::CONTROL));
        assert!(!super::takes_mouse(defaults, M::empty()));
        assert!(!super::takes_mouse(defaults, M::ALT));
        // Bound on the middle button, Alt alone takes the mouse, for any
        // button or the wheel, and Shift no longer does.
        let middle_alt = super::keymap_from_contexts(
            "[key_contexts.pointer]\ntake_mouse = \"alt+middle_click\"\n",
        );
        assert!(super::takes_mouse(&middle_alt, M::ALT));
        assert!(!super::takes_mouse(&middle_alt, M::SHIFT));
        assert!(
            !super::takes_mouse(&middle_alt, M::ALT | M::SHIFT),
            "Shift is not tolerated"
        );
        let middle = super::keymap_from_contexts(
            "[key_contexts.pointer]\ntake_mouse = { chord = \"middle_click\", extra_modifiers = true }\n",
        );
        assert!(
            super::takes_mouse(&middle, M::empty()),
            "no modifier needed"
        );
    }

    /// Issue #395: with `macos_shortcuts = true`, Command+C and Command+V on a
    /// macOS platform must resolve to copy and paste, not fall through to text.
    #[test]
    fn command_c_and_command_v_resolve_with_macos_shortcuts_enabled() {
        let keymap = KeyMap::from_config_with_platform(None, true, true).unwrap();
        let super_only = ModifiersState::SUPER;
        let c = Key::Character("c".into());
        let v = Key::Character("v".into());
        assert_eq!(
            keymap.action(&c, PhysicalKey::Code(KeyCode::KeyC), super_only),
            Some(Action::Copy)
        );
        assert_eq!(
            keymap.action(&v, PhysicalKey::Code(KeyCode::KeyV), super_only),
            Some(Action::Paste)
        );
    }

    use super::*;

    /// Float/Dock has a default chord and a config name, so it is listed with
    /// the other bindings and on the pane menu row.
    #[test]
    fn float_pane_has_a_default_chord_and_name() {
        assert_eq!(default_chords(Action::FloatPane), vec!["ctrl+alt+shift+f"]);
        assert_eq!(Action::FloatPane.name(), "float_pane");
        assert!(Action::all().contains(&Action::FloatPane));
    }

    fn mods(ctrl: bool, shift: bool, alt: bool, sup: bool) -> ModifiersState {
        let mut m = ModifiersState::empty();
        m.set(ModifiersState::CONTROL, ctrl);
        m.set(ModifiersState::SHIFT, shift);
        m.set(ModifiersState::ALT, alt);
        m.set(ModifiersState::SUPER, sup);
        m
    }

    fn one(name: &str, value: &str) -> BTreeMap<String, KeysValue> {
        BTreeMap::from([(name.to_string(), KeysValue::One(value.to_string()))])
    }

    fn unbound_by_default(action: Action) -> bool {
        matches!(
            action,
            Action::AgentMessages
                | Action::StartServer
                | Action::StopServer
                | Action::AttachSession
                | Action::ActivityMonitor
                | Action::UpdateRestart
                | Action::PluginsCheck
                | Action::PluginsUpdate
                | Action::RecentMessages
                | Action::PresetSingle
                | Action::PresetSplitH
                | Action::PresetSplitV
                | Action::PresetGrid
                | Action::PresetMainVertical
                | Action::PresetMainHorizontal
                | Action::ArrangeSingle
                | Action::ArrangeSplit
                | Action::ArrangeGrid
                | Action::RenamePane
                | Action::MoveTabLeft
                | Action::MoveTabRight
                | Action::OpenSpace
                | Action::DeleteSpace
                | Action::MovePaneToSpace
                | Action::SwapPanePrev
                | Action::SwapPaneNext
                | Action::BreakPane
                | Action::JoinPane
                | Action::RotatePanes
                | Action::RotatePanesBack
                | Action::FocusLastPane
                | Action::LastTab
                | Action::SpaceRailFocus
                | Action::SpaceRailContextMenu
                | Action::SpaceSettings
                | Action::UndoSpaceChange
                | Action::SpaceRailNext
                | Action::SpaceRailPrev
                | Action::SaveSpace
                | Action::OpenConfig
                | Action::FullSettings
                | Action::PaletteFilterNext
                | Action::PaletteFilterPrev
                | Action::Walkthrough
                | Action::WalkthroughReset
                | Action::ClearScrollback
                | Action::IncreaseFontSize
                | Action::DecreaseFontSize
                | Action::ResetFontSize
                | Action::BarColorPrev
                | Action::Transparency
                | Action::ChromeLayout
        )
    }

    #[test]
    fn break_and_join_pane_actions_exist_with_no_default_chord() {
        let map = KeyMap::default();
        for action in [Action::BreakPane, Action::JoinPane] {
            assert_eq!(Action::from_name(&action.name()), Some(action));
            assert!(
                map.chords(action).is_empty(),
                "{} must ship unbound",
                action.name()
            );
            assert_eq!(map.label(action), "");
            assert_eq!(action.group(), ActionGroup::Panes);
        }
        let bound = KeyMap::from_config(Some(&one("break_pane", "ctrl+alt+b"))).unwrap();
        assert_eq!(
            bound.spellings(Action::BreakPane),
            vec!["ctrl+alt+b".to_string()]
        );
        assert!(bound.chords(Action::JoinPane).is_empty());
    }

    #[test]
    fn move_tab_actions_exist_with_no_default_chord() {
        let map = KeyMap::default();
        for action in [Action::MoveTabLeft, Action::MoveTabRight] {
            assert_eq!(Action::from_name(&action.name()), Some(action));
            assert!(
                map.chords(action).is_empty(),
                "{} must ship unbound",
                action.name()
            );
            assert_eq!(map.label(action), "");
        }
        let bound = KeyMap::from_config(Some(&one("move_tab_left", "ctrl+alt+pageup"))).unwrap();
        assert_eq!(
            bound.spellings(Action::MoveTabLeft),
            vec!["ctrl+alt+pageup".to_string()]
        );
        assert!(bound.chords(Action::MoveTabRight).is_empty());
    }

    #[test]
    fn preset_actions_exist_with_no_default_chord() {
        let map = KeyMap::default();
        for action in [
            Action::PresetSingle,
            Action::PresetSplitH,
            Action::PresetSplitV,
            Action::PresetGrid,
            Action::PresetMainVertical,
            Action::PresetMainHorizontal,
        ] {
            assert_eq!(Action::from_name(&action.name()), Some(action));
            assert!(
                map.chords(action).is_empty(),
                "{} must ship unbound",
                action.name()
            );
            assert_eq!(map.label(action), "");
        }
        let bound = KeyMap::from_config(Some(&one("preset_grid", "ctrl+alt+g"))).unwrap();
        assert_eq!(
            bound.spellings(Action::PresetGrid),
            vec!["ctrl+alt+g".to_string()]
        );
        assert!(bound.chords(Action::PresetSingle).is_empty());
    }

    #[test]
    fn arrange_actions_exist_with_no_default_chord() {
        let map = KeyMap::default();
        for action in [
            Action::ArrangeSingle,
            Action::ArrangeSplit,
            Action::ArrangeGrid,
        ] {
            assert_eq!(Action::from_name(&action.name()), Some(action));
            assert!(
                map.chords(action).is_empty(),
                "{} must ship unbound",
                action.name()
            );
            assert_eq!(map.label(action), "");
            assert_eq!(action.group(), ActionGroup::Layout);
            assert!(action.note().is_some_and(|note| !note.is_empty()));
        }
        assert_eq!(Action::ArrangeSingle.name(), "arrange_single");
        assert_eq!(Action::ArrangeSplit.name(), "arrange_split");
        assert_eq!(Action::ArrangeGrid.name(), "arrange_grid");
        let bound = KeyMap::from_config(Some(&one("arrange_grid", "ctrl+alt+g"))).unwrap();
        assert_eq!(
            bound.spellings(Action::ArrangeGrid),
            vec!["ctrl+alt+g".to_string()]
        );
        assert!(bound.chords(Action::ArrangeSingle).is_empty());
    }

    #[test]
    fn recent_messages_action_is_listed_and_unbound() {
        let map = KeyMap::default();
        let action = Action::RecentMessages;
        assert_eq!(action.name(), "recent_messages");
        assert_eq!(Action::from_name("recent_messages"), Some(action));
        assert!(map.chords(action).is_empty());
        assert_eq!(action.group(), ActionGroup::ViewEdit);
        assert!(action.describe().contains("hidden"));
    }

    #[test]
    fn chrome_layout_is_in_layout_and_full_settings_is_in_settings() {
        let map = KeyMap::from_config_with_platform(None, false, false).unwrap();
        assert_eq!(Action::ChromeLayout.group(), ActionGroup::Layout);
        assert!(Action::ChromeLayout
            .describe()
            .contains("layout: bars | sidebar"));
        assert_eq!(Action::FullSettings.name(), "full_settings");
        assert_eq!(
            Action::from_name("full_settings"),
            Some(Action::FullSettings)
        );
        assert!(map.chords(Action::FullSettings).is_empty());
        assert_eq!(Action::FullSettings.group(), ActionGroup::Settings);
    }

    #[test]
    fn space_rail_actions_exist_with_no_default_chord() {
        let map = KeyMap::default();
        for action in [
            Action::SpaceRailFocus,
            Action::SpaceSettings,
            Action::UndoSpaceChange,
            Action::SpaceRailNext,
            Action::SpaceRailPrev,
            Action::SaveSpace,
        ] {
            assert_eq!(Action::from_name(&action.name()), Some(action));
            assert!(
                map.chords(action).is_empty(),
                "{} must ship unbound",
                action.name()
            );
            assert_eq!(map.label(action), "");
            assert_eq!(action.group(), ActionGroup::Spaces);
        }
        let bound = KeyMap::from_config(Some(&one("space_rail_focus", "ctrl+alt+s"))).unwrap();
        assert_eq!(
            bound.spellings(Action::SpaceRailFocus),
            vec!["ctrl+alt+s".to_string()]
        );
        assert!(bound.chords(Action::SpaceRailNext).is_empty());
    }

    #[test]
    fn space_picker_actions_exist_with_no_default_chord() {
        let map = KeyMap::default();
        for action in [
            Action::OpenSpace,
            Action::DeleteSpace,
            Action::MovePaneToSpace,
        ] {
            assert_eq!(Action::from_name(&action.name()), Some(action));
            assert!(
                map.chords(action).is_empty(),
                "{} must ship unbound",
                action.name()
            );
            assert_eq!(map.label(action), "");
        }
        let bound = KeyMap::from_config(Some(&one("open_space", "ctrl+alt+o"))).unwrap();
        assert_eq!(
            bound.spellings(Action::OpenSpace),
            vec!["ctrl+alt+o".to_string()]
        );
        assert!(bound.chords(Action::DeleteSpace).is_empty());
    }

    #[test]
    fn action_names_round_trip_and_are_unique() {
        let all = Action::all();
        let mut names: Vec<String> = all.iter().map(|a| a.name()).collect();
        for (action, name) in all.iter().zip(&names) {
            assert_eq!(Action::from_name(name), Some(*action));
        }
        names.sort();
        names.dedup();
        assert_eq!(names.len(), all.len());
        assert_eq!(Action::from_name("nope"), None);
    }

    #[test]
    fn chord_grammar_parses_modifiers_keys_and_aliases() {
        let c = Chord::parse("Ctrl + Shift + \\").unwrap();
        assert!(c.ctrl && c.shift && !c.alt && !c.super_key);
        assert_eq!(c.key, KeySpec::Char('\\'));
        assert_eq!(
            Chord::parse("ctrl+shift+|").unwrap(),
            c,
            "shifted glyph folds"
        );
        assert_eq!(Chord::parse("control+shift+backslash").unwrap(), c);
        assert_eq!(c.to_string(), "ctrl+shift+\\");
        assert_eq!(c.label(), "C-S-\\");

        let f = Chord::parse("cmd+shift+F2").unwrap();
        assert!(f.super_key && f.shift);
        assert_eq!(f.key, KeySpec::Named(KeyName::F2));
        assert_eq!(
            f.to_string(),
            "shift+super+f2",
            "canonical order is ctrl, shift, alt, super"
        );
        assert_eq!(f.label(), "S-Su-F2");

        let pg = Chord::parse("alt+PgUp").unwrap();
        assert_eq!(pg.key, KeySpec::Named(KeyName::PageUp));
        assert_eq!(pg.to_string(), "alt+pageup");
        assert_eq!(Chord::parse("ctrl++").unwrap().key, KeySpec::Char('='));
        assert_eq!(
            Chord::parse("ctrl+space").unwrap().key,
            KeySpec::Named(KeyName::Space)
        );
    }

    #[test]
    fn chord_grammar_rejects_bad_input_without_panicking() {
        for bad in [
            "",
            "+",
            "ctrl+",
            "ctrl+shift+",
            "hyper+a",
            "ctrl+f99",
            "ctrl+ä",
            "a",
            "shift+a",
            "shift+f2",
            "ctrl+a+b",
        ] {
            assert!(Chord::parse(bad).is_err(), "{bad:?} should be rejected");
        }
        assert!(Chord::parse("ctrl+shift+")
            .unwrap_err()
            .contains("missing key"));
        assert!(Chord::parse("shift+a")
            .unwrap_err()
            .contains("needs ctrl, alt, or super"));
    }

    #[test]
    fn matching_is_physical_first_then_logical_and_exact_on_ctrl_shift_alt() {
        let c = Chord::parse("ctrl+shift+\\").unwrap();
        let cs = mods(true, true, false, false);
        // Physical wins even with empty logical text.
        assert!(c.matches(
            &Key::Character("".into()),
            PhysicalKey::Code(KeyCode::Backslash),
            cs
        ));
        assert!(c.matches(
            &Key::Character("".into()),
            PhysicalKey::Code(KeyCode::IntlBackslash),
            cs
        ));
        // Logical glyph on either side of Shift.
        let bare = PhysicalKey::Code(KeyCode::KeyA);
        assert!(c.matches(&Key::Character("|".into()), bare, cs));
        assert!(c.matches(&Key::Character("\\".into()), bare, cs));
        // Wrong modifiers.
        assert!(!c.matches(
            &Key::Character("|".into()),
            bare,
            mods(true, false, false, false)
        ));
        assert!(!c.matches(
            &Key::Character("|".into()),
            bare,
            mods(true, true, true, false)
        ));
        // Super tolerated when not named.
        assert!(c.matches(
            &Key::Character("|".into()),
            bare,
            mods(true, true, false, true)
        ));
        // Super required when named.
        let n = Chord::parse("super+n").unwrap();
        assert!(n.matches(
            &Key::Character("n".into()),
            bare,
            mods(false, false, false, true)
        ));
        assert!(!n.matches(
            &Key::Character("n".into()),
            bare,
            mods(false, false, false, false)
        ));
        assert!(!n.matches(
            &Key::Character("N".into()),
            bare,
            mods(false, true, false, true)
        ));
        // Case-insensitive letters.
        let w = Chord::parse("ctrl+shift+w").unwrap();
        assert!(w.matches(&Key::Character("W".into()), bare, cs));
        // Named keys: logical, physical, and the macOS Fn shape.
        let f2 = Chord::parse("ctrl+shift+f2").unwrap();
        let unidentified = PhysicalKey::Unidentified(winit::keyboard::NativeKeyCode::Unidentified);
        assert!(f2.matches(&Key::Named(NamedKey::F2), unidentified, cs));
        assert!(f2.matches(
            &Key::Named(NamedKey::Fn),
            PhysicalKey::Code(KeyCode::F2),
            cs
        ));
        assert!(!f2.matches(&Key::Named(NamedKey::F3), unidentified, cs));
        let minus = Chord::parse("ctrl+shift+-").unwrap();
        assert!(minus.matches(
            &Key::Character("".into()),
            PhysicalKey::Code(KeyCode::NumpadSubtract),
            cs
        ));
        assert!(minus.matches(&Key::Character("_".into()), bare, cs));
    }

    #[test]
    fn no_two_actions_share_a_default_chord_on_any_platform() {
        for mac_platform in [false, true] {
            for macos_shortcuts in [false, true] {
                let map = KeyMap::from_config_with_platform(None, macos_shortcuts, mac_platform)
                    .expect("the defaults load");
                for (index, (action, chord)) in map.bindings().iter().enumerate() {
                    if let Some((other, _)) = map.bindings()[..index]
                        .iter()
                        .find(|(other, seen)| seen == chord && other != action)
                    {
                        panic!(
                            "{} and {} share a default chord {chord:?} \
                             (macOS {mac_platform}, Command shortcuts {macos_shortcuts})",
                            other.name(),
                            action.name()
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn default_map_has_no_overlaps_and_covers_every_action() {
        let map = KeyMap::default();
        for action in Action::all() {
            if unbound_by_default(action) {
                assert!(
                    map.chords(action).is_empty(),
                    "{} must be unbound by default",
                    action.name()
                );
                continue;
            }
            assert!(
                !map.chords(action).is_empty(),
                "{} has no default",
                action.name()
            );
        }
        let cs = mods(true, true, false, false);
        assert_eq!(
            map.action(
                &Key::Character("".into()),
                PhysicalKey::Code(KeyCode::KeyF),
                cs
            ),
            Some(Action::Find)
        );
        assert_eq!(
            map.action(
                &Key::Character("<".into()),
                PhysicalKey::Code(KeyCode::Comma),
                cs
            ),
            Some(Action::ThemePicker)
        );
        assert_eq!(
            map.action(
                &Key::Character("p".into()),
                PhysicalKey::Code(KeyCode::KeyP),
                cs
            ),
            Some(Action::CommandPalette)
        );
        assert_eq!(
            map.action(
                &Key::Character("2".into()),
                PhysicalKey::Code(KeyCode::Digit2),
                cs
            ),
            Some(Action::SelectTab(2))
        );
        assert_eq!(
            map.action(
                &Key::Character("2".into()),
                PhysicalKey::Code(KeyCode::Digit2),
                mods(true, false, true, false)
            ),
            Some(Action::Layout(2))
        );
        assert_eq!(
            map.action(
                &Key::Named(NamedKey::ArrowLeft),
                PhysicalKey::Code(KeyCode::ArrowLeft),
                mods(false, false, true, false)
            ),
            Some(Action::FocusLeft)
        );
        assert_eq!(
            map.action(
                &Key::Named(NamedKey::ArrowLeft),
                PhysicalKey::Code(KeyCode::ArrowLeft),
                mods(true, false, true, false)
            ),
            None
        );
        assert_eq!(
            map.action(
                &Key::Character("n".into()),
                PhysicalKey::Code(KeyCode::KeyN),
                mods(false, false, false, true)
            ),
            Some(Action::NewWindow)
        );
        assert_eq!(
            map.action(
                &Key::Character("c".into()),
                PhysicalKey::Code(KeyCode::KeyC),
                mods(true, false, false, false)
            ),
            None,
            "plain Ctrl+C is not a table action"
        );
    }

    #[test]
    fn labels_share_modifier_prefix_when_possible() {
        let map = KeyMap::default();
        assert_eq!(map.label(Action::SplitRight), "C-S-\\/E");
        assert_eq!(map.label(Action::SplitDown), "C-S--/D");
        assert_eq!(map.label(Action::ThemePicker), "C-S-,");
        assert_eq!(map.label(Action::FocusLeft), "A-Left");
        assert_eq!(
            map.label(Action::Layout(2)),
            "C-S-F2/C-S-A-F2/S-Su-F2/C-A-2"
        );
        assert_eq!(
            map.spellings(Action::Paste),
            vec!["ctrl+shift+v".to_string()]
        );
    }

    #[test]
    fn user_entry_replaces_defaults_and_can_unbind() {
        let map = KeyMap::from_config(Some(&one("split_right", "ctrl+alt+enter"))).unwrap();
        assert_eq!(
            map.spellings(Action::SplitRight),
            vec!["ctrl+alt+enter".to_string()]
        );
        let cs = mods(true, true, false, false);
        assert_eq!(
            map.action(
                &Key::Character("".into()),
                PhysicalKey::Code(KeyCode::Backslash),
                cs
            ),
            None,
            "old default gone"
        );
        assert_eq!(
            map.action(
                &Key::Named(NamedKey::Enter),
                PhysicalKey::Code(KeyCode::Enter),
                mods(true, false, true, false)
            ),
            Some(Action::SplitRight)
        );
        // Other actions keep their defaults.
        assert_eq!(map.label(Action::SplitDown), "C-S--/D");

        let unbound = KeyMap::from_config(Some(&BTreeMap::from([(
            "theme_picker".to_string(),
            KeysValue::Many(vec![]),
        )])))
        .unwrap();
        assert!(unbound.chords(Action::ThemePicker).is_empty());
        assert_eq!(unbound.label(Action::ThemePicker), "");

        let aliases = KeyMap::from_config(Some(&BTreeMap::from([(
            "find".to_string(),
            KeysValue::Many(vec![
                "ctrl+shift+f".into(),
                "ctrl+alt+f".into(),
                "ctrl+shift+f".into(),
            ]),
        )])))
        .unwrap();
        assert_eq!(
            aliases.chords(Action::Find).len(),
            2,
            "duplicate alias collapses"
        );
    }

    #[test]
    fn macos_shortcuts_are_opt_in_and_user_entries_replace_them() {
        let defaults = KeyMap::default();
        assert_eq!(defaults.spellings(Action::Copy), vec!["ctrl+shift+c"]);
        assert_eq!(defaults.spellings(Action::Quit), vec!["super+q"]);

        let mac = KeyMap::from_config_with_macos(None, true).unwrap();
        assert_eq!(mac.spellings(Action::Copy), vec!["ctrl+shift+c", "super+c"]);
        assert_eq!(
            mac.spellings(Action::NewTab),
            vec!["ctrl+shift+t", "super+t"]
        );
        assert_eq!(mac.spellings(Action::Quit), vec!["super+q"]);
        assert_eq!(
            mac.spellings(Action::FocusLeft),
            vec!["alt+left"],
            "the portable macOS-shortcuts map does not move focus"
        );
        assert_eq!(
            mac.spellings(Action::IncreaseFontSize),
            vec!["shift+super+="]
        );
        let listing = mac.listing();
        assert!(listing.contains("clear_scrollback"));
        assert!(listing.contains("super+k"));

        let overrides = BTreeMap::from([
            ("copy".to_string(), KeysValue::Many(vec![])),
            ("quit".to_string(), KeysValue::Many(vec![])),
            (
                "new_window".to_string(),
                KeysValue::One("ctrl+alt+n".into()),
            ),
        ]);
        let custom = KeyMap::from_config_with_macos(Some(&overrides), true).unwrap();
        assert!(custom.chords(Action::Copy).is_empty());
        assert!(custom.chords(Action::Quit).is_empty());
        assert_eq!(custom.spellings(Action::NewWindow), vec!["ctrl+alt+n"]);
    }

    #[test]
    fn macos_settings_binding_respects_overrides_and_unbinding() {
        let mac = KeyMap::from_config_with_platform(None, false, true).unwrap();
        assert_eq!(mac.spellings(Action::FullSettings), vec!["super+,"]);
        assert!(mac.chords(Action::OpenConfig).is_empty());
        let custom = KeyMap::from_config_with_platform(
            Some(&one("full_settings", "ctrl+alt+,")),
            false,
            true,
        )
        .unwrap();
        assert_eq!(custom.spellings(Action::FullSettings), vec!["ctrl+alt+,"]);
        let keys = BTreeMap::from([("full_settings".into(), KeysValue::Many(vec![]))]);
        let unbound = KeyMap::from_config_with_platform(Some(&keys), false, true).unwrap();
        assert!(unbound.chords(Action::FullSettings).is_empty());
    }

    #[test]
    fn macos_platform_moves_horizontal_focus_off_option_unless_overridden() {
        let mac = KeyMap::from_config_with_platform(None, false, true).unwrap();
        assert_eq!(mac.spellings(Action::FocusLeft), vec!["ctrl+alt+left"]);
        assert_eq!(mac.spellings(Action::FocusRight), vec!["ctrl+alt+right"]);
        assert_eq!(mac.spellings(Action::FocusUp), vec!["alt+up"]);
        assert_eq!(mac.spellings(Action::FocusDown), vec!["alt+down"]);
        assert_eq!(mac.label(Action::FocusLeft), "C-A-Left");
        let alt = mods(false, false, true, false);
        let ctrl_alt = mods(true, false, true, false);
        assert_eq!(
            mac.action(
                &Key::Named(NamedKey::ArrowLeft),
                PhysicalKey::Code(KeyCode::ArrowLeft),
                alt
            ),
            None,
            "Option+Left is free for the shell word jump"
        );
        assert_eq!(
            mac.action(
                &Key::Named(NamedKey::ArrowLeft),
                PhysicalKey::Code(KeyCode::ArrowLeft),
                ctrl_alt
            ),
            Some(Action::FocusLeft)
        );
        assert_eq!(
            mac.action(
                &Key::Named(NamedKey::ArrowUp),
                PhysicalKey::Code(KeyCode::ArrowUp),
                alt
            ),
            Some(Action::FocusUp)
        );

        let linux = KeyMap::from_config_with_platform(None, false, false).unwrap();
        assert_eq!(linux, KeyMap::default());
        assert_eq!(linux.spellings(Action::FocusLeft), vec!["alt+left"]);

        let keep =
            KeyMap::from_config_with_platform(Some(&one("focus_left", "alt+left")), false, true)
                .unwrap();
        assert_eq!(keep.spellings(Action::FocusLeft), vec!["alt+left"]);
        assert_eq!(keep.spellings(Action::FocusRight), vec!["ctrl+alt+right"]);
        assert_eq!(
            keep.action(
                &Key::Named(NamedKey::ArrowLeft),
                PhysicalKey::Code(KeyCode::ArrowLeft),
                alt
            ),
            Some(Action::FocusLeft),
            "an explicit [keys] entry still consumes Option+Left"
        );

        let conflict = BTreeMap::from([(
            "split_right".to_string(),
            KeysValue::One("ctrl+alt+left".into()),
        )]);
        let err = KeyMap::from_config_with_platform(Some(&conflict), false, true).unwrap_err();
        assert!(
            err.contains("focus_left") && err.contains("split_right"),
            "{err}"
        );
    }

    #[test]
    fn macos_suppressed_actions_reports_overrides_but_not_unbinds() {
        // No table: nothing is suppressed.
        assert!(KeyMap::macos_suppressed_actions(None).is_empty());

        // The issue example: an explicit copy binding without super+c.
        let overrides =
            BTreeMap::from([("copy".to_string(), KeysValue::One("ctrl+shift+c".into()))]);
        let suppressed = KeyMap::macos_suppressed_actions(Some(&overrides));
        assert_eq!(suppressed, vec![(Action::Copy, "super+c".to_string())]);
        // The replacement rule itself is unchanged: only the explicit chord.
        let map = KeyMap::from_config_with_macos(Some(&overrides), true).unwrap();
        assert_eq!(map.spellings(Action::Copy), vec!["ctrl+shift+c"]);

        // Keeping the Command chord (alone or as an alias) is not suppressed.
        let keeps = BTreeMap::from([
            (
                "copy".to_string(),
                KeysValue::Many(vec!["ctrl+shift+c".into(), "super+c".into()]),
            ),
            ("paste".to_string(), KeysValue::One("super+v".into())),
        ]);
        assert!(KeyMap::macos_suppressed_actions(Some(&keeps)).is_empty());

        // Intentional unbinding with [] stays silent.
        let unbound = BTreeMap::from([
            ("copy".to_string(), KeysValue::Many(vec![])),
            ("new_tab".to_string(), KeysValue::Many(vec![])),
        ]);
        assert!(KeyMap::macos_suppressed_actions(Some(&unbound)).is_empty());

        // Actions without a macOS chord never report, even when overridden.
        let other = BTreeMap::from([(
            "split_right".to_string(),
            KeysValue::One("ctrl+alt+enter".into()),
        )]);
        assert!(KeyMap::macos_suppressed_actions(Some(&other)).is_empty());
    }

    #[test]
    fn conflicts_are_load_errors_that_name_both_sides() {
        let err = KeyMap::from_config(Some(&one("split_right", "ctrl+shift+w"))).unwrap_err();
        assert!(
            err.contains("split_right")
                && err.contains("close_pane")
                && err.contains("ctrl+shift+w"),
            "{err}"
        );
        let err = KeyMap::from_config(Some(&BTreeMap::from([
            ("find".to_string(), KeysValue::One("ctrl+alt+k".into())),
            ("copy".to_string(), KeysValue::One("ctrl+alt+k".into())),
        ])))
        .unwrap_err();
        assert!(err.contains("find") && err.contains("copy"), "{err}");
        // Moving a default onto another action is fine once the old owner moved.
        let map = KeyMap::from_config(Some(&BTreeMap::from([
            (
                "close_pane".to_string(),
                KeysValue::One("ctrl+shift+k".into()),
            ),
            (
                "split_right".to_string(),
                KeysValue::One("ctrl+shift+w".into()),
            ),
        ])))
        .unwrap();
        assert_eq!(
            map.spellings(Action::SplitRight),
            vec!["ctrl+shift+w".to_string()]
        );
    }

    #[test]
    fn unknown_actions_bad_chords_and_fixed_inputs_are_rejected() {
        let err = KeyMap::from_config(Some(&one("split_rite", "ctrl+shift+e"))).unwrap_err();
        assert!(
            err.contains("unknown action") && err.contains("split_rite"),
            "{err}"
        );
        let err = KeyMap::from_config(Some(&one("find", "ctrl+bogus"))).unwrap_err();
        assert!(
            err.contains("keys.find") && err.contains("unknown key"),
            "{err}"
        );
        let err = KeyMap::from_config(Some(&one("find", "shift+f"))).unwrap_err();
        assert!(err.contains("needs ctrl, alt, or super"), "{err}");
        for reserved in [
            "ctrl+c",
            "ctrl+2",
            "ctrl+space",
            "ctrl+shift+/",
            "ctrl+shift+?",
        ] {
            let err = KeyMap::from_config(Some(&one("copy", reserved))).unwrap_err();
            assert!(err.contains("reserved"), "{reserved}: {err}");
        }
        let err = KeyMap::from_config(Some(&one("copy", "ctrl+c"))).unwrap_err();
        assert!(
            err.contains("smart_ctrl_c") && err.contains("interrupt"),
            "{err}"
        );
        assert!(
            !err.contains("copy with a selection, else interrupt"),
            "{err}"
        );
    }
}
