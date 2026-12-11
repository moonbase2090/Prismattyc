//! The pending-update record: what a live update of the pmux server has done
//! so far, kept on disk so an update cut off halfway is finished or undone on
//! the next start instead of being forgotten.
//!
//! The record is `{stem}.update-pending.json` beside the control socket. The
//! updater writes it before it asks the running server to hand over, moves it
//! through its phases (`installed`, `trial`, then `committed` or
//! `rolled_back`) and deletes it once the result is reported. Every write is
//! durable: a temporary file is written and synced, renamed over the record,
//! and the directory is synced, so a crash leaves either the old record or
//! the new one.
//!
//! Every server start reads the record and turns it into a [`Decision`] with
//! [`decide`], a pure function of the record and the start.

use std::fs;
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};

use anyhow::{bail, Context, Result};
use serde::{Deserialize, Serialize};

/// The record format this build writes and acts on. A start never acts on a
/// record in another format: a newer pmux may have meant something else.
pub const FORMAT: u32 = 1;

const SUFFIX: &str = ".update-pending.json";

static WRITE_ID: AtomicU64 = AtomicU64::new(0);

/// How far a live update has gone.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Phase {
    /// The new release is installed; the running server is untouched.
    Installed,
    /// The running server was asked to hand over to the new release, which
    /// has not yet been found healthy.
    Trial,
    /// The new release took over and was found healthy.
    Committed,
    /// The previous release took the sessions back.
    RolledBack,
}

/// One live update in flight.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Record {
    pub format: u32,
    /// The version of the server that was running before the update.
    pub from_version: String,
    /// The version the update moves to.
    pub to_version: String,
    pub phase: Phase,
    /// When the current trial must be decided by, in milliseconds since the
    /// Unix epoch. Set when the trial starts.
    #[serde(default)]
    pub trial_deadline_ms: Option<u64>,
    /// Starts of the new release after the first trial was cut off.
    #[serde(default)]
    pub attempts: u32,
    /// The workspace saved before the hand-over, to restore from, when the
    /// updater wrote one.
    #[serde(default)]
    pub workspace: Option<PathBuf>,
    /// The checked installation of the version before the update, when this
    /// pmux was installed by the updater.
    #[serde(default)]
    pub rollback: Option<crate::release_update::RollbackTarget>,
    /// The standby the old server started to keep the panes during the
    /// trial, when it started one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub standby_pid: Option<u32>,
    /// The old server is about to exec the new release: from here on, a
    /// server answering on the socket is the new one.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub handed_over: bool,
    /// Why the update was rolled back, once it was, or why a new release
    /// that failed was kept because there was nothing to go back to.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
}

impl Record {
    /// A record for an update from `from_version` to `to_version` whose
    /// sessions were saved to `workspace`, if anywhere.
    #[must_use]
    pub fn new(from_version: &str, to_version: &str, workspace: Option<PathBuf>) -> Self {
        Self {
            format: FORMAT,
            from_version: from_version.to_owned(),
            to_version: to_version.to_owned(),
            phase: Phase::Installed,
            trial_deadline_ms: None,
            attempts: 0,
            workspace,
            rollback: None,
            standby_pid: None,
            handed_over: false,
            reason: None,
        }
    }
}

/// How long a new release has, from the hand-over, to be found healthy
/// before the standby rolls it back.
pub const TRIAL_DEADLINE: std::time::Duration = std::time::Duration::from_secs(20);

/// How long after a trial's deadline the restart that started it may still
/// be waiting to report it. A start keeps a finished record until then.
pub const REPORT_GRACE: std::time::Duration = std::time::Duration::from_secs(30);

/// [`TRIAL_DEADLINE`], or `PMUX_TEST_TRIAL_DEADLINE_MS` in a debug build, so
/// tests can prove a hung trial is rolled back without waiting 20 s.
#[must_use]
pub fn trial_deadline() -> std::time::Duration {
    #[cfg(debug_assertions)]
    if let Some(ms) = std::env::var("PMUX_TEST_TRIAL_DEADLINE_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
    {
        return std::time::Duration::from_millis(ms);
    }
    TRIAL_DEADLINE
}

/// Milliseconds since the Unix epoch, for [`Record::trial_deadline_ms`].
#[must_use]
pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |since| {
            u64::try_from(since.as_millis()).unwrap_or(u64::MAX)
        })
}

