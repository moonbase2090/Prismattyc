// SPDX-License-Identifier: MIT
//! A plug-in view's own key actions under the user's keymap.
//!
//! A view's manifest lists its key actions with default chords; the user
//! rebinds them under `[key_contexts."plugin.<plug-in id>.<view>"]` in the
//! shared config. `pmux:keys/actions` asks which action a key the view
//! received triggers.

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};

use pmux_plugin_api::host::pmux::{keys::bindings::Binding, view::frame};
use prismattyc_keys::{
    ChordEntry, ContextValue, Facts, KeyContexts, KeyName, Logical, Mods, Physical,
};

use super::Manifest;

/// The key actions of one open view.
#[derive(Debug, Clone, PartialEq, Eq)]
pub(super) struct ViewKeys {
    /// The id the view's events carry.
    pub view: u64,
    /// Its keymap context, `plugin.<plug-in id>.<contribution>`.
    pub context: String,
    /// Each action's name and default chords, from the manifest.
    pub actions: Vec<(String, Vec<String>)>,
}

impl ViewKeys {
    /// The key actions the manifest gives `contribution`, or None when it
    /// gives none.
    pub fn new(manifest: &Manifest, view: u64, contribution: &str) -> Option<Self> {
        let actions: Vec<(String, Vec<String>)> = manifest
            .keys
            .iter()
            .filter(|key| key.contribution == contribution)
            .map(|key| (key.action.clone(), key.default.clone()))
            .collect();
        (!actions.is_empty()).then(|| Self {
            view,
            context: prismattyc_keys::plugin_context(&manifest.id, contribution),
            actions,
        })
    }

    /// The action `key` triggers under the user's `[key_contexts]`. A
    /// config the keymap refuses for this context leaves the view with no
    /// actions rather than its defaults, so a mistake is not silent.
    pub fn action(&self, user: Option<&KeyContexts>, key: &frame::Key) -> Option<String> {
        let bindings = prismattyc_keys::plugin_bindings(user, &self.context, &self.actions).ok()?;
        let (logical, mods) = event(key)?;
        prismattyc_keys::resolve_plugin(
            &bindings,
            &logical,
            Physical::Unidentified,
            mods,
            Facts::default(),
        )
        .map(str::to_string)
    }
}

impl ViewKeys {
    /// The chords bound to each action, in manifest order, under the user's
    /// `[key_contexts]`, as written there or in the manifest. A config the
    /// keymap refuses for this context gives every action no chords, as
    /// [`ViewKeys::action`] then gives no action.
    pub fn bindings(&self, user: Option<&KeyContexts>) -> Vec<Binding> {
        if prismattyc_keys::plugin_bindings(user, &self.context, &self.actions).is_err() {
            return self.unbound();
        }
        let configured = user.and_then(|user| user.get(&self.context));
        self.actions
            .iter()
            .map(|(action, defaults)| {
                match configured.and_then(|configured| configured.get(action)) {
                    Some(value) => Binding {
                        action: action.clone(),
                        chords: written(value),
                        rebound: true,
                    },
                    None => Binding {
                        action: action.clone(),
                        chords: defaults.clone(),
                        rebound: false,
                    },
                }
            })
            .collect()
    }

    /// Every action with no chords: what a config the keymap cannot use
    /// leaves the view.
    fn unbound(&self) -> Vec<Binding> {
        self.actions
            .iter()
            .map(|(action, _)| Binding {
                action: action.clone(),
                chords: Vec::new(),
                rebound: true,
            })
            .collect()
    }

    /// The bindings under the config at `path`, as the daemon gives them. A
    /// config that cannot be read or parsed fails closed: no chords.
    pub fn answer_bindings(&self, path: &Path) -> Vec<Binding> {
        match CONFIG.contexts(path) {
            Ok(user) => self.bindings(user.as_deref()),
            Err(()) => self.unbound(),
        }
    }

    /// The action for `key` under the config at `path`, as the daemon asks.
    /// A config that cannot be read or parsed fails closed: no actions.
    pub fn answer(&self, path: &Path, key: &frame::Key) -> Option<String> {
        let user = CONFIG.contexts(path).ok()?;
        self.action(user.as_deref(), key)
    }
}

