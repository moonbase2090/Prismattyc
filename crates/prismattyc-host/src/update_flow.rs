// SPDX-License-Identifier: MIT
//! One owner for the consent, installation, restart, and restoration flow.
use super::*;
use prismattyc_mux::release_update::progress::{self, Progress};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::io::{BufRead, BufReader, Read};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Duration;
use update_meter::{Meter, Sessions};

/// How often a step without a fraction moves its bar.
const TICK: std::time::Duration = std::time::Duration::from_millis(150);

/// Which confirmation Restart now and the update notice use.
/// The command palette keeps the full review.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub(super) enum ConfirmStyle {
    /// Three choices, with the session list folded.
    #[default]
    Review,
    /// The session list is shown, and Save and restart is the one confirm.
    OneConfirm,
}

#[derive(Clone, Copy, Debug)]
pub(super) enum Action {
    /// Command palette: open the full review.
    Start,
    /// Restart now, or the post-update prompt: one confirm.
    StartOneConfirm,
    SaveAndContinue,
    Continue,
    /// Restart the pmux server after the last session ends.
    RestartWhenIdle,
    /// The session server was down. Install, then start the new server.
    StartAndRetry,
    /// Re-check the server: save it if it is running, otherwise restore.
    SkipAndContinue,
    Cancel,
    Restore,
    KeepSaved,
}

#[derive(Debug, Deserialize, Clone)]
pub(super) struct Plan {
    installed: String,
    available: String,
    update_available: bool,
    sessions: Vec<(u64, String)>,
}

impl Plan {
    /// The version every component runs afterwards: the new release, or the
    /// installed one when there is nothing newer to install. A build newer
    /// than the newest release restarts on itself.
    fn target(&self) -> &str {
        if self.update_available {
            &self.available
        } else {
            &self.installed
        }
    }
}

#[derive(Debug)]
pub(super) enum Event {
    Prepared(Result<Plan, String>),
    /// A stage reported by `pmux update --progress` or `pmux restart
    /// --progress`, or a restart step the app takes itself.
    Progress(Progress),
    /// A check the app makes itself within the current step.
    Doing(&'static str),
    /// Move the bar of a step that has no fraction.
    Tick,
    /// A session server the update would save is not running. Nothing was saved.
    SessionServersDown {
        plan: Plan,
        save: bool,
        views: Vec<restart::WindowState>,
        down: Vec<DownServer>,
        live_only: bool,
    },
    /// The update learned what the restart does with the running sessions.
    Sessions(Sessions),
    /// A restart that skipped the dialog could not hand the sessions to the
    /// new pmux server, so it stopped nothing. Says why.
    HandOffDeferred(String),
    /// The new release did not start, and the restart put the previous one
    /// back with the sessions kept. The text says why and what follows.
    RolledBack {
        text: String,
        /// The release is tried once more when the last session ends.
        try_again: bool,
        /// Set when the sessions were restored from the saved workspace:
        /// the live sessions `(id, name)`, listed by the worker, that the
        /// windows' panes reattach to.
        restored: Option<Vec<(String, String)>>,
    },
    Installed(Result<Box<Resume>, String>),
    Restored(Result<String, String>),
}

#[derive(Debug, Serialize, Deserialize, Clone)]
pub(super) struct Resume {
    notice: String,
    backup: Option<PathBuf>,
    /// Set when the restarted daemon already brought the saved sessions
    /// back. An app from before this field asks before restoring instead.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    restored: Option<Restored>,
    /// Every app window's tabs, size and place when the user chose Save and
    /// restart. Used only when the sessions came back with their IDs.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    views: Vec<restart::WindowState>,
    /// The update's meter, which the relaunched app finishes. An app from
    /// before this field relaunches without it and shows only the notice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    progress: Option<Carried>,
}

/// The progress an update carries into the relaunched app.
#[derive(Debug, Serialize, Deserialize, Clone)]
pub(super) struct Carried {
    installed: String,
    available: Option<String>,
    /// The meter as the app left it, at the relaunch step.
    meter: Option<Meter>,
    /// The last step, which the relaunched app takes: opening its windows.
    open_windows: Progress,
}

impl Carried {
    /// Take the last step and finish the meter; `None` without a meter.
    fn finish(&self) -> Option<Meter> {
        let mut meter = self.meter.clone()?;
        meter.apply(&self.open_windows);
        eprintln!("prismattyc-host: update progress: {}", meter.step_line());
        meter.finish();
        eprintln!("prismattyc-host: update progress: {}", meter.step_line());
        Some(meter)
    }
}

/// Which saved sessions the restarted daemon brought back, by name.
#[derive(Debug, Serialize, Deserialize, Clone, Default, PartialEq)]
pub(super) struct Restored {
    restored: Vec<String>,
    lost: Vec<String>,
    /// The sessions were handed to the new server without stopping
    /// (`updated_live`); they kept running rather than being restored.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    live: bool,
}

/// Whether a `pmux restart --json` report handed the sessions to the new
/// daemon live (`updated_live`) instead of stopping and restarting it.
fn updated_live(report: &str) -> bool {
    serde_json::from_str::<Value>(report).is_ok_and(|value| {
        value["components"].as_array().is_some_and(|components| {
            components.iter().any(|component| {
                component["component"] == "daemon" && component["status"] == "updated_live"
            })
        })
    })
}

/// The result's line about the daemon: a live update kept the sessions
/// running on the new server; the fallback path restarted it.
fn daemon_line(live: bool, version: &str) -> String {
    if live {
        format!(
            "The pmux server moved to {version} without stopping; running sessions kept running."
        )
    } else {
        format!("The daemon restarted on {version}.")
    }
}

impl Restored {
    /// The `sessions` entry of a `pmux restart --json` report, when the
    /// restarted daemon confirmed which sessions it brought back. An
    /// unconfirmed or malformed entry is `None`, so the app asks instead.
    fn from_report(report: &str) -> Option<Self> {
        let value: Value = serde_json::from_str(report).ok()?;
        let entry = value["components"]
            .as_array()?
            .iter()
            .find(|component| component["component"] == "sessions")?;
        // `kept` names the sessions a live update kept running; `failed`
        // replaces `lost`, which older servers still send alone.
        let lost_key = if entry["failed"].is_array() {
            "failed"
        } else {
            "lost"
        };
        if !matches!(
            entry["status"].as_str(),
            Some("kept" | "restored" | "partial")
        ) || !entry["restored"].is_array()
            || !entry[lost_key].is_array()
        {
            return None;
        }
        let names = |key: &str| -> Vec<String> {
            entry[key]
                .as_array()
                .map(|names| {
                    names
                        .iter()
                        .filter_map(|name| name.as_str().map(String::from))
                        .collect()
                })
                .unwrap_or_default()
        };
        let mut restored = names("kept");
        restored.extend(names("restored"));
        Some(Self {
            restored,
            lost: names(lost_key),
            live: updated_live(report),
        })
    }

    fn summary(&self) -> String {
        if self.live {
            return self.live_summary();
        }
        let mut text = match self.restored.len() {
            0 => "No sessions were restored.".to_string(),
            1 => format!(
                "Restored 1 session with its layout and scrollback: {}.",
                self.restored[0]
            ),
            n => format!(
                "Restored {n} sessions with their layouts and scrollback: {}.",
                self.restored.join(", ")
            ),
        };
        if !self.restored.is_empty() {
            text.push_str(" Their programs started again.");
        }
        if !self.lost.is_empty() {
            text.push_str(&format!(
                "\nNot restored: {}. Restore them from the saved configuration.",
                self.lost.join(", ")
            ));
        }
        text
    }

    /// After a live update nothing was restored: the same processes kept
    /// running, with their layouts and scrollback.
    fn live_summary(&self) -> String {
        let mut text = match self.restored.len() {
            0 => "No sessions were running.".to_string(),
            1 => format!(
                "1 session kept running through the update: {}.",
                self.restored[0]
            ),
            n => format!(
                "{n} sessions kept running through the update: {}.",
                self.restored.join(", ")
            ),
        };
        if !self.lost.is_empty() {
            text.push_str(&format!(
                "\nNot running after the update: {}. Restore them from the saved configuration.",
                self.lost.join(", ")
            ));
        }
        text
    }
}

#[derive(Default)]
pub(super) enum Flow {
    #[default]
    Idle,
    Busy,
    Confirm(Plan),
    /// Installing and restarting; the flag stops the meter's ticker.
    Installing(Meter, Arc<AtomicBool>),
    /// Stopped before saving because a session server is not running.
    Preflight {
        plan: Plan,
        save: bool,
        views: Vec<restart::WindowState>,
        live_only: bool,
    },
    Restore(Box<Resume>),
}

/// A restart with `--live-only` did not hand the sessions over and stopped
/// nothing. The app asks before it restarts them another way.
#[derive(Debug)]
struct HandOffDeferred(String);

impl std::fmt::Display for HandOffDeferred {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "the sessions could not move to the new pmux server: {}",
            self.0
        )
    }
}

impl std::error::Error for HandOffDeferred {}

/// Why a `--live-only` restart's report stopped nothing, if it did.
fn hand_off_deferred(report: &str) -> Option<String> {
    let report: Value = serde_json::from_str(report).ok()?;
    report["components"]
        .as_array()?
        .iter()
        .find_map(|component| {
            (component["component"] == "daemon"
                && component["status"] == "deferred"
                && component["live_only"] == true)
                .then(|| {
                    component["detail"]
                        .as_str()
                        .unwrap_or("no reason given")
                        .to_string()
                })
        })
}

/// How long the worker waits for the restored server to list its sessions
/// after a rollback. A server still busy then is left; its panes keep the
/// placeholder, whose Enter reopens them.
const RESTORED_LIST_LIMIT: Duration = Duration::from_secs(10);

/// The restart rolled the update back: the new release did not start, and
/// the previous one serves the same sessions.
#[derive(Debug)]
struct UpdateRolledBack {
    /// The release that did not start.
    release: String,
    /// The restart's one-line notice, with the reason.
    notice: String,
    /// The restart was installing `release` as a new release. A restart of
    /// the installed release has no release to offer again, only the
    /// restart itself.
    installs: bool,
    /// The new server was lost with no standby, so the previous release
    /// restored the sessions from the saved workspace instead of keeping
    /// them running.
    restored: bool,
}

impl std::fmt::Display for UpdateRolledBack {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.notice)
    }
}

impl std::error::Error for UpdateRolledBack {}

/// The rollback a `pmux restart --json` report names, if the restart put
/// the previous release back.
fn update_rolled_back(report: &str, release: &str, installs: bool) -> Option<UpdateRolledBack> {
    let report: Value = serde_json::from_str(report).ok()?;
    report["components"]
        .as_array()?
        .iter()
        .find(|component| {
            component["component"] == "daemon" && component["status"] == "rolled_back"
        })
        .map(|component| UpdateRolledBack {
            release: component["attempted"]
                .as_str()
                .unwrap_or(release)
                .to_string(),
            notice: component["detail"]
                .as_str()
                .map(str::to_string)
                .unwrap_or_else(|| {
                    format!("The update to {release} did not start and was rolled back.")
                }),
            installs,
            restored: component["sessions"] == "restored",
        })
}

/// Remember the rollback, and on the first one ask for the release once
/// more at the next idle restart. Returns the text to show and whether the
/// idle restart was set.
fn after_rollback(
    rolled_back: &UpdateRolledBack,
    record: &Path,
    idle: &Path,
    plugins: impl FnOnce() -> Result<Vec<String>>,
) -> (String, bool) {
    let notice = &rolled_back.notice;
    let next = match crate::update_reoffer::note_rollback(record, &rolled_back.release) {
        Ok(next) => next,
        Err(error) => {
            return (
                format!("{notice}\nIt is not tried again automatically: the rollback could not be recorded ({error})."),
                false,
            )
        }
    };
    if next == crate::update_reoffer::AfterRollback::Hold {
        let how = if rolled_back.installs {
            "it is not offered again automatically. Update and restart still installs it."
        } else {
            "it is not tried again automatically. Restart now still tries it."
        };
        return (
            format!("{notice}\nIt was rolled back before, so {how}"),
            false,
        );
    }
    // The consent the idle restart compares with its fresh check: the new
    // release when there is one, none for a restart of the installed one.
    let armed = plugins().and_then(|plugins| {
        let consent = IdleConsent {
            release: rolled_back.installs.then(|| rolled_back.release.clone()),
            plugins,
        };
        remember_idle_restart(idle, &consent).map_err(anyhow::Error::from)
    });
    match armed {
        Ok(()) => (
            format!("{notice}\nIt is tried once more after the last session ends."),
            true,
        ),
        Err(error) => (
            format!("{notice}\nIt could not be set to try again later: {error:#}"),
            false,
        ),
    }
}

/// A session server the update would save, and why it cannot be saved yet.
#[derive(Clone, Debug)]
pub(super) struct DownServer {
    socket: PathBuf,
    message: String,
}

fn show(app: &mut App, text: &str, actions: &[(&str, Action)]) {
    for host in app.windows.values_mut() {
        space_panel::update_page(host, text, actions);
    }
}

/// Redraw the meter after it changed, while the install is still running.
/// Apply an event that changes the progress meter. Returns whether the
/// meter changed.
fn meter_event(meter: &mut Meter, event: &Event) -> bool {
    match event {
        Event::Progress(progress) => {
            meter.apply(progress);
            true
        }
        Event::Doing(text) => {
            meter.doing(text);
            true
        }
        Event::Tick => meter.tick(),
        Event::Sessions(sessions) => meter.set_sessions(*sessions),
        _ => false,
    }
}

fn refresh_meter(app: &mut App, change: impl FnOnce(&mut Meter) -> bool) {
    let Flow::Installing(meter, _) = &mut app.full_update else {
        return;
    };
    let before = meter.step_line();
    if !change(meter) {
        return;
    }
    let meter = meter.clone();
    let after = meter.step_line();
    if after != before {
        // Steps only, never byte counts, so the log stays short.
        eprintln!("prismattyc-host: update progress: {after}");
    }
    restart_modal::show_progress(app, &meter);
}

/// Restart now, the update notice and Plug-ins Restart ask for nothing when
/// the running sessions move to the new pmux server and keep running: no
/// session ends, so there is nothing to confirm. That restart runs with
/// `--live-only`, so it stops nothing if the hand-over does not happen. The
/// command palette keeps its full review; with live updates off, or after a
/// hand-over that did not happen (`refused`), the dialog asks.
fn confirm_needed(style: ConfirmStyle, hands_off: bool, refused: bool) -> bool {
    !(style == ConfirmStyle::OneConfirm && hands_off && !refused)
}

/// Whether the restart hands the sessions to the new pmux server: unless
/// `live_update = false`. Tests keep the dialog unless they ask otherwise.
fn hands_off_expected() -> bool {
    !cfg!(test)
        && cfg!(any(unix, windows))
        && prismattyc_mux::load_mux_section(&prismattyc_mux::prism_config_path())
            .map(|section| section.live_update())
            .unwrap_or(true)
}

/// What the progress note says the restart does with the running sessions.
/// It takes the choices that build the `pmux restart` command
/// ([`restart_daemon_args`]), plus what the saved file turned out to be
/// (`saved`, `None` when nothing was saved) and whether live updates are on.
/// The update that continues after a choice in the preflight dialog.
struct AfterPreflight {
    plan: Plan,
    save: bool,
    views: Vec<restart::WindowState>,
    live_only: bool,
}

/// What Start and retry or Skip and continue go on with, from the preflight
/// `flow`. `None` when the dialog is no longer open.
///
/// Skip never stops the server: a server that came back while the dialog was
/// open is only handed over (`live_only`) and, if it refuses, left running
/// with the update deferred. Restart without saving (`save` false) already
/// consents to ending the sessions, so it keeps its choice.
fn after_preflight(flow: Flow, action: Action) -> Option<AfterPreflight> {
    let Flow::Preflight {
        plan,
        save,
        views,
        live_only,
    } = flow
    else {
        return None;
    };
    let live_only = live_only || (matches!(action, Action::SkipAndContinue) && save);
    Some(AfterPreflight {
        plan,
        save,
        views,
        live_only,
    })
}

