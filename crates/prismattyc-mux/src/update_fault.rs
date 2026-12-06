//! Faults a debug build can inject into a live update, so tests can prove
//! that a failed trial is rolled back with the panes kept.
//!
//! Faults are named, comma-separated, by `PMUX_TEST_UPDATE_FAULT`, and act
//! only while the update record is in `trial`: the server before the
//! update, and the previous release after a rollback, run normally with the
//! same environment. Release builds never read it.

use std::path::Path;

/// The environment variable naming the faults.
pub const VAR: &str = "PMUX_TEST_UPDATE_FAULT";

/// A way for the trial of a live update to fail.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Fault {
    /// The old server's exec of the new release fails.
    ExecFails,
    /// The new server is killed as it starts, before it adopts the panes.
    KillAtStart,
    /// The new server rejects the hand-over record and exits.
    RefuseRecord,
    /// The new server is killed after it adopted the panes, before it
    /// commits.
    KillAfterAdopt,
    /// The new server adopts the panes and then never answers.
    HangAfterAdopt,
    /// The new server commits but does not wake the standby.
    DropCommitSignal,
    /// One binary of the installation to go back to changes during the
    /// trial, so it fails its check when the rollback comes.
    TamperTarget,
    /// The old server starts no standby, as a release from before the
    /// standby does.
    NoStandby,
}

impl Fault {
    fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "exec-fails" => Self::ExecFails,
            "kill-at-start" => Self::KillAtStart,
            "refuse-record" => Self::RefuseRecord,
            "kill-after-adopt" => Self::KillAfterAdopt,
            "hang-after-adopt" => Self::HangAfterAdopt,
            "drop-commit-signal" => Self::DropCommitSignal,
            "tamper-target" => Self::TamperTarget,
            "no-standby" => Self::NoStandby,
            _ => return None,
        })
    }
}

/// The faults to inject into the trial of the update of the server on
/// `socket`: those a debug build was asked for, while that update is in
/// trial.
#[must_use]
pub fn in_trial(socket: &Path) -> Vec<Fault> {
    #[cfg(debug_assertions)]
    {
        use crate::update_record::{load, Loaded, Phase};
        let Ok(names) = std::env::var(VAR) else {
            return Vec::new();
        };
        match load(socket) {
            Loaded::Record(record) if record.phase == Phase::Trial => names
                .split(',')
                .filter_map(|name| Fault::parse(name.trim()))
                .collect(),
            _ => Vec::new(),
        }
    }
    #[cfg(not(debug_assertions))]
    {
        let _ = (socket, Fault::parse);
        Vec::new()
    }
}

/// End this process at once, as a crash would: no clean-up and no save.
#[cfg(unix)]
pub fn crash() -> ! {
    // SAFETY: sending a signal to this process has no memory effects.
    unsafe {
        libc::kill(libc::getpid(), libc::SIGKILL);
    }
    unreachable!("SIGKILL ends the process")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn each_fault_has_a_name_and_unknown_names_inject_nothing() {
        for (name, fault) in [
            ("exec-fails", Fault::ExecFails),
            ("kill-at-start", Fault::KillAtStart),
            ("refuse-record", Fault::RefuseRecord),
            ("kill-after-adopt", Fault::KillAfterAdopt),
            ("hang-after-adopt", Fault::HangAfterAdopt),
            ("drop-commit-signal", Fault::DropCommitSignal),
            ("tamper-target", Fault::TamperTarget),
            ("no-standby", Fault::NoStandby),
        ] {
            assert_eq!(Fault::parse(name), Some(fault), "{name}");
        }
        assert_eq!(Fault::parse("kill"), None);
        assert_eq!(Fault::parse(""), None);
    }
}
