// SPDX-License-Identifier: MIT
//! The monitor's key actions. The package manifest declares each one with its
//! default keys, and the host's keymap says which action a key press means,
//! so every key can be rebound under
//! `[key_contexts."plugin.org.moonbase.activity-monitor.<view>"]`.

/// What a key press asks the monitor to do. Each screen reads the action in
/// its own way: `select` opens the timeline from the list, expands a line in
/// the details and confirms a removal.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Action {
    Quit,
    Interrupt,
    Help,
    Pixels,
    Ids,
    Up,
    Down,
    PageUp,
    PageDown,
    First,
    Last,
    NextHost,
    PreviousHost,
    Select,
    Open,
    Back,
    Details,
    Filter,
    Sort,
    Remove,
    ClearStopped,
    Rescan,
    Palette,
    ToggleLine,
    ToggleAll,
    Confirm,
    Deny,
    PaletteRemove,
    PaletteClear,
}

impl Action {
    pub const ALL: [Action; 29] = [
        Action::Quit,
        Action::Interrupt,
        Action::Help,
        Action::Pixels,
        Action::Ids,
        Action::Up,
        Action::Down,
        Action::PageUp,
        Action::PageDown,
        Action::First,
        Action::Last,
        Action::NextHost,
        Action::PreviousHost,
        Action::Select,
        Action::Open,
        Action::Back,
        Action::Details,
        Action::Filter,
        Action::Sort,
        Action::Remove,
        Action::ClearStopped,
        Action::Rescan,
        Action::Palette,
        Action::ToggleLine,
        Action::ToggleAll,
        Action::Confirm,
        Action::Deny,
        Action::PaletteRemove,
        Action::PaletteClear,
    ];

    /// The name the manifest and the config use.
    pub fn name(self) -> &'static str {
        match self {
            Action::Quit => "quit",
            Action::Interrupt => "interrupt",
            Action::Help => "help",
            Action::Pixels => "pixels",
            Action::Ids => "ids",
            Action::Up => "up",
            Action::Down => "down",
            Action::PageUp => "page_up",
            Action::PageDown => "page_down",
            Action::First => "first",
            Action::Last => "last",
            Action::NextHost => "next_host",
            Action::PreviousHost => "previous_host",
            Action::Select => "select",
            Action::Open => "open",
            Action::Back => "back",
            Action::Details => "details",
            Action::Filter => "filter",
            Action::Sort => "sort",
            Action::Remove => "remove",
            Action::ClearStopped => "clear_stopped",
            Action::Rescan => "rescan",
            Action::Palette => "palette",
            Action::ToggleLine => "toggle_line",
            Action::ToggleAll => "toggle_all",
            Action::Confirm => "confirm",
            Action::Deny => "deny",
            Action::PaletteRemove => "palette_remove",
            Action::PaletteClear => "palette_clear",
        }
    }

    /// The action the host named, or `None` for a name this build does not
    /// know, which acts like an unbound key.
    pub fn from_name(name: &str) -> Option<Action> {
        Action::ALL.into_iter().find(|action| action.name() == name)
    }
}

#[cfg(test)]
pub(crate) mod tests_support {
    //! Resolves a key the way the host does, with the manifest's defaults, so
    //! the key tests drive the shipped bindings rather than a copy of them.
    use super::Action;
    use lunatui_term::{KeyCode, KeyEvent, KeyKind};
    use prismattyc_keys::{KeyName, Logical, Mods, Physical, PluginBinding};
    use std::sync::OnceLock;

    pub const VIEWS: [&str; 3] = ["main", "block", "ascii"];
    const MANIFEST: &str = include_str!("../package/plugin.toml");

    #[derive(serde::Deserialize)]
    pub struct Manifest {
        pub id: String,
        pub keys: Vec<Key>,
    }

    #[derive(serde::Deserialize)]
    pub struct Key {
        pub contribution: String,
        pub action: String,
        pub default: Vec<String>,
    }

    pub fn manifest() -> Manifest {
        toml::from_str(MANIFEST).expect("the package manifest parses")
    }

    /// The defaults of one view, as the host reads them.
    pub fn defaults(view: &str) -> Vec<(String, Vec<String>)> {
        manifest()
            .keys
            .into_iter()
            .filter(|key| key.contribution == view)
            .map(|key| (key.action, key.default))
            .collect()
    }