/// The chords of one `[key_contexts]` value, as the user wrote them.
fn written(value: &ContextValue) -> Vec<String> {
    let entries = match value {
        ContextValue::One(entry) => std::slice::from_ref(entry),
        ContextValue::Many(entries) => entries.as_slice(),
    };
    entries
        .iter()
        .map(|entry| match entry {
            ChordEntry::Text(chord) | ChordEntry::Full { chord, .. } => chord.clone(),
        })
        .collect()
}

/// What the daemon answers when a view worker asks `pmux:keys/bindings`:
/// the chords bound to its own view's key actions under the config at
/// `path`. A worker without key actions, or another view, gets none.
pub(super) fn worker_bindings(
    keys: Option<&ViewKeys>,
    view: u64,
    path: &Path,
) -> Option<Vec<Binding>> {
    Some(keys.filter(|keys| keys.view == view)?.answer_bindings(path))
}

/// What the daemon answers when a view worker asks `pmux:keys/actions`: the
/// action for a key its own view received, under the config at `path`. A
/// worker without key actions, or a key for another view, gets none.
pub(super) fn worker_answer(
    keys: Option<&ViewKeys>,
    view: u64,
    path: &Path,
    key: &frame::Key,
) -> Option<String> {
    keys.filter(|keys| keys.view == view)?.answer(path, key)
}

/// The `[key_contexts]` table of the config at `path`: none when there is
/// no config or it has no such table, and an error when the file cannot be
/// read or is not a config the keymap can read.
/// The daemon's parsed `[key_contexts]`, shared by every view worker's key
/// questions.
static CONFIG: ConfigCache = ConfigCache::new();

/// The `[key_contexts]` of the shared config, kept until the file changes.
/// Views ask on every key and every frame, so the answer must not wait on a
/// read and a parse; a stat of the file says whether the copy is current.
pub(super) struct ConfigCache {
    entry: Mutex<Option<Cached>>,
    reads: AtomicUsize,
}

struct Cached {
    path: PathBuf,
    identity: Identity,
    contexts: Result<Option<Arc<KeyContexts>>, ()>,
}

/// What changes when the config file is replaced or rewritten.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Identity {
    len: u64,
    modified: Option<std::time::SystemTime>,
    #[cfg(unix)]
    inode: (u64, u64),
    #[cfg(unix)]
    changed: (i64, i64),
}

impl Identity {
    /// The file's identity, none when there is no file, and an error when it
    /// cannot be examined.
    fn of(path: &Path) -> Result<Option<Self>, ()> {
        let metadata = match std::fs::metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Err(_) => return Err(()),
        };
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Some(Self {
            len: metadata.len(),
            modified: metadata.modified().ok(),
            #[cfg(unix)]
            inode: (metadata.dev(), metadata.ino()),
            #[cfg(unix)]
            changed: (metadata.ctime(), metadata.ctime_nsec()),
        }))
    }
}

impl ConfigCache {
    pub(super) const fn new() -> Self {
        Self {
            entry: Mutex::new(None),
            reads: AtomicUsize::new(0),
        }
    }

    /// The `[key_contexts]` at `path`, as [`user_contexts`] reads it, read
    /// again only when the file's identity changed. No file means no table;
    /// a file that cannot be examined, read or parsed is an error, so the
    /// view fails closed.
    pub(super) fn contexts(&self, path: &Path) -> Result<Option<Arc<KeyContexts>>, ()> {
        let Some(identity) = Identity::of(path)? else {
            return Ok(None);
        };
        let mut entry = self
            .entry
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(cached) = entry.as_ref() {
            if cached.path == path && cached.identity == identity {
                return cached.contexts.clone();
            }
        }
        self.reads.fetch_add(1, Ordering::Relaxed);
        // A change after the stat shows as a new identity next time, so the
        // copy kept here is never trusted past it.
        let contexts = user_contexts(path).map(|user| user.map(Arc::new));
        *entry = Some(Cached {
            path: path.to_owned(),
            identity,
            contexts: contexts.clone(),
        });
        contexts
    }