/// What a start found on disk.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Loaded {
    Missing,
    Record(Record),
    /// The record could not be read, or is in another format. It is left in
    /// place and never acted on.
    Unreadable(String),
}

/// `{stem}.update-pending.json` beside the control socket.
#[must_use]
pub fn path(socket: &Path) -> PathBuf {
    let mut file = socket.file_stem().map_or_else(
        || std::ffi::OsString::from("prism"),
        std::ffi::OsStr::to_os_string,
    );
    file.push(SUFFIX);
    match socket.parent() {
        Some(dir) => dir.join(file),
        None => PathBuf::from(file),
    }
}

/// Read the record for the server on `socket`.
#[must_use]
pub fn load(socket: &Path) -> Loaded {
    load_file(&path(socket))
}

fn load_file(path: &Path) -> Loaded {
    let path = path.to_path_buf();
    let bytes = match fs::read(&path) {
        Ok(bytes) => bytes,
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Loaded::Missing,
        Err(error) => return Loaded::Unreadable(format!("read {}: {error}", path.display())),
    };
    #[derive(Deserialize)]
    struct Format {
        format: u32,
    }
    match serde_json::from_slice::<Format>(&bytes) {
        Ok(Format { format: FORMAT }) => {}
        Ok(Format { format }) => {
            return Loaded::Unreadable(format!(
                "{} is in format {format}; this pmux reads format {FORMAT}",
                path.display()
            ))
        }
        Err(error) => return Loaded::Unreadable(format!("{}: {error}", path.display())),
    }
    match serde_json::from_slice(&bytes) {
        Ok(record) => Loaded::Record(record),
        Err(error) => Loaded::Unreadable(format!("{}: {error}", path.display())),
    }
}

/// A record in `dir`, the directory of the control sockets, whose trial is
/// still running at `now_ms`: it has not passed its deadline. A trial past
/// its deadline is for the next start to decide and does not count.
#[must_use]
pub fn live_trial_in(dir: &Path, now_ms: u64) -> Option<Record> {
    fs::read_dir(dir)
        .ok()?
        .filter_map(Result::ok)
        .filter(|entry| entry.file_name().to_string_lossy().ends_with(SUFFIX))
        .find_map(|entry| match load_file(&entry.path()) {
            Loaded::Record(record)
                if record.phase == Phase::Trial
                    && record
                        .trial_deadline_ms
                        .is_some_and(|deadline| now_ms < deadline) =>
            {
                Some(record)
            }
            _ => None,
        })
}

/// What a start that found the instance lock held does about the update
/// record it found.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum WhileHeld {
    /// A trial is running and its standby holds the lock: wait for it.
    WaitForTrial,
    /// The trial just ended and a server holds the lock: stand aside once it
    /// answers, and wait until then.
    StandAside,
    /// No update explains the held lock.
    NoUpdate,
}

/// What a start that found the lock held does about `found` at `now_ms`.
/// Both waits end [`REPORT_GRACE`] after the trial's deadline, so a standby
/// that never finishes cannot keep a start waiting.
#[must_use]
pub fn while_held(found: &Loaded, now_ms: u64) -> WhileHeld {
    let Loaded::Record(record) = found else {
        return WhileHeld::NoUpdate;
    };
    let grace = u64::try_from(REPORT_GRACE.as_millis()).unwrap_or(u64::MAX);
    let current = record
        .trial_deadline_ms
        .is_some_and(|deadline| now_ms <= deadline.saturating_add(grace));
    match record.phase {
        Phase::Trial if current => WhileHeld::WaitForTrial,
        Phase::Committed | Phase::RolledBack if current => WhileHeld::StandAside,
        _ => WhileHeld::NoUpdate,
    }
}

