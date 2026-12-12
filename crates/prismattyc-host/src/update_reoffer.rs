// SPDX-License-Identifier: MIT
//! What the app remembers about a release whose update was rolled back.
//!
//! After the first rollback the same release is tried once more, when the
//! last session ends. After a second rollback it is no longer offered
//! automatically: the update check stays quiet about it, while an update the
//! user starts still installs it. A newer release clears the record.

use std::path::{Path, PathBuf};

/// The release whose update was rolled back, and how many times.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct RolledBack {
    release: String,
    rollbacks: u32,
}

/// What the app does after an update to a release was rolled back.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum AfterRollback {
    /// The first rollback: try the release once more when no session runs.
    TryOnceMore,
    /// It was rolled back again: offer it only when the user asks.
    Hold,
}

/// Where the record is kept, next to the restart-when-idle request.
pub(super) fn file() -> PathBuf {
    prismattyc_mux::spaces_dir().join("rolled-back-release")
}

fn encode(record: &RolledBack) -> String {
    format!(
        "v1\nrelease={}\nrollbacks={}\n",
        record.release, record.rollbacks
    )
}

fn decode(text: &str) -> Option<RolledBack> {
    let mut lines = text.lines();
    if lines.next()? != "v1" {
        return None;
    }
    let release = lines.next()?.strip_prefix("release=")?;
    let rollbacks = lines.next()?.strip_prefix("rollbacks=")?.parse().ok()?;
    (!release.is_empty()).then(|| RolledBack {
        release: release.to_string(),
        rollbacks,
    })
}

fn read(path: &Path) -> Option<RolledBack> {
    decode(&std::fs::read_to_string(path).ok()?)
}

/// Count a rollback of the update to `release` and say what follows. A
/// rollback of another release starts the count again.
pub(super) fn note_rollback(path: &Path, release: &str) -> std::io::Result<AfterRollback> {
    let rollbacks = match read(path) {
        Some(record) if record.release == release => record.rollbacks.saturating_add(1),
        _ => 1,
    };
    if let Some(parent) = path.parent() {
        prismattyc_mux::private_fs::create_dir(parent)?;
    }
    prismattyc_mux::private_fs::write(
        path,
        encode(&RolledBack {
            release: release.to_string(),
            rollbacks,
        }),
    )?;
    Ok(if rollbacks == 1 {
        AfterRollback::TryOnceMore
    } else {
        AfterRollback::Hold
    })
}

/// Whether the automatic update check stays quiet about `available`: its
/// update was rolled back more than once. A different release clears the
/// record, so a newer one is offered as usual.
pub(super) fn held(path: &Path, available: &str) -> bool {
    match read(path) {
        Some(record) if record.release == available => record.rollbacks > 1,
        Some(_) => {
            clear(path);
            false
        }
        None => false,
    }
}

/// Whether a finished update check offers its release: the prompt on macOS,
/// the toast elsewhere. A check the user started always offers it. An
/// automatic one offers it only while automatic checks are on and the release
/// is not held.
pub(super) fn offered(
    path: &Path,
    check: &crate::update_check::ReleaseCheck,
    automatic: bool,
    automatic_checks: bool,
) -> bool {
    check.update_available && (!automatic || (automatic_checks && !held(path, &check.available)))
}

/// Forget the record, as after the release finally installed.
pub(super) fn clear(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            eprintln!("prismattyc-host: could not clear the rolled-back release: {error}")
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn record_in(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!("reoffer-{name}-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        dir.join("rolled-back-release")
    }

    #[test]
    fn a_release_is_tried_once_more_then_held_until_a_newer_one() {
        let path = record_in("held");
        assert!(!held(&path, "0.4.0"));
        assert_eq!(
            note_rollback(&path, "0.4.0").unwrap(),
            AfterRollback::TryOnceMore
        );
        // Tried once more: the check may still announce it.
        assert!(!held(&path, "0.4.0"));
        assert_eq!(note_rollback(&path, "0.4.0").unwrap(), AfterRollback::Hold);
        assert!(held(&path, "0.4.0"));
        assert_eq!(note_rollback(&path, "0.4.0").unwrap(), AfterRollback::Hold);
        assert!(held(&path, "0.4.0"));
        // A newer release clears it and is offered as usual.
        assert!(!held(&path, "0.4.1"));
        assert!(!path.exists());
        assert!(!held(&path, "0.4.0"));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_rollback_of_another_release_starts_the_count_again() {
        let path = record_in("other");
        note_rollback(&path, "0.4.0").unwrap();
        note_rollback(&path, "0.4.0").unwrap();
        assert_eq!(
            note_rollback(&path, "0.4.1").unwrap(),
            AfterRollback::TryOnceMore
        );
        assert!(!held(&path, "0.4.1"));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn only_an_automatic_check_skips_a_held_release() {
        let path = record_in("offered");
        let check = |available: &str| crate::update_check::ReleaseCheck {
            available: available.to_string(),
            update_available: true,
            release_notes: String::new(),
        };
        // Nothing rolled back: offered unless automatic checks are off.
        assert!(offered(&path, &check("0.4.0"), true, true));
        assert!(!offered(&path, &check("0.4.0"), true, false));
        assert!(offered(&path, &check("0.4.0"), false, false));
        // Rolled back once: still offered, so the one retry can happen.
        note_rollback(&path, "0.4.0").unwrap();
        assert!(offered(&path, &check("0.4.0"), true, true));
        // Rolled back twice: the automatic check stays quiet, the user's
        // own check still offers it.
        note_rollback(&path, "0.4.0").unwrap();
        assert!(!offered(&path, &check("0.4.0"), true, true));
        assert!(offered(&path, &check("0.4.0"), false, true));
        assert!(offered(&path, &check("0.4.0"), false, false));
        // No update: nothing is offered, and the record is kept.
        let current = crate::update_check::ReleaseCheck {
            update_available: false,
            ..check("0.3.9")
        };
        assert!(!offered(&path, &current, false, true));
        assert!(path.exists());
        // A newer release is offered by the automatic check.
        assert!(offered(&path, &check("0.4.1"), true, true));
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }

    #[test]
    fn an_unreadable_record_holds_nothing() {
        let path = record_in("unreadable");
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        for text in [
            "",
            "v2\nrelease=0.4.0\nrollbacks=2\n",
            "v1\nrelease=\nrollbacks=2\n",
            "v1\nrelease=0.4.0\nrollbacks=two\n",
        ] {
            std::fs::write(&path, text).unwrap();
            assert!(!held(&path, "0.4.0"), "{text:?}");
        }
        // A record it cannot read is replaced by the next rollback.
        assert_eq!(
            note_rollback(&path, "0.4.0").unwrap(),
            AfterRollback::TryOnceMore
        );
        std::fs::remove_dir_all(path.parent().unwrap()).unwrap();
    }
}