    /// How many times the file was read and parsed.
    #[cfg(test)]
    pub(super) fn reads(&self) -> usize {
        self.reads.load(Ordering::Relaxed)
    }
}

pub(super) fn user_contexts(path: &Path) -> Result<Option<KeyContexts>, ()> {
    #[derive(serde::Deserialize)]
    struct Tables {
        #[serde(default)]
        key_contexts: Option<KeyContexts>,
    }
    let text = match std::fs::read_to_string(path) {
        Ok(text) => text,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(None),
        Err(_) => return Err(()),
    };
    toml::from_str::<Tables>(&text)
        .map(|tables| tables.key_contexts)
        .map_err(|_| ())
}

/// A frame key as the keymap sees it.
fn event(key: &frame::Key) -> Option<(Logical, Mods)> {
    let bit = |mask: u8| key.modifiers & mask != 0;
    let mut mods = Mods {
        shift: bit(pmux_plugin_api::modifiers::SHIFT),
        alt: bit(pmux_plugin_api::modifiers::ALT),
        ctrl: bit(pmux_plugin_api::modifiers::CONTROL),
        super_key: bit(pmux_plugin_api::modifiers::SUPER),
    };
    let logical = match key.code {
        frame::KeyCode::Character(c) => {
            mods = prismattyc_keys::typed_character_mods(c, mods);
            Logical::Character(c.to_string())
        }
        frame::KeyCode::Function(n) => Logical::Named(function(n)?),
        frame::KeyCode::Named(named) => Logical::Named(match named {
            frame::NamedKey::Escape => KeyName::Escape,
            frame::NamedKey::Enter => KeyName::Enter,
            frame::NamedKey::Tab => KeyName::Tab,
            frame::NamedKey::BackTab => {
                mods.shift = true;
                KeyName::Tab
            }
            frame::NamedKey::Backspace => KeyName::Backspace,
            frame::NamedKey::Delete => KeyName::Delete,
            frame::NamedKey::Insert => KeyName::Insert,
            frame::NamedKey::Up => KeyName::ArrowUp,
            frame::NamedKey::Down => KeyName::ArrowDown,
            frame::NamedKey::Left => KeyName::ArrowLeft,
            frame::NamedKey::Right => KeyName::ArrowRight,
            frame::NamedKey::Home => KeyName::Home,
            frame::NamedKey::End => KeyName::End,
            frame::NamedKey::PageUp => KeyName::PageUp,
            frame::NamedKey::PageDown => KeyName::PageDown,
        }),
    };
    Some((logical, mods))
}

fn function(n: u8) -> Option<KeyName> {
    use KeyName::*;
    const KEYS: [KeyName; 24] = [
        F1, F2, F3, F4, F5, F6, F7, F8, F9, F10, F11, F12, F13, F14, F15, F16, F17, F18, F19, F20,
        F21, F22, F23, F24,
    ];
    KEYS.get(usize::from(n).checked_sub(1)?).copied()
}

#[cfg(test)]
mod tests {
    use super::*;

    fn manifest() -> Manifest {
        Manifest::parse(
            br#"
manifest_version = 2
id = "org.moonbase.example"
version = "1.2.3"
plugin_api = ">=2, <3"
component = "view.wasm"
notices = ["LICENSE"]
[requires]
"pmux:view/frame" = "^2"
"pmux:keys/actions" = "^1"
[[contributions]]
kind = "view"
id = "main"
title = "Example"
[[contributions]]
kind = "view"
id = "other"
title = "Other"
[[keys]]
contribution = "main"
action = "refresh"
description = "Reload the list"
default = ["r", "f5", "shift+tab"]
"#,
        )
        .unwrap()
    }

    fn key(code: frame::KeyCode, modifiers: u8) -> frame::Key {
        frame::Key { code, modifiers }
    }

