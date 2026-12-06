//! The installed release a live update can go back to, and whether it is
//! still sound.
//!
//! Before a running server is asked to hand over, the updater finds the
//! installation of the version that server runs. On Linux and Windows that
//! is a version directory: `current` for a restart onto the same version,
//! otherwise `previous`. On macOS it is the app bundle, or the kept
//! `previous_app` after an update. The target is checked before anything is
//! touched: every core binary is there and executable, the receipt names this
//! release, and the binaries still match the digests recorded at install.

use std::path::{Path, PathBuf};

use serde::{Deserialize, Serialize};

use super::{receipt, Receipt, BINARIES, REPOSITORY};

/// How a rollback target was checked.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Check {
    /// Every binary matched the digest recorded when it was installed.
    Digests,
    /// The app bundle's signature and notarization were verified (macOS).
    Signature,
    /// An installation from before digests were recorded: every binary is
    /// there and the receipt names the release.
    Receipt,
}

impl std::fmt::Display for Check {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(match self {
            Self::Digests => "checked by digest",
            Self::Signature => "checked by signature",
            Self::Receipt => "checked by receipt only; no digests were recorded",
        })
    }
}

/// A verified installation of the running version.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct RollbackTarget {
    pub version: String,
    /// The version directory (Linux, Windows) or app bundle (macOS).
    pub location: PathBuf,
    pub check: Check,
}

/// What the updater found to go back to.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum TargetCheck {
    Verified(RollbackTarget),
    /// This pmux was not installed by `pmux update` (a build tree, or
    /// binaries installed another way), so there is no managed installation
    /// to go back to.
    Unmanaged,
    /// There is a managed installation, but the running version's is missing
    /// or fails its check. The reason says which.
    Unusable(String),
}

/// The installation of `running`, the version the running server reports.
#[must_use]
pub fn rollback_target(running: &str) -> TargetCheck {
    let Ok(root) = super::root() else {
        return TargetCheck::Unmanaged;
    };
    #[cfg(target_os = "macos")]
    {
        app_target(&root, running)
    }
    #[cfg(not(target_os = "macos"))]
    {
        directory_target(&root, running)
    }
}

/// The version directory of `running` under the update `root`.
#[cfg_attr(target_os = "macos", allow(dead_code))]
pub(super) fn directory_target(root: &Path, running: &str) -> TargetCheck {
    let Ok(current) = super::current_directory(root) else {
        return TargetCheck::Unmanaged;
    };
    if !current.join("receipt.json").is_file() {
        return TargetCheck::Unmanaged;
    }
    let candidates = [Some(current), previous_directory(root)];
    for directory in candidates.into_iter().flatten() {
        let Ok(installed) = receipt(&directory) else {
            continue;
        };
        if installed.version == running {
            return match check_directory(&directory, &installed) {
                Ok(target) => TargetCheck::Verified(target),
                Err(why) => TargetCheck::Unusable(format!(
                    "the installed {running} to go back to failed its check: {why}"
                )),
            };
        }
    }
    TargetCheck::Unusable(format!(
        "no installed {running} is kept to go back to if the update fails"
    ))
}

#[cfg(unix)]
fn previous_directory(root: &Path) -> Option<PathBuf> {
    let link = std::fs::read_link(root.join("previous")).ok()?;
    (link.components().count() == 1).then(|| root.join(link))
}

#[cfg(windows)]
fn previous_directory(root: &Path) -> Option<PathBuf> {
    Some(root.join(super::windows_update::load(root).ok()?.previous?))
}

#[cfg(not(any(unix, windows)))]
fn previous_directory(_root: &Path) -> Option<PathBuf> {
    None
}