/// Write `record` durably for the server on `socket`.
pub fn write(socket: &Path, record: &Record) -> Result<()> {
    let path = path(socket);
    let dir = path
        .parent()
        .filter(|dir| !dir.as_os_str().is_empty())
        .unwrap_or_else(|| Path::new("."));
    let mut bytes = serde_json::to_vec_pretty(record).context("serialize the update record")?;
    bytes.push(b'\n');
    let name = path
        .file_name()
        .map_or_else(Default::default, |name| name.to_string_lossy());
    let temporary = dir.join(format!(
        ".{name}.{}.{}.tmp",
        std::process::id(),
        WRITE_ID.fetch_add(1, Ordering::Relaxed)
    ));
    let result = (|| -> Result<()> {
        let mut file = crate::private_fs::open(
            &temporary,
            fs::OpenOptions::new().write(true).create_new(true),
        )
        .with_context(|| format!("write {}", temporary.display()))?;
        file.write_all(&bytes)
            .with_context(|| format!("write {}", temporary.display()))?;
        file.sync_all()
            .with_context(|| format!("sync {}", temporary.display()))?;
        drop(file);
        crate::platform::replace_file(&temporary, &path)
            .with_context(|| format!("replace {}", path.display()))?;
        crate::platform::sync_directory(dir)
            .with_context(|| format!("sync directory {}", dir.display()))
    })();
    if result.is_err() {
        let _ = fs::remove_file(&temporary);
    }
    result
}

/// Delete the record for the server on `socket`, durably. A missing record
/// is not an error.
pub fn remove(socket: &Path) -> Result<()> {
    let path = path(socket);
    match fs::remove_file(&path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
        Err(error) => return Err(error).with_context(|| format!("remove {}", path.display())),
    }
    if let Some(dir) = path.parent().filter(|dir| !dir.as_os_str().is_empty()) {
        crate::platform::sync_directory(dir)
            .with_context(|| format!("sync directory {}", dir.display()))?;
    }
    Ok(())
}

/// The server start that reads the record.
#[derive(Debug, Clone, Copy)]
pub struct Start<'a> {
    /// The version of the starting server.
    pub version: &'a str,
    /// Whether it took the running panes over from another server, as a live
    /// update does, rather than starting fresh.
    pub adopted: bool,
    /// The time of the start, in milliseconds since the Unix epoch.
    pub now_ms: u64,
}

/// What a start does with the record it found.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Decision {
    /// No update in flight.
    Normal,
    /// The update stopped before the running server was touched: drop the
    /// record. The new release stays installed for the next update.
    Discard,
    /// The update finished (`committed` or `rolled_back`) and the updater did
    /// not get to delete the record: drop it.
    Clear,
    /// The update finished so recently that the restart which started it may
    /// still be waiting to report it: leave the record for it.
    Reporting,
    /// This server is the new release taking over in a trial: it commits when
    /// healthy.
    Trial,
    /// The trial was cut off with no server left (the machine stopped, or the
    /// user logged out) and this is the new release starting fresh: try it
    /// once more, restoring from the saved workspace.
    Retry,
    /// The new release was already retried, and is starting fresh again: go
    /// back to the previous release and restore the saved workspace there
    /// (see [`roll_back_at_start`]).
    RollBack,
    /// This server is the previous release after a trial: the update was
    /// rolled back.
    RolledBack,
    /// The record cannot be acted on safely (unreadable, another format, or
    /// for versions other than this one): leave it and say why.
    Keep(String),
}

/// Decide what the start in `start` does with what it `found`.
#[must_use]
pub fn decide(found: &Loaded, start: Start<'_>) -> Decision {
    let record = match found {
        Loaded::Missing => return Decision::Normal,
        Loaded::Unreadable(why) => return Decision::Keep(why.clone()),
        Loaded::Record(record) => record,
    };
    match record.phase {
        Phase::Installed => Decision::Discard,
        Phase::Committed | Phase::RolledBack => {
            let grace = u64::try_from(REPORT_GRACE.as_millis()).unwrap_or(u64::MAX);
            match record.trial_deadline_ms {
                Some(deadline) if start.now_ms <= deadline.saturating_add(grace) => {
                    Decision::Reporting
                }
                _ => Decision::Clear,
            }
        }
        Phase::Trial if start.version == record.to_version => {
            if start.adopted {
                Decision::Trial
            } else if record.attempts == 0 {
                Decision::Retry
            } else {
                Decision::RollBack
            }
        }
        Phase::Trial if start.version == record.from_version => Decision::RolledBack,
        Phase::Trial => Decision::Keep(format!(
            "an update from {} to {} is in trial, and this server is {}",
            record.from_version, record.to_version, start.version
        )),
    }
}