    #[test]
    fn the_activity_monitor_manifest_is_accepted_and_resolves_its_keys() {
        let manifest = Manifest::parse(include_bytes!(
            "../../../pmux-activity-monitor-plugin/package/plugin.toml"
        ))
        .expect("the shipped monitor manifest is valid");
        let shift = pmux_plugin_api::modifiers::SHIFT;
        for view in ["main", "block", "ascii"] {
            let keys = ViewKeys::new(&manifest, 1, view).expect("the view has key actions");
            let action =
                |code, modifiers| keys.action(None, &key(code, modifiers)).unwrap_or_default();
            let c = frame::KeyCode::Character;
            assert_eq!(action(c('g'), 0), "first");
            assert_eq!(action(c('G'), 0), "last");
            assert_eq!(action(c('G'), shift), "last");
            assert_eq!(action(c(':'), shift), "palette");
            assert_eq!(action(c('X'), 0), "clear_stopped");
            assert_eq!(
                action(frame::KeyCode::Named(frame::NamedKey::BackTab), 0),
                "previous_host"
            );
            assert_eq!(
                action(c('c'), pmux_plugin_api::modifiers::CONTROL),
                "interrupt"
            );
            assert_eq!(action(c('z'), 0), "", "an unbound key has no action");
        }
    }

    #[test]
    fn a_typed_character_matches_the_same_chord_whatever_shift_the_terminal_reports() {
        let manifest = Manifest::parse(
            br#"
manifest_version = 2
id = "org.moonbase.example"
version = "1.2.3"
plugin_api = ">=2, <3"
component = "view.wasm"
notices = ["LICENSE"]
[requires]
"pmux:view/frame" = "^2"
"pmux:keys/actions" = "^1"
[[contributions]]
kind = "view"
id = "main"
title = "Example"
[[keys]]
contribution = "main"
action = "first"
description = "First row"
default = ["g"]
[[keys]]
contribution = "main"
action = "last"
description = "Last row"
default = ["shift+g"]
[[keys]]
contribution = "main"
action = "help"
description = "Show the keys"
default = ["?"]
[[keys]]
contribution = "main"
action = "toggle"
description = "Toggle the line"
default = ["space"]
"#,
        )
        .unwrap();
        let keys = ViewKeys::new(&manifest, 7, "main").unwrap();
        let shift = pmux_plugin_api::modifiers::SHIFT;
        let action =
            |c, modifiers| keys.action(None, &key(frame::KeyCode::Character(c), modifiers));
        // A legacy terminal sends "G" alone; one with full key reports sends
        // Shift too. Both are Shift+G, never plain g.
        assert_eq!(action('G', 0).as_deref(), Some("last"));
        assert_eq!(action('G', shift).as_deref(), Some("last"));
        assert_eq!(action('g', 0).as_deref(), Some("first"));
        // A symbol is its glyph, with or without the Shift that typed it.
        assert_eq!(action('?', 0).as_deref(), Some("help"));
        assert_eq!(action('?', shift).as_deref(), Some("help"));
        assert_eq!(action(' ', 0).as_deref(), Some("toggle"));
    }

