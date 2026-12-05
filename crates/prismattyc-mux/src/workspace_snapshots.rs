//! Rolling copies of the saved workspace, so an earlier layout can come back.
//!
//! The checkpointer copies the saved workspace into `snapshots/` beside it
//! when the workspace changed and the newest copy is at least
//! [`INTERVAL`] old, and keeps the newest [`KEEP`]. `pmux workspace
//! snapshots` lists them and restores one into the saved workspace.

use anyhow::{bail, Context, Result};
use serde::Serialize;
use std::path::{Path, PathBuf};
use std::time::Duration;

/// At most one snapshot per this long.
pub const INTERVAL: Duration = Duration::from_secs(15 * 60);
/// Snapshots kept; older ones are removed (about twelve hours at the interval).
pub const KEEP: usize = 48;

const PREFIX: &str = "workspace-";
const SUFFIX: &str = ".json";

/// One kept snapshot. `id` is the Unix second it was taken.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct Snapshot {
    pub id: u64,
    pub path: PathBuf,
    pub sessions: Vec<String>,
}

pub fn dir(socket: &Path) -> PathBuf {
    dir_for(&crate::workspace::path(socket))
}

fn dir_for(workspace: &Path) -> PathBuf {
    workspace.with_file_name("snapshots")
}

fn snapshot_path(dir: &Path, id: u64) -> PathBuf {
    dir.join(format!("{PREFIX}{id}{SUFFIX}"))
}

fn ids(dir: &Path) -> Vec<u64> {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return Vec::new();
    };
    let mut ids: Vec<u64> = entries
        .filter_map(Result::ok)
        .filter_map(|entry| {
            let name = entry.file_name();
            let name = name.to_str()?;
            name.strip_prefix(PREFIX)?
                .strip_suffix(SUFFIX)?
                .parse()
                .ok()
        })
        .collect();
    ids.sort_unstable();
    ids
}

fn session_names(path: &Path) -> Vec<String> {
    let Ok(raw) = std::fs::read(path) else {
        return Vec::new();
    };
    let Ok(value) = serde_json::from_slice::<serde_json::Value>(&raw) else {
        return Vec::new();
    };
    value["sessions"]
        .as_array()
        .map(|sessions| {
            sessions
                .iter()
                .filter_map(|session| session["name"].as_str().map(str::to_owned))
                .collect()
        })
        .unwrap_or_default()
}

/// Kept snapshots, newest first.
pub fn list(socket: &Path) -> Vec<Snapshot> {
    list_at(&crate::workspace::path(socket))
}

fn list_at(workspace: &Path) -> Vec<Snapshot> {
    let dir = dir_for(workspace);
    ids(&dir)
        .into_iter()
        .rev()
        .map(|id| {
            let path = snapshot_path(&dir, id);
            Snapshot {
                id,
                sessions: session_names(&path),
                path,
            }
        })
        .collect()
}

/// Copy the saved workspace into a new snapshot when the newest one is at
/// least [`INTERVAL`] older than `now` (Unix seconds), then keep the newest
/// [`KEEP`]. Returns the new snapshot's id. Called by the checkpointer right
/// after it wrote a changed workspace, off every input and render path.
pub fn maybe_take(socket: &Path, now: u64) -> Result<Option<u64>> {
    maybe_take_at(&crate::workspace::path(socket), now)
}

fn maybe_take_at(workspace: &Path, now: u64) -> Result<Option<u64>> {
    let dir = dir_for(workspace);
    if ids(&dir)
        .last()
        .is_some_and(|newest| now.saturating_sub(*newest) < INTERVAL.as_secs())
    {
        return Ok(None);
    }
    take(workspace, now).map(Some)
}

/// Copy the saved workspace into a snapshot now, whatever the interval.
fn take(workspace: &Path, now: u64) -> Result<u64> {
    let dir = dir_for(workspace);
    let bytes = std::fs::read(workspace).context("read the saved workspace")?;
    // Two snapshots in one second (a forced one right after a periodic one)
    // take the next free second.
    let existing = ids(&dir);
    let mut id = now;
    while existing.contains(&id) {
        id += 1;
    }
    crate::workspace::write_private(&snapshot_path(&dir, id), &bytes)?;
    prune(&dir, KEEP);
    Ok(id)
}

fn prune(dir: &Path, keep: usize) {
    let ids = ids(dir);
    let excess = ids.len().saturating_sub(keep);
    for id in &ids[..excess] {
        let _ = std::fs::remove_file(snapshot_path(dir, *id));
    }
}

/// Make snapshot `id` the saved workspace, for the next server start. The
/// server must be stopped, so its checkpoints cannot replace the restored
/// copy. The workspace it replaces is kept as a snapshot first, so nothing is
/// lost. Returns the id of that kept copy, if there was a workspace.
pub fn restore(socket: &Path, id: u64, now: u64) -> Result<Option<u64>> {
    restore_at(&crate::workspace::path(socket), id, now)
}

fn restore_at(workspace: &Path, id: u64, now: u64) -> Result<Option<u64>> {
    let source = snapshot_path(&dir_for(workspace), id);
    if !source.is_file() {
        bail!("no snapshot {id}; `pmux workspace snapshots` lists them");
    }
    // The same check the daemon makes when it loads a workspace, before
    // anything is copied or replaced: a snapshot the daemon could not start
    // from must never take the saved workspace's place.
    match crate::workspace::load_from(&source) {
        Ok(Some(_)) => {}
        Ok(None) => bail!("no snapshot {id}; `pmux workspace snapshots` lists them"),
        Err(error) => {
            return Err(error.context(format!(
                "snapshot {id} is not a workspace the server can load"
            )))
        }
    }
    let bytes = std::fs::read(&source).with_context(|| format!("read snapshot {id}"))?;
    let kept = if workspace.is_file() {
        Some(take(workspace, now)?)
    } else {
        None
    };
    crate::workspace::write_private(workspace, &bytes)?;
    Ok(kept)
}