impl std::fmt::Display for Decision {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Normal => write!(f, "no update in flight"),
            Self::Discard => write!(
                f,
                "an update stopped before the server was touched; its record was dropped"
            ),
            Self::Clear => write!(f, "a finished update's record was dropped"),
            Self::Reporting => write!(
                f,
                "an update just finished; its record is kept for the restart to report"
            ),
            Self::Trial => write!(f, "this server is the new release in trial"),
            Self::Retry => write!(
                f,
                "an update's trial was cut off; this start is its one retry"
            ),
            Self::RollBack => write!(
                f,
                "the new release was already retried; the update is rolled back"
            ),
            Self::RolledBack => write!(f, "the previous release is serving again (record kept)"),
            Self::Keep(why) => write!(f, "the update record was left as it is: {why}"),
        }
    }
}

/// What a trial can fall back on, for the log.
#[must_use]
pub fn protection(record: &Record) -> String {
    match &record.rollback {
        Some(target) => format!(
            "it can go back to the installed {} ({})",
            target.version, target.check
        ),
        None => "protection is limited: no installed release was kept to go back to".into(),
    }
}

/// The workspace the updater saved before the hand-over, named by the
/// record for the server on `socket`: what a [`Decision::Retry`] restores.
pub fn frozen_workspace(socket: &Path) -> Result<Option<crate::workspace::Workspace>> {
    let Loaded::Record(record) = load(socket) else {
        return Ok(None);
    };
    let Some(path) = record.workspace else {
        return Ok(None);
    };
    crate::workspace::load_from(&path)
        .with_context(|| format!("read the saved workspace {}", path.display()))
}

/// What a start of the new release does on [`Decision::RollBack`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum StartRollback {
    /// Start this `pmuxd` of the previous release in place of this server.
    /// It was checked again and put back as the installed release, the
    /// workspace saved before the update is the one it restores, and the
    /// record says rolled back.
    Previous(PathBuf),
    /// There is nothing to go back to: this release starts once more from
    /// the workspace saved before the update. The record ends with this
    /// reason, so the start is never retried.
    KeepThis(String),
}

/// Go back to the previous release at a start of the new release that
/// failed its trial and its one retry: put the workspace saved before the
/// update in place, check the kept installation again and put it back, and
/// record the rollback. When any of it cannot be done, the record ends with
/// the reason instead ([`keep_at_start`]).
pub fn roll_back_at_start(socket: &Path, now_ms: u64) -> Result<StartRollback> {
    let Loaded::Record(mut record) = load(socket) else {
        bail!("the update record cannot be read");
    };
    let previous = (|| {
        let target = record.rollback.as_ref().ok_or_else(|| {
            "this pmux was not installed by pmux update, so no release was kept to go back to"
                .to_owned()
        })?;
        if let Some(saved) = &record.workspace {
            crate::workspace::put_in_place(socket, saved).map_err(|error| {
                format!(
                    "the workspace saved before the update could not be put in place: {error:#}"
                )
            })?;
        }
        crate::release_update::put_back(target).map(|binary| (binary, target.version.clone()))
    })();
    let (binary, version) = match previous {
        Ok(found) => found,
        Err(why) => return keep_at_start(socket, &why, now_ms).map(StartRollback::KeepThis),
    };
    record.phase = Phase::RolledBack;
    record.reason = Some(format!(
        "the new release stopped twice before it was found healthy, so {version} was started again from the workspace saved before the update"
    ));
    // A start reports the rollback from now, not from the trial's deadline.
    record.trial_deadline_ms = Some(now_ms);
    record.standby_pid = None;
    write(socket, &record)?;
    Ok(StartRollback::Previous(binary))
}

