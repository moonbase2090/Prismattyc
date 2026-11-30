// SPDX-License-Identifier: MIT

use std::collections::{BTreeMap, BTreeSet};

use anyhow::{ensure, Context, Result};
use pmux_plugin_api::{API_VERSION, CONTRACTS};
use semver::{Version, VersionReq};
use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Manifest {
    pub manifest_version: u16,
    pub id: String,
    pub version: String,
    pub plugin_api: String,
    pub component: String,
    #[serde(default)]
    pub requires: BTreeMap<String, String>,
    #[serde(default)]
    pub optional: BTreeMap<String, String>,
    #[serde(default)]
    pub assets: Vec<String>,
    pub notices: Vec<String>,
    pub contributions: Vec<Contribution>,
    /// Key actions a view or command offers (manifest version 2). The host
    /// binds their default chords in the keymap context
    /// `plugin.<id>.<contribution>`, where the user can rebind them.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub keys: Vec<KeyContribution>,
}

/// One key action a plug-in contribution offers.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct KeyContribution {
    /// The view or command the action belongs to.
    pub contribution: String,
    /// The action's name within that contribution.
    pub action: String,
    /// What the action does, shown wherever keys are listed.
    pub description: String,
    /// Default chords, in the keymap's chord syntax.
    #[serde(default)]
    pub default: Vec<String>,
}

/// The highest manifest version this core reads.
pub const MANIFEST_VERSION: u16 = 2;
/// The keymap capability a manifest with key actions requires.
pub const KEYS_CAPABILITY: &str = "pmux:keys/actions";

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Contribution {
    View {
        id: String,
        title: String,
    },
    Command {
        id: String,
        #[serde(default)]
        mcp_name: Option<String>,
        input_schema: String,
        output_schema: String,
    },
}

impl Contribution {
    pub fn id(&self) -> &str {
        match self {
            Self::View { id, .. } | Self::Command { id, .. } => id,
        }
    }
}

impl Manifest {
    pub fn parse(bytes: &[u8]) -> Result<Self> {
        ensure!(
            bytes.len() <= 64 * 1024,
            "plug-in manifest exceeds its byte budget"
        );
        let manifest: Self = toml::from_str(std::str::from_utf8(bytes)?)?;
        manifest.validate()?;
        Ok(manifest)
    }

    fn validate_keys(&self) -> Result<()> {
        if self.keys.is_empty() {
            return Ok(());
        }
        ensure!(
            self.manifest_version >= 2,
            "key actions need manifest version 2"
        );
        ensure!(
            self.keys.len() <= 128,
            "plug-in key actions exceed their limit"
        );
        ensure!(
            self.requires.contains_key(KEYS_CAPABILITY)
                || self.optional.contains_key(KEYS_CAPABILITY),
            "key actions require their capability"
        );
        let mut seen = BTreeSet::new();
        for key in &self.keys {
            ensure!(
                self.contributions
                    .iter()
                    .any(|c| c.id() == key.contribution),
                "key action names a contribution the plug-in does not have"
            );
            ensure!(
                valid_id(&key.action, 64) && seen.insert((&key.contribution, &key.action)),
                "invalid or duplicate key action"
            );
            ensure!(
                !key.description.is_empty()
                    && key.description.len() <= 200
                    && !key.description.chars().any(char::is_control),
                "invalid key action description"
            );
            ensure!(
                key.default.len() <= 8,
                "key action has too many default chords"
            );
            for chord in &key.default {
                let parsed = prismattyc_keys::Chord::parse_any(chord)
                    .map_err(|e| anyhow::anyhow!("invalid default chord {chord:?}: {e}"))?;
                ensure!(
                    !parsed.is_mouse(),
                    "key action default {chord:?} is a mouse button"
                );
            }
        }
        // Each view's defaults must bind as the keymap would: two actions one
        // key press could match would leave the view with no actions.
        let contributions: BTreeSet<&str> = self
            .keys
            .iter()
            .map(|key| key.contribution.as_str())
            .collect();
        for contribution in contributions {
            let actions: Vec<(String, Vec<String>)> = self
                .keys
                .iter()
                .filter(|key| key.contribution == contribution)
                .map(|key| (key.action.clone(), key.default.clone()))
                .collect();
            let context = prismattyc_keys::plugin_context(&self.id, contribution);
            prismattyc_keys::plugin_bindings(None, &context, &actions)
                .map_err(|e| anyhow::anyhow!("key action defaults clash: {e}"))?;
        }
        Ok(())
    }