fn restart_sessions(
    saved: Option<&SavedFile>,
    delete_consent: bool,
    restore_saved: bool,
    live_only: bool,
    hands_off: bool,
) -> Sessions {
    let Some(saved) = saved else {
        // No snapshot: a down server starts from its saved workspace.
        return if restore_saved {
            Sessions::FromWorkspace
        } else {
            Sessions::Stop
        };
    };
    if let SavedFile::Unreadable(_) = saved {
        // `pmux restart` reads the consented list again before it stops or
        // deletes anything. If that read fails too it stops nothing; if it
        // works the restart goes ahead as chosen, so the note promises
        // neither.
        return Sessions::Unread;
    }
    if delete_consent {
        // Restart without saving: the consented sessions are ended.
        return Sessions::Discard;
    }
    // A server one protocol generation behind keeps its sessions only by a
    // live update; when it refuses, nothing is stopped.
    let only_hand_over = live_only || *saved == SavedFile::ConsentOnly;
    match (hands_off, only_hand_over) {
        (true, true) => Sessions::HandOverOnly,
        (true, false) => Sessions::HandOver,
        (false, true) => Sessions::Kept,
        (false, false) => Sessions::Stop,
    }
}

/// What the dialog says after a restart that skipped it could not hand the
/// sessions over.
fn hand_off_question(reason: &str) -> String {
    format!(
        "The sessions could not move to the new pmux server ({reason}). Nothing was stopped. Continue to stop them and bring them back with their layouts and scrollback; their programs start again."
    )
}

fn check_again(app: &App) -> Action {
    match app.update_confirm {
        ConfirmStyle::OneConfirm => Action::StartOneConfirm,
        ConfirmStyle::Review => Action::Start,
    }
}

/// Check the release, then open the confirmation for `app.update_confirm`.
fn start_prepare(app: &mut App) {
    // Check again after a failed update closes its dialog first.
    restart_modal::close(app);
    app.full_update = Flow::Busy;
    let text = if app.idle_restart_commit {
        "The last session ended. Checking the pmux server before it restarts."
    } else if app.update_confirm == ConfirmStyle::OneConfirm {
        "Checking the pmux server. Your sessions are still running."
    } else {
        "Checking for updates. Your sessions are still running."
    };
    show(app, text, &[]);
    let proxy = app.event_proxy.clone();
    std::thread::spawn(move || {
        let result = prepare().map_err(|error| prepare_failure(&error));
        let _ = proxy.send_event(UserAction::FullUpdate(Event::Prepared(result)));
    });
}

pub(super) fn action(app: &mut App, action: Action) {
    // No session is running, so waiting would only delay the restart.
    let idle_sessions = match (&action, &app.full_update) {
        (Action::RestartWhenIdle, Flow::Confirm(plan)) => {
            Some((plan.sessions.is_empty(), plan.clone()))
        }
        (Action::RestartWhenIdle, _) => return,
        _ => None,
    };
    let action = if let Some((empty, plan)) = idle_sessions {
        if empty {
            Action::SaveAndContinue
        } else {
            let consent = match idle_consent_for(&plan) {
                Ok(consent) => consent,
                Err(error) => {
                    show(
                        app,
                        &format!("The pmux server was not set to restart later.\n{error:#}"),
                        &[("Check again", check_again(app))],
                    );
                    return;
                }
            };
            if let Err(error) = remember_idle_restart(&idle_restart_file(), &consent) {
                show(
                    app,
                    &format!("The pmux server was not set to restart later.\n{error}"),
                    &[("Check again", check_again(app))],
                );
                return;
            }
            restart_modal::close(app);
            app.full_update = Flow::Idle;
            show(
                app,
                "The pmux server will restart after the last session ends. Nothing stops now.",
                &[],
            );
            ensure_idle_watch(app);
            return;
        }
    } else {
        action
    };
    match action {
        Action::Start | Action::StartOneConfirm if !matches!(app.full_update, Flow::Busy) => {
            app.idle_restart_commit = false;
            app.update_confirm = if matches!(action, Action::StartOneConfirm) {
                ConfirmStyle::OneConfirm
            } else {
                ConfirmStyle::Review
            };
            start_prepare(app);
        }
        Action::SaveAndContinue | Action::Continue => {
            clear_idle_restart(&idle_restart_file());
            app.idle_restart_commit = false;
            let live_only = std::mem::take(&mut app.update_live_only);
            let Flow::Confirm(plan) = &app.full_update else {
                return;
            };
            let plan = plan.clone();
            let save = matches!(action, Action::SaveAndContinue);
            // Record each window now, while its sessions are still running.
            // A window without sessions (only blank terminals) is not kept;
            // a session window whose view cannot be saved stops the update
            // before anything is stopped.
            let views = if save {
                match app
                    .windows
                    .values_mut()
                    .map(restart::save_window_view)
                    .collect::<Result<Vec<_>>>()
                {
                    Ok(views) => views.into_iter().flatten().collect(),
                    Err(error) => {
                        restart_modal::close(app);
                        app.full_update = Flow::Idle;
                        show(
                            app,
                            &format!("The update did not start: a window could not be saved ({error:#}). Your sessions are still running."),
                            &[("Check again", check_again(app))],
                        );
                        return;
                    }
                }
            } else {
                Vec::new()
            };
            begin_install(app, plan, save, views, false, save && live_only);
        }
        Action::StartAndRetry | Action::SkipAndContinue => {
            // Re-probe inside the install. A server KeepAlive brought back is
            // saved. One that is still down is restored from its workspace
            // by the new binary, after the release is installed. The binary
            // that just ran out of files is not started again first.
            let Some(next) =
                after_preflight(std::mem::replace(&mut app.full_update, Flow::Idle), action)
            else {
                return;
            };
            begin_install(app, next.plan, next.save, next.views, true, next.live_only);
        }
        Action::Restore => {
            let Flow::Restore(resume) = &app.full_update else {
                return;
            };
            let Some(backup) = resume.backup.clone() else {
                return;
            };
            app.full_update = Flow::Busy;
            show(
                app,
                "Restoring saved sessions and relaunching their commands. Please wait.",
                &[],
            );
            let proxy = app.event_proxy.clone();
            std::thread::spawn(move || {
                let result = run(
                    &find_mux_bin(),
                    &["session-config", "restore", &backup.to_string_lossy()],
                )
                .map_err(|e| format!("{e:#}"));
                let _ = proxy.send_event(UserAction::FullUpdate(Event::Restored(result)));
            });
        }
        Action::RestartWhenIdle => {}
        Action::Cancel => {
            let preflight = matches!(
                app.full_update,
                Flow::Preflight { .. } | Flow::Installing(..)
            );
            if let Flow::Installing(_, stop) = &app.full_update {
                stop.store(true, Ordering::Relaxed);
            }
            withdraw_idle_restart();
            restart_modal::close(app);
            app.full_update = Flow::Idle;
            let text = if preflight {
                "Update canceled. Nothing was saved."
            } else {
                "Update canceled. Your sessions are still running."
            };
            show(app, text, &[]);
        }
        Action::KeepSaved => {
            app.full_update = Flow::Idle;
            show(
                app,
                "No sessions were restored. Any saved session configuration remains available.",
                &[],
            );
        }
        Action::Start | Action::StartOneConfirm => {}
    }
}

pub(super) fn event(app: &mut App, event: Event) {
    match event {
        Event::Prepared(Ok(plan)) => {
            if std::mem::take(&mut app.idle_restart_commit) {
                if !plan.sessions.is_empty() {
                    app.full_update = Flow::Idle;
                    show(
                        app,
                        "A session is still running. The pmux server restarts when the last session ends.",
                        &[],
                    );
                    ensure_idle_watch(app);
                    return;
                }
                let saved = idle_restart_consent(&idle_restart_file());
                let fresh = idle_consent_for(&plan).ok();
                if idle_restart_matches(saved.as_ref(), fresh.as_ref()) {
                    let installed = plan.installed.clone();
                    let available = plan.update_available.then(|| plan.available.clone());
                    clear_idle_restart(&idle_restart_file());
                    restart_modal::open(
                        app,
                        &installed,
                        available.as_deref(),
                        &[],
                        ConfirmStyle::OneConfirm,
                    );
                    app.full_update = Flow::Confirm(plan);
                    action(app, Action::SaveAndContinue);
                } else {
                    withdraw_idle_restart();
                    let installed = plan.installed.clone();
                    let available = plan.update_available.then(|| plan.available.clone());
                    let names: Vec<String> =
                        plan.sessions.iter().map(|(_, name)| name.clone()).collect();
                    restart_modal::open(
                        app,
                        &installed,
                        available.as_deref(),
                        &names,
                        ConfirmStyle::OneConfirm,
                    );
                    app.full_update = Flow::Confirm(plan);
                    show(
                            app,
                            "The release or the pending plug-ins changed, so that restart was withdrawn. Review this one.",
                            &[],
                        );
                }
                return;
            }
            let names: Vec<String> = plan.sessions.iter().map(|(_, name)| name.clone()).collect();
            let style = app.update_confirm;
            restart_modal::open(
                app,
                &plan.installed,
                plan.update_available.then_some(plan.available.as_str()),
                &names,
                style,
            );
            app.full_update = Flow::Confirm(plan);
            let refused = app.hand_off_refused.take();
            if !confirm_needed(style, hands_off_expected(), refused.is_some()) {
                // The dialog turns straight into the update's progress.
                app.update_live_only = true;
                action(app, Action::SaveAndContinue);
            } else if let Some(reason) = refused {
                show(app, &hand_off_question(&reason), &[]);
            }
        }
        event @ (Event::Progress(_) | Event::Doing(_) | Event::Tick | Event::Sessions(_)) => {
            refresh_meter(app, |meter| meter_event(meter, &event));
        }
        Event::SessionServersDown {
            plan,
            save,
            views,
            down,
            live_only,
        } => {
            // Cancel during the probe leaves the flow idle. A late report
            // must not open the dialog again.
            let Flow::Installing(_, stop) = &app.full_update else {
                return;
            };
            stop.store(true, Ordering::Relaxed);
            let message = down
                .iter()
                .map(|server| server.message.as_str())
                .collect::<Vec<_>>()
                .join("\n");
            restart_modal::show_preflight(app, &message);
            app.full_update = Flow::Preflight {
                plan,
                save,
                views,
                live_only,
            };
        }
        Event::HandOffDeferred(reason) => {
            // Nothing stopped. Check again, and this time ask.
            if let Flow::Installing(_, stop) = &app.full_update {
                stop.store(true, Ordering::Relaxed);
            }
            restart_modal::close(app);
            app.full_update = Flow::Idle;
            app.hand_off_refused = Some(reason);
            action(app, Action::StartOneConfirm);
        }
        Event::RolledBack {
            text,
            try_again,
            restored,
        } => {
            if let Flow::Installing(meter, stop) = std::mem::take(&mut app.full_update) {
                stop.store(true, Ordering::Relaxed);
                eprintln!("prismattyc-host: update progress: {}", meter.step_line());
            }
            eprintln!("prismattyc-host: {text}");
            if let Some(live) = restored {
                // The app is not relaunched after a rollback, so the saved
                // tabs are not reopened for it: reattach the panes that lost
                // their sessions to the restored ones, as Enter on each would.
                for host in app.windows.values_mut() {
                    crate::reattach_restored_sessions(host, &live);
                }
            }
            restart_modal::close(app);
            show(app, &text, &[]);
            if try_again {
                ensure_idle_watch(app);
            }
        }
        Event::Installed(Err(error)) => {
            let text = format!("The operation could not finish.\n{error}");
            let again = check_again(app);
            let actions = [("Check again", again)];
            match std::mem::take(&mut app.full_update) {
                Flow::Installing(mut meter, stop) => {
                    stop.store(true, Ordering::Relaxed);
                    meter.fail();
                    eprintln!("prismattyc-host: update progress: {}", meter.step_line());
                    if restart_modal::is_open(app) {
                        restart_modal::fail(app, &meter, &error);
                    } else {
                        show(app, &text, &actions);
                    }
                }
                _ => show(app, &text, &actions),
            }
        }
        Event::Installed(Ok(mut resume)) => {
            if let Flow::Installing(meter, stop) = &app.full_update {
                stop.store(true, Ordering::Relaxed);
                if let Some(carried) = resume.progress.as_mut() {
                    carried.meter = Some(meter.clone());
                }
            }
            if let Err(error) = relaunch(&resume) {
                app.full_update = Flow::Restore(resume.clone());
                show(
                    app,
                    &relaunch_failure_text(&resume.notice, &error, resume.backup.as_deref()),
                    &[],
                );
            }
        }
        Event::Restored(Ok(text)) => {
            app.full_update = Flow::Idle;
            reopen_views(app);
            show(app, &format!("{text}\nSession restoration finished. Open a saved Space or select a session to view it."), &[]);
        }
        Event::Prepared(Err(error)) | Event::Restored(Err(error)) => {
            let idle = std::mem::take(&mut app.idle_restart_commit);
            app.full_update = Flow::Idle;
            show(
                app,
                &format!("The operation could not finish.\n{error}"),
                &[("Check again", check_again(app))],
            );
            if idle {
                ensure_idle_watch(app);
            }
        }
    }
}

/// Reopen each window's saved tabs on the sessions that now exist, and let
/// the windows write their view again.
fn reopen_views(app: &mut App) {
    for host in app.windows.values_mut() {
        host.restore_prompt = host
            .attach_layout_path
            .as_ref()
            .and_then(|path| attach_tabs::load(path))
            .and_then(restore_prompt::RestorePrompt::new);
        if host.restore_prompt.is_some() {
            restore_prompt::finish(host, true);
        }
        host.cache_writer = true;
        host.local_views.fresh = false;
    }
}

/// What the dialog says when the check before an update fails. A server
/// that does not answer in time is busy, for example while it hands a large
/// set of sessions to a new version; it has not failed, and nothing stopped.
fn prepare_failure(error: &anyhow::Error) -> String {
    let busy = error.chain().any(|cause| {
        cause.downcast_ref::<std::io::Error>().is_some_and(|io| {
            matches!(
                io.kind(),
                // busy-io: the probe's own deadline; a signal does not end it.
                std::io::ErrorKind::TimedOut | std::io::ErrorKind::WouldBlock
            )
        })
    });
    if busy {
        format!(
            "The pmux server is busy and did not answer in {} s. It may be handing its \
             sessions to a new version. Nothing was stopped and your sessions are still \
             running. Check again in a minute.",
            PROBE_LIMIT.as_secs()
        )
    } else {
        format!("{error:#}")
    }
}

fn prepare() -> Result<Plan> {
    let check: Value = serde_json::from_str(&probe(
        &find_mux_bin(),
        &["update", "--check", "--json"],
        CHECK_LIMIT,
    )?)?;
    Ok(Plan {
        installed: check["installed"]
            .as_str()
            .context("update check omitted the installed version")?
            .into(),
        available: check["available"]
            .as_str()
            .context("update check omitted release version")?
            .into(),
        update_available: check["update_available"]
            .as_bool()
            .context("update check omitted availability")?,
        sessions: sessions(&find_mux_bin())?,
    })
}

fn sessions(pmux: &Path) -> Result<Vec<(u64, String)>> {
    let value: Value =
        serde_json::from_str(&probe(pmux, &["restart", "--plan", "--json"], PROBE_LIMIT)?)?;
    serde_json::from_value(value["sessions"].clone()).context("read running sessions")
}

fn require_same_sessions(plan: &Plan, pmux: &Path) -> Result<()> {
    let mut current = sessions(pmux)?;
    let mut consented = plan.sessions.clone();
    current.sort();
    consented.sort();
    anyhow::ensure!(current == consented, "The running sessions changed since confirmation. No sessions were stopped. Check again to review the current list.");
    Ok(())
}

/// A fresh, unused file in the private session-configuration directory.
/// `session-config save` refuses to overwrite, so the name carries the pid and
/// a millisecond timestamp.
pub(super) fn snapshot_path(prefix: &str) -> Result<PathBuf> {
    let directory = prismattyc_mux::spaces_dir()
        .parent()
        .context("configuration data directory")?
        .join("session-configurations");
    prismattyc_mux::private_fs::create_dir(&directory)?;
    Ok(directory.join(format!(
        "{prefix}-{}-{}.json",
        std::process::id(),
        prismattyc_mux::host_render_status::unix_ms()
    )))
}