    fn bindings() -> &'static [PluginBinding] {
        static BINDINGS: OnceLock<Vec<PluginBinding>> = OnceLock::new();
        BINDINGS.get_or_init(|| {
            let context = prismattyc_keys::plugin_context(&manifest().id, "main");
            prismattyc_keys::plugin_bindings(None, &context, &defaults("main"))
                .expect("the defaults are a valid keymap")
        })
    }

    /// The action the default keymap gives this key, or `None` when it is
    /// unbound. A release has no action and does not reach the monitor.
    pub fn action(key: &KeyEvent) -> Option<Option<Action>> {
        if key.kind == KeyKind::Release {
            return None;
        }
        let mut mods = Mods {
            shift: key.modifiers.is_shift(),
            alt: key.modifiers.is_alt(),
            ctrl: key.modifiers.is_control(),
            super_key: key.modifiers.is_super(),
        };
        let logical = match key.code {
            KeyCode::Char(c) => {
                mods = prismattyc_keys::typed_character_mods(c, mods);
                Logical::Character(c.to_string())
            }
            KeyCode::Esc => Logical::Named(KeyName::Escape),
            KeyCode::Enter => Logical::Named(KeyName::Enter),
            KeyCode::Tab => Logical::Named(KeyName::Tab),
            KeyCode::Backspace => Logical::Named(KeyName::Backspace),
            KeyCode::Up => Logical::Named(KeyName::ArrowUp),
            KeyCode::Down => Logical::Named(KeyName::ArrowDown),
            KeyCode::Left => Logical::Named(KeyName::ArrowLeft),
            KeyCode::Right => Logical::Named(KeyName::ArrowRight),
            KeyCode::Home => Logical::Named(KeyName::Home),
            KeyCode::End => Logical::Named(KeyName::End),
            KeyCode::PageUp => Logical::Named(KeyName::PageUp),
            KeyCode::PageDown => Logical::Named(KeyName::PageDown),
            _ => return Some(None),
        };
        let name = prismattyc_keys::resolve_plugin(
            bindings(),
            &logical,
            Physical::Unidentified,
            mods,
            Default::default(),
        );
        Some(name.map(|name| Action::from_name(name).expect("a manifest action the monitor knows")))
    }
}

#[cfg(test)]
mod tests {
    use super::tests_support::{defaults, manifest, VIEWS};
    use super::Action;

    #[test]
    fn every_view_declares_every_action_with_the_same_keys() {
        let manifest = manifest();
        assert_eq!(manifest.id, "org.moonbase.activity-monitor");
        let names: Vec<&str> = Action::ALL.iter().map(|action| action.name()).collect();
        let main = defaults("main");
        assert_eq!(
            main.iter()
                .map(|(name, _)| name.as_str())
                .collect::<Vec<_>>(),
            names,
            "the manifest declares each action once, in order"
        );
        for view in VIEWS {
            assert_eq!(defaults(view), main, "{view} keys match the main view's");
        }
        assert_eq!(manifest.keys.len(), names.len() * VIEWS.len());
    }

    #[test]
    fn the_documented_rebinding_moves_the_keys_in_every_view() {
        use prismattyc_keys::{KeyContexts, Logical, Mods, Physical};
        let docs = include_str!("../../../docs/config.md");
        let marker = "[key_contexts.\"plugin.org.moonbase.activity-monitor.main\"]";
        let start = docs.find(marker).expect("the documented example");
        let example = &docs[start..start + docs[start..].find("```").unwrap()];
        #[derive(serde::Deserialize)]
        struct Config {
            key_contexts: KeyContexts,
        }
        let config: Config = toml::from_str(example).expect("the example parses");
        let id = manifest().id;
        let ctrl = Mods {
            ctrl: true,
            ..Mods::default()
        };
        let press = |view: &str, user: Option<&KeyContexts>, c: &str, mods| {
            let context = prismattyc_keys::plugin_context(&id, view);
            let bindings = prismattyc_keys::plugin_bindings(user, &context, &defaults(view))
                .expect("a valid keymap");
            prismattyc_keys::resolve_plugin(
                &bindings,
                &Logical::Character(c.into()),
                Physical::Unidentified,
                mods,
                Default::default(),
            )
            .map(str::to_string)
        };
        let user = Some(&config.key_contexts);
        assert_eq!(press("main", user, "n", ctrl).as_deref(), Some("down"));
        assert_eq!(press("main", user, "p", ctrl).as_deref(), Some("up"));
        assert_eq!(
            press("main", user, "j", Mods::default()),
            None,
            "j is moved"
        );
        // Each view has its own context: the other views keep their keys.
        for view in ["block", "ascii"] {
            assert_eq!(
                press(view, user, "j", Mods::default()).as_deref(),
                Some("down")
            );
            assert_eq!(press(view, user, "n", ctrl), None);
        }
    }

    #[test]
    fn names_round_trip_and_an_unknown_name_is_no_action() {
        for action in Action::ALL {
            assert_eq!(Action::from_name(action.name()), Some(action));
        }
        assert_eq!(Action::from_name("launch"), None);
    }
}