    #[test]
    fn a_view_resolves_its_manifest_keys_and_the_users_overrides() {
        let manifest = manifest();
        assert!(
            ViewKeys::new(&manifest, 7, "other").is_none(),
            "no actions, no table"
        );
        let keys = ViewKeys::new(&manifest, 7, "main").unwrap();
        assert_eq!(keys.context, "plugin.org.moonbase.example.main");
        let r = key(frame::KeyCode::Character('r'), 0);
        assert_eq!(keys.action(None, &r).as_deref(), Some("refresh"));
        assert_eq!(
            keys.action(None, &key(frame::KeyCode::Function(5), 0))
                .as_deref(),
            Some("refresh")
        );
        // Back-tab is Shift+Tab.
        assert_eq!(
            keys.action(
                None,
                &key(frame::KeyCode::Named(frame::NamedKey::BackTab), 0)
            )
            .as_deref(),
            Some("refresh")
        );
        assert_eq!(
            keys.action(None, &key(frame::KeyCode::Character('q'), 0)),
            None
        );
        // Ctrl is not tolerated by the plain "r" default.
        let ctrl = pmux_plugin_api::modifiers::CONTROL;
        assert_eq!(
            keys.action(None, &key(frame::KeyCode::Character('r'), ctrl)),
            None
        );

        // The user's config moves the action.
        let dir = std::env::temp_dir().join(format!("plugin-keys-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "theme = \"x\"\n[key_contexts.\"plugin.org.moonbase.example.main\"]\nrefresh = \"ctrl+r\"\n",
        )
        .unwrap();
        let user = user_contexts(&path).unwrap();
        assert_eq!(keys.action(user.as_ref(), &r), None);
        assert_eq!(
            keys.action(user.as_ref(), &key(frame::KeyCode::Character('r'), ctrl))
                .as_deref(),
            Some("refresh")
        );
        // A config the keymap refuses for this context gives no actions.
        std::fs::write(
            &path,
            "[key_contexts.\"plugin.org.moonbase.example.main\"]\nteleport = \"t\"\n",
        )
        .unwrap();
        assert_eq!(keys.answer(&path, &r), None);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_config_that_cannot_be_read_gives_no_actions_and_a_missing_one_the_defaults() {
        let keys = ViewKeys::new(&manifest(), 7, "main").unwrap();
        let r = key(frame::KeyCode::Character('r'), 0);
        let dir = std::env::temp_dir().join(format!("plugin-keys-bad-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        // No config file: the manifest's defaults apply.
        assert_eq!(keys.answer(&path, &r).as_deref(), Some("refresh"));
        // A file that is not TOML, or a key_contexts table of the wrong
        // type, fails closed: no actions at all.
        for text in [
            "this is = not [toml",
            "key_contexts = 5\n",
            "[key_contexts]\n\"plugin.org.moonbase.example.main\" = 3\n",
        ] {
            std::fs::write(&path, text).unwrap();
            assert_eq!(keys.answer(&path, &r), None, "{text:?}");
        }
        // A good file without plug-in entries keeps the defaults.
        std::fs::write(&path, "theme = \"x\"\n").unwrap();
        assert_eq!(keys.answer(&path, &r).as_deref(), Some("refresh"));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    fn monitor_keys() -> ViewKeys {
        let manifest = Manifest::parse(include_bytes!(
            "../../../pmux-activity-monitor-plugin/package/plugin.toml"
        ))
        .unwrap();
        ViewKeys::new(&manifest, 3, "main").unwrap()
    }

    fn chords(bindings: &[Binding], action: &str) -> (Vec<String>, bool) {
        let binding = bindings
            .iter()
            .find(|binding| binding.action == action)
            .unwrap();
        (binding.chords.clone(), binding.rebound)
    }

    fn strings(chords: &[&str]) -> Vec<String> {
        chords.iter().map(|chord| chord.to_string()).collect()
    }

    #[test]
    fn bindings_list_each_action_in_manifest_order_with_its_default_chords() {
        let keys = monitor_keys();
        let bindings = keys.bindings(None);
        assert_eq!(
            bindings
                .iter()
                .map(|binding| binding.action.as_str())
                .collect::<Vec<_>>(),
            keys.actions
                .iter()
                .map(|(action, _)| action.as_str())
                .collect::<Vec<_>>()
        );
        assert_eq!(chords(&bindings, "quit"), (strings(&["q"]), false));
        assert_eq!(
            chords(&bindings, "last"),
            (strings(&["end", "shift+g"]), false)
        );
        assert_eq!(chords(&bindings, "palette"), (strings(&[":"]), false));
        assert_eq!(
            chords(&bindings, "interrupt"),
            (strings(&["ctrl+c", "ctrl+shift+c"]), false)
        );
        assert!(bindings.iter().all(|binding| !binding.rebound));
    }

    #[test]
    fn a_rebound_or_unbound_action_says_so_and_a_refused_config_binds_nothing() {
        let keys = monitor_keys();
        let user: KeyContexts = toml::from_str(
            "[\"plugin.org.moonbase.activity-monitor.main\"]\nquit = [\"z\"]\nhelp = []\n",
        )
        .unwrap();
        let bindings = keys.bindings(Some(&user));
        assert_eq!(chords(&bindings, "quit"), (strings(&["z"]), true));
        assert_eq!(chords(&bindings, "help"), (Vec::new(), true), "unbound");
        assert_eq!(chords(&bindings, "first"), (strings(&["home", "g"]), false));

        // Two actions on one key: the keymap refuses the context, so nothing
        // is bound, as action-for then answers nothing.
        let clash: KeyContexts =
            toml::from_str("[\"plugin.org.moonbase.activity-monitor.main\"]\nquit = [\"g\"]\n")
                .unwrap();
        let refused = keys.bindings(Some(&clash));
        assert_eq!(refused.len(), keys.actions.len());
        assert!(refused
            .iter()
            .all(|binding| binding.chords.is_empty() && binding.rebound));
        assert_eq!(
            keys.action(Some(&clash), &key(frame::KeyCode::Character('q'), 0)),
            None
        );
    }

    #[test]
    fn the_daemon_answers_bindings_from_the_config_file_and_fails_closed() {
        let keys = monitor_keys();
        let dir = std::env::temp_dir().join(format!("plugin-key-bindings-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let config = dir.join("config.toml");
        let answer = |view| worker_bindings(Some(&keys), view, &config);
        assert_eq!(
            chords(&answer(3).unwrap(), "quit"),
            (strings(&["q"]), false),
            "no config"
        );
        std::fs::write(
            &config,
            "[key_contexts.\"plugin.org.moonbase.activity-monitor.main\"]\nquit = [\"z\"]\n",
        )
        .unwrap();
        assert_eq!(chords(&answer(3).unwrap(), "quit"), (strings(&["z"]), true));
        assert_eq!(answer(4), None, "another view");
        assert_eq!(worker_bindings(None, 3, &config), None, "no key actions");
        std::fs::write(&config, "[key_contexts\n").unwrap();
        assert!(answer(3)
            .unwrap()
            .iter()
            .all(|binding| binding.chords.is_empty() && binding.rebound));
        std::fs::remove_file(&config).unwrap();
        std::fs::create_dir(&config).unwrap();
        assert!(answer(3)
            .unwrap()
            .iter()
            .all(|binding| binding.chords.is_empty() && binding.rebound));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_worker_gets_answers_only_for_its_own_view() {
        let keys = ViewKeys::new(&manifest(), 7, "main").unwrap();
        let missing = std::env::temp_dir().join(format!("plugin-keys-none-{}", std::process::id()));
        let r = key(frame::KeyCode::Character('r'), 0);
        assert_eq!(
            worker_answer(Some(&keys), 7, &missing, &r).as_deref(),
            Some("refresh")
        );
        assert_eq!(
            worker_answer(Some(&keys), 8, &missing, &r),
            None,
            "another view"
        );
        assert_eq!(worker_answer(None, 7, &missing, &r), None, "no key actions");
    }

    #[test]
    fn the_config_is_read_once_until_it_changes_and_still_fails_closed() {
        let cache = ConfigCache::new();
        let dir = std::env::temp_dir().join(format!("plugin-keys-cache-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        let quit = |cache: &ConfigCache| -> Result<Option<Vec<String>>, ()> {
            Ok(cache
                .contexts(&path)?
                .map(|user| written(&user["plugin.org.moonbase.activity-monitor.main"]["quit"])))
        };
        assert_eq!(quit(&cache), Ok(None), "no config");
        assert_eq!(cache.reads(), 0, "a missing file is not read");

        let entry = |chord: &str| {
            format!("[key_contexts.\"plugin.org.moonbase.activity-monitor.main\"]\nquit = [\"{chord}\"]\n")
        };
        std::fs::write(&path, entry("z")).unwrap();
        for _ in 0..5 {
            assert_eq!(quit(&cache), Ok(Some(vec!["z".to_string()])));
        }
        assert_eq!(cache.reads(), 1, "repeated questions read the file once");

        std::fs::write(&path, entry("ctrl+q")).unwrap();
        assert_eq!(quit(&cache), Ok(Some(vec!["ctrl+q".to_string()])));
        assert_eq!(cache.reads(), 2, "a changed file is read again");

        std::fs::write(&path, "[key_contexts\n").unwrap();
        assert_eq!(quit(&cache), Err(()), "a broken file fails closed");
        assert_eq!(quit(&cache), Err(()), "and stays closed while unchanged");
        assert_eq!(cache.reads(), 3);

        std::fs::remove_file(&path).unwrap();
        std::fs::create_dir(&path).unwrap();
        assert_eq!(quit(&cache), Err(()), "an unreadable path fails closed");
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
