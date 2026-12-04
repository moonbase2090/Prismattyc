//! Background release checks and install commands for the macOS app menu.

use std::process::{Output, Stdio};
use std::thread;

use anyhow::{ensure, Context, Result};
use serde::Deserialize;
use winit::event_loop::EventLoopProxy;

use crate::{find_mux_bin, UserAction};

#[derive(Debug)]
pub(super) struct InstallResult {
    pub notice: String,
}

#[derive(Deserialize)]
struct InstallReport {
    status: String,
    version: Option<String>,
    message: Option<String>,
}

#[derive(Deserialize)]
struct RestartReport {
    components: Vec<RestartComponent>,
}

#[derive(Deserialize)]
struct RestartComponent {
    component: String,
    status: String,
}

pub(super) fn start_install(proxy: EventLoopProxy<UserAction>, rollback: bool) {
    thread::spawn(move || {
        let result = install_release(rollback).map_err(|error| format!("{error:#}"));
        let _ = proxy.send_event(UserAction::UpdateInstallFinished { rollback, result });
    });
}

fn install_release(rollback: bool) -> Result<InstallResult> {
    let pmux = find_mux_bin();
    // The menu path never stops sessions, but the app restarts afterwards, so
    // keep a restorable record. A failed save is reported, not fatal: the
    // rollback itself leaves sessions running.
    let snapshot = rollback.then(|| save_snapshot(&pmux));
    let output = run(
        &pmux,
        if rollback {
            &["update", "--rollback", "--json"]
        } else {
            &["update", "--json"]
        },
    )?;
    ensure!(output.status.success(), "{}", command_error(&output));
    let report: InstallReport =
        serde_json::from_slice(&output.stdout).context("parse pmux update result")?;
    ensure!(
        matches!(report.status.as_str(), "installed" | "rolled_back"),
        "pmux update returned unexpected status {:?}",
        report.status
    );
    let daemon = restart_daemon(&pmux);
    let operation = if rollback { "rolled back" } else { "updated" };
    let version = report.version.as_deref().unwrap_or("the installed version");
    let message = report.message.unwrap_or_default();
    let message = if message.is_empty() {
        String::new()
    } else {
        format!(" {message}")
    };
    Ok(InstallResult {
        notice: format!(
            "Prismattyc {operation} to {version}.{message} {daemon}{}",
            snapshot.map(|s| format!(" {s}")).unwrap_or_default()
        ),
    })
}

/// Saves a session configuration before an app-replacing step and describes
/// the outcome for the result message.
fn save_snapshot(pmux: &std::path::Path) -> String {
    let saved = crate::update_flow::snapshot_path("rollback").and_then(|file| {
        crate::update_flow::run(pmux, &["session-config", "save", &file.to_string_lossy()])?;
        Ok(file)
    });
    match saved {
        Ok(file) => format!("Session configuration saved at {}.", file.display()),
        Err(error) => format!("No session configuration was saved: {error:#}."),
    }
}

fn restart_daemon(pmux: &std::path::Path) -> String {
    let Ok(output) = run(pmux, &["restart", "--daemon", "--json"]) else {
        return ensure_daemon(pmux);
    };
    if output.status.success() {
        if let Some(message) = daemon_report_message(&output.stdout) {
            return message;
        }
        return "The pmux daemon restart finished.".into();
    }
    ensure_daemon(pmux)
}

/// The result line for a `pmux restart --json` report. A hand-over that fell
/// back reports the skipped hand-over first and the restart last, so the
/// last daemon entry is the outcome.
fn daemon_report_message(stdout: &[u8]) -> Option<String> {
    let report = serde_json::from_slice::<RestartReport>(stdout).ok()?;
    let daemon = report
        .components
        .iter()
        .rev()
        .find(|component| component.component == "daemon")?;
    Some(daemon_message(&daemon.status))
}

/// The result line for the daemon's final restart status.
fn daemon_message(status: &str) -> String {
    match status {
        "updated_live" => {
            "The pmux server moved to the new version; running sessions kept running.".into()
        }
        "restarted" => "The pmux daemon restarted on the new version.".into(),
        "deferred" => {
            "The pmux sessions could not be moved or restored, so their daemon was left running."
                .into()
        }
        "failed" => {
            "The pmux daemon did not come back. Run pmux up --restore-workspace to bring the saved sessions back."
                .into()
        }
        _ => format!("The pmux daemon reported status {status}."),
    }
}

fn ensure_daemon(pmux: &std::path::Path) -> String {
    let Ok(output) = run(pmux, &["up"]) else {
        return "The pmux daemon will start when the next session opens.".into();
    };
    if output.status.success() {
        "The pmux daemon is running.".into()
    } else {
        "The pmux daemon could not be started; pmux sessions were left untouched.".into()
    }
}

fn run(pmux: &std::path::Path, args: &[&str]) -> Result<Output> {
    prismattyc_process::spawn(
        prismattyc_process::capture_command(pmux)
            .args(args)
            .stdin(Stdio::null()),
    )
    .and_then(std::process::Child::wait_with_output)
    .with_context(|| format!("run {} {}", pmux.display(), args.join(" ")))
}

fn command_error(output: &Output) -> String {
    let stderr = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if stderr.is_empty() {
        String::from_utf8_lossy(&output.stdout).trim().to_string()
    } else {
        stderr
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_result_names_the_final_daemon_outcome_after_a_fallback() {
        let live = br#"{"status":"restart_results","components":[{"component":"daemon","status":"updated_live","version":"0.4.0"},{"component":"sessions","status":"kept","kept":["work"],"restored":[],"failed":[]}]}"#;
        assert_eq!(
            daemon_report_message(live).unwrap(),
            "The pmux server moved to the new version; running sessions kept running."
        );
        let fallback = br#"{"status":"restart_results","components":[{"component":"daemon","status":"live_update_skipped","detail":"refused"},{"component":"daemon","status":"restarted"}]}"#;
        assert_eq!(
            daemon_report_message(fallback).unwrap(),
            "The pmux daemon restarted on the new version."
        );
        let failed = br#"{"status":"restart_results","components":[{"component":"daemon","status":"live_update_failed","detail":"x"},{"component":"daemon","status":"failed","detail":"y"}]}"#;
        assert!(daemon_report_message(failed)
            .unwrap()
            .contains("pmux up --restore-workspace"));
    }
}