/// End the record of an update whose new release failed its trial and its
/// one retry and cannot be rolled back, for `why`: the release is kept, and
/// the reason says it was started once more and is never retried. Returns
/// the reason.
pub fn keep_at_start(socket: &Path, why: &str, now_ms: u64) -> Result<String> {
    let Loaded::Record(mut record) = load(socket) else {
        bail!("the update record cannot be read");
    };
    let reason = format!(
        "the new release {} stopped twice before it was found healthy and could not be rolled back: {why}. It was started once more from the workspace saved before the update and is not retried again",
        record.to_version
    );
    record.phase = Phase::Committed;
    record.reason = Some(reason.clone());
    record.trial_deadline_ms = Some(now_ms);
    record.standby_pid = None;
    write(socket, &record)?;
    Ok(reason)
}

/// Read the record at a server start, act on what this release acts on, and
/// return what was decided.
///
/// A start drops the record on [`Decision::Discard`] and [`Decision::Clear`],
/// and on [`Decision::Retry`] counts the attempt durably before it goes on,
/// so a second cut-off start rolls back instead of retrying again. The retry
/// is a trial of its own, with no standby, and commits when healthy. Every
/// other decision leaves the record as it is.
pub fn on_start(socket: &Path, start: Start<'_>) -> Result<Decision> {
    let found = load(socket);
    let decision = decide(&found, start);
    match (&decision, found) {
        (Decision::Discard | Decision::Clear, _) => remove(socket)?,
        (Decision::Retry, Loaded::Record(mut record)) => {
            record.attempts += 1;
            // The cut-off trial's standby went with it: its pid may belong
            // to another process now, so it is never signalled. The retry
            // has a deadline of its own.
            record.standby_pid = None;
            let deadline = u64::try_from(trial_deadline().as_millis()).unwrap_or(u64::MAX);
            record.trial_deadline_ms = Some(start.now_ms.saturating_add(deadline));
            write(socket, &record)?;
        }
        _ => {}
    }
    Ok(decision)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn scratch(name: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "pmux-update-record-{name}-{}-{}",
            std::process::id(),
            WRITE_ID.fetch_add(1, Ordering::Relaxed)
        ));
        let _ = fs::remove_dir_all(&dir);
        fs::create_dir_all(&dir).unwrap();
        dir
    }

    /// A start long after the test record's deadline of 1 000 ms.
    const LATE: u64 = 1_000_000;

    fn record(phase: Phase, attempts: u32) -> Record {
        Record {
            phase,
            attempts,
            trial_deadline_ms: Some(1_000),
            ..Record::new(
                "0.3.89",
                "0.3.90",
                Some(PathBuf::from("/saved/update-workspace.json")),
            )
        }
    }

    #[test]
    fn the_record_sits_beside_the_socket_under_its_stem() {
        assert_eq!(
            path(Path::new("/run/pmux/work.sock")),
            PathBuf::from("/run/pmux/work.update-pending.json")
        );
        assert_eq!(
            path(Path::new("prism.sock")),
            PathBuf::from("prism.update-pending.json")
        );
    }

    #[test]
    fn a_written_record_reads_back_and_each_write_replaces_it_whole() {
        let dir = scratch("round-trip");
        let socket = dir.join("work.sock");
        assert_eq!(load(&socket), Loaded::Missing);
        let mut written = record(Phase::Installed, 0);
        write(&socket, &written).unwrap();
        assert_eq!(load(&socket), Loaded::Record(written.clone()));
        written.phase = Phase::Trial;
        written.attempts = 1;
        write(&socket, &written).unwrap();
        assert_eq!(load(&socket), Loaded::Record(written));
        // Only the record is left: no temporary file survives a write.
        let names: Vec<_> = fs::read_dir(&dir)
            .unwrap()
            .map(|entry| entry.unwrap().file_name())
            .collect();
        assert_eq!(
            names,
            vec![std::ffi::OsString::from("work.update-pending.json")]
        );
        remove(&socket).unwrap();
        assert_eq!(load(&socket), Loaded::Missing);
        // Removing a record that is gone is fine.
        remove(&socket).unwrap();
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_record_that_cannot_be_read_is_kept_and_never_acted_on() {
        let dir = scratch("unreadable");
        let socket = dir.join("work.sock");
        let start = Start {
            version: "0.3.90",
            adopted: false,
            now_ms: LATE,
        };
        for (bytes, why) in [
            (b"{ not json".to_vec(), "work.update-pending.json"),
            (
                br#"{"format":2,"phase":"trial"}"#.to_vec(),
                "in format 2; this pmux reads format 1",
            ),
            (br#"{"format":1,"phase":"trial"}"#.to_vec(), "missing field"),
        ] {
            fs::write(path(&socket), &bytes).unwrap();
            let Decision::Keep(reason) = decide(&load(&socket), start) else {
                panic!("acted on {}", String::from_utf8_lossy(&bytes));
            };
            assert!(reason.contains(why), "{reason}");
        }
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn each_start_decides_from_the_phase_the_attempts_and_its_own_version() {
        let new = Start {
            version: "0.3.90",
            adopted: false,
            now_ms: LATE,
        };
        let new_adopted = Start {
            version: "0.3.90",
            adopted: true,
            now_ms: LATE,
        };
        let previous = Start {
            version: "0.3.89",
            adopted: false,
            now_ms: LATE,
        };
        let previous_adopted = Start {
            version: "0.3.89",
            adopted: true,
            now_ms: LATE,
        };
        let other = Start {
            version: "0.4.0",
            adopted: false,
            now_ms: LATE,
        };
        let found = |phase, attempts| Loaded::Record(record(phase, attempts));
        let table = [
            // No update in flight.
            (Loaded::Missing, new, Decision::Normal),
            (Loaded::Missing, new_adopted, Decision::Normal),
            // Stopped before the server was touched, whoever starts.
            (found(Phase::Installed, 0), new, Decision::Discard),
            (found(Phase::Installed, 0), previous, Decision::Discard),
            (found(Phase::Installed, 0), new_adopted, Decision::Discard),
            // Finished, and the updater did not get to delete the record.
            (found(Phase::Committed, 0), new, Decision::Clear),
            (found(Phase::RolledBack, 0), previous, Decision::Clear),
            // The new release taking the panes over is the trial.
            (found(Phase::Trial, 0), new_adopted, Decision::Trial),
            (found(Phase::Trial, 1), new_adopted, Decision::Trial),
            // Cut off with no server left (the machine stopped): the new
            // release gets one more try from the snapshot, then rolls back.
            (found(Phase::Trial, 0), new, Decision::Retry),
            (found(Phase::Trial, 1), new, Decision::RollBack),
            (found(Phase::Trial, 3), new, Decision::RollBack),
            // The previous release is serving again.
            (found(Phase::Trial, 0), previous, Decision::RolledBack),
            (
                found(Phase::Trial, 1),
                previous_adopted,
                Decision::RolledBack,
            ),
        ];
        for (found, start, expected) in table {
            assert_eq!(decide(&found, start), expected, "{found:?} at {start:?}");
        }
        // A third version never acts on another update's trial.
        let Decision::Keep(reason) = decide(&found(Phase::Trial, 0), other) else {
            panic!("a third version acted on the trial");
        };
        assert!(reason.contains("from 0.3.89 to 0.3.90"), "{reason}");
        assert!(reason.contains("this server is 0.4.0"), "{reason}");
    }

    #[test]
    fn a_start_drops_finished_records_and_leaves_the_rest() {
        let dir = scratch("on-start");
        let socket = dir.join("work.sock");
        let fresh = Start {
            version: "0.3.90",
            adopted: false,
            now_ms: LATE,
        };
        for (phase, start, expected, kept) in [
            (Phase::Installed, fresh, Decision::Discard, false),
            (Phase::Committed, fresh, Decision::Clear, false),
            (Phase::RolledBack, fresh, Decision::Clear, false),
            (
                Phase::Trial,
                Start {
                    version: "0.3.90",
                    adopted: true,
                    now_ms: LATE,
                },
                Decision::Trial,
                true,
            ),
            (
                Phase::Trial,
                Start {
                    version: "0.3.89",
                    adopted: false,
                    now_ms: LATE,
                },
                Decision::RolledBack,
                true,
            ),
        ] {
            let written = record(phase, 0);
            write(&socket, &written).unwrap();
            assert_eq!(on_start(&socket, start).unwrap(), expected, "{phase:?}");
            let after = load(&socket);
            if kept {
                assert_eq!(after, Loaded::Record(written), "{phase:?}");
            } else {
                assert_eq!(after, Loaded::Missing, "{phase:?}");
            }
        }
        // No record: nothing is written.
        remove(&socket).unwrap();
        assert_eq!(on_start(&socket, fresh).unwrap(), Decision::Normal);
        assert_eq!(load(&socket), Loaded::Missing);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_trial_cut_off_twice_retries_once_then_rolls_back() {
        // The machine stopped during the trial, so no server is left, and
        // the new release starts fresh. The first start retries and counts
        // it before going on; a second cut-off start rolls back.
        let dir = scratch("cut-off");
        let socket = dir.join("work.sock");
        write(
            &socket,
            &Record {
                standby_pid: Some(4242),
                ..record(Phase::Trial, 0)
            },
        )
        .unwrap();
        let fresh = Start {
            version: "0.3.90",
            adopted: false,
            now_ms: LATE,
        };
        assert_eq!(on_start(&socket, fresh).unwrap(), Decision::Retry);
        let Loaded::Record(after_retry) = load(&socket) else {
            panic!("the retry dropped the record");
        };
        assert_eq!(after_retry.attempts, 1);
        assert_eq!(after_retry.phase, Phase::Trial);
        // The cut-off trial's standby is not this retry's, and the retry has
        // its own deadline, counted from this start.
        assert_eq!(after_retry.standby_pid, None);
        let deadline = u64::try_from(trial_deadline().as_millis()).unwrap();
        assert_eq!(after_retry.trial_deadline_ms, Some(LATE + deadline));
        assert_eq!(on_start(&socket, fresh).unwrap(), Decision::RollBack);
        assert_eq!(on_start(&socket, fresh).unwrap(), Decision::RollBack);
        // Rolling back is not done here, so the record stays for it.
        assert_eq!(load(&socket), Loaded::Record(after_retry));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_rollback_at_start_with_nothing_to_go_back_to_ends_the_update_once() {
        // The trial and its retry were cut off, and this pmux was not
        // installed by the updater, so no release was kept to go back to.
        let dir = scratch("nothing-kept");
        let socket = dir.join("work.sock");
        write(
            &socket,
            &Record {
                standby_pid: Some(4242),
                ..record(Phase::Trial, 1)
            },
        )
        .unwrap();
        let fresh = Start {
            version: "0.3.90",
            adopted: false,
            now_ms: LATE,
        };
        assert_eq!(on_start(&socket, fresh).unwrap(), Decision::RollBack);
        let StartRollback::KeepThis(reason) = roll_back_at_start(&socket, LATE).unwrap() else {
            panic!("there was nothing to go back to");
        };
        assert!(reason.contains("not installed by pmux update"), "{reason}");
        assert!(reason.contains("is not retried again"), "{reason}");
        let Loaded::Record(ended) = load(&socket) else {
            panic!("the record went away");
        };
        assert_eq!(ended.phase, Phase::Committed);
        assert_eq!(ended.reason.as_deref(), Some(reason.as_str()));
        assert_eq!(ended.standby_pid, None);
        // Later starts report the outcome, then drop it: never another retry
        // or rollback.
        assert_eq!(on_start(&socket, fresh).unwrap(), Decision::Reporting);
        let grace = u64::try_from(REPORT_GRACE.as_millis()).unwrap();
        let later = Start {
            now_ms: LATE + grace + 1,
            ..fresh
        };
        assert_eq!(on_start(&socket, later).unwrap(), Decision::Clear);
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn only_a_trial_before_its_deadline_counts_as_running() {
        let dir = scratch("live-trial");
        assert_eq!(live_trial_in(&dir, 500), None);
        let socket = dir.join("work.sock");
        // Phases other than trial never count.
        write(&socket, &record(Phase::Committed, 0)).unwrap();
        assert_eq!(live_trial_in(&dir, 500), None);
        // The trial's deadline is 1000 ms.
        write(&socket, &record(Phase::Trial, 0)).unwrap();
        assert_eq!(live_trial_in(&dir, 500), Some(record(Phase::Trial, 0)));
        assert_eq!(live_trial_in(&dir, 1_000), None);
        // A trial without a deadline is not running.
        let mut open_ended = record(Phase::Trial, 0);
        open_ended.trial_deadline_ms = None;
        write(&socket, &open_ended).unwrap();
        assert_eq!(live_trial_in(&dir, 500), None);
        // Another instance's record beside it counts too.
        write(&dir.join("pmux-other.sock"), &record(Phase::Trial, 1)).unwrap();
        assert_eq!(live_trial_in(&dir, 500), Some(record(Phase::Trial, 1)));
        fs::remove_dir_all(dir).unwrap();
    }

    #[test]
    fn a_start_that_finds_the_lock_held_waits_only_for_a_current_update() {
        // The trial's deadline is at 1 000 ms; both waits end the report
        // grace after it.
        let grace = u64::try_from(REPORT_GRACE.as_millis()).unwrap();
        let found = |phase| Loaded::Record(record(phase, 0));
        for now in [0, 1_000, 1_000 + grace] {
            assert_eq!(
                while_held(&found(Phase::Trial), now),
                WhileHeld::WaitForTrial,
                "{now}"
            );
            for phase in [Phase::Committed, Phase::RolledBack] {
                assert_eq!(
                    while_held(&found(phase), now),
                    WhileHeld::StandAside,
                    "{phase:?} at {now}"
                );
            }
        }
        for phase in [
            Phase::Trial,
            Phase::Committed,
            Phase::RolledBack,
            Phase::Installed,
        ] {
            assert_eq!(
                while_held(&found(phase), 1_001 + grace),
                WhileHeld::NoUpdate,
                "{phase:?}"
            );
        }
        // An installed release has not touched the server holding the lock.
        assert_eq!(while_held(&found(Phase::Installed), 0), WhileHeld::NoUpdate);
        // A record with no deadline was never handed over.
        let undated = Loaded::Record(Record {
            trial_deadline_ms: None,
            ..record(Phase::Trial, 0)
        });
        assert_eq!(while_held(&undated, 0), WhileHeld::NoUpdate);
        assert_eq!(while_held(&Loaded::Missing, 0), WhileHeld::NoUpdate);
        assert_eq!(
            while_held(&Loaded::Unreadable("format 9".into()), 0),
            WhileHeld::NoUpdate
        );
    }

    #[test]
    fn a_finished_record_is_kept_while_its_restart_may_still_report_it() {
        // The trial's deadline is at 1 000 ms; the restart that started it
        // waits up to the report grace after that for the outcome.
        let grace = u64::try_from(REPORT_GRACE.as_millis()).unwrap();
        let at = |now_ms| Start {
            version: "0.3.89",
            adopted: true,
            now_ms,
        };
        for phase in [Phase::Committed, Phase::RolledBack] {
            let found = Loaded::Record(record(phase, 0));
            assert_eq!(decide(&found, at(900)), Decision::Reporting, "{phase:?}");
            assert_eq!(
                decide(&found, at(1_000 + grace)),
                Decision::Reporting,
                "{phase:?}"
            );
            assert_eq!(
                decide(&found, at(1_001 + grace)),
                Decision::Clear,
                "{phase:?}"
            );
        }
        // A finished record without a deadline has no restart waiting on it.
        let undated = Loaded::Record(Record {
            trial_deadline_ms: None,
            ..record(Phase::RolledBack, 0)
        });
        assert_eq!(decide(&undated, at(0)), Decision::Clear);
        // The start keeps the record it is leaving for the restart.
        let dir = scratch("reporting");
        let socket = dir.join("work.sock");
        let written = record(Phase::RolledBack, 0);
        write(&socket, &written).unwrap();
        assert_eq!(on_start(&socket, at(1_500)).unwrap(), Decision::Reporting);
        assert_eq!(load(&socket), Loaded::Record(written));
        fs::remove_dir_all(dir).unwrap();
    }
}