/// Session servers the update would save: the main socket, and each other
/// daemon that has a Spaces identity next to it.
fn session_server_sockets(main: &Path) -> Vec<PathBuf> {
    let mut sockets = vec![main.to_path_buf()];
    let Some(dir) = main.parent() else {
        return sockets;
    };
    let Ok(entries) = std::fs::read_dir(dir) else {
        return sockets;
    };
    for entry in entries.flatten() {
        let name = entry.file_name();
        let Some(name) = name.to_str() else {
            continue;
        };
        let Some(socket_name) = name.strip_suffix(".spaces-identity") else {
            continue;
        };
        if socket_name.is_empty() {
            continue;
        }
        let socket = entry.path().with_file_name(socket_name);
        if socket != *main && !sockets.iter().any(|have| have == &socket) {
            sockets.push(socket);
        }
    }
    sockets
}

fn subjects_for(main: bool, space_names: &[String]) -> Vec<String> {
    if main {
        return vec!["Main session server".to_string()];
    }
    if space_names.is_empty() {
        return vec!["Session server".to_string()];
    }
    space_names
        .iter()
        .map(|name| format!("Space {name}"))
        .collect()
}

fn server_notice(subjects: &[String], open_files: bool) -> String {
    let reason = if open_files {
        "it stopped after running out of open files"
    } else {
        "not responding"
    };
    subjects
        .iter()
        .map(|subject| format!("{subject} isn't running; {reason}."))
        .collect::<Vec<_>>()
        .join("\n")
}

fn log_reports_open_files(socket: &Path) -> bool {
    let path = socket.with_extension("log");
    let Ok(mut file) = std::fs::File::open(path) else {
        return false;
    };
    let Ok(meta) = file.metadata() else {
        return false;
    };
    use std::io::{Read, Seek, SeekFrom};
    let start = meta.len().saturating_sub(256 * 1024);
    if file.seek(SeekFrom::Start(start)).is_err() {
        return false;
    }
    let mut bytes = Vec::new();
    if file.read_to_end(&mut bytes).is_err() {
        return false;
    }
    let text = String::from_utf8_lossy(&bytes);
    text.contains("Too many open files") || text.contains("os error 24") || text.contains("EMFILE")
}

fn socket_connect_error(text: &str) -> bool {
    let connect = text.contains("connect ") || text.contains(".sock");
    connect && (text.contains("os error") || text.contains("No such file"))
}

fn space_names(socket: &Path) -> Vec<String> {
    prismattyc_mux::list_spaces(&prismattyc_mux::spaces_dir_for_socket(socket))
        .map(|spaces| spaces.into_iter().map(|space| space.name).collect())
        .unwrap_or_default()
}

/// Servers that are not answering, excluding ones the user chose to skip.
/// The message names the server and never includes a socket path.
fn unreachable_servers(main: &Path, skipped: &[PathBuf]) -> Vec<DownServer> {
    let mut down = Vec::new();
    for socket in session_server_sockets(main) {
        if skipped.iter().any(|path| path == &socket) {
            continue;
        }
        if prismattyc_mux::probe_socket_liveness(&socket) == prismattyc_mux::SocketLiveness::Live {
            continue;
        }
        let subjects = subjects_for(socket == *main, &space_names(&socket));
        let open_files = log_reports_open_files(&socket);
        down.push(DownServer {
            message: server_notice(&subjects, open_files),
            socket,
        });
    }
    down
}

/// The meter an install opens with. Until the install checks the server, it
/// expects this generation's server to be saved; [`prepare_restart`]
/// corrects the note when the server is down or older, or the saved list
/// cannot be read back.
fn install_meter(plan: &Plan, save: bool, live_only: bool) -> Meter {
    Meter::new(plan.update_available).with_sessions(restart_sessions(
        Some(&SavedFile::Restorable),
        !save,
        false,
        live_only,
        hands_off_expected(),
    ))
}

/// How the main session server is restarted.
enum MainRestart {
    /// A snapshot was just written, so stopping its sessions is allowed.
    Snapshot,
    /// It is down. Do not stop anything; start from the saved workspace.
    RestoreSaved,
}

fn begin_install(
    app: &mut App,
    plan: Plan,
    save: bool,
    views: Vec<restart::WindowState>,
    after_preflight: bool,
    live_only: bool,
) {
    let meter = install_meter(&plan, save, live_only);
    let stop = Arc::new(AtomicBool::new(false));
    // The dialog turns into the update's progress.
    restart_modal::show_progress(app, &meter);
    app.full_update = Flow::Installing(meter, stop.clone());
    let ticker = app.event_proxy.clone();
    let ticking = stop.clone();
    std::thread::spawn(move || {
        while !ticking.load(Ordering::Relaxed) {
            std::thread::sleep(TICK);
            if ticker
                .send_event(UserAction::FullUpdate(Event::Tick))
                .is_err()
            {
                return;
            }
        }
    });
    let proxy = app.event_proxy.clone();
    let cancel = stop.clone();
    std::thread::spawn(move || {
        let report = |event| {
            let _ = proxy.send_event(UserAction::FullUpdate(event));
        };
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let socket = host_mux_socket().unwrap_or_default();
        // Always re-probe. A server that came back is saved; one that is
        // still down is not stopped.
        let down = unreachable_servers(&socket, &[]);
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        let main_down = down.iter().any(|server| server.socket == socket);
        if !after_preflight && !down.is_empty() {
            report(Event::SessionServersDown {
                plan,
                save,
                views,
                down,
                live_only,
            });
            return;
        }
        let mode = if main_down {
            MainRestart::RestoreSaved
        } else {
            MainRestart::Snapshot
        };
        let result = install(plan, save, views, mode, live_only, &report);
        if let Some(rolled_back) = result
            .as_ref()
            .err()
            .and_then(|error| error.downcast_ref::<UpdateRolledBack>())
        {
            let (text, try_again) = after_rollback(
                rolled_back,
                &crate::update_reoffer::file(),
                &idle_restart_file(),
                || pending_plugins(&find_mux_bin()),
            );
            // Listed here, off the UI thread, and bounded: the restored
            // server may still be busy taking the sessions back.
            let restored = rolled_back
                .restored
                .then(|| crate::live_sessions_within(RESTORED_LIST_LIMIT));
            if !cancel.load(Ordering::Relaxed) {
                report(Event::RolledBack {
                    text,
                    try_again,
                    restored,
                });
            }
            return;
        }
        if let Some(HandOffDeferred(reason)) =
            result.as_ref().err().and_then(|error| error.downcast_ref())
        {
            if !cancel.load(Ordering::Relaxed) {
                report(Event::HandOffDeferred(reason.clone()));
            }
            return;
        }
        let result = result.map_err(|error| {
            let text = format!("{error:#}");
            if socket_connect_error(&text) {
                server_notice(&["Main session server".to_string()], false)
            } else {
                text
            }
        });
        if cancel.load(Ordering::Relaxed) {
            return;
        }
        report(Event::Installed(result.map(Box::new)));
    });
}

fn install(
    plan: Plan,
    save: bool,
    views: Vec<restart::WindowState>,
    mode: MainRestart,
    live_only: bool,
    report: &dyn Fn(Event),
) -> Result<Resume> {
    let pmux = find_mux_bin();
    let Prepared {
        file,
        saved,
        delete_consent,
        restore_saved,
    } = prepare_restart(
        &plan,
        &pmux,
        mode,
        save,
        live_only,
        || snapshot_path("update"),
        report,
    )?;
    let consent_only = matches!(saved, Some(SavedFile::ConsentOnly));
    let backup = restorable_backup(file.clone(), save, restore_saved, saved.as_ref());
    let result = complete_install(
        &plan,
        &pmux,
        file.as_deref(),
        delete_consent,
        restore_saved,
        live_only,
        report,
    );
    match result {
        Ok((notice, restored, steps)) => {
            if plan.update_available {
                crate::update_reoffer::clear(&crate::update_reoffer::file());
            }
            // The consent served its update; nothing restores it later.
            if consent_only {
                if let Some(path) = &file {
                    let _ = std::fs::remove_file(path);
                }
            }
            Ok(Resume {
                notice,
                backup,
                views: if restored.is_some() {
                    views
                } else {
                    Vec::new()
                },
                restored,
                progress: Some(Carried {
                    installed: plan.installed.clone(),
                    available: plan.update_available.then(|| plan.available.clone()),
                    meter: None,
                    open_windows: restart_progress("Opening the windows", steps + 3, steps),
                }),
            })
        }
        Err(error) => {
            if !save || consent_only {
                if let Some(path) = &file {
                    let _ = std::fs::remove_file(path);
                }
            }
            Err(error).context(failure_context(backup.as_deref(), saved.as_ref()))
        }
    }
}

/// What [`prepare_restart`] saved for the restart.
struct Prepared {
    /// The snapshot just written; `None` for a down server.
    file: Option<PathBuf>,
    /// What the snapshot turned out to be when read back.
    saved: Option<SavedFile>,
    delete_consent: bool,
    restore_saved: bool,
}

/// Save the sessions the restart may stop (a running server), read the file
/// back and tell the meter what the restart does with the sessions.
/// `snapshot` names the file to save to.
fn prepare_restart(
    plan: &Plan,
    pmux: &Path,
    mode: MainRestart,
    save: bool,
    live_only: bool,
    snapshot: impl FnOnce() -> Result<PathBuf>,
    report: &dyn Fn(Event),
) -> Result<Prepared> {
    let (file, delete_consent, restore_saved) = match mode {
        MainRestart::RestoreSaved => {
            report(Event::Doing("Checking the session servers"));
            (None, true, true)
        }
        MainRestart::Snapshot => {
            require_same_sessions(plan, pmux)?;
            let file = snapshot()?;
            report(Event::Doing("Saving the session configuration"));
            run(pmux, &["session-config", "save", &file.to_string_lossy()])?;
            (Some(file), !save, false)
        }
    };
    // A server one protocol generation behind gets a consent-only file: the
    // sessions a live update may keep, with no layouts. It is not a backup,
    // so nothing offers to restore it or says it is saved. Neither is a file
    // that cannot be read back.
    let saved = file.as_deref().map(SavedFile::read);
    report(Event::Sessions(restart_sessions(
        saved.as_ref(),
        delete_consent,
        restore_saved,
        live_only,
        hands_off_expected(),
    )));
    Ok(Prepared {
        file,
        saved,
        delete_consent,
        restore_saved,
    })
}

/// What a saved session configuration turned out to be when read back.
#[derive(Debug, Clone, PartialEq, Eq)]
enum SavedFile {
    /// A configuration `pmux session-config restore` brings back.
    Restorable,
    /// Written for a server of the previous protocol generation: the
    /// sessions a live update may keep, with no layouts. Restore refuses it.
    ConsentOnly,
    /// It could not be read back, so it is not offered as anything.
    Unreadable(String),
}

impl SavedFile {
    fn read(path: &Path) -> Self {
        let value = std::fs::read(path)
            .map_err(|error| error.to_string())
            .and_then(|bytes| {
                serde_json::from_slice::<Value>(&bytes).map_err(|error| error.to_string())
            });
        match value {
            Ok(value) if value.get("consent_only").and_then(Value::as_bool) == Some(true) => {
                Self::ConsentOnly
            }
            Ok(_) => Self::Restorable,
            Err(error) => Self::Unreadable(error),
        }
    }
}

/// What a failed update says about the sessions' configuration.
fn failure_context(backup: Option<&Path>, saved: Option<&SavedFile>) -> String {
    match (backup, saved) {
        (Some(path), _) => format!("Session configuration remains saved at {}", path.display()),
        (None, Some(SavedFile::ConsentOnly)) => "The pmux server speaks an older protocol, so its \
            sessions were not saved as a backup; a refused live update stops nothing"
            .into(),
        (None, Some(SavedFile::Unreadable(error))) => format!(
            "The session configuration could not be read back ({error}), so no backup is \
             offered"
        ),
        (None, Some(SavedFile::Restorable)) => {
            "No restore backup was requested; the temporary session snapshot was discarded".into()
        }
        (None, None) => "Nothing was saved.".into(),
    }
}

/// What the update says when the app could not restart itself.
fn relaunch_failure_text(notice: &str, error: &anyhow::Error, backup: Option<&Path>) -> String {
    let saved = match backup {
        Some(path) => format!("Your session configuration is saved at {}.", path.display()),
        None => "No session configuration backup was saved.".into(),
    };
    format!("{notice}\nCould not restart the app: {error:#}. Quit and reopen Prismattyc. {saved}")
}

/// The saved file the user may restore later: one asked for (`save`), from
/// this update's snapshot, and read back as restorable.
fn restorable_backup(
    file: Option<PathBuf>,
    save: bool,
    restore_saved: bool,
    saved: Option<&SavedFile>,
) -> Option<PathBuf> {
    file.filter(|_| save && !restore_saved && saved == Some(&SavedFile::Restorable))
}

/// Arguments for `pmux restart` of the session server.
///
/// `--stop-sessions` is included only when a snapshot was just written
/// (`consent`). A down server is started from its saved workspace and is
/// not stopped. `live_only` (no dialog was shown) adds `--live-only`: the
/// sessions are handed over, or nothing stops.
fn restart_daemon_args(
    consent: Option<&Path>,
    delete_consent: bool,
    restore_saved: bool,
    live_only: bool,
) -> Vec<String> {
    let mut restart = vec!["restart".to_string(), "--daemon".to_string()];
    if let Some(consent) = consent {
        restart.push("--stop-sessions".to_string());
        restart.push("--consented-config".to_string());
        restart.push(consent.to_string_lossy().into_owned());
        if delete_consent {
            restart.push("--delete-consented-config".to_string());
        } else if live_only {
            restart.push("--live-only".to_string());
        }
    } else if restore_saved {
        restart.push("--restore-workspace".to_string());
    }
    restart
}

fn complete_install(
    plan: &Plan,
    pmux: &Path,
    consent: Option<&Path>,
    delete_consent: bool,
    restore_saved: bool,
    live_only: bool,
    report: &dyn Fn(Event),
) -> Result<(String, Option<Restored>, usize)> {
    if plan.update_available {
        let installed: Value = serde_json::from_str(&update_with_progress(pmux, report)?)?;
        anyhow::ensure!(
            installed["status"] == "installed",
            "The release was not installed. {}",
            space_panel::maintenance_result(&installed.to_string())
        );
        anyhow::ensure!(installed["version"].as_str() == Some(plan.available.as_str()), "The installed release changed during the update. No sessions were stopped. Check again.");
    }
    // Resolve the replacement after installation, so the daemon, CLI and
    // MCP supervisor all use the same activated release.
    let installed = prismattyc_mux::release_update::installed_binary("pmux")
        .unwrap_or_else(|| pmux.to_path_buf());
    let launcher = monitor_launcher(&installed, plan, report);
    report(Event::Doing("Checking the installed versions"));
    let installed_versions: Value =
        serde_json::from_str(&probe(&installed, &["versions"], PROBE_LIMIT)?)?;
    verify_installed_versions(&installed_versions, plan.target())?;
    if consent.is_some() {
        report(Event::Doing("Checking the sessions"));
        require_same_sessions(plan, &installed)?;
    }
    // Every other open app process must restart too, or it keeps running the
    // old release while this result reports success. They restart first, while
    // their sessions still exist: a window whose sessions were already stopped
    // cannot save its view and would defer.
    let own = std::process::id();
    let others_before: Value =
        serde_json::from_str(&probe(&installed, &["versions"], PROBE_LIMIT)?)?;
    let others = other_host_pids(&others_before, own);
    let host_restart = if others.is_empty() {
        None
    } else {
        let own = own.to_string();
        let args = ["restart", "--host", "--except-pid", own.as_str(), "--json"];
        Some(
            run(&installed, &args)
                .context("The files are installed, but restarting the other app windows failed. No sessions were stopped")?,
        )
    };
    let mut restart = restart_daemon_args(consent, delete_consent, restore_saved, live_only);
    restart.extend(["--worker".to_string(), "--json".to_string()]);
    let restart_args = restart.iter().map(String::as_str).collect::<Vec<_>>();
    let (restarted, steps) = match restart_daemon(
        &installed,
        &restart_args,
        plan.target(),
        plan.update_available,
        report,
    ) {
        Err(error) if error.is::<UpdateRolledBack>() => {
            // The previous release is back in place. App windows restarted
            // above run the new one, so they restart again onto it.
            if host_restart.is_some() {
                let own = own.to_string();
                let args = ["restart", "--host", "--except-pid", own.as_str(), "--json"];
                if let Err(error) = run(&installed, &args) {
                    eprintln!("prismattyc-host: the other app windows did not restart after the rollback: {error:#}");
                }
            }
            return Err(error);
        }
        result => result.context("The files are installed, but the daemon restart failed")?,
    };
    let live = updated_live(&restarted);
    let restored = (consent.is_some() && !delete_consent)
        .then(|| Restored::from_report(&restarted))
        .flatten();
    report(restart_step("Restarting the MCP adapter", steps + 1, steps));
    let mcp = run(&installed, &["restart", "--mcp", "--json"])
        .context("The daemon restarted, but the MCP restart failed")?;
    report(Event::Doing("Checking the running versions"));
    let mut versions: Value =
        serde_json::from_str(&probe(&installed, &["versions"], PROBE_LIMIT)?)?;
    verify_installed_versions(&versions, plan.target())?;
    // This host is replaced next; do not present its old heartbeat as the
    // final running version in the replacement's result view.
    if let Some(running) = versions["running"].as_array_mut() {
        running.retain(|component| {
            component["component"] != "host" || component["pid"].as_u64() != Some(u64::from(own))
        });
    }
    let host_lines = other_host_lines(host_restart.as_deref(), &versions, plan.target());
    let actual = versions["daemon"]["version"].as_str().with_context(|| {
        format!(
            "could not verify the restarted daemon version: {}",
            versions["daemon"]["detail"]
                .as_str()
                .unwrap_or("daemon version unavailable")
        )
    })?;
    anyhow::ensure!(
        actual == plan.target(),
        "The running daemon is {actual}; expected {}. The app has not restarted.",
        plan.target()
    );
    report(restart_step("Relaunching the app", steps + 2, steps));
    Ok((
        format!(
            "Prismattyc {} is installed. {}\n{}{}\n{}{}",
            plan.target(),
            daemon_line(live, actual),
            launcher,
            space_panel::maintenance_result(&mcp),
            space_panel::maintenance_result(&versions.to_string()),
            host_lines
        ),
        restored,
        steps,
    ))
}

