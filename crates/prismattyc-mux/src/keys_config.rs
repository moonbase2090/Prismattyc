//! Change key bindings in the config file, safely.
//!
//! Every writer (the keybinding studio, Settings, `pmux keys`, the pmux
//! server for bots) goes through [`commit`]: it applies the changes inside the
//! config lock, refuses when the file changed since the caller's base
//! revision, and validates the result with the shared keymap before writing.
//! `[[key_sends]]` is never touched here; only a person edits those.

use std::collections::BTreeMap;
use std::path::Path;

use anyhow::{bail, Context as _, Result};
use prismattyc_keys::{Context, KeyContexts, KeyMap, KeySend, KeysValue};
use sha2::{Digest, Sha256};

/// The revision of a config file: SHA-256 of its bytes, in hex. A missing
/// file is the revision of empty text.
pub fn revision(text: &str) -> String {
    let digest = Sha256::digest(text.as_bytes());
    digest.iter().map(|byte| format!("{byte:02x}")).collect()
}

/// The current revision of the config file at `path`.
pub fn current_revision(path: &Path) -> Result<String> {
    match std::fs::read_to_string(path) {
        Ok(text) => Ok(revision(&text)),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(revision("")),
        Err(error) => Err(error).with_context(|| format!("read {}", path.display())),
    }
}

/// Where a binding lives: the global `[keys]` table or one context.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Scope {
    Global,
    Context(Context),
}

impl Scope {
    fn table_path(&self) -> Vec<String> {
        match self {
            Scope::Global => vec!["keys".into()],
            Scope::Context(context) => vec!["key_contexts".into(), context.name().into()],
        }
    }
}

/// One change to the bindings.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Change {
    /// Bind `action` to exactly these chords. `confirm_reserved` writes them
    /// as tables that use a reserved terminal key on purpose.
    Set {
        scope: Scope,
        action: String,
        chords: Vec<String>,
        confirm_reserved: bool,
    },
    /// Leave `action` with no chord (`[]`).
    Unset { scope: Scope, action: String },
    /// Remove the entry so the defaults apply again.
    Reset { scope: Scope, action: String },
}

/// What a commit wrote.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Committed {
    pub revision: String,
    pub warnings: Vec<String>,
}

/// The parts of the config the keymap reads.
#[derive(Debug, Default, serde::Deserialize)]
struct KeyTables {
    #[serde(default)]
    keys: Option<BTreeMap<String, KeysValue>>,
    #[serde(default)]
    key_contexts: Option<KeyContexts>,
    #[serde(default)]
    key_sends: Option<Vec<KeySend>>,
    #[serde(default)]
    macos_shortcuts: Option<bool>,
}

/// Validate the key tables of a whole config text with the shared keymap.
pub fn validate(text: &str) -> Result<Vec<String>> {
    let tables: KeyTables = toml::from_str(text).context("parse config")?;
    let map = KeyMap::from_config_full(
        tables.keys.as_ref(),
        tables.key_contexts.as_ref(),
        tables.key_sends.as_deref(),
        tables.macos_shortcuts.unwrap_or(false),
        cfg!(target_os = "macos"),
    )
    .map_err(|e| anyhow::anyhow!(e))?;
    Ok(map.warnings().to_vec())
}

fn table<'a>(
    document: &'a mut toml_edit::DocumentMut,
    path: &[String],
) -> Result<&'a mut toml_edit::Table> {
    let mut current = document.as_table_mut();
    for key in path {
        if !current.contains_key(key) {
            let mut new = toml_edit::Table::new();
            new.set_implicit(path.len() > 1 && key == &path[0]);
            current.insert(key, toml_edit::Item::Table(new));
        }
        current = current
            .get_mut(key)
            .and_then(toml_edit::Item::as_table_mut)
            .with_context(|| format!("{key} is not a table"))?;
    }
    Ok(current)
}

fn check_action(scope: &Scope, action: &str) -> Result<()> {
    let known = match scope {
        Scope::Global => prismattyc_keys::Action::from_name(action).is_some(),
        Scope::Context(context) => context.action(action).is_some(),
    };
    if !known {
        bail!("unknown action {action:?}");
    }
    Ok(())
}

fn apply(document: &mut toml_edit::DocumentMut, change: &Change) -> Result<()> {
    match change {
        Change::Set {
            scope,
            action,
            chords,
            confirm_reserved,
        } => {
            check_action(scope, action)?;
            let mut array = toml_edit::Array::new();
            for chord in chords {
                if *confirm_reserved {
                    let mut inline = toml_edit::InlineTable::new();
                    inline.insert("chord", chord.as_str().into());
                    inline.insert("confirm_reserved", true.into());
                    array.push(inline);
                } else {
                    array.push(chord.as_str());
                }
            }
            table(document, &scope.table_path())?.insert(action, toml_edit::value(array));
        }
        Change::Unset { scope, action } => {
            check_action(scope, action)?;
            table(document, &scope.table_path())?
                .insert(action, toml_edit::value(toml_edit::Array::new()));
        }
        Change::Reset { scope, action } => {
            check_action(scope, action)?;
            table(document, &scope.table_path())?.remove(action);
        }
    }
    Ok(())
}