    fn validate(&self) -> Result<()> {
        ensure!(
            (1..=MANIFEST_VERSION).contains(&self.manifest_version),
            "unsupported plug-in manifest version"
        );
        validate_plugin_id(&self.id)?;
        Version::parse(&self.version).context("invalid plug-in version")?;
        VersionReq::parse(&self.plugin_api)?;
        ensure!(
            valid_path(&self.component) && self.component.ends_with(".wasm"),
            "invalid component path"
        );
        ensure!(
            !self.contributions.is_empty() && self.contributions.len() <= 64,
            "plug-in contributions exceed their limit"
        );
        ensure!(
            self.assets.len() <= 128 && !self.notices.is_empty() && self.notices.len() <= 16,
            "invalid plug-in asset/notice count"
        );
        for (name, range) in &self.requires {
            ensure!(
                name.len() <= 128 && name.is_ascii() && !name.chars().any(char::is_control),
                "invalid required capability name"
            );
            VersionReq::parse(range)?;
        }
        for (name, range) in &self.optional {
            ensure!(
                !self.requires.contains_key(name),
                "capability declared as both required and optional"
            );
            ensure!(
                name.len() <= 128 && name.is_ascii() && !name.chars().any(char::is_control),
                "invalid optional capability name"
            );
            VersionReq::parse(range)?;
        }
        let mut ids = BTreeSet::new();
        let mut exports = BTreeSet::new();
        for contribution in &self.contributions {
            ensure!(
                valid_id(contribution.id(), 64) && ids.insert(contribution.id()),
                "invalid or duplicate contribution ID"
            );
            match contribution {
                Contribution::View { title, .. } => {
                    ensure!(
                        !title.is_empty()
                            && title.len() <= 128
                            && !title.chars().any(char::is_control),
                        "invalid view title"
                    );
                    ensure!(
                        self.requires.contains_key("pmux:view/frame"),
                        "view contribution requires its capability"
                    );
                }
                Contribution::Command {
                    mcp_name,
                    input_schema,
                    output_schema,
                    ..
                } => {
                    ensure!(
                        self.requires.contains_key("pmux:tool/call"),
                        "command contribution requires its capability"
                    );
                    ensure!(
                        valid_path(input_schema) && valid_path(output_schema),
                        "invalid command schema path"
                    );
                    if let Some(name) = mcp_name {
                        ensure!(
                            valid_id(name, 64) && exports.insert(name),
                            "invalid or duplicate MCP export"
                        );
                    }
                }
            }
        }
        let mut files = BTreeSet::from([self.component.as_str(), "plugin.toml"]);
        for name in self.assets.iter().chain(&self.notices) {
            ensure!(
                valid_path(name) && files.insert(name.as_str()),
                "invalid or duplicate package file"
            );
        }
        for contribution in &self.contributions {
            if let Contribution::Command {
                input_schema,
                output_schema,
                ..
            } = contribution
            {
                ensure!(
                    !files.contains(input_schema.as_str())
                        && !files.contains(output_schema.as_str()),
                    "schema aliases a non-schema package file"
                );
            }
        }
        self.validate_keys()?;
        Ok(())
    }

    /// The local permissions its required capabilities need: what to
    /// pre-select when nothing has been granted yet.
    pub fn required_grants(&self) -> Vec<String> {
        [
            ("pmux:activity/read", "activity.read:local"),
            ("pmux:activity/manage", "activity.manage:local"),
        ]
        .into_iter()
        .filter(|(capability, _)| self.requires.contains_key(*capability))
        .map(|(_, grant)| grant.to_owned())
        .collect()
    }

    pub fn compatibility(&self) -> Result<()> {
        ensure!(
            VersionReq::parse(&self.plugin_api)?.matches(&Version::parse(API_VERSION)?),
            "incompatible plug-in API"
        );
        for (name, range) in &self.requires {
            let (_, version) = CONTRACTS
                .iter()
                .find(|(contract, _)| contract == name)
                .context("unsupported required plug-in capability")?;
            ensure!(
                VersionReq::parse(range)?.matches(&Version::parse(version)?),
                "incompatible plug-in capability"
            );
        }
        Ok(())
    }