/// The monitor launcher is part of the update on Linux and Windows (the
/// macOS app carries its own). Returns the result's line for it, ending in a
/// newline, or nothing on macOS. A launcher that cannot be replaced is kept
/// and named with what to do; it does not stop the restart.
fn monitor_launcher(pmux: &Path, plan: &Plan, report: &dyn Fn(Event)) -> String {
    if cfg!(target_os = "macos") {
        return String::new();
    }
    report(Event::Doing("Updating the monitor launcher"));
    let launcher =
        prismattyc_mux::release_update::repair_monitor_launcher(pmux, &plan.installed, None);
    let mut line = format!("Monitor launcher: {}\n", launcher.summary(plan.target()));
    if let Some(next) = launcher.next(plan.target()) {
        line.push_str(&next);
        line.push('\n');
    }
    line
}

/// Steps the app takes itself after the daemon restart: the MCP adapter,
/// the relaunch, then (in the relaunched app) opening the windows.
const AFTER_DAEMON: usize = 3;

/// Restart step `index`, counted with the app's own steps after the
/// daemon's `daemon_steps`.
fn restart_progress(item: &str, index: usize, daemon_steps: usize) -> Progress {
    Progress::Restart {
        item: item.into(),
        index,
        count: daemon_steps + AFTER_DAEMON,
    }
}

fn restart_step(item: &str, index: usize, daemon_steps: usize) -> Event {
    Event::Progress(restart_progress(item, index, daemon_steps))
}

/// Run the daemon restart and report each of its steps; returns its report
/// and how many steps it took. A command-line tool from before restart
/// progress rejects the option before it stops anything, so the restart
/// then runs without it, as one step. A `--live-only` restart that stopped
/// nothing is a [`HandOffDeferred`] error, so nothing after it runs.
/// Restart the daemon onto `release`. A hand-over it deferred, or an update
/// it rolled back, is an error of its own type.
fn restart_daemon(
    pmux: &Path,
    args: &[&str],
    release: &str,
    installs: bool,
    report: &dyn Fn(Event),
) -> Result<(String, usize)> {
    let (restarted, steps) = restart_daemon_steps(pmux, args, report)?;
    if let Some(reason) = hand_off_deferred(&restarted) {
        return Err(HandOffDeferred(reason).into());
    }
    if let Some(rolled_back) = update_rolled_back(&restarted, release, installs) {
        return Err(rolled_back.into());
    }
    Ok((restarted, steps))
}

fn restart_daemon_steps(
    pmux: &Path,
    args: &[&str],
    report: &dyn Fn(Event),
) -> Result<(String, usize)> {
    let steps = std::cell::Cell::new(0);
    let mut forward = |progress| {
        if let Progress::Restart { item, index, count } = progress {
            steps.set(count);
            report(restart_step(&item, index, count));
        }
    };
    let with_progress = [args, &["--progress"]].concat();
    match run_with_progress(pmux, &with_progress, &mut forward) {
        Err(error) if format!("{error:#}").contains(r#"option "--progress""#) => {
            report(restart_step("Restarting the daemon and sessions", 1, 1));
            Ok((run(pmux, args)?, 1))
        }
        result => result.map(|report| (report, steps.get())),
    }
}

/// Process ids of every live app process except this one.
fn other_host_pids(versions: &Value, own: u32) -> Vec<u64> {
    versions["running"]
        .as_array()
        .into_iter()
        .flatten()
        .filter(|component| component["component"] == "host")
        .filter_map(|component| component["pid"].as_u64())
        .filter(|pid| *pid != u64::from(own))
        .collect()
}

/// One line per other app process that is not on the new release, with the
/// exact next action. Empty when every other app process was restarted.
fn other_host_lines(restart: Option<&str>, versions: &Value, expected: &str) -> String {
    let mut lines = Vec::new();
    let results: Value = restart
        .and_then(|text| serde_json::from_str(text).ok())
        .unwrap_or(Value::Null);
    for entry in results["components"].as_array().into_iter().flatten() {
        let response = entry.get("response").unwrap_or(entry);
        match response["status"].as_str().unwrap_or("") {
            "restarted" => {}
            "deferred" => lines.push(format!(
                "Another Prismattyc app window was not restarted and still runs the previous version: {} Next: fix that, then choose Update and restart all components again, or close and reopen that window.",
                response["detail"].as_str().unwrap_or("it asked to wait.")
            )),
            _ => lines.push(
                "Another Prismattyc app window did not confirm its restart. Next: close and reopen it, then check running versions."
                    .to_owned(),
            ),
        }
    }
    let own = u64::from(std::process::id());
    for component in versions["running"].as_array().into_iter().flatten() {
        if component["component"] != "host" || component["pid"].as_u64() == Some(own) {
            continue;
        }
        let version = component["version"].as_str().unwrap_or("");
        if version != expected {
            lines.push(format!(
                "Prismattyc app process {} still reports {}, not {expected}.",
                component["pid"],
                if version.is_empty() {
                    "an unreadable version"
                } else {
                    version
                }
            ));
        }
    }
    if lines.is_empty() {
        String::new()
    } else {
        format!("\n{}", lines.join("\n"))
    }
}

fn verify_installed_versions(value: &Value, expected: &str) -> Result<()> {
    let installed = value["installed"]
        .as_array()
        .context("installed component versions were not reported")?;
    let required: &[&str] = if cfg!(target_os = "macos") {
        &["pmux", "pmuxd", "pmux-attach", "prismattyc-host"]
    } else {
        &prismattyc_mux::release_update::BINARIES
    };
    for name in required {
        anyhow::ensure!(
            installed.iter().any(
                |component| component["component"] == *name && component["version"].is_string()
            ),
            "The installed {name} version could not be read. No complete restart was performed."
        );
    }
    for component in installed {
        // Older macOS bundles did not include the optional command-line
        // frontend or MCP adapter. Their absence is not an install failure.
        let Some(label) = component["version"].as_str() else {
            continue;
        };
        anyhow::ensure!(
            label.split_whitespace().any(|word| word == expected),
            "Installed {} is {}, expected {}. The app has not restarted.",
            component["component"].as_str().unwrap_or("component"),
            label,
            expected
        );
    }
    Ok(())
}

fn command(pmux: &Path) -> std::process::Command {
    let mut cmd = prismattyc_mux::platform::hidden_command(pmux);
    if let Some(socket) = host_mux_socket() {
        cmd.arg("--socket").arg(socket);
    }
    if let Some(parent) = pmux.parent() {
        let server = parent.join(prismattyc_mux::platform::executable_name("pmuxd"));
        if server.is_file() {
            cmd.env("PMUX_SERVER", server);
        }
    }
    cmd
}

/// `pmux update --json`, with staged progress when the CLI supports it. A
/// command-line tool from before progress reporting rejects the option before
/// it downloads anything, so the update runs again without it.
fn update_with_progress(pmux: &Path, report: &dyn Fn(Event)) -> Result<String> {
    let mut forward = |progress| report(Event::Progress(progress));
    match run_with_progress(pmux, &["update", "--json", "--progress"], &mut forward) {
        Err(error) if format!("{error:#}").contains(r#"option "--progress""#) => {
            run(pmux, &["update", "--json"])
        }
        result => result,
    }
}

/// Run a command that reports progress lines on stderr. Each event goes to
/// `on_progress` as it arrives; other stderr lines are kept for the error.
fn run_with_progress(
    pmux: &Path,
    args: &[&str],
    on_progress: &mut dyn FnMut(Progress),
) -> Result<String> {
    let mut child = prismattyc_process::spawn(
        command(pmux)
            .args(args)
            .stdin(std::process::Stdio::null())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped()),
    )
    .context("run update command")?;
    let mut stdout = child.stdout.take().context("update command output")?;
    let reader = std::thread::spawn(move || {
        let mut text = String::new();
        let _ = stdout.read_to_string(&mut text);
        text
    });
    let stderr = child.stderr.take().context("update command messages")?;
    let messages = read_progress(BufReader::new(stderr), on_progress);
    let status = child.wait().context("wait for update command")?;
    let stdout = reader.join().unwrap_or_default();
    anyhow::ensure!(status.success(), "{stdout}{messages}");
    Ok(stdout.trim().into())
}

/// Hand each progress line to `on_progress` and return the other lines.
fn read_progress(input: impl BufRead, on_progress: &mut dyn FnMut(Progress)) -> String {
    let mut messages = String::new();
    for line in input.lines().map_while(Result::ok) {
        match progress::parse(&line) {
            Some(event) => on_progress(event),
            None => {
                messages.push_str(&line);
                messages.push('\n');
            }
        }
    }
    messages
}

/// Run a pmux command and return its standard output.
///
/// Output is collected in private files, not pipes. A daemon the command
/// starts can end up holding a copy of a pipe's write end (Windows children
/// inherit every inheritable handle), and then the end of output never comes,
/// so waiting on a pipe could block until that daemon exits.
pub(super) fn run(pmux: &Path, args: &[&str]) -> Result<String> {
    run_limited(pmux, args, None)
}

/// The longest an update probe may run. `pmux versions` and
/// `pmux restart --plan` answer from the local server. Tests use a short
/// limit so a hung probe fails them quickly.
const PROBE_LIMIT: Duration = if cfg!(test) {
    Duration::from_secs(3)
} else {
    Duration::from_secs(30)
};
/// `pmux update --check` and `pmux plugin pending` may also reach the
/// network.
const CHECK_LIMIT: Duration = Duration::from_secs(120);

/// Run an update probe, stopping it at `limit` so a hung probe cannot hang
/// the update or its dialog.
fn probe(pmux: &Path, args: &[&str], limit: Duration) -> Result<String> {
    run_limited(pmux, args, Some(limit))
}

fn run_limited(pmux: &Path, args: &[&str], limit: Option<Duration>) -> Result<String> {
    let capture = Capture::new()?;
    let mut command = command(pmux);
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(capture.create("stdout")?)
        .stderr(capture.create("stderr")?);
    let status = match limit {
        // A probe runs with its whole process tree under the deadline, so a
        // transfer it started cannot outlive it.
        Some(limit) => {
            let what = format!("pmux {}", args.join(" "));
            let mut running = prismattyc_mux::child_deadline::spawn(&mut command)
                .context("run update command")?;
            prismattyc_mux::child_deadline::wait(&mut running, limit, &what)
        }
        None => prismattyc_process::status(&mut command),
    }
    .context("run update command")?;
    let stdout = capture.read("stdout")?;
    anyhow::ensure!(status.success(), "{stdout}{}", capture.read("stderr")?);
    Ok(stdout.trim().into())
}

/// A private directory for one command's output, removed when dropped.
struct Capture {
    dir: PathBuf,
}

impl Capture {
    fn new() -> Result<Self> {
        static NEXT: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
        let dir = std::env::temp_dir().join(format!(
            "prismattyc-run-{}-{}-{}",
            std::process::id(),
            prismattyc_mux::host_render_status::unix_ms(),
            NEXT.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
        ));
        prismattyc_mux::private_fs::create_dir(&dir).context("create command output directory")?;
        Ok(Capture { dir })
    }

    fn create(&self, name: &str) -> Result<std::fs::File> {
        prismattyc_mux::platform::private_options()
            .write(true)
            .create_new(true)
            .open(self.dir.join(name))
            .with_context(|| format!("create command {name} file"))
    }

    fn read(&self, name: &str) -> Result<String> {
        let bytes =
            std::fs::read(self.dir.join(name)).with_context(|| format!("read command {name}"))?;
        Ok(String::from_utf8_lossy(&bytes).into_owned())
    }
}

impl Drop for Capture {
    fn drop(&mut self) {
        let _ = std::fs::remove_dir_all(&self.dir);
    }
}

fn relaunch(resume: &Resume) -> Result<()> {
    let exe = prismattyc_mux::release_update::installed_binary("prismattyc-host")
        .or_else(|| std::env::current_exe().ok())
        .context("installed app executable")?;
    let mut cmd = std::process::Command::new(exe);
    cmd.env("PRISMATTYC_COMPLETE_UPDATE", serde_json::to_string(resume)?);
    #[cfg(unix)]
    {
        Err(prismattyc_process::exec(&mut cmd)).context("launch updated app")
    }
    #[cfg(windows)]
    {
        instance::release();
        prismattyc_process::spawn(&mut cmd).context("launch updated app")?;
        std::process::exit(0);
    }
}

/// After an update that kept the sessions, open every saved app window at
/// its saved size and place, each on its own saved view file. Returns false
/// when there is nothing to open, so the app opens its usual first window.
/// [`resume`] then applies each window's tabs and shows the update notice.
pub(super) fn open_saved_windows(
    app: &mut App,
    event_loop: &ActiveEventLoop,
) -> (bool, Vec<String>) {
    let Some(raw) = std::env::var_os("PRISMATTYC_COMPLETE_UPDATE") else {
        return (false, Vec::new());
    };
    let Ok(resume) = serde_json::from_str::<Resume>(&raw.to_string_lossy()) else {
        return (false, Vec::new());
    };
    if resume.restored.is_none() || resume.views.is_empty() {
        return (false, Vec::new());
    }
    let (opened, failures) = restart::reopen(app, event_loop, &resume.views);
    (opened > 0, failures)
}

/// `unopened` names each saved window the relaunch could not reopen, and why.
pub(super) fn resume(app: &mut App, unopened: &[String]) {
    let Some(raw) = std::env::var_os("PRISMATTYC_COMPLETE_UPDATE") else {
        return;
    };
    std::env::remove_var("PRISMATTYC_COMPLETE_UPDATE");
    let Ok(mut resume) = serde_json::from_str::<Resume>(&raw.to_string_lossy()) else {
        return;
    };
    resume.notice.push_str(&format!(
        "\nThe app restarted on {}.",
        env!("CARGO_PKG_VERSION")
    ));
    for host in app.windows.values_mut() {
        host.restore_prompt = None;
    }
    // The previous app's meter ends here, on its receipt.
    if let Some(carried) = &resume.progress {
        if let Some(meter) = carried.finish() {
            restart_modal::show_finished(
                app,
                &carried.installed,
                carried.available.as_deref(),
                &meter,
            );
        }
    }
    if let Some(restored) = &resume.restored {
        // The restarted daemon already brought the sessions back with their
        // IDs, so the saved tabs open on them directly. The user agreed to
        // this when choosing Save and restart; there is nothing more to ask.
        let mut text = format!("{}\n{}", resume.notice, restored.summary());
        for reason in unopened {
            text.push_str(&format!(
                "\nA saved window could not be reopened: {reason}."
            ));
        }
        if let Some(path) = &resume.backup {
            text.push_str(&format!(
                "\nThe session configuration also remains saved at {}.",
                path.display()
            ));
        }
        app.full_update = Flow::Idle;
        // Every window, reopened from its saved view or the usual first
        // one, applies its saved tabs to the sessions that came back.
        reopen_views(app);
        show(app, &text, &[]);
        return;
    }
    if let Some(path) = &resume.backup {
        let text = format!("{}\nSession configuration saved at {}. Restore these sessions and relaunch their saved commands?", resume.notice, path.display());
        app.full_update = Flow::Restore(Box::new(resume));
        show(
            app,
            &text,
            &[
                ("Restore sessions", Action::Restore),
                ("Keep configuration for later", Action::KeepSaved),
            ],
        );
    } else {
        show(app, &resume.notice, &[]);
    }
}