/// Apply `changes` to the config at `path` if its revision is still `base`
/// (or always, when `base` is `None`), after validating the result. Nothing
/// is written when any change or the validation fails.
pub fn commit(path: &Path, base: Option<&str>, changes: &[Change]) -> Result<Committed> {
    let outcome = crate::config::transact_file(path, None, |raw| {
        let current = revision(raw);
        if let Some(base) = base {
            if base != current {
                bail!(
                    "the config changed since revision {base}; the current revision is {current}"
                );
            }
        }
        let mut document = raw
            .parse::<toml_edit::DocumentMut>()
            .context("parse config before edit")?;
        for change in changes {
            apply(&mut document, change)?;
        }
        let text = document.to_string();
        let warnings = validate(&text)?;
        let new_revision = revision(&text);
        Ok((
            text,
            Committed {
                revision: new_revision,
                warnings,
            },
        ))
    })?;
    Ok(outcome.value)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A private directory removed when the test ends.
    struct Dir(std::path::PathBuf);

    impl Drop for Dir {
        fn drop(&mut self) {
            let _ = std::fs::remove_dir_all(&self.0);
        }
    }

    fn config(text: &str) -> (Dir, std::path::PathBuf) {
        static NEXT: std::sync::atomic::AtomicUsize = std::sync::atomic::AtomicUsize::new(0);
        let dir = std::env::temp_dir().join(format!(
            "keys-config-{}-{}",
            std::process::id(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(&path, text).unwrap();
        (Dir(dir), path)
    }

    fn set(scope: Scope, action: &str, chords: &[&str]) -> Change {
        Change::Set {
            scope,
            action: action.into(),
            chords: chords.iter().map(|c| c.to_string()).collect(),
            confirm_reserved: false,
        }
    }

    #[test]
    fn set_unset_and_reset_write_valid_tables_and_keep_other_text() {
        let (_dir, path) = config("# my config\ntheme = \"prismattyc-dark\"\n");
        let base = current_revision(&path).unwrap();
        let committed = commit(
            &path,
            Some(&base),
            &[
                set(Scope::Global, "zoom_pane", &["ctrl+alt+z"]),
                set(Scope::Context(Context::Terminal), "find_slash", &["?"]),
                Change::Unset {
                    scope: Scope::Global,
                    action: "detach".into(),
                },
            ],
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert_eq!(committed.revision, revision(&text));
        assert!(
            text.starts_with("# my config\ntheme = \"prismattyc-dark\"\n"),
            "{text}"
        );
        assert!(text.contains("zoom_pane = [\"ctrl+alt+z\"]"), "{text}");
        assert!(text.contains("[key_contexts.terminal]"), "{text}");
        assert!(text.contains("detach = []"), "{text}");
        assert!(validate(&text).is_ok());

        commit(
            &path,
            None,
            &[Change::Reset {
                scope: Scope::Global,
                action: "zoom_pane".into(),
            }],
        )
        .unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(!text.contains("zoom_pane"), "{text}");
        assert!(text.contains("detach = []"), "{text}");
    }

    #[test]
    fn a_stale_base_revision_is_refused_and_nothing_is_written() {
        let (_dir, path) = config("theme = \"prismattyc-dark\"\n");
        let stale = revision("something else");
        let err = commit(
            &path,
            Some(&stale),
            &[set(Scope::Global, "zoom_pane", &["ctrl+alt+z"])],
        )
        .unwrap_err();
        assert!(
            format!("{err:#}").contains("the config changed since revision"),
            "{err:#}"
        );
        assert_eq!(
            std::fs::read_to_string(&path).unwrap(),
            "theme = \"prismattyc-dark\"\n"
        );
    }

    #[test]
    fn invalid_changes_are_refused_and_nothing_is_written() {
        let original = "theme = \"prismattyc-dark\"\n";
        let (_dir, path) = config(original);
        for change in [
            set(Scope::Global, "teleport", &["ctrl+alt+t"]),
            set(Scope::Global, "zoom_pane", &["ctrl+shift+t"]),
            set(Scope::Global, "zoom_pane", &["ctrl+c"]),
            set(Scope::Context(Context::Terminal), "mark", &["ctrl+nowhere"]),
        ] {
            assert!(
                commit(&path, None, std::slice::from_ref(&change)).is_err(),
                "{change:?}"
            );
            assert_eq!(std::fs::read_to_string(&path).unwrap(), original);
        }
    }

    #[test]
    fn the_documented_key_context_examples_are_valid() {
        let docs = include_str!("../../../docs/config.md");
        let section = docs
            .split("### Keys that act in one part of the app")
            .nth(1)
            .expect("docs section")
            .split("\n## ")
            .next()
            .unwrap();
        let examples: Vec<&str> = section
            .split("```toml\n")
            .skip(1)
            .map(|block| block.split("```").next().unwrap())
            .collect();
        assert_eq!(examples.len(), 2, "both examples are found");
        for example in examples {
            validate(example).unwrap_or_else(|e| panic!("{e:#}\n{example}"));
        }
        let reserved = "[keys]\nzoom_pane = { chord = \"ctrl+c\", confirm_reserved = true }\n";
        assert!(validate(reserved)
            .unwrap()
            .iter()
            .any(|w| w.contains("bound on purpose")));
    }

    #[test]
    fn a_reserved_key_is_written_only_when_confirmed() {
        let (_dir, path) = config("");
        let committed = commit(
            &path,
            None,
            &[Change::Set {
                scope: Scope::Global,
                action: "zoom_pane".into(),
                chords: vec!["ctrl+c".into()],
                confirm_reserved: true,
            }],
        )
        .unwrap();
        assert!(committed
            .warnings
            .iter()
            .any(|w| w.contains("bound on purpose")));
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(text.contains("confirm_reserved = true"), "{text}");
    }
}