#[cfg(test)]
mod tests {
    use super::*;

    /// A private workspace file in its own directory.
    fn workspace(tag: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pmux-snapshots-{tag}-{}-{}",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        dir.join("workspace.json")
    }

    /// A workspace the server can load, with these session names.
    fn save(workspace: &Path, names: &[&str]) {
        let sessions: Vec<_> = names
            .iter()
            .zip(1u64..)
            .map(|(name, id)| {
                serde_json::json!({"id": id, "name": name, "agent_id": null, "space_id": null, "windows": []})
            })
            .collect();
        let next = names.len() as u64 + 1;
        crate::workspace::write_private(
            workspace,
            serde_json::json!({
                "version": 1,
                "next_ids": {"session": next, "window": 1, "pane": 1},
                "sessions": sessions,
                "view": null
            })
            .to_string()
            .as_bytes(),
        )
        .unwrap();
        assert!(
            crate::workspace::load_from(workspace).unwrap().is_some(),
            "fixture loads"
        );
    }

    #[test]
    fn one_snapshot_per_interval_and_only_the_newest_are_kept() {
        let workspace = workspace("rotate");
        save(&workspace, &["a"]);
        let start = 1_000_000;
        assert_eq!(maybe_take_at(&workspace, start).unwrap(), Some(start));
        assert_eq!(
            maybe_take_at(&workspace, start + INTERVAL.as_secs() - 1).unwrap(),
            None,
            "inside the interval"
        );
        let mut now = start;
        for _ in 0..KEEP + 5 {
            now += INTERVAL.as_secs();
            assert_eq!(maybe_take_at(&workspace, now).unwrap(), Some(now));
        }
        let kept = list_at(&workspace);
        assert_eq!(kept.len(), KEEP);
        assert_eq!(kept[0].id, now, "newest first");
        assert_eq!(
            kept[KEEP - 1].id,
            now - (KEEP as u64 - 1) * INTERVAL.as_secs(),
            "the oldest kept"
        );
        assert!(
            kept.iter().all(|snapshot| snapshot.id > start),
            "the first were removed"
        );
    }

    #[test]
    fn snapshots_keep_earlier_layouts_and_restore_brings_one_back() {
        let workspace = workspace("restore");
        save(&workspace, &["old-a", "old-b"]);
        let first = maybe_take_at(&workspace, 2_000).unwrap().unwrap();
        save(&workspace, &["new"]);
        let second = maybe_take_at(&workspace, 2_000 + INTERVAL.as_secs())
            .unwrap()
            .unwrap();
        let kept = list_at(&workspace);
        assert_eq!(
            kept.iter()
                .map(|s| (s.id, s.sessions.clone()))
                .collect::<Vec<_>>(),
            vec![
                (second, vec!["new".to_string()]),
                (first, vec!["old-a".to_string(), "old-b".to_string()])
            ]
        );
        save(&workspace, &["current"]);
        let set_aside = restore_at(&workspace, first, 9_000).unwrap().unwrap();
        assert_eq!(session_names(&workspace), ["old-a", "old-b"]);
        let current = list_at(&workspace)
            .into_iter()
            .find(|snapshot| snapshot.id == set_aside)
            .unwrap();
        assert_eq!(
            current.sessions,
            ["current"],
            "the replaced workspace is kept"
        );
    }

    #[test]
    fn a_snapshot_the_server_cannot_load_never_replaces_the_workspace() {
        let workspace = workspace("semantic");
        save(&workspace, &["current"]);
        let before = std::fs::read(&workspace).unwrap();
        // Valid JSON with a sessions list, but no version, ids or layout; and
        // a version this server does not read.
        for (id, bytes) in [
            (50u64, &br#"{"sessions":[]}"#[..]),
            (
                51,
                &br#"{"version":2,"next_ids":{"session":1,"window":1,"pane":1},"sessions":[],"view":null}"#[..],
            ),
        ] {
            crate::workspace::write_private(&snapshot_path(&dir_for(&workspace), id), bytes).unwrap();
            let error = restore_at(&workspace, id, 9_000).unwrap_err();
            assert!(
                format!("{error:#}").contains("not a workspace the server can load"),
                "{error:#}"
            );
        }
        assert_eq!(
            std::fs::read(&workspace).unwrap(),
            before,
            "the saved workspace is unchanged"
        );
        assert_eq!(
            list_at(&workspace).iter().map(|s| s.id).collect::<Vec<_>>(),
            [51, 50],
            "no copy of the current workspace was taken"
        );
    }

    #[test]
    fn restoring_a_missing_or_broken_snapshot_changes_nothing() {
        let workspace = workspace("broken");
        save(&workspace, &["current"]);
        assert!(restore_at(&workspace, 42, 9_000).is_err());
        crate::workspace::write_private(&snapshot_path(&dir_for(&workspace), 43), b"{ not json")
            .unwrap();
        assert!(restore_at(&workspace, 43, 9_000).is_err());
        assert_eq!(session_names(&workspace), ["current"]);
        assert_eq!(
            list_at(&workspace).len(),
            1,
            "only the broken file; nothing was added"
        );
    }
}