/// A bare waiting file from before the consent was recorded. It is withdrawn.
const STALE_IDLE_MARK: &[u8] = b"waiting\n";
/// How often the idle watcher asks the daemon whether any session is left.
/// The request can sit for days, so this is not once a second.
const IDLE_POLL: std::time::Duration = std::time::Duration::from_secs(15);

/// The release and official plug-ins the user agreed would apply at idle.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct IdleConsent {
    /// The release to install. None means restart without installing a release.
    release: Option<String>,
    /// Sorted `id`, previous version, and next version for each pending plug-in.
    plugins: Vec<String>,
}

/// Where a restart-when-idle choice is remembered, next to this server's spaces.
pub(super) fn idle_restart_file() -> PathBuf {
    prismattyc_mux::spaces_dir().join("restart-when-idle")
}

fn idle_consent_for(plan: &Plan) -> Result<IdleConsent> {
    Ok(IdleConsent {
        release: plan.update_available.then(|| plan.available.clone()),
        plugins: pending_plugins(&find_mux_bin())?,
    })
}

fn pending_plugins(pmux: &Path) -> Result<Vec<String>> {
    let value: Value = serde_json::from_str(&probe(pmux, &["plugin", "pending"], CHECK_LIMIT)?)
        .context("the pending official plug-ins were not readable")?;
    if let Some(reason) = value["unchecked"].as_str() {
        anyhow::bail!("the pending official plug-ins could not be checked: {reason}");
    }
    anyhow::ensure!(
        value["result"] == "restart_pending",
        "the pending official plug-ins were not listed"
    );
    let mut plugins = Vec::new();
    for plugin in value["plugins"]
        .as_array()
        .context("the pending official plug-ins were not listed")?
    {
        let id = plugin["id"]
            .as_str()
            .context("a pending plug-in omitted its id")?;
        let from = plugin["from"].as_str().unwrap_or("");
        let to = plugin["to"]
            .as_str()
            .context("a pending plug-in omitted its version")?;
        anyhow::ensure!(
            !id.contains(['\t', '\n', '\r'])
                && !from.contains(['\t', '\n', '\r'])
                && !to.contains(['\t', '\n', '\r']),
            "a pending plug-in id or version is not a single line"
        );
        plugins.push(format!("{id}\t{from}\t{to}"));
    }
    plugins.sort();
    plugins.dedup();
    Ok(plugins)
}

fn encode_idle_consent(consent: &IdleConsent) -> String {
    let mut text = format!("v1\nrelease={}\n", consent.release.as_deref().unwrap_or(""));
    for plugin in &consent.plugins {
        text.push_str("plugin=");
        text.push_str(plugin);
        text.push('\n');
    }
    text
}

fn decode_idle_consent(bytes: &[u8]) -> Option<IdleConsent> {
    let text = std::str::from_utf8(bytes).ok()?;
    let mut lines = text.lines();
    if lines.next()? != "v1" {
        return None;
    }
    let release = lines.next()?.strip_prefix("release=")?;
    let release = if release.is_empty() {
        None
    } else {
        Some(release.to_string())
    };
    let mut plugins = Vec::new();
    for line in lines {
        let record = line.strip_prefix("plugin=")?;
        if record.split('\t').count() != 3 {
            return None;
        }
        plugins.push(record.to_string());
    }
    Some(IdleConsent { release, plugins })
}

/// Remember the release and plug-ins the user agreed to, until no session is running.
pub(super) fn remember_idle_restart(path: &Path, consent: &IdleConsent) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        prismattyc_mux::private_fs::create_dir(parent)?;
    }
    prismattyc_mux::private_fs::write(path, encode_idle_consent(consent).as_bytes())
}

/// Whether an idle restart may continue. A missing record, a failed fresh
/// check, or any difference withdraws it.
pub(super) fn idle_restart_matches(
    saved: Option<&IdleConsent>,
    fresh: Option<&IdleConsent>,
) -> bool {
    matches!((saved, fresh), (Some(saved), Some(fresh)) if saved == fresh)
}

/// The consent stored at `path`, if it is one this build understands.
pub(super) fn idle_restart_consent(path: &Path) -> Option<IdleConsent> {
    let mut file =
        match prismattyc_mux::private_fs::open(path, std::fs::OpenOptions::new().read(true)) {
            Ok(file) => file,
            Err(_) => return None,
        };
    let mut buf = Vec::new();
    if file.read_to_end(&mut buf).is_err() {
        return None;
    }
    if buf == STALE_IDLE_MARK {
        clear_idle_restart(path);
        return None;
    }
    decode_idle_consent(&buf)
}

/// Whether `path` is a restart-when-idle request. Anything else is ignored.
pub(super) fn idle_restart_waiting(path: &Path) -> bool {
    idle_restart_consent(path).is_some()
}

pub(super) fn clear_idle_restart(path: &Path) {
    match std::fs::remove_file(path) {
        Ok(()) => {}
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
        Err(error) => {
            eprintln!("prismattyc-host: could not clear the idle restart: {error}")
        }
    }
}

/// Withdraw a pending idle restart, including one left by an older build.
pub(super) fn withdraw_idle_restart() {
    clear_idle_restart(&idle_restart_file());
}

/// A waiting restart runs only after the last session has ended.
/// A session that starts later still waits.
pub(super) fn idle_restart_ready(waiting: bool, running_sessions: usize) -> bool {
    waiting && running_sessions == 0
}

/// Start the watcher when a request is waiting. The thread leaves the UI
/// thread alone and sends one event when a snapshot has no sessions.
pub(super) fn ensure_idle_watch(app: &App) {
    if !idle_restart_waiting(&idle_restart_file()) {
        return;
    }
    if app.idle_watch.swap(true, Ordering::Relaxed) {
        return;
    }
    let proxy = app.event_proxy.clone();
    let flag = Arc::clone(&app.idle_watch);
    let _ = std::thread::Builder::new()
        .name("idle-restart".into())
        .spawn(move || loop {
            std::thread::sleep(IDLE_POLL);
            if !idle_restart_waiting(&idle_restart_file()) {
                flag.store(false, Ordering::Relaxed);
                return;
            }
            let Some(running) =
                crate::attach_log::live_snapshot().map(|snapshot| snapshot.sessions.len())
            else {
                continue;
            };
            if idle_restart_ready(idle_restart_waiting(&idle_restart_file()), running) {
                flag.store(false, Ordering::Relaxed);
                let _ = proxy.send_event(UserAction::IdleRestartReady);
                return;
            }
        });
}