    pub fn files(&self) -> BTreeSet<&str> {
        let mut files = BTreeSet::from(["plugin.toml", self.component.as_str()]);
        files.extend(self.assets.iter().chain(&self.notices).map(String::as_str));
        for contribution in &self.contributions {
            if let Contribution::Command {
                input_schema,
                output_schema,
                ..
            } = contribution
            {
                files.extend([input_schema.as_str(), output_schema.as_str()]);
            }
        }
        files
    }
}

pub(super) fn validate_plugin_id(id: &str) -> Result<()> {
    ensure!(
        id.len() <= 128
            && id.split('.').count() >= 3
            && id.split('.').all(|part| valid_id(part, 64)),
        "invalid publisher-qualified plug-in ID"
    );
    Ok(())
}

fn valid_id(id: &str, max: usize) -> bool {
    !id.is_empty()
        && id.len() <= max
        && id
            .bytes()
            .next()
            .is_some_and(|byte| byte.is_ascii_lowercase())
        && id
            .bytes()
            .all(|byte| byte.is_ascii_lowercase() || byte.is_ascii_digit() || b"-_".contains(&byte))
}

pub(super) fn valid_path(path: &str) -> bool {
    !path.is_empty()
        && path.len() <= 512
        && path.split('/').count() <= 8
        && path.split('/').all(|part| {
            let stem = part
                .split('.')
                .next()
                .unwrap_or_default()
                .to_ascii_uppercase();
            !part.is_empty()
                && part.len() <= 128
                && part != "."
                && part != ".."
                && !part.ends_with('.')
                && part
                    .bytes()
                    .all(|byte| byte.is_ascii_alphanumeric() || b"-_.".contains(&byte))
                && !matches!(stem.as_str(), "CON" | "PRN" | "AUX" | "NUL")
                && !(stem.len() == 4
                    && (stem.starts_with("COM") || stem.starts_with("LPT"))
                    && matches!(stem.as_bytes()[3], b'1'..=b'9'))
        })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn source() -> &'static str {
        r#"
manifest_version = 1
id = "org.moonbase.example"
version = "1.2.3"
plugin_api = ">=2, <3"
component = "view.wasm"
notices = ["LICENSE"]
[requires]
"pmux:view/frame" = "^2"
[[contributions]]
kind = "view"
id = "main"
title = "Example"
"#
    }

    /// A version 2 manifest whose view offers two key actions.
    fn with_keys() -> String {
        source()
            .replace("manifest_version = 1", "manifest_version = 2")
            .replace(
                "\"pmux:view/frame\" = \"^2\"",
                "\"pmux:view/frame\" = \"^2\"\n\"pmux:keys/actions\" = \"^1\"",
            )
            + r#"
[[keys]]
contribution = "main"
action = "refresh"
description = "Reload the list"
default = ["r", "f5"]
[[keys]]
contribution = "main"
action = "remove"
description = "Remove the selected session"
"#
    }

    #[test]
    fn version_two_manifests_declare_key_actions_and_version_one_still_loads() {
        let manifest = Manifest::parse(with_keys().as_bytes()).unwrap();
        assert_eq!(manifest.keys.len(), 2);
        assert_eq!(manifest.keys[0].default, ["r", "f5"]);
        assert!(
            manifest.keys[1].default.is_empty(),
            "no default chord is fine"
        );
        // A version 1 manifest loads as before, and serializes without keys.
        let old = Manifest::parse(source().as_bytes()).unwrap();
        assert!(old.keys.is_empty());
        assert!(!toml::to_string(&old).unwrap().contains("keys"));

        let refused = |text: String| Manifest::parse(text.as_bytes()).unwrap_err().to_string();
        let keys = with_keys();
        // Key actions need version 2 and their capability.
        assert!(
            refused(keys.replace("manifest_version = 2", "manifest_version = 1"))
                .contains("version 2")
        );
        assert!(refused(keys.replace("\"pmux:keys/actions\" = \"^1\"", "")).contains("capability"));
        assert!(
            refused(keys.replace("manifest_version = 2", "manifest_version = 3"))
                .contains("unsupported")
        );
        // Each names a real contribution, once, with a valid name, text and chords.
        assert!(
            refused(keys.replacen("contribution = \"main\"", "contribution = \"other\"", 1))
                .contains("contribution")
        );
        assert!(
            refused(keys.replace("action = \"remove\"", "action = \"refresh\""))
                .contains("duplicate")
        );
        assert!(
            refused(keys.replace("action = \"refresh\"", "action = \"Refresh!\""))
                .contains("key action")
        );
        assert!(
            refused(keys.replace("description = \"Reload the list\"", "description = \"\""))
                .contains("description")
        );
        assert!(refused(keys.replace("[\"r\", \"f5\"]", "[\"ctrl+nowhere\"]")).contains("chord"));
        assert!(refused(keys.replace("[\"r\", \"f5\"]", "[\"ctrl+click\"]")).contains("mouse"));
        assert!(
            refused(keys.replace("default = [\"r\", \"f5\"]", "default = [\"r\"]\nextra = 1"))
                .contains("unknown field")
        );
    }

    #[test]
    fn key_actions_whose_defaults_collide_are_refused_at_validation() {
        // Two actions of one view on the same default key would leave the
        // view with no actions at run time, so the manifest is refused.
        let colliding = with_keys().replace(
            "description = \"Remove the selected session\"",
            "description = \"Remove the selected session\"\ndefault = [\"r\"]",
        );
        let error = Manifest::parse(colliding.as_bytes())
            .unwrap_err()
            .to_string();
        assert!(error.contains("same key"), "{error}");
        // Without the collision the manifest loads.
        let other_view = colliding.replace("default = [\"r\", \"f5\"]", "default = [\"f5\"]");
        assert!(Manifest::parse(other_view.as_bytes()).is_ok());
    }

    #[test]
    fn required_capabilities_name_the_permissions_to_preselect() {
        let mut manifest = Manifest::parse(source().as_bytes()).unwrap();
        assert!(
            manifest.required_grants().is_empty(),
            "a view needs no activity permission"
        );
        manifest
            .requires
            .insert("pmux:activity/read".into(), "^1".into());
        manifest
            .requires
            .insert("pmux:activity/manage".into(), "^1".into());
        assert_eq!(
            manifest.required_grants(),
            vec!["activity.read:local", "activity.manage:local"]
        );
        // An optional capability is offered, not pre-selected.
        manifest.requires.remove("pmux:activity/manage");
        manifest
            .optional
            .insert("pmux:activity/manage".into(), "^1".into());
        assert_eq!(manifest.required_grants(), vec!["activity.read:local"]);
    }

    #[test]
    fn manifests_reject_unknown_authority_paths_and_duplicate_contributions() {
        assert_eq!(
            Manifest::parse(source().as_bytes()).unwrap().id,
            "org.moonbase.example"
        );
        for (old, new) in [
            ("component = \"view.wasm\"", "component = \"../view.wasm\""),
            ("\"pmux:view/frame\"", "\"pmux:pty/write\""),
            (
                "title = \"Example\"",
                "title = \"Example\"\nexecutable = \"run.exe\"",
            ),
        ] {
            assert!(Manifest::parse(source().replace(old, new).as_bytes()).is_err());
        }
        assert!(Manifest::parse(
            format!(
                "{}\n[[contributions]]\nkind = \"view\"\nid = \"main\"\ntitle = \"Again\"",
                source()
            )
            .as_bytes()
        )
        .is_err());
    }

    #[test]
    fn incompatible_manifests_remain_readable_without_becoming_executable() {
        let manifest = Manifest::parse(
            source()
                .replace("plugin_api = \">=2, <3\"", "plugin_api = \"^1\"")
                .as_bytes(),
        )
        .unwrap();
        assert_eq!(manifest.version, "1.2.3");
        assert!(manifest.compatibility().is_err());
        // A package built for the 1.x view event, as the published 1.0.0
        // activity monitor is, cannot link against the 2.0 event.
        assert!(Manifest::parse(
            source()
                .replace(
                    "\"pmux:view/frame\" = \"^2\"",
                    "\"pmux:view/frame\" = \"^1.0.0\""
                )
                .as_bytes(),
        )
        .unwrap()
        .compatibility()
        .is_err());
        assert!(Manifest::parse(source().as_bytes())
            .unwrap()
            .compatibility()
            .is_ok());
    }

    #[test]
    fn package_paths_are_portable_regular_file_names() {
        assert!(valid_path("schemas/poll-input.json"));
        for path in [
            "/tmp/run",
            "a/../b",
            "a\\b",
            "a:b",
            "a//b",
            "CON",
            "a/NUL.txt",
            "com1.wasm",
            "a.",
            ".",
        ] {
            assert!(!valid_path(path), "{path}");
        }
    }
}