fn check_directory(directory: &Path, installed: &Receipt) -> Result<RollbackTarget, String> {
    if installed.repository != REPOSITORY {
        return Err(format!("it came from {}", installed.repository));
    }
    if super::target().ok() != Some(installed.target.as_str()) {
        return Err(format!("it is built for {}", installed.target));
    }
    for binary in BINARIES {
        let path = directory.join(crate::platform::executable_name(binary));
        if !path.is_file() {
            return Err(format!("{binary} is missing"));
        }
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path)
                .map_err(|error| format!("{binary}: {error}"))?
                .permissions()
                .mode();
            if mode & 0o111 == 0 {
                return Err(format!("{binary} is not executable"));
            }
        }
        if let Some(expected) = installed.digests.get(binary) {
            let actual =
                super::file_sha256(&path).map_err(|error| format!("{binary}: {error:#}"))?;
            if !actual.eq_ignore_ascii_case(expected) {
                return Err(format!(
                    "{binary} changed since it was installed (recorded sha256 {expected}, now {actual})"
                ));
            }
        }
    }
    let check = if BINARIES
        .iter()
        .all(|binary| installed.digests.contains_key(*binary))
    {
        Check::Digests
    } else {
        Check::Receipt
    };
    Ok(RollbackTarget {
        version: installed.version.clone(),
        location: std::fs::canonicalize(directory).unwrap_or_else(|_| directory.to_path_buf()),
        check,
    })
}

/// Check `target` again, as a rollback does just before it starts it: it
/// must still be the installation that was checked before the hand-over.
pub fn recheck(target: &RollbackTarget) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        recheck_app(target)
    }
    #[cfg(not(target_os = "macos"))]
    {
        let installed = receipt(&target.location)
            .map_err(|error| format!("its receipt cannot be read: {error:#}"))?;
        if installed.version != target.version {
            return Err(format!("it is now {}", installed.version));
        }
        check_directory(&target.location, &installed).map(drop)
    }
}

/// The kept app checked again: its signature, notarization and version,
/// under the same deadline as before the hand-over.
#[cfg(target_os = "macos")]
fn recheck_app(target: &RollbackTarget) -> Result<(), String> {
    semver::Version::parse(&target.version)
        .map_err(anyhow::Error::from)
        .and_then(|version| {
            super::verify_macos_trust_within(
                &target.location,
                &format!("v{version}"),
                super::MACOS_BUNDLE_TARGET,
                Some(std::time::Instant::now() + MACOS_TRUST_LIMIT),
            )?;
            super::reported_release_version(&target.location.join("Contents/MacOS/pmux"), &version)
        })
        .map_err(|error| format!("{error:#}"))
}

/// How long the signature and notarization check of the kept app may take.
/// A check that does not finish counts as failed: the update is deferred.
#[cfg(target_os = "macos")]
const MACOS_TRUST_LIMIT: std::time::Duration = std::time::Duration::from_secs(60);