/// The watcher saw no sessions. Prepare again, and restart only if that is still true.
pub(super) fn begin_idle_restart(app: &mut App) {
    if !idle_restart_waiting(&idle_restart_file()) {
        return;
    }
    if app.idle_restart_commit || matches!(app.full_update, Flow::Busy | Flow::Installing(..)) {
        return;
    }
    app.update_confirm = ConfirmStyle::OneConfirm;
    app.idle_restart_commit = true;
    start_prepare(app);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_a_configuration_read_back_as_restorable_is_offered_as_a_backup() {
        let dir = std::env::temp_dir().join(format!("consent-only-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let consent = dir.join("consent.json");
        std::fs::write(
            &consent,
            r#"{"version":1,"consent_only":true,"session_ids":[1],"owners":[["work",null]],"space":{"version":1,"saved_at_unix":0,"sessions":[]}}"#,
        )
        .unwrap();
        let saved = dir.join("saved.json");
        std::fs::write(
            &saved,
            r#"{"version":1,"session_ids":[1],"owners":[["work",null]],"space":{"version":1,"saved_at_unix":0,"sessions":[]}}"#,
        )
        .unwrap();
        let missing = dir.join("missing.json");
        let garbled = dir.join("garbled.json");
        std::fs::write(&garbled, b"{not json").unwrap();

        assert_eq!(SavedFile::read(&consent), SavedFile::ConsentOnly);
        assert_eq!(SavedFile::read(&saved), SavedFile::Restorable);
        assert!(matches!(
            SavedFile::read(&missing),
            SavedFile::Unreadable(_)
        ));
        assert!(matches!(
            SavedFile::read(&garbled),
            SavedFile::Unreadable(_)
        ));

        // Save and restart: only the restorable file becomes the backup.
        let backup = |path: &Path| {
            restorable_backup(
                Some(path.to_owned()),
                true,
                false,
                Some(&SavedFile::read(path)),
            )
        };
        assert_eq!(backup(&saved), Some(saved.clone()));
        assert_eq!(backup(&consent), None);
        assert_eq!(backup(&missing), None, "a missing file is not a backup");
        assert_eq!(backup(&garbled), None);
        // Restart without saving, or restoring what was saved: no backup.
        let restorable = Some(&SavedFile::Restorable);
        assert_eq!(
            restorable_backup(Some(saved.clone()), false, false, restorable),
            None
        );
        assert_eq!(
            restorable_backup(Some(saved.clone()), true, true, restorable),
            None
        );

        // What a failed update says.
        assert_eq!(
            failure_context(Some(&saved), Some(&SavedFile::Restorable)),
            format!("Session configuration remains saved at {}", saved.display())
        );
        let unreadable = SavedFile::read(&missing);
        let text = failure_context(None, Some(&unreadable));
        assert!(text.contains("could not be read back"), "{text}");
        assert!(!text.contains("remains saved"), "{text}");
        let text = failure_context(None, Some(&SavedFile::ConsentOnly));
        assert!(text.contains("not saved as a backup"), "{text}");

        // What a failed relaunch says, with and without a backup.
        let error = anyhow::anyhow!("no app bundle");
        let text = relaunch_failure_text("Updated.", &error, None);
        assert!(
            text.contains("No session configuration backup was saved."),
            "{text}"
        );
        assert!(!text.contains("saved at"), "{text}");
        let text = relaunch_failure_text("Updated.", &error, Some(&saved));
        assert!(
            text.contains(&format!("saved at {}", saved.display())),
            "{text}"
        );
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[cfg(unix)]
    /// Tests that run commands through [`run`] hold this, so the check that
    /// a failed command leaves no output directory sees only its own.
    fn run_lock() -> std::sync::MutexGuard<'static, ()> {
        static RUN: std::sync::Mutex<()> = std::sync::Mutex::new(());
        RUN.lock()
            .unwrap_or_else(std::sync::PoisonError::into_inner)
    }

    #[cfg(unix)]
    fn fake_pmux(name: &str, body: &str) -> PathBuf {
        let dir = std::env::temp_dir().join(format!(
            "update-flow-{name}-{}-{}",
            std::process::id(),
            prismattyc_mux::host_render_status::unix_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("pmux");
        crate::test_support::write_script(&path, &format!("#!/bin/sh\n{body}\n"), "755");
        path
    }

    #[test]
    fn an_idle_restart_waits_while_a_session_remains_and_runs_when_none_do() {
        let dir = std::env::temp_dir().join(format!(
            "idle-restart-{}-{}",
            std::process::id(),
            prismattyc_mux::host_render_status::unix_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let file = dir.join("restart-when-idle");
        assert!(!idle_restart_waiting(&file));
        assert!(
            !idle_restart_ready(false, 0),
            "nothing was requested, so an empty server does not restart"
        );
        let consent = IdleConsent {
            release: Some("0.3.78".into()),
            plugins: vec!["monitor\t1.0.0\t1.1.0".into()],
        };
        remember_idle_restart(&file, &consent).expect("remember");
        assert_eq!(idle_restart_consent(&file), Some(consent));
        assert!(idle_restart_waiting(&file));
        assert!(
            !idle_restart_ready(true, 2),
            "sessions that are still running must keep the pmux server up"
        );
        assert!(idle_restart_ready(true, 0));
        std::fs::write(&file, b"no\n").unwrap();
        assert!(
            !idle_restart_waiting(&file),
            "a different file is not a request"
        );
        let again = IdleConsent {
            release: None,
            plugins: Vec::new(),
        };
        remember_idle_restart(&file, &again).unwrap();
        clear_idle_restart(&file);
        assert!(!idle_restart_waiting(&file));
        assert!(!file.exists());
        std::fs::write(&file, STALE_IDLE_MARK).unwrap();
        assert!(
            idle_restart_consent(&file).is_none(),
            "a bare waiting file is not consent"
        );
        assert!(!file.exists(), "a bare waiting file is withdrawn");
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[test]
    fn an_idle_restart_runs_only_for_the_release_and_plug_ins_that_were_confirmed() {
        let consent = IdleConsent {
            release: Some("0.3.78".into()),
            plugins: vec!["monitor\t1.0.0\t1.1.0".into()],
        };
        let same = decode_idle_consent(encode_idle_consent(&consent).as_bytes()).unwrap();
        assert_eq!(same, consent);
        let newer = IdleConsent {
            release: Some("0.3.79".into()),
            plugins: consent.plugins.clone(),
        };
        assert_ne!(newer, consent, "a later release was not confirmed");
        let extra = IdleConsent {
            release: consent.release.clone(),
            plugins: vec!["monitor\t1.0.0\t1.1.0".into(), "other\t\t1.0.0".into()],
        };
        assert_ne!(extra, consent, "a new plug-in was not confirmed");
        let none = IdleConsent {
            release: None,
            plugins: Vec::new(),
        };
        assert_ne!(
            IdleConsent {
                release: Some("0.3.78".into()),
                plugins: Vec::new(),
            },
            none,
            "a release that appeared later was not confirmed"
        );
        assert!(decode_idle_consent(b"waiting\n").is_none());
        assert!(decode_idle_consent(b"v1\nrelease=0.3.78\nplugin=broken\n").is_none());
        assert!(
            idle_restart_matches(Some(&consent), Some(&consent)),
            "the same release and plug-ins may restart"
        );
        assert!(
            !idle_restart_matches(Some(&consent), Some(&newer)),
            "a later release must not restart"
        );
        assert!(
            !idle_restart_matches(Some(&consent), Some(&extra)),
            "a new plug-in must not restart"
        );
        assert!(
            !idle_restart_matches(Some(&none), Some(&consent)),
            "a release that was not confirmed must not restart"
        );
        assert!(
            !idle_restart_matches(None, Some(&consent)),
            "a missing record must not restart"
        );
        assert!(
            !idle_restart_matches(Some(&consent), None),
            "a failed fresh check must not restart"
        );
    }

    #[cfg(unix)]
    #[test]
    fn a_child_left_holding_the_output_does_not_block_the_result() {
        let _run = run_lock();
        // The command starts a background process that keeps its standard
        // output open, as a started daemon could. Its pid is kept to end it.
        let pmux = fake_pmux(
            "held",
            r#"sleep 30 &
echo $! > "$(dirname "$0")/held.pid"
echo done
echo note >&2"#,
        );
        let started = std::time::Instant::now();
        let output = run(&pmux, &[]).unwrap();
        let elapsed = started.elapsed();
        let pid = std::fs::read_to_string(pmux.parent().unwrap().join("held.pid")).unwrap();
        let _ = prismattyc_process::status(std::process::Command::new("kill").arg(pid.trim()));
        assert_eq!(output, "done");
        assert!(
            elapsed < std::time::Duration::from_secs(10),
            "returned when the command exited, not when its child did: {elapsed:?}"
        );
        std::fs::remove_dir_all(pmux.parent().unwrap()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_server_too_busy_to_answer_reads_as_busy_not_failed() {
        let _run = run_lock();
        let pmux = fake_pmux("busy-plan", "exec sleep 30");
        let busy = prepare_failure(&sessions(&pmux).unwrap_err());
        assert!(busy.contains("The pmux server is busy"), "{busy}");
        assert!(busy.contains("Nothing was stopped"), "{busy}");
        assert!(!busy.contains("did not finish"), "{busy}");
        std::fs::remove_dir_all(pmux.parent().unwrap()).unwrap();

        // A server that answers with an error still shows that error.
        let pmux = fake_pmux("refused-plan", "echo 'foreign control socket' >&2; exit 1");
        let refused = prepare_failure(&sessions(&pmux).unwrap_err());
        assert!(refused.contains("foreign control socket"), "{refused}");
        assert!(!refused.contains("busy"), "{refused}");
        std::fs::remove_dir_all(pmux.parent().unwrap()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_hung_update_probe_is_stopped_at_its_deadline() {
        let _run = run_lock();
        // The probe starts a transfer of its own, as the update check does,
        // then hangs. The transfer holds a FIFO open for writing, so the
        // reader sees its end only once the transfer has stopped.
        let pmux = fake_pmux(
            "hung-probe",
            r#"sleep 30 > "$(dirname "$0")/transfer.fifo" &
sleep 30"#,
        );
        let fifo = pmux.parent().unwrap().join("transfer.fifo");
        let path = std::ffi::CString::new(fifo.to_string_lossy().as_bytes()).unwrap();
        // SAFETY: a valid C path and mode.
        assert_eq!(unsafe { libc::mkfifo(path.as_ptr(), 0o600) }, 0);
        let started = std::time::Instant::now();
        let transfer = std::thread::spawn(move || {
            let mut rest = Vec::new();
            std::fs::File::open(&fifo)
                .and_then(|mut file| file.read_to_end(&mut rest))
                .map(|_| std::time::Instant::now())
        });
        let error = format!("{:#}", sessions(&pmux).unwrap_err());
        let elapsed = started.elapsed();
        assert!(error.contains("did not finish"), "{error}");
        assert!(
            elapsed < std::time::Duration::from_secs(15),
            "the probe waited for the hung command: {elapsed:?}"
        );
        let ended = transfer.join().unwrap().unwrap();
        assert!(
            ended.duration_since(started) < std::time::Duration::from_secs(15),
            "the probe's child outlived the deadline: {:?}",
            ended.duration_since(started)
        );
        std::fs::remove_dir_all(pmux.parent().unwrap()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_command_reports_both_outputs_and_leaves_no_files() {
        let _run = run_lock();
        let pmux = fake_pmux("fails", "echo out; echo err >&2; exit 3");
        let before: std::collections::BTreeSet<_> = std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
            .filter(|name| {
                name.to_string_lossy()
                    .starts_with(&format!("prismattyc-run-{}-", std::process::id()))
            })
            .collect();
        let error = run(&pmux, &[]).unwrap_err().to_string();
        assert!(error.contains("out") && error.contains("err"), "{error}");
        let after: std::collections::BTreeSet<_> = std::fs::read_dir(std::env::temp_dir())
            .unwrap()
            .filter_map(|entry| entry.ok().map(|entry| entry.file_name()))
            .filter(|name| {
                name.to_string_lossy()
                    .starts_with(&format!("prismattyc-run-{}-", std::process::id()))
            })
            .collect();
        assert!(after.is_subset(&before), "output files removed: {after:?}");
        std::fs::remove_dir_all(pmux.parent().unwrap()).unwrap();
    }
    #[test]
    fn a_restart_report_names_the_sessions_the_daemon_brought_back() {
        let report = r#"{"components":[{"component":"daemon","status":"restarted"},{"component":"sessions","lost":["gone"],"restored":["work","notes"],"status":"partial"},{"component":"plugins","status":"reconciled"}],"status":"restart_results"}"#;
        let restored = Restored::from_report(report).expect("sessions entry");
        assert_eq!(restored.restored, ["work", "notes"]);
        assert_eq!(restored.lost, ["gone"]);
        let text = restored.summary();
        assert!(text.starts_with("Restored 2 sessions"), "{text}");
        assert!(text.contains("work, notes"), "{text}");
        assert!(text.contains("Not restored: gone."), "{text}");

        let without = r#"{"components":[{"component":"daemon","status":"restarted"}],"status":"restart_results"}"#;
        assert_eq!(
            Restored::from_report(without),
            None,
            "a CLI that did not restore"
        );
        assert_eq!(Restored::from_report("not json"), None);
    }

    #[test]
    fn restart_now_and_the_update_notice_skip_the_dialog_when_sessions_are_handed_over() {
        assert!(!confirm_needed(ConfirmStyle::OneConfirm, true, false));
        // With live updates off, sessions would restart: the dialog asks.
        assert!(confirm_needed(ConfirmStyle::OneConfirm, false, false));
        // After a hand-over that did not happen, the dialog asks.
        assert!(confirm_needed(ConfirmStyle::OneConfirm, true, true));
        // The command palette keeps its full review either way.
        assert!(confirm_needed(ConfirmStyle::Review, true, false));
        assert!(confirm_needed(ConfirmStyle::Review, false, false));
    }

    #[test]
    fn the_progress_note_follows_the_restart_command() {
        let file = PathBuf::from("/tmp/prismattyc-consent.json");
        let restorable = SavedFile::Restorable;
        let older = SavedFile::ConsentOnly;
        let unreadable = SavedFile::Unreadable("No such file or directory".into());
        // (case, saved, delete_consent, restore_saved, live_only, live
        // updates on, an argument the command carries, the note's mode)
        #[rustfmt::skip]
        let cases = [
            // Restart without saving ends the sessions even with live
            // updates on: nothing is handed over or saved.
            ("without saving", Some(&restorable), true, false, false, true, "--delete-consented-config", Sessions::Discard),
            ("without saving, older server", Some(&older), true, false, false, true, "--delete-consented-config", Sessions::Discard),
            // `pmux restart` reads the consented list before it stops or
            // deletes anything: a file it cannot read stops nothing.
            ("without saving, unreadable", Some(&unreadable), true, false, false, true, "--delete-consented-config", Sessions::Unread),
            ("save, unreadable", Some(&unreadable), false, false, false, true, "--consented-config", Sessions::Unread),
            ("one step, unreadable", Some(&unreadable), false, false, true, true, "--live-only", Sessions::Unread),
            // A server still down after the preflight starts from its saved
            // workspace; there is nothing running to hand over.
            ("down server", None, true, true, false, true, "--restore-workspace", Sessions::FromWorkspace),
            ("down server, one step", None, true, true, true, true, "--restore-workspace", Sessions::FromWorkspace),
            // Save and restart: handed over, or saved and restored.
            ("save", Some(&restorable), false, false, false, true, "--consented-config", Sessions::HandOver),
            ("save, live updates off", Some(&restorable), false, false, false, false, "--consented-config", Sessions::Stop),
            // A reviewed Save and restart of a server one protocol generation
            // behind: its consent file is no backup, and a refused hand-over
            // leaves the old sessions running.
            ("save, older server", Some(&older), false, false, false, true, "--consented-config", Sessions::HandOverOnly),
            ("save, older server, live updates off", Some(&older), false, false, false, false, "--consented-config", Sessions::Kept),
            // The dialog-less restart runs `--live-only`.
            ("one step", Some(&restorable), false, false, true, true, "--live-only", Sessions::HandOverOnly),
        ];
        for (case, saved, delete_consent, restore_saved, live_only, hands_off, arg, sessions) in
            cases
        {
            let consent = saved.map(|_| file.as_path());
            let args = restart_daemon_args(consent, delete_consent, restore_saved, live_only);
            assert!(args.iter().any(|a| a == arg), "{case}: {args:?}");
            assert_eq!(
                restart_sessions(saved, delete_consent, restore_saved, live_only, hands_off),
                sessions,
                "{case}"
            );
        }
    }

    /// The install opens the meter on its first guess, then corrects the
    /// note once it has checked the server and read the saved list back.
    /// The events come from [`prepare_restart`] and reach the meter through
    /// the dialog's own handler.
    #[cfg(unix)]
    #[test]
    fn the_install_corrects_the_note_once_it_checks_the_server() {
        let _run = run_lock();
        // A server with one session. `session-config save` copies `saves`
        // next to the script to the snapshot (the last argument), or writes
        // nothing without it.
        let pmux = fake_pmux(
            "prepare",
            r#"dir=$(dirname "$0")
for last; do :; done
case " $* " in
*" restart --plan "*) echo '{"sessions":[[1,"main"]]}' ;;
*" session-config save "*) if [ -f "$dir/saves" ]; then cp "$dir/saves" "$last"; fi ;;
*) exit 2 ;;
esac"#,
        );
        let dir = pmux.parent().unwrap().to_path_buf();
        let plan = Plan {
            installed: "0.4.0".into(),
            available: "0.4.0".into(),
            update_available: false,
            sessions: vec![(1, "main".into())],
        };
        let stopping = "Stopping the running sessions and restarting each component.";
        // (case, the server is down, what `session-config save` writes,
        // the note at the restart step)
        let cases = [
            (
                "current",
                false,
                Some(r#"{"version":1,"sessions":[]}"#),
                stopping,
            ),
            (
                "older",
                false,
                Some(r#"{"consent_only":true}"#),
                "This restart cannot hand the sessions over, so it stops nothing and they keep \
                 running.",
            ),
            (
                "missing",
                false,
                None,
                "The saved session list could not be read back. The restart reads it again before anything stops: if it still cannot, nothing is stopped; if it can, the restart goes ahead as chosen.",
            ),
            (
                "down",
                true,
                None,
                "Starting the pmux server from its saved workspace and restarting each component.",
            ),
        ];
        for (case, down, saves, note) in cases {
            let _ = std::fs::remove_file(dir.join("saves"));
            if let Some(body) = saves {
                std::fs::write(dir.join("saves"), body).unwrap();
            }
            let mode = if down {
                MainRestart::RestoreSaved
            } else {
                MainRestart::Snapshot
            };
            let mut meter = install_meter(&plan, true, false);
            // A restart of the installed version opens on the restart step,
            // with the guess that this generation's server is saved.
            assert_eq!(meter.note(), stopping, "{case}");
            let events = std::cell::RefCell::new(Vec::new());
            let snapshot = dir.join(format!("{case}.json"));
            prepare_restart(&plan, &pmux, mode, true, false, || Ok(snapshot), &|event| {
                events.borrow_mut().push(event)
            })
            .unwrap_or_else(|error| panic!("{case}: {error:#}"));
            for event in events.into_inner() {
                meter_event(&mut meter, &event);
            }
            meter.apply(&restart_progress("Saving the sessions", 1, 3));
            assert_eq!(meter.note(), note, "{case}");
            assert!(!meter.note().contains("saved and come back"), "{case}");
        }

        // A read error that passes: with **Restart without saving** the
        // host cannot read the list, but the restart reads it again and,
        // finding it, still ends the sessions. The note must not say
        // nothing stops.
        let _ = std::fs::remove_file(dir.join("saves"));
        let snapshot = dir.join("passing.json");
        let mut meter = install_meter(&plan, false, false);
        let events = std::cell::RefCell::new(Vec::new());
        let prepared = prepare_restart(
            &plan,
            &pmux,
            MainRestart::Snapshot,
            false,
            false,
            || Ok(snapshot.clone()),
            &|event| events.borrow_mut().push(event),
        )
        .unwrap();
        for event in events.into_inner() {
            meter_event(&mut meter, &event);
        }
        assert!(
            matches!(prepared.saved, Some(SavedFile::Unreadable(_))),
            "{:?}",
            prepared.saved
        );
        // The file turns up before the restart reads it.
        std::fs::write(&snapshot, r#"{"version":1,"sessions":[]}"#).unwrap();
        let args = restart_daemon_args(
            prepared.file.as_deref(),
            prepared.delete_consent,
            prepared.restore_saved,
            false,
        );
        assert!(
            args.iter().any(|arg| arg == "--delete-consented-config"),
            "{args:?}"
        );
        meter.apply(&restart_progress("Stopping the sessions", 1, 3));
        let note = meter.note();
        assert!(
            note.contains("if it can, the restart goes ahead as chosen"),
            "{note}"
        );
        assert!(!note.contains("keep running"), "{note}");
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The one-step restart runs `--live-only`. When the new server does not
    /// take the sessions, pmux stops nothing and says so; the app stops there
    /// and asks, with the reason, before anything is stopped another way.
    #[cfg(unix)]
    #[test]
    fn a_refused_hand_off_stops_the_update_and_asks_before_stopping_sessions() {
        let deferred = r#"{"status":"restart_results","components":[{"component":"daemon","status":"deferred","live_only":true,"detail":"the new pmux server refused the hand-over: a pane did not pause"},{"component":"plugins","status":"pending"}]}"#;
        let pmux = fake_pmux(
            "live-only",
            &format!(
                r#"echo "$*" >> "$(dirname "$0")/args"
case " $* " in *" --live-only "*) echo '{deferred}';; *) echo '{{"status":"restart_results","components":[{{"component":"daemon","status":"restarted"}}]}}';; esac"#
            ),
        );
        let saved = PathBuf::from("/tmp/prismattyc-consent.json");
        let mut args = restart_daemon_args(Some(&saved), false, false, true);
        args.extend(["--worker".into(), "--json".into()]);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let error = restart_daemon(&pmux, &args, "0.4.0", true, &|_| {}).unwrap_err();
        let HandOffDeferred(reason) = error
            .downcast_ref::<HandOffDeferred>()
            .unwrap_or_else(|| panic!("not a deferral: {error:#}"));
        assert!(reason.contains("a pane did not pause"), "{reason}");
        let ran = std::fs::read_to_string(pmux.parent().unwrap().join("args")).unwrap();
        assert!(ran.contains("--live-only"), "{ran}");
        // The next check opens the dialog, and says why, before any stop.
        assert!(confirm_needed(ConfirmStyle::OneConfirm, true, true));
        assert!(hand_off_question(reason).contains("Nothing was stopped"));
        // A hand-over that happened, or a restart the user agreed to, is no
        // deferral.
        for report in [
            r#"{"components":[{"component":"daemon","status":"updated_live","version":"0.4.0"}]}"#,
            r#"{"components":[{"component":"daemon","status":"restarted"}]}"#,
            r#"{"components":[{"component":"daemon","status":"deferred","detail":"sessions are running"}]}"#,
        ] {
            assert_eq!(hand_off_deferred(report), None, "{report}");
        }
        std::fs::remove_dir_all(pmux.parent().unwrap()).unwrap();
    }

    /// A restart that rolled the update back comes through the restart as a
    /// report, and reads as a rollback of the release it attempted, with the
    /// restart's own one-line reason. Any other daemon result is none.
    #[cfg(unix)]
    #[test]
    fn a_rolled_back_restart_reads_as_a_rollback_with_its_reason() {
        let rolled_back = r#"{"status":"restart_results","components":[{"component":"daemon","status":"rolled_back","version":"0.3.9","attempted":"0.4.0","detail":"The update to 0.4.0 did not start (the new pmux server 0.4.0 ended before it was found healthy) and was rolled back. Your sessions kept running on 0.3.9."},{"component":"sessions","status":"kept","kept":["work"],"restored":[],"failed":[]}]}"#;
        let pmux = fake_pmux("rolled-back", &format!("echo '{rolled_back}'"));
        let args = ["restart", "--daemon", "--worker", "--json"];
        let error = restart_daemon(&pmux, &args, "0.4.0", true, &|_| {}).unwrap_err();
        let found = error
            .downcast_ref::<UpdateRolledBack>()
            .unwrap_or_else(|| panic!("not a rollback: {error:#}"));
        assert_eq!(found.release, "0.4.0");
        assert!(
            found.notice.starts_with("The update to 0.4.0 did not start (the new pmux server 0.4.0 ended before it was found healthy) and was rolled back."),
            "{}",
            found.notice
        );
        // The sessions kept running there; a lost new server with no
        // standby restores them instead, and the windows reattach.
        assert!(!found.restored);
        let restored = update_rolled_back(
            r#"{"components":[{"component":"daemon","status":"rolled_back","version":"0.3.9","attempted":"0.4.0","sessions":"restored","detail":"The update to 0.4.0 did not start (the new pmux server did not answer in 20s) and was rolled back. Your sessions were restored on 0.3.9 from the saved workspace; their programs were started again."}]}"#,
            "0.4.0",
            true,
        )
        .expect("a rollback");
        assert!(restored.restored);
        // Without a reason or the attempted release it still names both.
        let bare = update_rolled_back(
            r#"{"components":[{"component":"daemon","status":"rolled_back"}]}"#,
            "0.4.1",
            true,
        )
        .expect("a rollback");
        assert_eq!(bare.release, "0.4.1");
        assert_eq!(
            bare.notice,
            "The update to 0.4.1 did not start and was rolled back."
        );
        for report in [
            r#"{"components":[{"component":"daemon","status":"updated_live","version":"0.4.0"}]}"#,
            r#"{"components":[{"component":"daemon","status":"restarted"}]}"#,
            r#"{"components":[{"component":"sessions","status":"rolled_back"}]}"#,
            "not json",
        ] {
            assert!(
                update_rolled_back(report, "0.4.0", true).is_none(),
                "{report}"
            );
        }
        std::fs::remove_dir_all(pmux.parent().unwrap()).unwrap();
    }

    /// The first rollback of a release sets the next idle restart to try it
    /// once more; a second one does not, and says how to install it anyway.
    #[test]
    fn a_rolled_back_release_is_tried_once_more_when_idle_then_held() {
        let dir = std::env::temp_dir().join(format!(
            "after-rollback-{}-{}",
            std::process::id(),
            prismattyc_mux::host_render_status::unix_ms()
        ));
        let record = dir.join("rolled-back-release");
        let idle = dir.join("restart-when-idle");
        let rolled_back = UpdateRolledBack {
            release: "0.4.0".into(),
            notice: "The update to 0.4.0 did not start (it crashed) and was rolled back.".into(),
            installs: true,
            restored: false,
        };
        let plugins = || Ok(vec!["monitor\t1.0.0\t1.1.0".to_string()]);

        let (text, try_again) = after_rollback(&rolled_back, &record, &idle, plugins);
        assert!(try_again);
        assert_eq!(
            text,
            "The update to 0.4.0 did not start (it crashed) and was rolled back.\nIt is tried once more after the last session ends."
        );
        assert_eq!(
            idle_restart_consent(&idle),
            Some(IdleConsent {
                release: Some("0.4.0".into()),
                plugins: vec!["monitor\t1.0.0\t1.1.0".into()],
            })
        );
        // The idle restart ran and was rolled back again.
        clear_idle_restart(&idle);
        let (text, try_again) = after_rollback(&rolled_back, &record, &idle, plugins);
        assert!(!try_again);
        assert!(
            text.ends_with("It was rolled back before, so it is not offered again automatically. Update and restart still installs it."),
            "{text}"
        );
        assert!(!idle_restart_waiting(&idle));
        assert!(crate::update_reoffer::held(&record, "0.4.0"));

        // A newer release that is rolled back is tried once more, but an
        // idle restart that cannot be set says so.
        let newer = UpdateRolledBack {
            release: "0.4.1".into(),
            notice: "The update to 0.4.1 did not start and was rolled back.".into(),
            installs: true,
            restored: false,
        };
        let (text, try_again) = after_rollback(&newer, &record, &idle, || {
            anyhow::bail!("the pending official plug-ins were not listed")
        });
        assert!(!try_again);
        assert!(
            text.ends_with("It could not be set to try again later: the pending official plug-ins were not listed"),
            "{text}"
        );
        assert!(!idle_restart_waiting(&idle));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    /// A restart of the installed release that is rolled back is tried once
    /// more as a restart: the idle restart's fresh check of a plan with no
    /// new release must agree with what was saved, or it would be withdrawn
    /// instead of run.
    #[test]
    fn a_rolled_back_restart_without_a_new_release_is_retried_as_a_restart() {
        let dir = std::env::temp_dir().join(format!(
            "restart-rollback-{}-{}",
            std::process::id(),
            prismattyc_mux::host_render_status::unix_ms()
        ));
        let record = dir.join("rolled-back-release");
        let idle = dir.join("restart-when-idle");
        let rolled_back = UpdateRolledBack {
            release: "0.4.0".into(),
            notice: "The update to 0.4.0 did not start (it crashed) and was rolled back.".into(),
            installs: false,
            restored: false,
        };
        let plugins = || Ok(Vec::new());
        let (text, try_again) = after_rollback(&rolled_back, &record, &idle, plugins);
        assert!(try_again, "{text}");
        // What `idle_consent_for` gives a plan with nothing newer to install.
        let fresh = IdleConsent {
            release: None,
            plugins: Vec::new(),
        };
        let saved = idle_restart_consent(&idle);
        assert!(
            idle_restart_matches(saved.as_ref(), Some(&fresh)),
            "{saved:?}"
        );
        clear_idle_restart(&idle);
        let (text, try_again) = after_rollback(&rolled_back, &record, &idle, plugins);
        assert!(!try_again);
        assert!(
            text.ends_with("It was rolled back before, so it is not tried again automatically. Restart now still tries it."),
            "{text}"
        );
        assert!(!idle_restart_waiting(&idle));
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_receipt_that_names_kept_and_failed_sessions_reads_as_a_live_update() {
        let report = r#"{"components":[{"component":"daemon","status":"updated_live","version":"0.4.0"},{"component":"sessions","status":"partial","kept":["work"],"restored":[],"failed":["gone"],"lost":["gone"]}],"status":"restart_results"}"#;
        let text = Restored::from_report(report)
            .expect("sessions entry")
            .summary();
        assert!(
            text.starts_with("1 session kept running through the update: work."),
            "{text}"
        );
        assert!(
            text.contains("Not running after the update: gone."),
            "{text}"
        );
        let all_kept = r#"{"components":[{"component":"daemon","status":"updated_live","version":"0.4.0"},{"component":"sessions","status":"kept","kept":["work","notes"],"restored":[],"failed":[]}],"status":"restart_results"}"#;
        assert_eq!(
            Restored::from_report(all_kept).unwrap().summary(),
            "2 sessions kept running through the update: work, notes."
        );
    }

    #[test]
    fn a_live_update_says_the_sessions_kept_running() {
        let live = r#"{"components":[{"component":"daemon","status":"updated_live","version":"0.4.0"},{"component":"sessions","lost":[],"restored":["work","notes"],"status":"restored"},{"component":"plugins","status":"reconciled"}],"status":"restart_results"}"#;
        assert!(updated_live(live));
        let kept = Restored::from_report(live).expect("sessions entry");
        let text = kept.summary();
        assert_eq!(
            text,
            "2 sessions kept running through the update: work, notes."
        );
        assert!(
            !text.contains("Restored") && !text.contains("started again"),
            "{text}"
        );
        assert_eq!(
            daemon_line(true, "0.4.0"),
            "The pmux server moved to 0.4.0 without stopping; running sessions kept running."
        );
        let one_lost = r#"{"components":[{"component":"daemon","status":"updated_live","version":"0.4.0"},{"component":"sessions","lost":["gone"],"restored":["work"],"status":"partial"}],"status":"restart_results"}"#;
        let text = Restored::from_report(one_lost).unwrap().summary();
        assert!(
            text.starts_with("1 session kept running through the update: work."),
            "{text}"
        );
        assert!(
            text.contains("Not running after the update: gone."),
            "{text}"
        );

        // The fallback path (live update skipped or unavailable) restarted
        // the daemon, and keeps the restart wording.
        let fallback = r#"{"components":[{"component":"daemon","status":"live_update_skipped","detail":"refused"},{"component":"daemon","status":"restarted"},{"component":"sessions","lost":[],"restored":["work"],"status":"restored"}],"status":"restart_results"}"#;
        assert!(!updated_live(fallback));
        let restarted = Restored::from_report(fallback).unwrap();
        assert!(
            restarted.summary().starts_with("Restored 1 session"),
            "{}",
            restarted.summary()
        );
        assert_eq!(
            daemon_line(false, "0.4.0"),
            "The daemon restarted on 0.4.0."
        );
        assert!(!updated_live("not json"));
    }

    #[test]
    fn a_captured_live_receipt_reads_as_kept_running() {
        // Printed by `pmux restart --daemon --stop-sessions --consented-config
        // ... --worker --json` after a live hand-over (live-update-result-e2e.py).
        let receipt = r#"{"components":[{"component":"daemon","status":"updated_live","version":"0.3.81"},{"component":"sessions","lost":[],"restored":["default","alpha","beta"],"status":"restored"},{"changed":[],"component":"plugins","failures":[],"status":"reconciled"}],"status":"restart_results"}"#;
        assert!(updated_live(receipt));
        assert_eq!(
            Restored::from_report(receipt).unwrap().summary(),
            "3 sessions kept running through the update: default, alpha, beta."
        );
    }

    #[test]
    fn a_live_resume_round_trips_and_an_older_resume_reads_as_restarted() {
        let kept = Restored {
            restored: vec!["work".into()],
            lost: Vec::new(),
            live: true,
        };
        let json = serde_json::to_string(&kept).unwrap();
        assert!(json.contains("\"live\":true"), "{json}");
        assert_eq!(serde_json::from_str::<Restored>(&json).unwrap(), kept);
        // An app from before this field wrote no `live`: it reads as a restart.
        let older: Restored = serde_json::from_str(r#"{"restored":["work"],"lost":[]}"#).unwrap();
        assert!(!older.live);
        assert!(older.summary().starts_with("Restored 1 session"));
    }

    #[test]
    fn an_unconfirmed_restore_keeps_the_saved_configuration_question() {
        // The restart could not read the new daemon's sessions: nothing is
        // known to be back, so the app must still offer the saved file.
        let unconfirmed = r#"{"components":[{"component":"sessions","status":"unconfirmed","saved":["work"],"detail":"connect failed"}],"status":"restart_results"}"#;
        assert_eq!(Restored::from_report(unconfirmed), None);
        let without_lists = r#"{"components":[{"component":"sessions","status":"restored"}],"status":"restart_results"}"#;
        assert_eq!(Restored::from_report(without_lists), None);
        let unknown = r#"{"components":[{"component":"sessions","status":"later","restored":[],"lost":[]}],"status":"restart_results"}"#;
        assert_eq!(Restored::from_report(unknown), None);
    }

    #[test]
    fn an_older_app_relaunch_still_asks_before_restoring() {
        // The relaunch payload written by an app from before automatic
        // restore has no `restored` field; the new app must then ask.
        let older: Resume =
            serde_json::from_str(r#"{"notice":"done","backup":"/tmp/saved.json"}"#).unwrap();
        assert!(older.restored.is_none());
        assert!(older.backup.is_some());
        assert!(older.progress.is_none(), "no meter to finish");
        let newer = Resume {
            notice: "done".into(),
            backup: None,
            restored: Some(Restored {
                restored: vec!["work".into()],
                lost: Vec::new(),
                live: false,
            }),
            views: Vec::new(),
            progress: None,
        };
        let round: Resume = serde_json::from_str(&serde_json::to_string(&newer).unwrap()).unwrap();
        assert_eq!(round.restored, newer.restored);
    }

    #[test]
    fn the_relaunched_app_finishes_the_meter_the_update_carried() {
        let mut meter = Meter::new(true);
        meter.apply(&Progress::Install {
            item: "core binaries".into(),
        });
        meter.apply(&restart_progress("Relaunching the app", 7, 5));
        let resume = Resume {
            notice: "done".into(),
            backup: None,
            restored: None,
            views: Vec::new(),
            progress: Some(Carried {
                installed: "0.3.71".into(),
                available: Some("0.3.72".into()),
                meter: Some(meter),
                open_windows: restart_progress("Opening the windows", 8, 5),
            }),
        };
        // The meter crosses the relaunch in the environment, as text.
        let relaunched: Resume =
            serde_json::from_str(&serde_json::to_string(&resume).unwrap()).unwrap();
        let carried = relaunched.progress.unwrap();
        let finished = carried.finish().unwrap();
        assert_eq!(
            finished.lines(),
            [
                "Finished step 4 of 4: Restart",
                "Opening the windows (8 of 8)"
            ]
        );
        assert_eq!(finished.bar().1, "100%");
        assert_eq!(
            finished.receipt(),
            [
                "Download: done",
                "Verify: done",
                "Install: done",
                "Restart: done"
            ]
        );
        let without_meter = Carried {
            meter: None,
            ..carried
        };
        assert!(without_meter.finish().is_none(), "nothing to finish");
    }

    // The launcher-step tests that use it run on Linux and macOS only.
    #[cfg(unix)]
    fn update_plan(installed: &str, available: &str) -> Plan {
        Plan {
            installed: installed.into(),
            available: available.into(),
            update_available: true,
            sessions: Vec::new(),
        }
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn the_update_includes_the_monitor_launcher_checked_against_the_previous_release() {
        let pmux = fake_pmux(
            "launcher",
            r#"echo "$@" > "$(dirname "$0")/args"
echo '{"status":"repaired","binary":"pmux-activity-monitor","version":"0.3.73","warning":null}'"#,
        );
        let steps = std::cell::RefCell::new(Vec::new());
        let line = monitor_launcher(&pmux, &update_plan("0.3.72", "0.3.73"), &|event| {
            steps.borrow_mut().push(format!("{event:?}"));
        });
        assert_eq!(line, "Monitor launcher: installed 0.3.73\n");
        let args = std::fs::read_to_string(pmux.with_file_name("args")).unwrap();
        assert_eq!(
            args.trim(),
            "update --repair-monitor-launcher --json --from-monitor-version 0.3.72"
        );
        assert_eq!(
            *steps.borrow(),
            ["Doing(\"Updating the monitor launcher\")"]
        );
    }

    #[cfg(all(unix, not(target_os = "macos")))]
    #[test]
    fn a_launcher_that_cannot_be_replaced_is_kept_and_named_without_stopping_the_update() {
        let pmux = fake_pmux(
            "launcher-kept",
            "echo 'Error: existing monitor does not match the immutable official source asset' >&2\nexit 1",
        );
        let line = monitor_launcher(&pmux, &update_plan("0.3.72", "0.3.73"), &|_| {});
        let lines: Vec<&str> = line.lines().collect();
        assert_eq!(
            lines[0],
            "Monitor launcher: kept the existing launcher: existing monitor does not match the immutable official source asset"
        );
        assert!(
            lines[1].contains("pmux update --repair-monitor-launcher --from-monitor-version"),
            "{line}"
        );
    }

    #[cfg(target_os = "macos")]
    #[test]
    fn the_macos_app_carries_its_own_monitor_launcher() {
        let pmux = fake_pmux("launcher-macos", r#"echo ran > "$(dirname "$0")/args""#);
        let line = monitor_launcher(&pmux, &update_plan("0.3.72", "0.3.73"), &|_| {});
        assert_eq!(line, "");
        assert!(!pmux.with_file_name("args").exists());
    }

    #[test]
    fn a_restart_without_a_new_release_expects_the_installed_version() {
        let plan = |installed: &str, available: &str, update_available| Plan {
            installed: installed.into(),
            available: available.into(),
            update_available,
            sessions: Vec::new(),
        };
        // A build newer than the newest release restarts on itself, not on
        // the older release it would never install.
        assert_eq!(plan("0.3.72", "0.3.71", false).target(), "0.3.72");
        assert_eq!(plan("0.3.71", "0.3.71", false).target(), "0.3.71");
        assert_eq!(plan("0.3.70", "0.3.71", true).target(), "0.3.71");
    }

    #[test]
    fn incomplete_or_mixed_installations_cannot_report_success() {
        let absent = serde_json::json!({"installed": []});
        assert!(verify_installed_versions(&absent, "0.3.41").is_err());
        let mixed = serde_json::json!({"installed": [
            {"component":"pmux", "version":"pmux 0.3.41"},
            {"component":"pmuxd", "version":"pmuxd 0.3.38"},
            {"component":"pmux-attach", "version":"pmux-attach 0.3.41"},
            {"component":"prismattyc-host", "version":"prismattyc-host 0.3.41"},
            {"component":"pmux-mcp", "version":"pmux-mcp 0.3.41"},
            {"component":"prismattyc", "version":"prismattyc 0.3.41"}
        ]});
        let error = verify_installed_versions(&mixed, "0.3.41")
            .unwrap_err()
            .to_string();
        assert!(error.contains("pmuxd 0.3.38"), "{error}");
        assert!(error.contains("expected 0.3.41"), "{error}");
    }
    #[test]
    fn only_other_app_processes_are_restarted_and_reported() {
        let versions = serde_json::json!({"running": [
            {"component":"host","pid":10,"version":"0.3.69"},
            {"component":"host","pid":11,"version":"0.3.69"},
            {"component":"mcp","pid":12,"version":"0.3.69"},
            {"component":"host","pid":13,"version":"0.3.69"}
        ]});
        assert_eq!(other_host_pids(&versions, 10), vec![11, 13]);
        assert!(other_host_pids(&serde_json::json!({"running": []}), 10).is_empty());
    }

    #[test]
    fn other_windows_left_on_the_old_release_are_named_with_a_next_action() {
        let versions = serde_json::json!({"running": [
            {"component":"host","pid":11,"version":"0.3.70"},
            {"component":"host","pid":13,"version":"0.3.69"}
        ]});
        let restart = r#"{"status":"restart_results","components":[
            {"component":"host","response":{"status":"restarted","detail":"","version":"0.3.70"}},
            {"component":"host","response":{"status":"deferred","detail":"Restart deferred: this window owns blank terminals; close those terminals before restarting the host","version":"0.3.69"}}
        ]}"#;
        let lines = other_host_lines(Some(restart), &versions, "0.3.70");
        assert!(lines.contains("blank terminals"), "{lines}");
        assert!(lines.contains("Next:"), "{lines}");
        assert!(
            lines.contains("process 13 still reports 0.3.69, not 0.3.70"),
            "{lines}"
        );
        assert!(!lines.contains("process 11"), "{lines}");
    }

    #[test]
    fn nothing_is_reported_when_every_other_window_restarted() {
        let versions = serde_json::json!({"running": [
            {"component":"host","pid":11,"version":"0.3.70"}
        ]});
        let restart = r#"{"components":[{"component":"host","response":{"status":"restarted","detail":""}}]}"#;
        assert_eq!(other_host_lines(Some(restart), &versions, "0.3.70"), "");
        assert_eq!(other_host_lines(None, &versions, "0.3.70"), "");
    }

    #[test]
    fn an_unconfirmed_restart_asks_for_a_reopen() {
        let restart =
            r#"{"components":[{"component":"host","status":"pending","request_id":"x"}]}"#;
        let lines = other_host_lines(Some(restart), &serde_json::json!({"running": []}), "0.3.70");
        assert!(lines.contains("did not confirm"), "{lines}");
        assert!(lines.contains("close and reopen"), "{lines}");
    }

    #[test]
    fn progress_lines_are_forwarded_in_order_and_other_lines_kept() {
        let first = Progress::Download {
            item: "pmux".into(),
            received: 10,
            total: 40,
        };
        let second = Progress::Verify {
            item: "pmux".into(),
            index: 1,
            count: 6,
        };
        let input = format!(
            "Downloading pmux 0.3.70\n{}\n{}\nwarning: slow mirror\n",
            progress::line(&first),
            progress::line(&second)
        );
        let mut seen = Vec::new();
        let messages = read_progress(input.as_bytes(), &mut |event| seen.push(event));
        assert_eq!(seen, [first, second]);
        assert_eq!(messages, "Downloading pmux 0.3.70\nwarning: slow mirror\n");
    }

    #[cfg(unix)]
    #[test]
    fn a_running_update_streams_progress_and_returns_its_report() {
        let event = Progress::Install {
            item: "core binaries".into(),
        };
        let pmux = fake_pmux(
            "stream",
            &format!(
                "echo 'Downloading pmux' >&2\necho '{}' >&2\necho '{{\"status\":\"installed\"}}'",
                progress::line(&event)
            ),
        );
        let seen = std::cell::RefCell::new(Vec::new());
        let report = |event| seen.borrow_mut().push(event);
        let output = update_with_progress(&pmux, &report).unwrap();
        assert_eq!(output, r#"{"status":"installed"}"#);
        let seen = seen.into_inner();
        assert!(
            matches!(seen.as_slice(), [Event::Progress(p)] if *p == event),
            "{seen:?}"
        );
        std::fs::remove_dir_all(pmux.parent().unwrap()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_update_reports_its_messages_but_not_progress_lines() {
        let pmux = fake_pmux(
            "fail",
            &format!(
                "echo '{}' >&2\necho 'download digest mismatch for pmuxd' >&2\nexit 1",
                progress::line(&Progress::Download {
                    item: "pmuxd".into(),
                    received: 1,
                    total: 2
                })
            ),
        );
        let error = update_with_progress(&pmux, &|_| {})
            .unwrap_err()
            .to_string();
        assert!(
            error.contains("download digest mismatch for pmuxd"),
            "{error}"
        );
        assert!(!error.contains(progress::PREFIX), "{error}");
        std::fs::remove_dir_all(pmux.parent().unwrap()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn an_older_cli_without_progress_still_updates() {
        let _run = run_lock();
        // The release CLI's wording for an option it does not know.
        let pmux = fake_pmux(
            "older",
            r#"for arg in "$@"; do
  if [ "$arg" = --progress ]; then
    echo 'unknown release update option "--progress"; use --help' >&2
    exit 1
  fi
done
echo '{"status":"installed"}'"#,
        );
        let output = update_with_progress(&pmux, &|_| {}).unwrap();
        assert_eq!(output, r#"{"status":"installed"}"#);
        std::fs::remove_dir_all(pmux.parent().unwrap()).unwrap();
    }
    #[cfg(unix)]
    fn restarts(seen: Vec<Event>) -> Vec<(String, usize, usize)> {
        seen.into_iter()
            .map(|event| match event {
                Event::Progress(Progress::Restart { item, index, count }) => (item, index, count),
                other => panic!("not a restart step: {other:?}"),
            })
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn the_daemon_restart_steps_count_the_apps_own_steps() {
        let step = |item: &str, index| {
            progress::line(&Progress::Restart {
                item: item.into(),
                index,
                count: 5,
            })
        };
        let pmux = fake_pmux(
            "restart-steps",
            &format!(
                "echo '{}' >&2\necho 'a plain message' >&2\necho '{}' >&2\necho '{{\"status\":\"restart_results\"}}'",
                step("Saving the sessions", 1),
                step("Stopping the old daemon", 2)
            ),
        );
        let seen = std::cell::RefCell::new(Vec::new());
        let report = |event| seen.borrow_mut().push(event);
        let (output, steps) =
            restart_daemon(&pmux, &["restart", "--json"], "0.4.0", true, &report).unwrap();
        assert_eq!(output, r#"{"status":"restart_results"}"#);
        assert_eq!(steps, 5);
        assert_eq!(
            restarts(seen.into_inner()),
            [
                ("Saving the sessions".into(), 1, 8),
                ("Stopping the old daemon".into(), 2, 8)
            ],
            "the app's MCP adapter, relaunch and window steps follow the daemon's five"
        );
        std::fs::remove_dir_all(pmux.parent().unwrap()).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn an_older_cli_restarts_the_daemon_as_one_step() {
        let _run = run_lock();
        // The restart command's wording for an option it does not know.
        let pmux = fake_pmux(
            "restart-older",
            r#"for arg in "$@"; do
  if [ "$arg" = --progress ]; then
    echo 'Error: unknown restart option "--progress"; use pmux restart --help' >&2
    exit 1
  fi
done
echo '{"status":"restart_results"}'"#,
        );
        let seen = std::cell::RefCell::new(Vec::new());
        let report = |event| seen.borrow_mut().push(event);
        let (output, steps) =
            restart_daemon(&pmux, &["restart", "--json"], "0.4.0", true, &report).unwrap();
        assert_eq!(output, r#"{"status":"restart_results"}"#);
        assert_eq!(steps, 1);
        assert_eq!(
            restarts(seen.into_inner()),
            [("Restarting the daemon and sessions".into(), 1, 4)]
        );
        std::fs::remove_dir_all(pmux.parent().unwrap()).unwrap();
    }

    #[test]
    fn a_down_session_server_is_named_without_a_socket_error() {
        let open_files = server_notice(&["Main session server".into()], true);
        assert_eq!(
            open_files,
            "Main session server isn't running; it stopped after running out of open files."
        );
        let quiet = server_notice(&["Space lab".into()], false);
        assert_eq!(quiet, "Space lab isn't running; not responding.");
        assert_eq!(
            subjects_for(true, &["lab".into()]),
            ["Main session server".to_string()]
        );
        assert_eq!(
            subjects_for(false, &["lab".into(), "notes".into()]),
            ["Space lab".to_string(), "Space notes".to_string()]
        );
        assert!(socket_connect_error(
            "connect /tmp/prismattyc-501/pmux.sock: No such file or directory (os error 2)"
        ));
        let replaced = server_notice(&["Main session server".into()], false);
        assert!(!replaced.contains("pmux.sock"));
        assert!(!replaced.contains("os error"));
    }

    #[test]
    fn a_down_server_is_restored_and_a_saved_one_is_the_only_stop() {
        let saved = PathBuf::from("/tmp/prismattyc-consent.json");
        let snapshot = restart_daemon_args(Some(&saved), false, false, false);
        assert!(snapshot.iter().any(|arg| arg == "--stop-sessions"));
        assert!(snapshot.windows(2).any(|pair| {
            pair[0] == "--consented-config" && pair[1] == "/tmp/prismattyc-consent.json"
        }));
        assert!(!snapshot.iter().any(|arg| arg == "--restore-workspace"));

        let restored = restart_daemon_args(None, true, true, false);
        assert!(restored.iter().any(|arg| arg == "--restore-workspace"));
        assert!(
            !restored.iter().any(|arg| arg == "--stop-sessions"),
            "a down server is not stopped: {restored:?}"
        );
        assert!(!restored.iter().any(|arg| arg == "--consented-config"));

        let plain = restart_daemon_args(None, false, false, false);
        assert!(!plain.iter().any(|arg| arg == "--stop-sessions"));
        assert!(!plain.iter().any(|arg| arg == "--restore-workspace"));
    }

    /// The restart the update runs after `action` in the preflight dialog,
    /// against a server that came back while the dialog was open: the
    /// handler's own decision, then the arguments `prepare_restart` and
    /// `complete_install` build from it (`delete_consent` is `!save`).
    #[cfg(unix)]
    fn restart_after_preflight(action: Action, save: bool, live_only: bool) -> Vec<String> {
        let flow = Flow::Preflight {
            plan: Plan {
                installed: "0.3.89".into(),
                available: "0.3.90".into(),
                update_available: true,
                sessions: vec![(1, "work".into())],
            },
            save,
            views: Vec::new(),
            live_only,
        };
        let next = after_preflight(flow, action).expect("the preflight dialog is open");
        let saved = PathBuf::from("/tmp/prismattyc-consent.json");
        let mut args = restart_daemon_args(Some(&saved), !next.save, false, next.live_only);
        args.extend(["--worker".into(), "--json".into()]);
        args
    }

    #[cfg(unix)]
    #[test]
    fn skip_after_the_preflight_never_stops_a_running_server() {
        // A server that refuses the hand-over: with --live-only it is left
        // running and the restart says deferred; without, it is stopped.
        let deferred = r#"{"status":"restart_results","components":[{"component":"daemon","status":"deferred","live_only":true,"detail":"the new pmux server refused the hand-over"}]}"#;
        let pmux = fake_pmux(
            "skip-preflight",
            &format!(
                r#"echo "$*" >> "$(dirname "$0")/args"
case " $* " in *" --live-only "*) echo '{deferred}';; *) echo '{{"status":"restart_results","components":[{{"component":"daemon","status":"restarted"}}]}}';; esac"#
            ),
        );
        let args = restart_after_preflight(Action::SkipAndContinue, true, false);
        let args: Vec<&str> = args.iter().map(String::as_str).collect();
        let error = restart_daemon(&pmux, &args, "0.4.0", true, &|_| {})
            .expect_err("Skip must never stop the server, so a refused hand-over defers");
        assert!(
            error.downcast_ref::<HandOffDeferred>().is_some(),
            "not a deferral: {error:#}"
        );
        let ran = std::fs::read_to_string(pmux.parent().unwrap().join("args")).unwrap();
        assert!(ran.contains("--live-only"), "{ran}");
        std::fs::remove_dir_all(pmux.parent().unwrap()).unwrap();

        // Skip after Restart without saving keeps that explicit choice.
        let discard = restart_after_preflight(Action::SkipAndContinue, false, false);
        assert!(discard.iter().any(|arg| arg == "--delete-consented-config"));
        assert!(
            !discard.iter().any(|arg| arg == "--live-only"),
            "{discard:?}"
        );
        // Start and retry keeps the confirmed update as chosen.
        let retried = restart_after_preflight(Action::StartAndRetry, true, false);
        assert!(
            !retried.iter().any(|arg| arg == "--live-only"),
            "{retried:?}"
        );
        // An update that was already hand-over-only stays so.
        let one_step = restart_after_preflight(Action::StartAndRetry, true, true);
        assert!(
            one_step.iter().any(|arg| arg == "--live-only"),
            "{one_step:?}"
        );
        // Any other flow is no longer the preflight dialog.
        assert!(after_preflight(Flow::Idle, Action::SkipAndContinue).is_none());
    }

    #[test]
    fn a_restart_without_the_dialog_may_only_hand_the_sessions_over() {
        let saved = PathBuf::from("/tmp/prismattyc-consent.json");
        let one_step = restart_daemon_args(Some(&saved), false, false, true);
        assert!(
            one_step.iter().any(|arg| arg == "--live-only"),
            "{one_step:?}"
        );
        // After the dialog the user agreed: the fallback may stop sessions.
        let confirmed = restart_daemon_args(Some(&saved), false, false, false);
        assert!(
            !confirmed.iter().any(|arg| arg == "--live-only"),
            "{confirmed:?}"
        );
        // A down server is only started, never stopped.
        let down = restart_daemon_args(None, true, true, true);
        assert!(!down.iter().any(|arg| arg == "--live-only"), "{down:?}");
    }

    #[cfg(unix)]
    #[test]
    fn preflight_stops_before_saving_when_the_session_server_is_down() {
        let dir = std::env::temp_dir().join(format!(
            "update-preflight-{}-{}",
            std::process::id(),
            prismattyc_mux::host_render_status::unix_ms()
        ));
        std::fs::create_dir_all(&dir).unwrap();
        let main = dir.join("pmux.sock");
        std::fs::write(
            dir.join("pmux-lab.sock.spaces-identity"),
            b"preflight-lab\n",
        )
        .unwrap();
        let mut log = std::fs::File::create(main.with_extension("log")).unwrap();
        use std::io::Write;
        // A long prefix, then the crash line, so the tail reader still sees it.
        writeln!(log, "pmuxd: listening").unwrap();
        writeln!(
            log,
            "Error: Internal: live pane runtime failed: spawn \"/bin/zsh\" for pane 529: Too many open files (os error 24)"
        )
        .unwrap();
        drop(log);

        let down = unreachable_servers(&main, &[]);
        assert_eq!(down.len(), 2, "{down:?}");
        let main_down = down.iter().find(|server| server.socket == main).unwrap();
        assert_eq!(
            main_down.message,
            "Main session server isn't running; it stopped after running out of open files."
        );
        assert!(!main_down.message.contains(&*main.to_string_lossy()));
        assert!(!main_down.message.contains("os error"));
        let space = down
            .iter()
            .find(|server| server.socket == dir.join("pmux-lab.sock"))
            .unwrap();
        assert!(
            space.message.contains("isn't running") && space.message.contains("not responding"),
            "{}",
            space.message
        );
        assert!(!space.message.contains("pmux-lab.sock"));

        let skipped = unreachable_servers(&main, std::slice::from_ref(&main));
        assert!(
            skipped.iter().all(|server| server.socket != main),
            "a skipped server is not reported again"
        );
        assert_eq!(skipped.len(), 1);

        // A server that answers the handshake is left out of the list.
        let domain = prismattyc_mux::Domain::bootstrap("preflight").unwrap();
        let window = domain.sessions().next().unwrap().windows[0];
        let plane = prismattyc_mux::ControlPlane::new(
            domain,
            [prismattyc_mux::WindowBounds {
                window_id: window.get(),
                cols: 80,
                rows: 24,
            }],
            Some(8),
        )
        .unwrap();
        let live = dir.join("pmux-live.sock");
        std::fs::write(dir.join("pmux-live.sock.spaces-identity"), b"live\n").unwrap();
        let server = prismattyc_mux::ControlServer::bind(&live, plane).unwrap();
        let with_live = unreachable_servers(&main, &[]);
        assert!(
            with_live.iter().all(|server| server.socket != live),
            "a running session server is not blocked: {with_live:?}"
        );
        drop(server);
        let _ = std::fs::remove_dir_all(&dir);
    }
}