/// The app bundle of `running`: the installed app, or the one kept after an
/// update.
#[cfg(target_os = "macos")]
fn app_target(root: &Path, running: &str) -> TargetCheck {
    let Ok(state) = super::read_macos_state(root) else {
        return TargetCheck::Unmanaged;
    };
    let app = if state.version == running {
        state.app.clone()
    } else if state.previous_version.as_deref() == Some(running) {
        match state.previous_app.clone() {
            Some(app) => app,
            None => {
                return TargetCheck::Unusable(format!(
                    "the {running} app to go back to was not kept"
                ))
            }
        }
    } else {
        return TargetCheck::Unusable(format!(
            "no {running} app is kept to go back to if the update fails"
        ));
    };
    let checked = semver::Version::parse(running)
        .map_err(anyhow::Error::from)
        .and_then(|version| {
            super::verify_macos_trust_within(
                &app,
                &format!("v{version}"),
                super::MACOS_BUNDLE_TARGET,
                Some(std::time::Instant::now() + MACOS_TRUST_LIMIT),
            )?;
            super::reported_release_version(&app.join("Contents/MacOS/pmux"), &version)
        });
    match checked {
        Ok(()) => TargetCheck::Verified(RollbackTarget {
            version: running.to_owned(),
            location: app,
            check: Check::Signature,
        }),
        Err(error) => TargetCheck::Unusable(format!(
            "the {running} app to go back to failed its check: {error:#}"
        )),
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;
    use std::collections::BTreeMap;
    use std::fs;
    use std::os::unix::fs::{symlink, PermissionsExt};

    struct Root(PathBuf);

    impl Drop for Root {
        fn drop(&mut self) {
            let _ = fs::remove_dir_all(&self.0);
        }
    }

    fn root(tag: &str) -> Root {
        use std::sync::atomic::{AtomicU64, Ordering};
        static SEQ: AtomicU64 = AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "pmux-rollback-target-{tag}-{}-{}",
            std::process::id(),
            SEQ.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        Root(dir)
    }

    /// Install `version` as a version directory, with digests unless
    /// `legacy`.
    fn install(root: &Path, version: &str, legacy: bool) -> String {
        let name = format!("v{version}-{}-1", super::super::target().unwrap());
        let directory = root.join(&name);
        fs::create_dir(&directory).unwrap();
        let mut digests = BTreeMap::new();
        for binary in BINARIES {
            let path = directory.join(binary);
            fs::write(&path, format!("{binary} {version}")).unwrap();
            fs::set_permissions(&path, fs::Permissions::from_mode(0o755)).unwrap();
            digests.insert(binary.to_owned(), super::super::file_sha256(&path).unwrap());
        }
        let installed = Receipt {
            repository: REPOSITORY.into(),
            version: version.into(),
            target: super::super::target().unwrap().into(),
            bin_dir: root.join("bin"),
            digests: if legacy { BTreeMap::new() } else { digests },
        };
        super::super::write_receipt(&directory, &installed).unwrap();
        name
    }

    /// `previous` then `current`, as an update leaves them.
    fn updated(root: &Path, legacy_previous: bool) -> (PathBuf, PathBuf) {
        let previous = install(root, "0.3.89", legacy_previous);
        let current = install(root, "0.3.90", false);
        symlink(&previous, root.join("previous")).unwrap();
        symlink(&current, root.join("current")).unwrap();
        (root.join(previous), root.join(current))
    }

    fn unusable(check: TargetCheck) -> String {
        match check {
            TargetCheck::Unusable(why) => why,
            other => panic!("expected an unusable target, got {other:?}"),
        }
    }

    #[test]
    fn the_running_version_goes_back_to_its_own_kept_installation() {
        let root = root("found");
        let (previous, current) = updated(&root.0, false);
        // An update from 0.3.89 goes back to `previous`.
        assert_eq!(
            directory_target(&root.0, "0.3.89"),
            TargetCheck::Verified(RollbackTarget {
                version: "0.3.89".into(),
                location: fs::canonicalize(&previous).unwrap(),
                check: Check::Digests,
            })
        );
        // A restart onto the same version goes back to `current`.
        assert_eq!(
            directory_target(&root.0, "0.3.90"),
            TargetCheck::Verified(RollbackTarget {
                version: "0.3.90".into(),
                location: fs::canonicalize(&current).unwrap(),
                check: Check::Digests,
            })
        );
    }

    #[test]
    fn an_installation_from_before_digests_is_checked_by_its_receipt() {
        let root = root("legacy");
        updated(&root.0, true);
        let TargetCheck::Verified(target) = directory_target(&root.0, "0.3.89") else {
            panic!("a legacy installation was refused");
        };
        assert_eq!(target.check, Check::Receipt);
    }

    #[test]
    fn a_missing_or_changed_installation_is_unusable_and_says_why() {
        let root = root("unusable");
        let (previous, _) = updated(&root.0, false);
        // No installation of the running version at all.
        assert!(unusable(directory_target(&root.0, "0.3.80")).contains("no installed 0.3.80"),);
        // A binary that changed after install.
        fs::write(previous.join("pmuxd"), "tampered").unwrap();
        assert!(unusable(directory_target(&root.0, "0.3.89"))
            .contains("pmuxd changed since it was installed"));
        // A binary that is no longer executable.
        fs::write(previous.join("pmuxd"), "pmuxd 0.3.89").unwrap();
        fs::set_permissions(previous.join("pmux"), fs::Permissions::from_mode(0o644)).unwrap();
        assert!(unusable(directory_target(&root.0, "0.3.89")).contains("pmux is not executable"));
        // A binary that is gone.
        fs::remove_file(previous.join("pmux")).unwrap();
        assert!(unusable(directory_target(&root.0, "0.3.89")).contains("pmux is missing"));
        // The kept installation itself is gone.
        fs::remove_file(root.0.join("previous")).unwrap();
        assert!(unusable(directory_target(&root.0, "0.3.89")).contains("no installed 0.3.89"));
    }

    #[test]
    fn a_pmux_not_installed_by_the_updater_has_no_managed_target() {
        let root = root("unmanaged");
        assert_eq!(directory_target(&root.0, "0.3.89"), TargetCheck::Unmanaged);
        // A `current` without a receipt is not an installation either.
        fs::create_dir(root.0.join("build")).unwrap();
        symlink("build", root.0.join("current")).unwrap();
        assert_eq!(directory_target(&root.0, "0.3.89"), TargetCheck::Unmanaged);
    }
}
