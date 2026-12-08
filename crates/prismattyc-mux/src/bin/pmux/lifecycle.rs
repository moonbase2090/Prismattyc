//! User-facing restart coordinator. A restart with running sessions hands
//! them to the new pmux server; when it cannot, it saves them, stops the old
//! server in order and restores them, and defers only when both fail.
use super::*;
use prismattyc_mux::component_restart as components;
use prismattyc_mux::release_update::progress::{self, Progress};
use serde_json::json;

#[derive(Default, Debug)]
struct Options {
    host: bool,
    daemon: bool,
    mcp: bool,
    plan: bool,
    stop_sessions: bool,
    /// Start a down daemon from its saved workspace. Does not stop a live one.
    restore_workspace: bool,
    worker: bool,
    consent_config: Option<PathBuf>,
    delete_consent_config: bool,
    /// Hand the consented sessions to the new server, or stop nothing.
    live_only: bool,
    except_pids: Vec<u32>,
    /// Report each daemon restart step as a progress line on stderr.
    progress: bool,
    /// Worker only: the update workspace to restore after an ordered stop.
    restore_from: Option<PathBuf>,
    /// Worker only: where to write the components it reports.
    receipt: Option<PathBuf>,
    /// Worker only: the server that accepted a hand-over and never finished
    /// it. It may be stopped by signal while it still holds the instance lock.
    stuck_pid: Option<u32>,
}
fn parse(args: &[String]) -> Result<Options> {
    let mut opts = Options::default();
    let mut all = false;
    let mut args = args.iter();
    while let Some(arg) = args.next() {
        match arg.as_str() {
            "--host" => opts.host = true,
            "--daemon" | "--mux" => opts.daemon = true,
            "--mcp" => opts.mcp = true,
            "--all" => all = true,
            "--plan" => opts.plan = true,
            "--stop-sessions" => opts.stop_sessions = true,
            "--restore-workspace" => opts.restore_workspace = true,
            "--worker" => opts.worker = true,
            "--consented-config" => {
                opts.consent_config = Some(PathBuf::from(
                    args.next().context("--consented-config requires a file")?,
                ));
            }
            "--delete-consented-config" => opts.delete_consent_config = true,
            "--live-only" => opts.live_only = true,
            "--except-pid" => {
                let pid = args.next().context("--except-pid requires a process id")?;
                opts.except_pids
                    .push(pid.parse().context("--except-pid requires a process id")?);
            }
            "--restore-from" => {
                opts.restore_from = Some(PathBuf::from(
                    args.next().context("--restore-from requires a file")?,
                ));
            }
            "--receipt" => {
                opts.receipt = Some(PathBuf::from(
                    args.next().context("--receipt requires a file")?,
                ));
            }
            "--stuck-pid" => {
                let pid = args.next().context("--stuck-pid requires a process id")?;
                opts.stuck_pid = Some(pid.parse().context("--stuck-pid requires a process id")?);
            }
            "--json" => {}
            "--progress" => opts.progress = true,
            other => bail!("unknown restart option {other:?}; use pmux restart --help"),
        }
    }
    if all || (!opts.host && !opts.daemon && !opts.mcp) {
        opts.host = true;
        opts.daemon = true;
        opts.mcp = true;
    }
    anyhow::ensure!(
        !opts.stop_sessions || opts.daemon,
        "--stop-sessions requires a daemon restart"
    );
    anyhow::ensure!(
        opts.consent_config.is_none() || opts.stop_sessions,
        "--consented-config requires --stop-sessions"
    );
    anyhow::ensure!(
        !opts.delete_consent_config || opts.consent_config.is_some(),
        "--delete-consented-config requires --consented-config"
    );
    anyhow::ensure!(
        opts.restore_from.is_none() || (opts.worker && opts.receipt.is_some()),
        "--restore-from is for the restart worker"
    );
    anyhow::ensure!(
        !opts.live_only || (opts.consent_config.is_some() && !opts.delete_consent_config),
        "--live-only requires --consented-config without --delete-consented-config"
    );
    Ok(opts)
}

fn stop_idle(paths: &Paths) -> Result<()> {
    match probe_socket_liveness(&paths.socket) {
        SocketLiveness::Missing => return Ok(()),
        // A crashed daemon leaves its socket file behind. With no process
        // holding the instance lock there is nothing left to stop.
        SocketLiveness::Stale
            if !prismattyc_mux::daemon_lock::DaemonLock::is_held(&paths.socket)? =>
        {
            return Ok(());
        }
        _ => {}
    }
    let mut client = Client::connect(&paths.socket)?;
    let ControlResponseData::ClientRegistered { client_id } =
        client.request(|request_id| ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id,
        })?
    else {
        bail!("could not register restart coordinator");
    };
    shutdown_idle(paths, &mut client, client_id)
}

fn shutdown_idle(paths: &Paths, client: &mut Client, client_id: u64) -> Result<()> {
    let reply = client
        .request(|request_id| ControlRequest::ShutdownIdle {
            version: PROTOCOL_VERSION,
            request_id,
            client_id,
        })
        .context(
            "idle restart refused; older daemons require an explicit --stop-sessions restart",
        )?;
    anyhow::ensure!(
        matches!(reply, ControlResponseData::ShutdownAccepted),
        "idle shutdown rejected"
    );
    let deadline = Instant::now() + STOP_GRACE;
    while paths.socket.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    anyhow::ensure!(
        !paths.socket.exists(),
        "daemon did not finish shutdown; no signals sent"
    );
    Ok(())
}

/// Wait long enough for one update from a legacy writer. Its on-disk pane
/// records can take tens of minutes; individual operations remain bounded.
const SESSION_READ_WAIT: Duration = Duration::from_secs(60 * 60);
const BUSY_SESSION_READ_WAIT: Duration = Duration::from_secs(20);
const SESSION_READ_QUIET: Duration = Duration::from_secs(5);

fn session_read_wait() -> Duration {
    std::env::var("PMUX_SESSION_READ_WAIT_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(SESSION_READ_WAIT, Duration::from_millis)
}

const LEGACY_HANDOFF: &str =
    "A live hand-over is in progress. The pmux server keeps its sessions running while it hands them over.";

fn update_under_way(paths: &Paths) -> Option<String> {
    use prismattyc_mux::daemon_lock::DaemonLock;
    use prismattyc_mux::update_record::{load, Loaded, Phase};
    match load(&paths.socket) {
        Loaded::Record(record) if record.phase == Phase::Trial => Some(format!(
            "A live update of the pmux server from {} to {} is under way: the sessions keep running while they are handed over. Try again once it has finished.",
            record.from_version, record.to_version
        )),
        _ if DaemonLock::legacy_handoff_in_progress(&paths.socket) => Some(LEGACY_HANDOFF.into()),
        _ => None,
    }
}

/// Only a read-only inspection can be attempted on another connection.
enum SessionReadError {
    Retry(anyhow::Error),
    Fatal(anyhow::Error),
}

impl From<anyhow::Error> for SessionReadError {
    fn from(error: anyhow::Error) -> Self {
        if error.chain().any(|cause| {
            cause.downcast_ref::<io::Error>().is_some_and(|io| {
                matches!(
                    io.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::ConnectionRefused
                        | io::ErrorKind::ConnectionReset
                        | io::ErrorKind::ConnectionAborted
                        | io::ErrorKind::BrokenPipe
                        | io::ErrorKind::UnexpectedEof
                        | io::ErrorKind::NotFound
                )
            })
        }) {
            Self::Retry(error)
        } else {
            Self::Fatal(error)
        }
    }
}

fn retry_session_read<T>(
    mut wait: Duration,
    quiet: Duration,
    mut read: impl FnMut() -> Result<T, SessionReadError>,
    mut progress: impl FnMut(),
    extend: impl FnOnce() -> Option<Duration>,
) -> Result<T> {
    let started = Instant::now();
    let mut extend = Some(extend);
    let mut remaining = |elapsed| {
        if elapsed >= wait {
            if let Some(extended) = extend.take().and_then(|extend| extend()) {
                wait = extended.max(wait);
            }
        }
        wait.saturating_sub(elapsed)
    };
    let mut delay = Duration::from_millis(25);
    let mut reported = false;
    loop {
        let last = match read() {
            Ok(result) => return Ok(result),
            Err(SessionReadError::Fatal(error)) => return Err(error),
            Err(SessionReadError::Retry(error)) => error,
        };
        let elapsed = started.elapsed();
        if remaining(elapsed).is_zero() {
            return Err(last);
        }
        if !reported && elapsed >= quiet {
            reported = true;
            progress();
        }
        std::thread::sleep(delay.min(remaining(started.elapsed())));
        if remaining(started.elapsed()).is_zero() {
            return Err(last);
        }
        delay = (delay * 2).min(Duration::from_millis(250));
    }
}

struct RunningSessions {
    previous: bool,
    sessions: Vec<(u64, String)>,
}

fn running_sessions(paths: &Paths, wait: Duration) -> Result<RunningSessions> {
    use prismattyc_mux::daemon_lock::DaemonLock;
    // An unresponsive daemon can be stalled for reasons other than a live
    // hand-over. Only extend its normal budget when the lock holder has
    // started writing the hand-over record.
    let busy_wait = wait.min(BUSY_SESSION_READ_WAIT);
    let result = retry_session_read(
        busy_wait,
        SESSION_READ_QUIET,
        || {
            let held = DaemonLock::is_held(&paths.socket).map_err(anyhow::Error::from)?;
            match probe_socket_liveness(&paths.socket) {
                SocketLiveness::Live => {
                    let previous = previous_generation_after_probe(paths);
                    let sessions = if previous {
                        previous_sessions(paths)?
                            .into_iter()
                            .map(|session| (session.id, session.name))
                            .collect()
                    } else {
                        // This loop does its own waiting on a busy server.
                        list_sessions_once(paths)?
                    };
                    Ok(RunningSessions { previous, sessions })
                }
                SocketLiveness::Missing | SocketLiveness::Stale if !held => Ok(RunningSessions {
                    previous: false,
                    sessions: Vec::new(),
                }),
                SocketLiveness::Missing | SocketLiveness::Stale => {
                    Err(SessionReadError::Retry(anyhow::anyhow!(
                        "the daemon instance lock is occupied but no control peer answers"
                    )))
                }
                SocketLiveness::Foreign => Err(SessionReadError::Fatal(anyhow::anyhow!(
                    "foreign control socket"
                ))),
            }
        },
        || {
            let item = update_under_way(paths).unwrap_or_else(|| {
                format!(
                    "The pmux server is busy; waiting up to {}s for its sessions",
                    busy_wait.as_secs()
                )
            });
            progress::emit(&Progress::Restart {
                item,
                index: 1,
                count: 1,
            });
        },
        || {
            (wait > busy_wait && DaemonLock::legacy_handoff_in_progress(&paths.socket))
                .then_some(wait)
        },
    );
    result.map_err(|error| {
        if let Some(under_way) = update_under_way(paths) {
            anyhow::anyhow!(under_way)
        } else {
            let holder = DaemonLock::holder_description(&paths.socket);
            error.context(format!("Could not read running sessions from {holder}. Wait for the daemon to respond and retry. No sessions were stopped."))
        }
    })
}

pub(super) fn restart(paths: &Paths, args: Vec<String>) -> Result<()> {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("pmux restart [--all|--host|--daemon|--mcp] [--except-pid PID]... [--plan] [--json] [--progress]\n\nRestart cooperative components. Default: all safe components.\nHost: restore windows and reconnect mux sessions; defer if blank terminals exist.\n--except-pid PID leaves that host alone; the caller restarts itself last.\nMCP: restart supervised adapters without replaying pending operations.\nDaemon: running sessions move to the new server and keep their programs. If\nthat cannot happen, they are saved, the server stops in order and they come\nback with their layouts and scrollback, their programs started again. The\nrestart defers only when both fail. --stop-sessions explicitly permits\nstopping every session; the restart then runs from a detached helper.\n--consented-config FILE limits an update restart to the unchanged saved session list.\n--live-only with --consented-config hands the sessions to the new server or stops nothing.\n--restore-workspace starts a down daemon from its saved workspace and does not stop a running one.\nUse --plan to inspect the impact before changing anything.\n--progress reports each daemon restart step as a progress line on stderr.");
        return Ok(());
    }
    let opts = parse(&args)?;
    if opts.progress {
        progress::enable();
    }
    if let (Some(workspace), Some(receipt)) = (&opts.restore_from, &opts.receipt) {
        // The foreground coordinator holds the coordinator lock and waits. A
        // failed hand-over can leave a server that no longer answers, so the
        // worker does not ask it for its sessions first.
        let results = restore_worker(paths, workspace, opts.stuck_pid);
        let report = json!({"status":"restart_results","components":results});
        prismattyc_mux::private_fs::write(receipt, report.to_string())?;
        println!("{report}");
        return Ok(());
    }
    // A server one protocol generation behind is updated with requests in
    // its own generation's shapes (`compat::previous`).
    let RunningSessions { previous, sessions } = running_sessions(paths, session_read_wait())?;
    let mut hosts = components::live_components(&paths.socket, "host");
    hosts.retain(|pid| !opts.except_pids.contains(pid));
    let adapters = components::live_components(&paths.socket, "mcp");
    if opts.plan {
        println!(
            "{}",
            json!({"status":"planned","host_pids":if opts.host{hosts}else{Vec::new()},"mcp_supervisor_pids":if opts.mcp{adapters}else{Vec::new()},"daemon":opts.daemon,"sessions":sessions,"daemon_deferred":false,"hands_off_sessions":opts.daemon&&!sessions.is_empty()&&!opts.stop_sessions&&live_update_binary().is_ok(),"stops_sessions":opts.stop_sessions})
        );
        return Ok(());
    }
    if opts.daemon && opts.stop_sessions && !opts.worker {
        // The caller may itself live in a session being stopped. Detach the
        // entire coordinator before asking the old daemon to shut down.
        let executable = prismattyc_mux::release_update::installed_binary("pmux")
            .unwrap_or(std::env::current_exe()?);
        let log = paths.logfile.with_extension("restart.log");
        let output = prismattyc_mux::private_fs::append(&log)?;
        let mut child = Command::new(executable);
        child
            .arg("--socket")
            .arg(&paths.socket)
            .arg("restart")
            .args(&args)
            .arg("--worker")
            .stdin(Stdio::null())
            .stdout(output.try_clone()?)
            .stderr(output);
        let process = prismattyc_mux::platform::spawn_detached(&mut child)?;
        println!(
            "{}",
            json!({"status":"scheduled","pid":process.id(),"log":log,"sessions_to_stop":sessions})
        );
        return Ok(());
    }
    let _lock = components::coordinator_lock(&paths.socket)?;
    let mut results = Vec::new();
    if opts.daemon {
        if !sessions.is_empty() && !opts.stop_sessions && !opts.restore_workspace {
            if previous {
                hand_off_previous(paths, &sessions, &mut results)?;
            } else {
                hand_off_running(paths, &opts, &mut results);
            }
        } else {
            // Run lifecycle verbs as children so their progress cannot corrupt JSON.
            let executable = prismattyc_mux::release_update::installed_binary("pmux")
                .unwrap_or(std::env::current_exe()?);
            // A kept consent file means the user chose to save the sessions:
            // the new daemon restores them with their layouts and scrollback.
            let mut kept = None;
            let mut live_done = false;
            // `--live-only` and the hand-over did not happen: nothing stopped.
            let mut held_back = false;
            let mut steps = Steps::new(&opts, live_update_binary().is_ok());
            if let (Some(file), true) = (&opts.consent_config, previous) {
                let (done, names) =
                    restart_previous_generation(paths, &opts, file, &mut steps, &mut results)?;
                live_done = done;
                kept = names;
            } else if let Some(file) = &opts.consent_config {
                let (mut client, client_id, session_ids) =
                    session_config::check_for_restart(paths, file)
                        .context("session consent check failed; no sessions were stopped")?;
                if opts.delete_consent_config {
                    steps.start("Stopping the sessions");
                } else {
                    steps.start("Saving the sessions");
                }
                let snapshot = take_snapshot(&mut client)?;
                if opts.delete_consent_config {
                    session_config::hold_spaces(
                        snapshot
                            .sessions
                            .iter()
                            .filter(|session| session_ids.contains(&session.id))
                            .filter_map(|session| session.space_id.as_deref()),
                    )?;
                    std::fs::remove_file(file)?;
                    for session_id in session_ids {
                        super::destroy_session(&mut client, session_id).with_context(|| {
                            format!("consented session {session_id} could not be stopped")
                        })?;
                    }
                    shutdown_idle(paths, &mut client, client_id)?;
                } else {
                    let view = prismattyc_mux::attach_tabs::load(
                        &prismattyc_mux::attach_tabs::layout_path_from_socket(&paths.socket),
                    );
                    let workspace =
                        prismattyc_mux::workspace::Workspace::for_update(snapshot, view).context(
                            "could not record the sessions to restore; no sessions were stopped",
                        )?;
                    let (live, way_back) = match live_update_binary() {
                        Ok(binary) => {
                            steps.start("Handing the sessions to the new pmux server");
                            live_update(paths, &mut client, client_id, &binary, None, None)
                        }
                        Err(reason) => (LiveUpdate::Off(reason), None),
                    };
                    drop(client);
                    match live {
                        LiveUpdate::Done { version } => {
                            results.push(updated_live(paths, &version));
                            live_done = true;
                            kept = Some(workspace.session_names());
                        }
                        // Nothing was touched: the server keeps its sessions.
                        LiveUpdate::Deferred(reason) => {
                            results.push(
                                json!({"component":"daemon","status":"deferred","detail":reason}),
                            );
                            held_back = true;
                        }
                        // The previous release runs the same sessions: they
                        // were kept, and nothing is started.
                        LiveUpdate::RolledBack { from, to, reason } => {
                            results.push(rolled_back(&from, &to, &reason));
                            held_back = true;
                            live_done = true;
                            kept = Some(workspace.session_names());
                        }
                        // A standby keeps the sessions; nothing is stopped.
                        LiveUpdate::Undecided(reason) => {
                            results.push(
                                json!({"component":"daemon","status":"undecided","detail":reason}),
                            );
                            held_back = true;
                        }
                        LiveUpdate::Off(_) | LiveUpdate::Refused(_) | LiveUpdate::Lost(_)
                            if opts.live_only =>
                        {
                            // The caller asks before anything stops, so this
                            // path never stops a server. After a lost
                            // hand-over that holds even when the lock changes
                            // hands: whatever holds it may be the new server
                            // still taking over the panes.
                            let detail = match &live {
                                LiveUpdate::Off(reason) | LiveUpdate::Refused(reason) => reason.clone(),
                                LiveUpdate::Lost(reason) => format!(
                                    "{reason}; the server may still hold the sessions, so it was left running"
                                ),
                                LiveUpdate::Done { .. }
                                | LiveUpdate::Deferred(_)
                                | LiveUpdate::RolledBack { .. }
                                | LiveUpdate::Undecided(_) => {
                                    unreachable!("handled above")
                                }
                            };
                            results.push(json!({"component":"daemon","status":"deferred","live_only":true,"detail":detail}));
                            held_back = true;
                        }
                        LiveUpdate::Off(_) | LiveUpdate::Refused(_) | LiveUpdate::Lost(_) => {
                            if let LiveUpdate::Refused(reason) | LiveUpdate::Lost(reason) = &live {
                                results.push(json!({"component":"daemon","status":"live_update_skipped","detail":reason}));
                                steps.add(2);
                            }
                            if let (LiveUpdate::Lost(reason), Some(way_back)) = (&live, &way_back) {
                                results.extend(go_back_after_lost(way_back, reason).1);
                            }
                            let stuck =
                                prismattyc_mux::daemon_lock::DaemonLock::is_held(&paths.socket)
                                    .unwrap_or(true);
                            if !matches!(live, LiveUpdate::Lost(_)) || stuck {
                                steps.start("Stopping the old daemon");
                                // An orderly stop writes every pane's scrollback for the
                                // next daemon. Write the workspace after the old daemon
                                // exits so its last checkpoint cannot replace it.
                                stop_daemon(&executable, paths)?;
                            } else {
                                steps.start("The old daemon has stopped");
                            }
                            workspace.write(&paths.socket).context(
                                "the daemon stopped, but the sessions to restore could not be written",
                            )?;
                            kept = Some(workspace.session_names());
                        }
                    }
                }
            } else if opts.stop_sessions {
                steps.start("Stopping the old daemon");
                if previous {
                    stop_previous_generation(paths)?;
                } else {
                    stop_daemon(&executable, paths)?;
                }
            } else if opts.restore_workspace {
                // No snapshot was written for this restart, so nothing is
                // stopped. A server that came back on its own keeps running.
                steps.start("Starting the saved workspace");
            } else {
                steps.start("Stopping the old daemon");
                if previous {
                    stop_previous_idle(paths)?;
                } else {
                    stop_idle(paths)?;
                }
            }
            if held_back {
                results.push(json!({"component":"plugins","status":"pending","detail":"bundled plug-in migration waits for the daemon restart"}));
            } else if !live_done {
                steps.start("Starting the new daemon");
                let saved_workspace = prismattyc_mux::workspace::path(&paths.socket).is_file();
                start_daemon(
                    &executable,
                    paths,
                    kept.is_some() || (opts.restore_workspace && saved_workspace),
                )?;
                results.push(json!({"component":"daemon","status":"restarted"}));
            }
            if let Some(names) = kept {
                steps.start("Checking the restored sessions");
                results.push(if live_done {
                    kept_sessions(paths, names)
                } else {
                    restored_sessions(paths, names)
                });
            }
            if !held_back {
                steps.start("Reconciling the official plug-ins");
                results.push(reconciled_plugins(paths));
            }
        }
    }
    restart_cooperative(paths, &opts, hosts, adapters, &mut results)?;
    println!(
        "{}",
        json!({"status":"restart_results","components":results})
    );
    forget_reported_update(paths);
    Ok(())
}

/// Reports each step of a daemon restart as it starts, as a progress line
/// with `--progress` and as text otherwise.
struct Steps {
    index: usize,
    count: usize,
}

impl Steps {
    /// The steps the daemon restart in `opts` takes, in order.
    fn new(opts: &Options, live_update: bool) -> Self {
        let count = match &opts.consent_config {
            // Save the sessions, hand them to the new server, check the
            // sessions, plug-ins.
            Some(_) if !opts.delete_consent_config && live_update => 4,
            // Save the sessions, stop, start, check the sessions, plug-ins.
            Some(_) if !opts.delete_consent_config => 5,
            // Stop the sessions (and with them the daemon), or stop the
            // daemon; start; plug-ins.
            _ => 3,
        };
        Steps { index: 0, count }
    }

    /// A live update fell back to a restart: it stops and starts the server.
    fn add(&mut self, steps: usize) {
        self.count += steps;
    }

    fn start(&mut self, item: &str) {
        self.index += 1;
        progress::emit(&Progress::Restart {
            item: item.into(),
            index: self.index,
            count: self.count,
        });
    }
}

/// How a live update went.
enum LiveUpdate {
    /// Turned off with `[mux] live_update = false`, or no new pmuxd found.
    Off(String),
    /// The new server runs the sessions.
    Done { version: String },
    /// The old server said no and still runs the sessions unchanged.
    Refused(String),
    /// The old server accepted but no new server came up: the sessions ended.
    Lost(String),
    /// Not started: there is no sound installation to go back to if the
    /// update fails. The server was not touched.
    Deferred(String),
    /// The new server failed its trial, and the standby put the sessions
    /// back on the previous release, which runs them.
    RolledBack {
        from: String,
        to: String,
        reason: String,
    },
    /// A standby keeps the sessions and the trial was not decided in time.
    /// Nothing was stopped; the standby or the next start decides.
    Undecided(String),
}

/// The pmuxd to hand the sessions to, or why there is none: live updates are
/// off, or no new pmuxd was found. The installed release comes first, then the
/// server `pmux up` would start (`PMUX_SERVER`), then the one beside `pmux`.
fn live_update_binary() -> std::result::Result<PathBuf, String> {
    if !cfg!(any(unix, windows)) {
        return Err("live updates are not supported on this platform".into());
    }
    let enabled = prismattyc_mux::load_mux_section(&prismattyc_mux::prism_config_path())
        .map(|file| file.live_update())
        .unwrap_or(true);
    if !enabled {
        return Err("live updates are turned off ([mux] live_update = false)".into());
    }
    prismattyc_mux::release_update::installed_binary("pmuxd")
        .or_else(|| {
            std::env::var_os("PMUX_SERVER")
                .map(PathBuf::from)
                .filter(|path| path.is_file())
        })
        .or_else(|| prismattyc_mux::executable::sibling(&std::env::current_exe().ok()?, &["pmuxd"]))
        .ok_or_else(|| "no new pmux server was found to hand the sessions to".into())
}

/// Ask the running server to hand its sessions to `binary`, then wait for the
/// new server on the same socket. The sessions were saved to `workspace`, if
/// anywhere.
///
/// The pending-update record is written in `trial` before the server is
/// asked, so an update cut off from here on is found by the next start. It
/// ends `committed` when the new server answers; the restart deletes it once
/// the result is reported. Any other outcome deletes it here, and the caller
/// handles that outcome as before. Once the server was asked, it also
/// returns what the update can go back to if its new server is lost.
fn live_update(
    paths: &Paths,
    client: &mut Client,
    client_id: u64,
    binary: &Path,
    workspace: Option<&Path>,
    checked: Option<prismattyc_mux::release_update::TargetCheck>,
) -> (LiveUpdate, Option<WayBack>) {
    let refused = |reason: String| {
        (
            LiveUpdate::Refused(format!(
                "the new pmux server refused the hand-over: {reason}"
            )),
            None,
        )
    };
    let expected = match prismattyc_mux::handoff::probe(binary) {
        Ok(reply) => reply.package_version,
        Err(error) => return refused(error.to_string()),
    };
    let from = match client.request(|request_id| ControlRequest::ServerInfo {
        version: PROTOCOL_VERSION,
        request_id,
    }) {
        Ok(ControlResponseData::ServerInfo {
            package_version, ..
        }) => package_version,
        Ok(other) => return refused(format!("unexpected server info answer {other:?}")),
        Err(error) => return refused(format!("{error:#}")),
    };
    use prismattyc_mux::release_update::{rollback_target, TargetCheck};
    let check = checked.unwrap_or_else(|| rollback_target(&from));
    let rollback = match &check {
        TargetCheck::Verified(target) => Some(target.clone()),
        // Not installed by the updater: nothing managed to go back to, so
        // the update runs with the protection it had before.
        TargetCheck::Unmanaged => None,
        TargetCheck::Unusable(why) => {
            return (
                LiveUpdate::Deferred(format!(
                    "the update did not start and the server was left running: {why}"
                )),
                None,
            )
        }
    };
    let wait = prismattyc_mux::update_record::trial_deadline();
    if let Err(error) = begin_trial(paths, &from, &expected, workspace, rollback, wait) {
        return (
            LiveUpdate::Refused(format!(
                "the update could not be recorded, so the server was not asked to hand over: {error:#}"
            )),
            None,
        );
    }
    let way_back = WayBack {
        from: from.clone(),
        to: expected.clone(),
        check,
    };
    // The server probes the new binary, quiesces the panes, and prepares
    // the record before acknowledging. The normal control timeout is for
    // interactive requests, not this operation.
    if let Err(error) = client
        .writer
        .set_read_timeout(Some(wait.max(Duration::from_secs(20))))
    {
        let outcome = refused(error.to_string());
        end_trial(paths, &outcome.0);
        return outcome;
    }
    let accepted = client.request(|request_id| ControlRequest::HandoffUpgrade {
        version: PROTOCOL_VERSION,
        request_id,
        client_id,
        binary: binary.to_owned(),
    });
    let outcome = match accepted {
        Ok(ControlResponseData::ShutdownAccepted) => await_trial(paths, expected),
        Ok(other) => refused(format!("unexpected answer {other:?}")).0,
        Err(error) => {
            // A lost acknowledgement does not prove the request failed:
            // the writer may already own the panes. Protocol refusals are
            // explicit; ambiguous transport errors must never trigger stop.
            if error
                .downcast_ref::<prismattyc_mux::ControlError>()
                .is_some()
            {
                refused(format!("{error:#}")).0
            } else {
                LiveUpdate::Undecided(format!(
                    "The pmux server did not confirm its hand-over. The sessions were left alone; run pmux versions to check the result. {error:#}"
                ))
            }
        }
    };
    end_trial(paths, &outcome);
    (outcome, Some(way_back))
}

/// Record that the server on `paths` is about to be asked to hand over from
/// `from` to `to`, with `wait` to decide.
fn begin_trial(
    paths: &Paths,
    from: &str,
    to: &str,
    workspace: Option<&Path>,
    rollback: Option<prismattyc_mux::release_update::RollbackTarget>,
    wait: Duration,
) -> Result<()> {
    use prismattyc_mux::update_record::{self, Phase, Record};
    let wait_ms = u64::try_from(wait.as_millis()).unwrap_or(u64::MAX);
    let record = Record {
        phase: Phase::Trial,
        trial_deadline_ms: Some(update_record::now_ms().saturating_add(wait_ms)),
        rollback,
        ..Record::new(from, to, workspace.map(Path::to_owned))
    };
    update_record::write(&paths.socket, &record)
}

/// Move the record on from `trial` once the restart has an outcome. A
/// trial the standby decided is already `committed` or `rolled_back`, and an
/// undecided one is left for the standby or the next start. Without a
/// standby, the record ends `committed` when the new server answers, and is
/// deleted otherwise.
fn end_trial(paths: &Paths, outcome: &LiveUpdate) {
    use prismattyc_mux::update_record::{self, Loaded, Phase};
    if matches!(
        outcome,
        LiveUpdate::RolledBack { .. } | LiveUpdate::Undecided(_)
    ) {
        return;
    }
    if matches!(outcome, LiveUpdate::Done { .. }) {
        if let Loaded::Record(mut record) = update_record::load(&paths.socket) {
            if record.phase == Phase::Committed {
                return;
            }
            record.phase = Phase::Committed;
            match update_record::write(&paths.socket, &record) {
                Ok(()) => return,
                Err(error) => eprintln!("pmux: could not record the finished update: {error:#}"),
            }
        }
    }
    if let Err(error) = update_record::remove(&paths.socket) {
        eprintln!("pmux: could not remove the update record: {error:#}");
    }
}

/// The result of a live update to `version`, with the protection it ran
/// under: the installation it could have gone back to, or none. Limited
/// protection is also said on stderr, so it is never silent.
fn updated_live(paths: &Paths, version: &str) -> serde_json::Value {
    use prismattyc_mux::release_update::Check;
    use prismattyc_mux::update_record::{self, Loaded};
    let mut result = json!({"component":"daemon","status":"updated_live","version":version});
    let Loaded::Record(record) = update_record::load(&paths.socket) else {
        return result;
    };
    match record.rollback {
        Some(target) => {
            if target.check == Check::Receipt {
                eprintln!(
                    "pmux: the installed {} kept to go back to has no recorded digests; it was checked by its receipt only",
                    target.version
                );
            }
            result["protection"] = json!("rollback");
            result["rollback_to"] = json!(target.version);
            result["rollback_check"] = json!(target.check);
        }
        None => {
            let detail = "this pmux was not installed by pmux update, so no installed release was kept to go back to if the new server failed";
            eprintln!("pmux: limited update protection: {detail}");
            result["protection"] = json!("limited");
            result["protection_detail"] = json!(detail);
        }
    }
    result
}

/// Delete a finished update's record once its result is reported.
fn forget_reported_update(paths: &Paths) {
    use prismattyc_mux::update_record::{self, Loaded, Phase};
    if let Loaded::Record(record) = update_record::load(&paths.socket) {
        if matches!(record.phase, Phase::Committed | Phase::RolledBack) {
            if let Err(error) = update_record::remove(&paths.socket) {
                eprintln!("pmux: could not remove the update record: {error:#}");
            }
        }
    }
}

/// Wait for the release a standby rolled back to to answer: it takes every
/// pane back before it serves, which takes a while with many panes and
/// long scrollback. The rollback is reported once it serves, so the result
/// is true when it arrives and the next command finds the server. Waits at
/// most the report grace, then says the sessions are still coming back.
fn previous_release_answers(paths: &Paths) {
    let until = Instant::now() + prismattyc_mux::update_record::REPORT_GRACE;
    while prismattyc_mux::standby::answering_version(&paths.socket).is_none() {
        if Instant::now() >= until {
            eprintln!(
                "pmux: the previous release is still taking the sessions back; it serves them once it has"
            );
            return;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// After the old server accepted a live update, wait for its outcome.
///
/// With a standby keeping the panes, the record decides: `committed`, or
/// `rolled_back` with the reason, or undecided when neither comes by the
/// trial's deadline plus the report grace. The stop-and-restore fallback
/// never runs over a standby. Without one (it could not be started), wait
/// for the new server of version `expected` as before.
fn await_trial(paths: &Paths, expected: String) -> LiveUpdate {
    use prismattyc_mux::update_record::{self, Loaded, Phase, REPORT_GRACE};
    let grace = u64::try_from(REPORT_GRACE.as_millis()).unwrap_or(u64::MAX);
    let mut without_standby = NewServerWait::new(expected.clone());
    loop {
        // A server answering with the new version may still be the old one
        // when both versions are the same (a restart onto the same release):
        // it counts only once the old server marked the hand-over done.
        let mut answer_counts = true;
        if let Loaded::Record(record) = update_record::load(&paths.socket) {
            answer_counts = record.handed_over || record.from_version != expected;
            match record.phase {
                Phase::Committed if record.standby_pid.is_some() => {
                    return LiveUpdate::Done {
                        version: record.to_version,
                    }
                }
                Phase::RolledBack => {
                    previous_release_answers(paths);
                    return LiveUpdate::RolledBack {
                        from: record.from_version,
                        to: record.to_version,
                        reason: record
                            .reason
                            .unwrap_or_else(|| "no reason was recorded".into()),
                    };
                }
                Phase::Trial if record.standby_pid.is_some() => {
                    let decide_by = record.trial_deadline_ms.unwrap_or(0).saturating_add(grace);
                    if update_record::now_ms() > decide_by {
                        return LiveUpdate::Undecided(format!(
                            "the update to {} was not decided in time; nothing was stopped, and its standby keeps the sessions until it finishes or undoes the update. Run pmux versions to see which release runs",
                            record.to_version
                        ));
                    }
                    std::thread::sleep(Duration::from_millis(50));
                    continue;
                }
                _ => {}
            }
        }
        if let Some(outcome) = without_standby.poll(paths, answer_counts) {
            return outcome;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// After the old server accepted a live update, wait for the new server of
/// version `expected` on the same socket.
fn wait_for_new_server(paths: &Paths, expected: String) -> LiveUpdate {
    let mut wait = NewServerWait::new(expected);
    loop {
        if let Some(outcome) = wait.poll(paths, true) {
            return outcome;
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Waiting for the new server of a live update with no standby.
struct NewServerWait {
    expected: String,
    wait: Duration,
    deadline: Instant,
    legacy_deadline: Instant,
    saw_legacy_handoff: bool,
    /// On Windows the new server takes the instance lock only after the old
    /// one exits, so the lock is briefly free during a good update.
    free_since: Option<Instant>,
}

impl NewServerWait {
    fn new(expected: String) -> Self {
        let wait = live_update_wait();
        let started = Instant::now();
        Self {
            expected,
            wait,
            deadline: started + wait,
            legacy_deadline: started + session_read_wait(),
            saw_legacy_handoff: false,
            free_since: None,
        }
    }

    /// Look once: the outcome, or `None` to keep waiting. A server
    /// answering with the new version ends the wait only if `answer_counts`.
    fn poll(&mut self, paths: &Paths, answer_counts: bool) -> Option<LiveUpdate> {
        let running = answer_counts
            .then(|| {
                // The caller polls until its own deadline.
                Client::connect_once(&paths.socket).and_then(|mut client| {
                    client.request(|request_id| ControlRequest::ServerInfo {
                        version: PROTOCOL_VERSION,
                        request_id,
                    })
                })
            })
            .and_then(Result::ok);
        if let Some(ControlResponseData::ServerInfo {
            package_version, ..
        }) = running
        {
            if package_version == self.expected {
                return Some(LiveUpdate::Done {
                    version: package_version,
                });
            }
        }
        let held = prismattyc_mux::daemon_lock::DaemonLock::is_held(&paths.socket).unwrap_or(true);
        if held {
            self.free_since = None;
        } else if self.free_since.get_or_insert_with(Instant::now).elapsed() >= LOCK_GAP {
            return Some(LiveUpdate::Lost("the new pmux server did not start".into()));
        }
        let now = Instant::now();
        if now >= self.deadline {
            use prismattyc_mux::daemon_lock::DaemonLock;
            if held
                && (self.saw_legacy_handoff
                    || DaemonLock::legacy_handoff_in_progress(&paths.socket))
            {
                if !self.saw_legacy_handoff {
                    self.saw_legacy_handoff = true;
                    eprintln!("pmux: {LEGACY_HANDOFF}");
                }
                return if now < self.legacy_deadline {
                    None
                } else {
                    Some(LiveUpdate::Undecided(LEGACY_HANDOFF.into()))
                };
            }
            return Some(LiveUpdate::Lost(format!(
                "the new pmux server did not answer in {:?}",
                self.wait
            )));
        }
        None
    }
}

/// The result of a live update the standby rolled back, and the one-line
/// notice that says so.
fn rolled_back(from: &str, to: &str, reason: &str) -> serde_json::Value {
    let notice = format!(
        "The update to {to} did not start ({reason}) and was rolled back. Your sessions kept running on {from}."
    );
    eprintln!("pmux: {notice}");
    json!({"component":"daemon","status":"rolled_back","version":from,"attempted":to,"sessions":"kept_running","detail":notice})
}

/// What a live update can go back to if its new server is lost: the release
/// it came from, and how its installation checked out.
struct WayBack {
    from: String,
    to: String,
    check: prismattyc_mux::release_update::TargetCheck,
}

/// Before the restore that follows a hand-over whose new server was lost
/// with no standby keeping the sessions: put back the release the update
/// came from, checked again, so the restore starts it rather than the
/// release that failed. Returns whether it was put back, and the result to
/// report: a rollback with the sessions restored, or the limited protection
/// the restore runs under. A restart onto the same release reports nothing.
fn go_back_after_lost(way_back: &WayBack, reason: &str) -> (bool, Option<serde_json::Value>) {
    use prismattyc_mux::release_update::TargetCheck;
    let WayBack { from, to, check } = way_back;
    if from == to {
        return (false, None);
    }
    let why = match check {
        TargetCheck::Verified(target) => match prismattyc_mux::release_update::put_back(target) {
            Ok(_) => return (true, Some(restored_rollback(&target.version, to, reason))),
            Err(why) => why,
        },
        TargetCheck::Unmanaged => {
            "this pmux was not installed by pmux update, so no release was kept to go back to"
                .to_owned()
        }
        TargetCheck::Unusable(why) => why.clone(),
    };
    let detail = format!("the sessions are restored on {to} from the saved workspace: {why}");
    eprintln!("pmux: limited update protection: {detail}");
    (
        false,
        Some(json!({"component":"daemon","status":"limited_protection","detail":detail})),
    )
}

/// The result of a live update rolled back after its new server was lost,
/// and the one-line notice that says so.
fn restored_rollback(from: &str, to: &str, reason: &str) -> serde_json::Value {
    let notice = format!(
        "The update to {to} did not start ({reason}) and was rolled back. Your sessions were restored on {from} from the saved workspace; their programs were started again."
    );
    eprintln!("pmux: {notice}");
    json!({"component":"daemon","status":"rolled_back","version":from,"attempted":to,"sessions":"restored","detail":notice})
}

/// Whether the running server speaks the protocol generation before this
/// one. Its update requests then go in that generation's shapes; it refuses
/// this generation's.
pub(super) fn previous_generation(paths: &Paths) -> bool {
    probe_socket_liveness(&paths.socket) == SocketLiveness::Live
        && previous_generation_after_probe(paths)
}

fn previous_generation_after_probe(paths: &Paths) -> bool {
    use prismattyc_mux::compat::{negotiate, previous, ServerCompat};
    // Before the first bump the previous generation is this one, so tests
    // drive the path against today's server.
    #[cfg(debug_assertions)]
    if std::env::var_os("PMUX_TEST_PREVIOUS_GENERATION").is_some() {
        return true;
    }
    if previous::GENERATION == PROTOCOL_VERSION {
        return false;
    }
    matches!(
        negotiate(&paths.socket, Duration::from_secs(2)),
        Ok(ServerCompat::Mismatch { server_generation }) if server_generation == previous::GENERATION
    )
}

pub(super) fn previous_sessions(
    paths: &Paths,
) -> Result<Vec<prismattyc_mux::compat::previous::Session>> {
    prismattyc_mux::compat::previous::Connection::open(&paths.socket, Duration::from_secs(5))?
        .sessions()
}

/// The consented sessions, checked against a previous-generation server.
/// The consent file was written by that generation's pmux, so only its ids
/// and names are read: the rest of it may have another shape.
pub(super) fn previous_consented(
    file: &Path,
    running: &[prismattyc_mux::compat::previous::Session],
) -> Result<Vec<u64>> {
    #[derive(serde::Deserialize)]
    struct Consent {
        version: u32,
        #[serde(default)]
        session_ids: Vec<u64>,
        owners: Vec<(String, Option<String>)>,
    }
    let consent: Consent =
        serde_json::from_slice(&std::fs::read(file)?).context("read session configuration")?;
    anyhow::ensure!(
        consent.version == 1,
        "unsupported session configuration version"
    );
    anyhow::ensure!(
        consent.session_ids.len() == consent.owners.len(),
        "session configuration has no complete consented session list"
    );
    let expected: Vec<(u64, &str)> = consent
        .session_ids
        .iter()
        .copied()
        .zip(consent.owners.iter().map(|(name, _)| name.as_str()))
        .collect();
    let current: Vec<(u64, &str)> = running
        .iter()
        .map(|session| (session.id, session.name.as_str()))
        .collect();
    anyhow::ensure!(
        expected == current,
        "The running sessions changed since the configuration was saved. No sessions were stopped."
    );
    Ok(consent.session_ids)
}

/// The consented daemon restart for a server one generation behind.
/// Keeping the sessions is a live update only: that server cannot be asked
/// for a workspace in a shape this build is sure to read, so when it says no,
/// it keeps running its sessions and nothing is stopped. Returns whether the
/// new server already runs (no `pmux up` needed) and the session names it
/// must bring back, none when the sessions were stopped on purpose.
fn restart_previous_generation(
    paths: &Paths,
    opts: &Options,
    file: &Path,
    steps: &mut Steps,
    results: &mut Vec<serde_json::Value>,
) -> Result<(bool, Option<Vec<String>>)> {
    let running = previous_sessions(paths)
        .context("session consent check failed; no sessions were stopped")?;
    let consented = previous_consented(file, &running)
        .context("session consent check failed; no sessions were stopped")?;
    if opts.delete_consent_config {
        steps.start("Stopping the sessions");
        session_config::hold_spaces(
            running
                .iter()
                .filter(|session| consented.contains(&session.id))
                .filter_map(|session| session.space_id.as_deref()),
        )?;
        std::fs::remove_file(file)?;
        // End exactly the consented sessions, then stop the server only if
        // nothing else runs: a session started since the check keeps it, and
        // its programs, running.
        let mut old = prismattyc_mux::compat::previous::Connection::open(
            &paths.socket,
            Duration::from_secs(5),
        )?;
        let client_id = old.register_client()?;
        for session_id in consented {
            old.destroy_session(session_id)
                .with_context(|| format!("consented session {session_id} could not be stopped"))?;
        }
        old.shutdown_idle(client_id).context(
            "a session started after the consent was checked, so the pmux server keeps running it",
        )?;
        drop(old);
        wait_for_socket_gone(paths)?;
        return Ok((false, None));
    }
    steps.start("Saving the sessions");
    let binary = live_update_binary().map_err(anyhow::Error::msg).context(
        "the pmux server speaks an older protocol and live updates are off, so its sessions \
         cannot be kept across this update; nothing was stopped",
    )?;
    steps.start("Handing the sessions to the new pmux server");
    let names = running.iter().map(|session| session.name.clone()).collect();
    let (live, way_back) = previous_live_update(paths, &binary);
    match live {
        LiveUpdate::Done { version } => {
            results.push(
                json!({"component":"daemon","status":"updated_live","version":version,
                "from_generation":prismattyc_mux::compat::previous::GENERATION}),
            );
            Ok((true, Some(names)))
        }
        LiveUpdate::Off(_) => unreachable!("a binary was found above"),
        LiveUpdate::Refused(reason) => bail!(
            "the pmux server speaks an older protocol and did not hand over its sessions: \
             {reason}. Its sessions keep running; nothing was stopped."
        ),
        LiveUpdate::Deferred(reason) | LiveUpdate::Undecided(reason) => {
            bail!("{reason}. The sessions keep running; nothing was stopped.")
        }
        LiveUpdate::RolledBack { from, to, reason } => {
            results.push(rolled_back(&from, &to, &reason));
            Ok((true, Some(names)))
        }
        LiveUpdate::Lost(reason) => {
            // The old server wrote its workspace before handing over, so
            // the new server restores the sessions from it.
            results
                .push(json!({"component":"daemon","status":"live_update_skipped","detail":reason}));
            // As for this generation: the old server has stopped, then the
            // new one starts.
            steps.add(2);
            anyhow::ensure!(
                !prismattyc_mux::daemon_lock::DaemonLock::is_held(&paths.socket).unwrap_or(true),
                "the live update did not finish and the old pmux server still holds its socket: {reason}"
            );
            steps.start("The old daemon has stopped");
            if let Some(way_back) = &way_back {
                results.extend(go_back_after_lost(way_back, &reason).1);
            }
            Ok((false, Some(names)))
        }
    }
}

/// A live update of a previous-generation server, asked in its shapes, and
/// once the server was asked, what the update can go back to if its new
/// server is lost.
fn previous_live_update(paths: &Paths, binary: &Path) -> (LiveUpdate, Option<WayBack>) {
    let expected = match prismattyc_mux::handoff::probe(binary) {
        Ok(reply) => reply.package_version,
        Err(error) => return (LiveUpdate::Refused(error.to_string()), None),
    };
    let accepted = (|| -> Result<String> {
        let mut old = prismattyc_mux::compat::previous::Connection::open(
            &paths.socket,
            Duration::from_secs(10),
        )?;
        let client_id = old.register_client()?;
        let from = old.server_info()?.package_version;
        old.handoff_upgrade(client_id, binary)?;
        Ok(from)
    })();
    let from = match accepted {
        Ok(from) => from,
        Err(error) => return (LiveUpdate::Refused(format!("{error:#}")), None),
    };
    // Only a lost new server needs the way back: the restore uses it.
    let live = wait_for_new_server(paths, expected.clone());
    let way_back = matches!(live, LiveUpdate::Lost(_)).then(|| WayBack {
        check: prismattyc_mux::release_update::rollback_target(&from),
        from,
        to: expected,
    });
    (live, way_back)
}

/// Stop a previous-generation server in order, in its shapes, and wait for
/// its socket to go. An orderly stop writes every pane's scrollback. Only for
/// `--stop-sessions` without a consent list, which ends every session.
fn stop_previous_generation(paths: &Paths) -> Result<()> {
    let mut old =
        prismattyc_mux::compat::previous::Connection::open(&paths.socket, Duration::from_secs(5))?;
    let client_id = old.register_client()?;
    old.shutdown_server(client_id)?;
    drop(old);
    wait_for_socket_gone(paths)
}

/// Stop a previous-generation server that runs no session. The server
/// checks and stops in one step, so a session started meanwhile is kept.
fn stop_previous_idle(paths: &Paths) -> Result<()> {
    let mut old =
        prismattyc_mux::compat::previous::Connection::open(&paths.socket, Duration::from_secs(5))?;
    let client_id = old.register_client()?;
    old.shutdown_idle(client_id).context(
        "idle restart refused; sessions are running, so the pmux server keeps running them",
    )?;
    drop(old);
    wait_for_socket_gone(paths)
}

fn wait_for_socket_gone(paths: &Paths) -> Result<()> {
    let deadline = Instant::now() + STOP_GRACE * 5;
    while paths.socket.exists() && Instant::now() < deadline {
        std::thread::sleep(Duration::from_millis(50));
    }
    anyhow::ensure!(
        !paths.socket.exists(),
        "the older pmux server did not finish its shutdown"
    );
    Ok(())
}

/// How long the instance lock may stay free during a live update before the
/// new server counts as not started.
const LOCK_GAP: Duration = Duration::from_secs(3);

/// How long a live update may take before the restart gives up on it.
const LIVE_UPDATE_WAIT: Duration = Duration::from_secs(20);

/// [`LIVE_UPDATE_WAIT`], or `PMUX_HANDOFF_WAIT_MS` when set (tests use a
/// short deadline to prove a hung hand-over fails closed).
fn live_update_wait() -> Duration {
    std::env::var("PMUX_HANDOFF_WAIT_MS")
        .ok()
        .and_then(|ms| ms.parse().ok())
        .map_or(LIVE_UPDATE_WAIT, Duration::from_millis)
}

/// How long the foreground waits for the restore worker's receipt: an
/// ordered stop (with its TERM and KILL graces), a start and the checks.
const RESTORE_WAIT: Duration = Duration::from_secs(60);

/// Hand the running sessions to the new pmux server. If that cannot happen,
/// restore them through an ordered stop in a detached worker. Defer only when
/// the sessions cannot even be saved, and say why.
fn hand_off_running(paths: &Paths, opts: &Options, results: &mut Vec<serde_json::Value>) {
    let deferred = |results: &mut Vec<serde_json::Value>, why: String| {
        results.push(json!({"component":"daemon","status":"deferred","detail":why}));
        results.push(json!({"component":"plugins","status":"pending","detail":"bundled plug-in migration waits for the daemon restart"}));
    };
    let binary = live_update_binary();
    let mut steps = Steps {
        index: 0,
        // Save, hand over, check, plug-ins; or save, then the worker's stop,
        // start, check and plug-ins.
        count: if binary.is_ok() { 4 } else { 5 },
    };
    steps.start("Saving the sessions");
    let saved = (|| -> Result<_> {
        let mut client = Client::connect(&paths.socket)?;
        let ControlResponseData::ClientRegistered { client_id } =
            client.request(|request_id| ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id,
            })?
        else {
            bail!("could not register restart coordinator");
        };
        let snapshot = take_snapshot(&mut client)?;
        let view = prismattyc_mux::attach_tabs::load(
            &prismattyc_mux::attach_tabs::layout_path_from_socket(&paths.socket),
        );
        let workspace = prismattyc_mux::workspace::Workspace::for_update(snapshot, view)?;
        let (server_pid, running_version) =
            match client.request(|request_id| ControlRequest::ServerInfo {
                version: PROTOCOL_VERSION,
                request_id,
            })? {
                ControlResponseData::ServerInfo {
                    pid,
                    package_version,
                    ..
                } => (pid, package_version),
                other => bail!("unexpected server info answer {other:?}"),
            };
        // The way back is checked before anything is written, so an update
        // that is deferred leaves no saved workspace behind.
        let checked = binary
            .is_ok()
            .then(|| prismattyc_mux::release_update::rollback_target(&running_version));
        if let Some(prismattyc_mux::release_update::TargetCheck::Unusable(why)) = &checked {
            return Ok(Err(format!(
                "the update did not start and the server was left running: {why}"
            )));
        }
        // Written before anything changes, so a restore is always possible.
        workspace.write(&paths.socket)?;
        let pending = pending_workspace(&paths.socket);
        prismattyc_mux::private_fs::write(&pending, serde_json::to_vec(&workspace)?)?;
        Ok(Ok((
            client, client_id, workspace, pending, server_pid, checked,
        )))
    })();
    let (mut client, client_id, workspace, pending, server_pid, checked) = match saved {
        Ok(Ok(saved)) => saved,
        Ok(Err(reason)) => return deferred(results, reason),
        Err(error) => {
            return deferred(
                results,
                format!(
                    "the sessions could not be saved, so the server was left running: {error:#}"
                ),
            );
        }
    };
    let live = match &binary {
        Ok(binary) => {
            steps.start("Handing the sessions to the new pmux server");
            live_update(
                paths,
                &mut client,
                client_id,
                binary,
                Some(&pending),
                checked,
            )
        }
        Err(reason) => (LiveUpdate::Off(reason.clone()), None),
    };
    let (live, way_back) = live;
    drop(client);
    // A server that accepted the hand-over and never answered again still
    // holds the panes and the lock under its old process id.
    let stuck = matches!(live, LiveUpdate::Lost(_)).then_some(server_pid);
    let (mut went_back, mut lost_receipt) = (false, None);
    let fallback = match live {
        LiveUpdate::Done { version } => {
            let _ = std::fs::remove_file(&pending);
            results.push(updated_live(paths, &version));
            steps.start("Checking the sessions");
            results.push(kept_sessions(paths, workspace.session_names()));
            steps.start("Reconciling the official plug-ins");
            results.push(reconciled_plugins(paths));
            return;
        }
        LiveUpdate::Off(reason) | LiveUpdate::Refused(reason) => {
            json!({"component":"daemon","status":"live_update_skipped","detail":reason})
        }
        LiveUpdate::Lost(reason) => {
            if let Some(way_back) = &way_back {
                (went_back, lost_receipt) = go_back_after_lost(way_back, &reason);
            }
            json!({"component":"daemon","status":"live_update_failed","detail":reason})
        }
        // Nothing was touched, so nothing is stopped or restored.
        LiveUpdate::Deferred(reason) => {
            let _ = std::fs::remove_file(&pending);
            return deferred(results, reason);
        }
        // The previous release took the same sessions back.
        LiveUpdate::RolledBack { from, to, reason } => {
            let _ = std::fs::remove_file(&pending);
            results.push(rolled_back(&from, &to, &reason));
            steps.start("Checking the sessions");
            results.push(kept_sessions(paths, workspace.session_names()));
            return;
        }
        // A standby keeps the sessions; the saved workspace stays for the
        // next start in case the standby does not finish.
        LiveUpdate::Undecided(reason) => {
            results.push(json!({"component":"daemon","status":"undecided","detail":reason}));
            return;
        }
    };
    results.push(fallback);
    results.extend(lost_receipt);
    // Going back, the restore runs from this release, which knows how, and
    // starts the release put back.
    let worker = match (
        went_back,
        prismattyc_mux::release_update::installed_binary("pmux"),
    ) {
        (false, Some(installed)) => Ok(installed),
        _ => std::env::current_exe(),
    };
    let restored = worker
        .map_err(anyhow::Error::from)
        .and_then(|worker| restore_detached(paths, opts, &worker, &pending, stuck));
    match restored {
        Ok(components) => results.extend(components),
        Err(error) => deferred(
            results,
            format!("the sessions could not be handed over or restored: {error:#}"),
        ),
    }
}

/// A plain restart of a server one protocol generation behind. It is handed
/// over live. That server cannot be asked for a workspace in a shape this
/// build is sure to read, so when it refuses, or live updates are off, it
/// keeps running its sessions and nothing is stopped. Only a hand-over that
/// stopped the old server without a new one answering is restored, from the
/// workspace the old server wrote before handing over.
fn hand_off_previous(
    paths: &Paths,
    sessions: &[(u64, String)],
    results: &mut Vec<serde_json::Value>,
) -> Result<()> {
    let deferred = |results: &mut Vec<serde_json::Value>, why: String| {
        results.push(json!({"component":"daemon","status":"deferred","detail":why}));
        results.push(json!({"component":"plugins","status":"pending","detail":"bundled plug-in migration waits for the daemon restart"}));
    };
    let binary = match live_update_binary() {
        Ok(binary) => binary,
        Err(reason) => {
            deferred(
                results,
                format!("the pmux server speaks an older protocol and {reason}, so its sessions keep running"),
            );
            return Ok(());
        }
    };
    let names: Vec<String> = sessions.iter().map(|(_, name)| name.clone()).collect();
    // Hand over, check, plug-ins.
    let mut steps = Steps { index: 0, count: 3 };
    steps.start("Handing the sessions to the new pmux server");
    let (live, way_back) = previous_live_update(paths, &binary);
    match live {
        LiveUpdate::Done { version } => {
            results.push(
                json!({"component":"daemon","status":"updated_live","version":version,
                "from_generation":prismattyc_mux::compat::previous::GENERATION}),
            );
            steps.start("Checking the sessions");
            results.push(kept_sessions(paths, names));
        }
        LiveUpdate::Off(reason) | LiveUpdate::Refused(reason) => {
            deferred(
                results,
                format!("the pmux server speaks an older protocol and did not hand over its sessions: {reason}. Its sessions keep running; nothing was stopped."),
            );
            return Ok(());
        }
        LiveUpdate::Deferred(reason) | LiveUpdate::Undecided(reason) => {
            deferred(
                results,
                format!("{reason}. The sessions keep running; nothing was stopped."),
            );
            return Ok(());
        }
        LiveUpdate::RolledBack { from, to, reason } => {
            results.push(rolled_back(&from, &to, &reason));
            steps.start("Checking the sessions");
            results.push(kept_sessions(paths, names));
        }
        LiveUpdate::Lost(reason) => {
            results
                .push(json!({"component":"daemon","status":"live_update_failed","detail":reason}));
            if prismattyc_mux::daemon_lock::DaemonLock::is_held(&paths.socket).unwrap_or(true) {
                deferred(
                    results,
                    format!("the live update did not finish and the old pmux server still holds its socket: {reason}"),
                );
                return Ok(());
            }
            if let Some(way_back) = &way_back {
                results.extend(go_back_after_lost(way_back, &reason).1);
            }
            steps.add(1);
            steps.start("Starting the new daemon");
            let executable = prismattyc_mux::release_update::installed_binary("pmux")
                .unwrap_or(std::env::current_exe()?);
            start_daemon(&executable, paths, true)?;
            results.push(json!({"component":"daemon","status":"restarted"}));
            steps.start("Checking the restored sessions");
            results.push(restored_sessions(paths, names));
        }
    }
    steps.start("Reconciling the official plug-ins");
    results.push(reconciled_plugins(paths));
    Ok(())
}

/// The private copy of the update workspace the restore worker reads. The
/// saved workspace itself is rewritten by the old server's last checkpoint.
fn pending_workspace(socket: &Path) -> PathBuf {
    prismattyc_mux::workspace::path(socket).with_file_name("update-workspace.json")
}

/// Run the ordered stop and restore in a detached worker, so a caller inside
/// one of the sessions cannot be cut off halfway, and wait for its receipt.
fn restore_detached(
    paths: &Paths,
    opts: &Options,
    executable: &Path,
    pending: &Path,
    stuck: Option<u32>,
) -> Result<Vec<serde_json::Value>> {
    let log = paths.logfile.with_extension("restart.log");
    let receipt = pending.with_file_name(format!("restart-receipt-{}.json", std::process::id()));
    let _ = std::fs::remove_file(&receipt);
    let output = prismattyc_mux::private_fs::append(&log)?;
    let mut child = Command::new(executable);
    child
        .arg("--socket")
        .arg(&paths.socket)
        .args(["restart", "--daemon", "--worker", "--restore-from"])
        .arg(pending)
        .arg("--receipt")
        .arg(&receipt);
    if opts.progress {
        child.arg("--progress");
    }
    if let Some(pid) = stuck {
        child.arg("--stuck-pid").arg(pid.to_string());
    }
    child
        .stdin(Stdio::null())
        .stdout(output.try_clone()?)
        .stderr(output);
    let process = prismattyc_mux::platform::spawn_detached(&mut child)?;
    let deadline = Instant::now() + RESTORE_WAIT;
    loop {
        if let Ok(bytes) = std::fs::read(&receipt) {
            if let Ok(report) = serde_json::from_slice::<serde_json::Value>(&bytes) {
                let _ = std::fs::remove_file(&receipt);
                return Ok(report["components"].as_array().cloned().unwrap_or_default());
            }
        }
        if Instant::now() >= deadline {
            return Ok(vec![
                json!({"component":"daemon","status":"pending","pid":process.id(),"log":log,"detail":format!("the restore did not finish in {RESTORE_WAIT:?}; it keeps running and writes its result to the log")}),
            ]);
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// The detached half of [`hand_off_running`]: stop the old server in order
/// (or the stuck one a failed hand-over left), write the saved workspace and
/// start the new server with it.
fn restore_worker(paths: &Paths, pending: &Path, stuck: Option<u32>) -> Vec<serde_json::Value> {
    let mut results = Vec::new();
    let mut steps = Steps { index: 1, count: 5 };
    let workspace = match prismattyc_mux::workspace::load_from(pending) {
        Ok(Some(workspace)) => workspace,
        Ok(None) => {
            results.push(json!({"component":"daemon","status":"failed","detail":"the saved sessions were not found; nothing was stopped"}));
            return results;
        }
        Err(error) => {
            results.push(json!({"component":"daemon","status":"failed","detail":format!("the saved sessions could not be read; nothing was stopped: {error:#}")}));
            return results;
        }
    };
    let executable = prismattyc_mux::release_update::installed_binary("pmux")
        .or_else(|| std::env::current_exe().ok())
        .unwrap_or_else(|| PathBuf::from("pmux"));
    let held = prismattyc_mux::daemon_lock::DaemonLock::is_held(&paths.socket).unwrap_or(true);
    let holder = prismattyc_mux::daemon_lock::DaemonLock::recorded_holder_pid(&paths.socket);
    // Only a stuck old server refuses every request, so one that answers
    // after a lost hand-over is the new server: it finished late.
    let answering = stuck.and_then(|_| answering_server_version(paths));
    match fallback_stop(
        stuck,
        held,
        holder,
        answering.is_some(),
        SUCCESSOR_SHARES_PID,
    ) {
        FallbackStop::KeepLateHandOff => {
            let _ = std::fs::remove_file(pending);
            let version = answering.unwrap_or_default();
            results.push(json!({"component":"daemon","status":"updated_live","version":version,"detail":"the hand-over finished after the wait; the new server keeps the sessions"}));
            steps.start("Checking the sessions");
            results.push(kept_sessions(paths, workspace.session_names()));
            steps.start("Reconciling the official plug-ins");
            results.push(reconciled_plugins(paths));
            return results;
        }
        FallbackStop::KeepOtherHolder => {
            let other =
                holder.map_or_else(|| "another process".to_string(), |pid| format!("pid {pid}"));
            results.push(json!({"component":"daemon","status":"failed","detail":format!("the hand-over did not finish, and {other} now holds the server lock; it was left running. The saved sessions are in {}", pending.display())}));
            return results;
        }
        FallbackStop::KeepIndeterminate(pid) => {
            results.push(json!({"component":"daemon","status":"failed","detail":format!("the hand-over did not finish in time, and the server (pid {pid}) still holds the server lock without answering. It may still be taking over the sessions, so it was left running. If it never answers, pmux stop ends it and the programs in its panes, and pmux up --restore-workspace then brings the sessions back from their last save. The sessions saved for this restart are in {}", pending.display())}));
            return results;
        }
        FallbackStop::Stuck(pid) => {
            steps.start("Stopping the server that did not finish the hand-over");
            if let Err(error) = stop_stuck(paths, pid) {
                results.push(json!({"component":"daemon","status":"failed","detail":format!("the hand-over did not finish and its server (pid {pid}) could not be stopped: {error:#}")}));
                return results;
            }
        }
        FallbackStop::Running => {
            steps.start("Stopping the old daemon");
            // The server stops only while it runs exactly the saved sessions
            // and panes, so nothing made after the save is lost.
            match stop_covered(paths, &workspace) {
                Err(error) => {
                    let _ = std::fs::remove_file(pending);
                    results.push(json!({"component":"daemon","status":"deferred","detail":format!("the old server was not stopped, so its sessions keep running on it: {error:#}")}));
                    results.push(json!({"component":"plugins","status":"pending","detail":"bundled plug-in migration waits for the daemon restart"}));
                    return results;
                }
                Ok(CoveredStop::OtherHolder(other)) => {
                    let other = other
                        .map_or_else(|| "another process".to_string(), |pid| format!("pid {pid}"));
                    results.push(json!({"component":"daemon","status":"failed","detail":format!("the old server stopped, and {other} now holds the server lock; it was left running. The saved sessions are in {}", pending.display())}));
                    return results;
                }
                Ok(CoveredStop::Stopped) => {}
            }
        }
        FallbackStop::Stopped => steps.start("The old daemon has stopped"),
    }
    // Written after the old server exits so its last checkpoint cannot
    // replace it.
    if let Err(error) = workspace.write(&paths.socket) {
        results.push(json!({"component":"daemon","status":"failed","detail":format!("the server stopped, but the sessions to restore could not be written; the saved copy is {}: {error:#}", pending.display())}));
        return results;
    }
    let _ = std::fs::remove_file(pending);
    steps.start("Starting the new daemon");
    if let Err(error) = start_daemon(&executable, paths, true) {
        results.push(json!({"component":"daemon","status":"failed","detail":format!("{error:#}; run pmux up --restore-workspace to bring the sessions back")}));
        return results;
    }
    results.push(json!({"component":"daemon","status":"restarted"}));
    steps.start("Checking the restored sessions");
    results.push(restored_sessions(paths, workspace.session_names()));
    steps.start("Reconciling the official plug-ins");
    results.push(reconciled_plugins(paths));
    results
}

/// What the restore worker does with the server before it restores.
#[derive(Debug, PartialEq, Eq)]
enum FallbackStop {
    /// The hand-over finished after the wait: leave the new server running.
    KeepLateHandOff,
    /// After a lost hand-over, another process holds the lock: leave it.
    KeepOtherHolder,
    /// The server that accepted the hand-over still holds the lock, silent,
    /// and its replacement would have its pid: it may be that replacement,
    /// still taking over the panes. Leave it running.
    KeepIndeterminate(u32),
    /// The server that accepted the hand-over still holds the lock, silent,
    /// and a replacement would have a pid of its own: it is the old server.
    Stuck(u32),
    /// The old server refused or skipped the hand-over: stop it in order.
    Running,
    /// Nothing holds the lock.
    Stopped,
}

/// On Unix the new server runs in the old server's process (it execs in
/// place), so it keeps the old pid. On Windows it is a new process.
const SUCCESSOR_SHARES_PID: bool = cfg!(unix);

/// Decide [`FallbackStop`]. `stuck` is the pid of a server that accepted the
/// hand-over and did not answer in time; `answering` says whether a server
/// answers on the socket now; `successor_shares_pid` whether the new server
/// would run under the accepting server's pid.
fn fallback_stop(
    stuck: Option<u32>,
    held: bool,
    holder: Option<u32>,
    answering: bool,
    successor_shares_pid: bool,
) -> FallbackStop {
    match stuck {
        Some(_) if answering => FallbackStop::KeepLateHandOff,
        Some(pid) if held && holder == Some(pid) && successor_shares_pid => {
            FallbackStop::KeepIndeterminate(pid)
        }
        Some(pid) if held && holder == Some(pid) => FallbackStop::Stuck(pid),
        Some(_) if held => FallbackStop::KeepOtherHolder,
        None if held => FallbackStop::Running,
        _ => FallbackStop::Stopped,
    }
}

/// The package version of the server answering on the socket, if any.
fn answering_server_version(paths: &Paths) -> Option<String> {
    // A probe: a server that does not answer now counts as stuck.
    match Client::connect_once(&paths.socket)
        .ok()?
        .request(|request_id| ControlRequest::ServerInfo {
            version: PROTOCOL_VERSION,
            request_id,
        }) {
        Ok(ControlResponseData::ServerInfo {
            package_version, ..
        }) => Some(package_version),
        _ => None,
    }
}

/// How an orderly, covered stop ended.
#[derive(Debug, PartialEq, Eq)]
enum CoveredStop {
    /// The server that accepted the stop is gone and nothing holds the lock.
    Stopped,
    /// It is gone, but another server (pid if recorded) holds the lock now.
    OtherHolder(Option<u32>),
}

/// After the server `stopped` let go of the lock: whether another took it.
fn after_covered_stop(held: bool, holder: Option<u32>, stopped: u32) -> CoveredStop {
    if held && holder != Some(stopped) {
        CoveredStop::OtherHolder(holder)
    } else {
        CoveredStop::Stopped
    }
}

/// Stop the server in order, but only while it runs exactly the sessions and
/// panes in `workspace`; it refuses otherwise and keeps running. Then wait
/// for that server, by its pid, to let go of the lock, with TERM and KILL if
/// it does not; the socket is not looked up again, so a server that starts
/// meanwhile is never the one stopped.
fn stop_covered(
    paths: &Paths,
    workspace: &prismattyc_mux::workspace::Workspace,
) -> Result<CoveredStop> {
    let (session_ids, pane_ids) = workspace.session_and_pane_ids();
    let mut client = Client::connect(&paths.socket)?;
    let ControlResponseData::ServerInfo { pid, .. } =
        client.request(|request_id| ControlRequest::ServerInfo {
            version: PROTOCOL_VERSION,
            request_id,
        })?
    else {
        bail!("could not learn which server to stop");
    };
    let ControlResponseData::ClientRegistered { client_id } =
        client.request(|request_id| ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id,
        })?
    else {
        bail!("could not register restart coordinator");
    };
    let reply = client.request(|request_id| ControlRequest::ShutdownCovered {
        version: PROTOCOL_VERSION,
        request_id,
        client_id,
        session_ids,
        pane_ids,
    })?;
    anyhow::ensure!(
        matches!(reply, ControlResponseData::ShutdownAccepted),
        "unexpected stop answer {reply:?}"
    );
    drop(client);
    // An orderly stop writes every pane's scrollback for the next server:
    // give it the grace period before any signal.
    end_holder(paths, pid, true)?;
    Ok(after_covered_stop(
        prismattyc_mux::daemon_lock::DaemonLock::is_held(&paths.socket).unwrap_or(true),
        prismattyc_mux::daemon_lock::DaemonLock::recorded_holder_pid(&paths.socket),
        pid,
    ))
}

/// Stop the server a failed hand-over left behind: it holds the instance
/// lock under the old server's process id and answers nothing, so an orderly
/// stop cannot reach it. TERM, then KILL, each with a grace period.
fn stop_stuck(paths: &Paths, pid: u32) -> Result<()> {
    end_holder(paths, pid, false)
}

/// Wait for server `pid` to let go of the lock, after a grace period first
/// when it is already `stopping`, then with TERM and KILL. A signal is sent
/// only while `pid` is still the recorded lock holder.
fn end_holder(paths: &Paths, pid: u32, stopping: bool) -> Result<()> {
    let released = |grace: Duration| {
        let deadline = Instant::now() + grace;
        loop {
            let holder =
                prismattyc_mux::daemon_lock::DaemonLock::recorded_holder_pid(&paths.socket);
            if holder != Some(pid) || !pid_alive(pid) {
                return true;
            }
            if Instant::now() >= deadline {
                return false;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
    };
    if stopping && released(STOP_GRACE) {
        return Ok(());
    }
    if prismattyc_mux::daemon_lock::DaemonLock::recorded_holder_pid(&paths.socket) == Some(pid) {
        signal(pid, prismattyc_mux::platform::Signal::TERM)?;
    }
    if released(STOP_GRACE) {
        return Ok(());
    }
    // Checked again so a recycled pid that no longer holds the lock is spared.
    if prismattyc_mux::daemon_lock::DaemonLock::recorded_holder_pid(&paths.socket) == Some(pid) {
        signal(pid, prismattyc_mux::platform::Signal::KILL)?;
    }
    anyhow::ensure!(released(STOP_GRACE), "pid {pid} survived TERM and KILL");
    Ok(())
}

/// `pmux up`, with the saved workspace when `restore`, on the installed
/// release's server when there is one. `up` says why a dead daemon went down
/// and, when the new one fails, why and with which log lines: pass that on.
fn start_daemon(executable: &Path, paths: &Paths, restore: bool) -> Result<()> {
    let mut up = Command::new(executable);
    up.arg("--socket").arg(&paths.socket).arg("up");
    if restore {
        up.arg("--restore-workspace");
    }
    up.stdout(Stdio::null()).stderr(Stdio::piped());
    if let Some(server) = prismattyc_mux::release_update::installed_binary("pmuxd") {
        up.env("PMUX_SERVER", server);
    }
    let output = prismattyc_process::spawn(&mut up)
        .and_then(std::process::Child::wait_with_output)
        .context("run pmux up")?;
    let detail = String::from_utf8_lossy(&output.stderr).trim().to_string();
    if !output.status.success() {
        if detail.is_empty() {
            anyhow::bail!("daemon up failed ({})", output.status);
        }
        anyhow::bail!("daemon up failed: {detail}");
    }
    if !detail.is_empty() {
        eprintln!("{detail}");
    }
    Ok(())
}

/// Stop the daemon in order (its sessions end; their scrollback is written).
fn stop_daemon(executable: &Path, paths: &Paths) -> Result<()> {
    let stopped = prismattyc_process::status(
        Command::new(executable)
            .arg("--socket")
            .arg(&paths.socket)
            .arg("stop")
            .stdout(Stdio::null()),
    )?;
    anyhow::ensure!(stopped.success(), "daemon stop failed");
    Ok(())
}

/// `pmux stop --save`: record the running sessions as the workspace, stop
/// the server in order so every pane's scrollback is written, then write the
/// workspace for `pmux up --restore-workspace`. These are the steps a
/// restart that keeps its sessions takes, without the start.
pub(super) fn stop_saving(paths: &Paths) -> Result<()> {
    let _lock = components::coordinator_lock(&paths.socket)?;
    let mut client = Client::connect(&paths.socket).context("the pmux server is not running")?;
    let snapshot = take_snapshot(&mut client)?;
    let view = prismattyc_mux::attach_tabs::load(
        &prismattyc_mux::attach_tabs::layout_path_from_socket(&paths.socket),
    );
    let workspace = prismattyc_mux::workspace::Workspace::for_update(snapshot, view)
        .context("could not record the sessions to restore; nothing was stopped")?;
    let saved = workspace.session_names();
    drop(client);
    let executable = std::env::current_exe()?;
    stop_daemon(&executable, paths)?;
    // Written after the server exits so its last checkpoint cannot replace it.
    workspace
        .write(&paths.socket)
        .context("the server stopped, but the sessions to restore could not be written")?;
    println!("{}", json!({"status": "stopped", "saved": saved}));
    Ok(())
}

/// Which sessions kept running on the new server after a live update.
fn kept_sessions(paths: &Paths, saved: Vec<String>) -> serde_json::Value {
    let running = Client::connect(&paths.socket).and_then(|mut client| take_snapshot(&mut client));
    match running {
        Ok(snapshot) => {
            let live: std::collections::HashSet<_> =
                snapshot.sessions.iter().map(|s| s.name.as_str()).collect();
            let (kept, failed): (Vec<_>, Vec<_>) = saved
                .into_iter()
                .partition(|name| live.contains(name.as_str()));
            let status = if failed.is_empty() { "kept" } else { "partial" };
            json!({"component":"sessions","status":status,"kept":kept,"restored":[],"failed":failed,"lost":failed})
        }
        Err(error) => {
            json!({"component":"sessions","status":"unconfirmed","saved":saved,"detail":format!("{error:#}")})
        }
    }
}

/// Which saved sessions the restarted daemon brought back.
fn restored_sessions(paths: &Paths, saved: Vec<String>) -> serde_json::Value {
    let running = Client::connect(&paths.socket).and_then(|mut client| take_snapshot(&mut client));
    match running {
        Ok(snapshot) => {
            let live: std::collections::HashSet<_> =
                snapshot.sessions.iter().map(|s| s.name.as_str()).collect();
            let (restored, lost): (Vec<_>, Vec<_>) = saved
                .into_iter()
                .partition(|name| live.contains(name.as_str()));
            let status = if lost.is_empty() {
                "restored"
            } else {
                "partial"
            };
            // `lost` is kept for one release for readers that predate `failed`.
            json!({"component":"sessions","status":status,"kept":[],"restored":restored,"failed":lost,"lost":lost})
        }
        Err(error) => {
            json!({"component":"sessions","status":"unconfirmed","saved":saved,"detail":format!("{error:#}")})
        }
    }
}

fn reconciled_plugins(paths: &Paths) -> serde_json::Value {
    use prismattyc_mux::plugins::{Client, Reply, Request};

    let report = Client::connect(&paths.socket)
        .and_then(|mut client| client.request(Request::StartupReconciliation));
    match report {
        Ok(Reply::StartupReconciliation { changed, failures }) => {
            let status = if failures.is_empty() {
                "reconciled"
            } else {
                "failed"
            };
            json!({"component":"plugins","status":status,"changed":changed,"failures":failures})
        }
        Ok(_) => {
            json!({"component":"plugins","status":"unconfirmed","detail":"unexpected plug-in reconciliation response"})
        }
        Err(error) => {
            json!({"component":"plugins","status":"unconfirmed","detail":format!("{error:#}")})
        }
    }
}

fn restart_cooperative(
    paths: &Paths,
    opts: &Options,
    hosts: Vec<u32>,
    adapters: Vec<u32>,
    results: &mut Vec<serde_json::Value>,
) -> Result<()> {
    let mut pending = Vec::new();
    // A window that is open but has not renewed its registration (an idle
    // window from an older release) is named instead of being skipped silently.
    let idle_hosts: Vec<u32> = if opts.host {
        components::idle_components(&paths.socket, "host")
            .into_iter()
            .filter(|pid| !opts.except_pids.contains(pid))
            .collect()
    } else {
        Vec::new()
    };
    for pid in &idle_hosts {
        results.push(json!({"component":"host","status":"idle","pid":pid,"detail":"open but idle, so it was not asked to restart"}));
    }
    for (component, pids, enabled) in [("host", hosts, opts.host), ("mcp", adapters, opts.mcp)] {
        if !enabled {
            continue;
        }
        if pids.is_empty() && (component != "host" || idle_hosts.is_empty()) {
            results.push(json!({"component":component,"status":"not_registered","detail":"no cooperative component found; older hosts must be reopened manually"}));
        }
        for pid in pids {
            pending.push((
                component,
                components::request(&paths.socket, component, pid)?,
            ));
        }
    }
    let deadline = Instant::now() + Duration::from_secs(15);
    while !pending.is_empty() && Instant::now() < deadline {
        pending.retain(|(component, request)| {
            let path = components::response_path(&paths.socket, &request.id);
            let response = std::fs::read(&path)
                .ok()
                .and_then(|bytes| serde_json::from_slice::<components::Response>(&bytes).ok());
            if let Some(response) = response.filter(|r| {
                #[cfg(windows)]
                {
                    r.id == request.id && r.pid == request.pid && r.generation == request.generation
                }
                #[cfg(unix)]
                {
                    r.id == request.id
                }
            }) {
                results.push(json!({"component":component,"response":response}));
                let _ = std::fs::remove_file(path);
                false
            } else {
                true
            }
        });
        if !pending.is_empty() {
            std::thread::sleep(Duration::from_millis(100));
        }
    }
    for (component, request) in pending {
        results.push(json!({"component":component,"status":"pending","request_id":request.id,"receipt":components::response_path(&paths.socket,&request.id)}));
    }
    Ok(())
}

pub(super) fn versions(paths: &Paths) -> Result<()> {
    let mut installed = Vec::new();
    for binary in prismattyc_mux::release_update::BINARIES {
        let executable = prismattyc_mux::release_update::installed_binary(binary)
            .or_else(|| {
                std::env::current_exe()
                    .ok()
                    .and_then(|exe| prismattyc_mux::executable::sibling(&exe, &[binary]))
            })
            .unwrap_or_else(|| find_bin(&[], &[binary]));
        let label = prismattyc_mux::release_update::version_label(&executable).ok();
        installed.push(json!({"component":binary,"path":executable,"version":label}));
    }
    let mut running = Vec::new();
    for component in ["host", "mcp"] {
        for pid in components::live_components(&paths.socket, component) {
            let path = components::directory(&paths.socket).join(format!("{component}-{pid}.json"));
            if let Ok(Ok(value)) =
                std::fs::read(path).map(|b| serde_json::from_slice::<serde_json::Value>(&b))
            {
                running.push(value);
            }
        }
    }
    let liveness = probe_socket_liveness(&paths.socket);
    let occupied = liveness == SocketLiveness::Live
        || (matches!(liveness, SocketLiveness::Missing | SocketLiveness::Stale)
            && prismattyc_mux::daemon_lock::DaemonLock::is_held(&paths.socket)?);
    let daemon = if occupied {
        let report = (|| -> Result<serde_json::Value> {
            if previous_generation(paths) {
                let info = prismattyc_mux::compat::previous::Connection::open(
                    &paths.socket,
                    Duration::from_secs(5),
                )?
                .server_info()?;
                return Ok(json!({"version":info.package_version,"pid":info.pid,
                    "generation":prismattyc_mux::compat::previous::GENERATION}));
            }
            let mut client = Client::connect(&paths.socket)?;
            match client.request(|request_id| ControlRequest::ServerInfo {
                version: PROTOCOL_VERSION,
                request_id,
            })? {
                ControlResponseData::ServerInfo {
                    package_version,
                    pid,
                } => Ok(json!({"version":package_version,"pid":pid})),
                _ => bail!("daemon returned an unexpected version response"),
            }
        })();
        match report {
            Ok(report) => report,
            Err(error) => {
                let holder =
                    prismattyc_mux::daemon_lock::DaemonLock::holder_description(&paths.socket);
                json!({"status":"running","version":null,"pid":read_valid_pid(paths),"detail":format!("{holder} is still running, but its version could not be read: {error:#}. Wait for it to respond before restarting.")})
            }
        }
    } else {
        json!({"status":"not_running"})
    };
    println!(
        "{}",
        json!({"release_repository":prismattyc_mux::release_update::REPOSITORY,"installed":installed,"running":running,"daemon":daemon})
    );
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn session_reads_retry_each_transient_ipc_error_before_returning_sessions() {
        let would_block = || io::Error::from(io::ErrorKind::WouldBlock);
        #[cfg(unix)]
        let (again, interrupted) = (
            io::Error::from_raw_os_error(libc::EAGAIN),
            io::Error::from_raw_os_error(libc::EINTR),
        );
        #[cfg(not(unix))]
        let (again, interrupted) = (would_block(), io::Error::from(io::ErrorKind::Interrupted));
        let mut replies = [
            Err(would_block()),
            Err(again),
            Err(interrupted),
            Err(io::Error::from(io::ErrorKind::TimedOut)),
            Ok(vec![(42, "kept".to_owned())]),
        ]
        .into_iter();
        let mut reports = 0;
        let sessions = retry_session_read(
            Duration::from_secs(3),
            Duration::ZERO,
            || {
                replies
                    .next()
                    .expect("one request per result")
                    .map_err(|error| {
                        anyhow::Error::new(error)
                            .context("read the running sessions")
                            .into()
                    })
            },
            || reports += 1,
            || None,
        )
        .expect("a transient read failure does not end the restart");
        assert_eq!(sessions, [(42, "kept".to_owned())]);
        assert_eq!(reports, 1);
    }

    #[test]
    fn session_reads_stop_at_the_budget_or_a_permanent_error() {
        let mut attempts = 0;
        let error = retry_session_read::<()>(
            Duration::ZERO,
            Duration::ZERO,
            || {
                attempts += 1;
                Err(anyhow::Error::new(io::Error::from(io::ErrorKind::WouldBlock)).into())
            },
            || panic!("no time to report progress"),
            || None,
        )
        .unwrap_err();
        assert_eq!(attempts, 1);
        assert_eq!(
            error.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::WouldBlock
        );

        let error = retry_session_read::<()>(
            Duration::from_secs(3),
            Duration::ZERO,
            || Err(anyhow::Error::new(io::Error::from(io::ErrorKind::PermissionDenied)).into()),
            || panic!("a permanent error must not be retried"),
            || None,
        )
        .unwrap_err();
        assert_eq!(
            error.downcast_ref::<io::Error>().unwrap().kind(),
            io::ErrorKind::PermissionDenied
        );
    }

    #[test]
    fn an_active_handoff_can_extend_the_session_read_budget() {
        let mut replies = [
            Err(anyhow::Error::new(io::Error::from(io::ErrorKind::WouldBlock)).into()),
            Ok(42),
        ]
        .into_iter();
        let result = retry_session_read(
            Duration::ZERO,
            Duration::from_secs(5),
            || {
                replies
                    .next()
                    .expect("one retry after extending the budget")
            },
            || panic!("the server answered before the progress interval"),
            || Some(Duration::from_secs(3)),
        );
        assert_eq!(result.unwrap(), 42);
    }

    #[cfg(any(target_os = "macos", target_os = "linux"))]
    #[test]
    fn a_legacy_handoff_is_reported_from_the_lock_holders_open_file() {
        use prismattyc_mux::daemon_lock::DaemonLock;
        use prismattyc_mux::update_record::{load, Loaded};

        let dir = std::env::temp_dir().join(format!("pmux-legacy-handoff-{}", std::process::id()));
        let socket = dir.join("pmux.sock");
        let paths = Paths {
            view_path: None,
            target_is_explicit: true,
            pidfile: socket.with_extension("pid"),
            logfile: socket.with_extension("log"),
            socket,
        };
        let lock = DaemonLock::acquire(&paths.socket).unwrap();
        let record = dir.join(format!(".pmuxd-handoff-{}", std::process::id()));
        let mut writing = std::fs::File::create(&record).unwrap();
        std::fs::remove_file(&record).unwrap();
        assert!(matches!(load(&paths.socket), Loaded::Missing));
        assert!(
            update_under_way(&paths).is_none(),
            "an untouched descriptor may have been inherited"
        );
        writing.write_all(b"some record data").unwrap();
        let error = running_sessions(&paths, Duration::ZERO).err().unwrap();
        assert_eq!(error.to_string(), LEGACY_HANDOFF);

        let mut wait = NewServerWait::new("new-version".into());
        wait.deadline = Instant::now();
        assert!(
            wait.poll(&paths, false).is_none(),
            "the startup deadline must not stop an old writer"
        );
        wait.legacy_deadline = Instant::now();
        assert!(
            matches!(wait.poll(&paths, false), Some(LiveUpdate::Undecided(message)) if message == LEGACY_HANDOFF)
        );
        drop(writing);
        assert!(update_under_way(&paths).is_none());
        drop(lock);
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn except_pid_is_collected_and_must_be_a_process_id() {
        let args = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let opts = parse(&args(&["--host", "--except-pid", "7", "--except-pid", "9"])).unwrap();
        assert_eq!(opts.except_pids, vec![7, 9]);
        assert!(parse(&args(&["--host", "--except-pid", "x"])).is_err());
        assert!(parse(&args(&["--host", "--except-pid"])).is_err());
    }

    #[test]
    fn a_fallback_never_stops_a_server_that_took_over_or_another_holder() {
        // The hand-over finished after the wait: on Unix the new server runs
        // in the old process, so it has the old pid; on Windows a new pid.
        assert_eq!(
            fallback_stop(Some(7), true, Some(7), true, true),
            FallbackStop::KeepLateHandOff
        );
        assert_eq!(
            fallback_stop(Some(7), true, Some(9), true, true),
            FallbackStop::KeepLateHandOff
        );
        // Someone else took the lock and does not answer yet: leave it.
        assert_eq!(
            fallback_stop(Some(7), true, Some(9), false, true),
            FallbackStop::KeepOtherHolder
        );
        assert_eq!(
            fallback_stop(Some(7), true, None, false, true),
            FallbackStop::KeepOtherHolder
        );
        // The silent server that accepted the hand-over is stopped only where
        // a replacement would have a pid of its own (Windows). Where the
        // replacement takes over the old pid (Unix), the silent holder may be
        // that replacement still taking over the panes: it is left running.
        assert_eq!(
            fallback_stop(Some(7), true, Some(7), false, false),
            FallbackStop::Stuck(7)
        );
        assert_eq!(
            fallback_stop(Some(7), true, Some(7), false, true),
            FallbackStop::KeepIndeterminate(7)
        );
        assert_eq!(
            fallback_stop(Some(7), false, None, false, true),
            FallbackStop::Stopped
        );
        // No hand-over was accepted: the old server runs and stops in order.
        assert_eq!(
            fallback_stop(None, true, Some(7), true, true),
            FallbackStop::Running
        );
        assert_eq!(
            fallback_stop(None, false, None, false, true),
            FallbackStop::Stopped
        );
    }

    #[test]
    fn a_covered_stop_never_counts_another_server_as_stopped() {
        // The server that accepted the stop let go and nothing holds the lock.
        assert_eq!(after_covered_stop(false, None, 7), CoveredStop::Stopped);
        assert_eq!(after_covered_stop(false, Some(7), 7), CoveredStop::Stopped);
        // Another server took the lock meanwhile: it is not the one to stop.
        assert_eq!(
            after_covered_stop(true, Some(9), 7),
            CoveredStop::OtherHolder(Some(9))
        );
        assert_eq!(
            after_covered_stop(true, None, 7),
            CoveredStop::OtherHolder(None)
        );
    }

    #[test]
    fn the_restore_worker_flags_belong_to_the_worker_only() {
        let args = |list: &[&str]| list.iter().map(ToString::to_string).collect::<Vec<_>>();
        assert!(parse(&args(&["--daemon", "--restore-from", "w.json"])).is_err());
        assert!(parse(&args(&["--daemon", "--worker", "--restore-from", "w.json"])).is_err());
        let opts = parse(&args(&[
            "--daemon",
            "--worker",
            "--restore-from",
            "w.json",
            "--receipt",
            "r.json",
            "--stuck-pid",
            "42",
        ]))
        .unwrap();
        assert_eq!(opts.restore_from.as_deref(), Some(Path::new("w.json")));
        assert_eq!(opts.receipt.as_deref(), Some(Path::new("r.json")));
        assert_eq!(opts.stuck_pid, Some(42));
        assert!(parse(&args(&["--stuck-pid", "x"])).is_err());
    }

    #[test]
    fn restart_selection_requires_explicit_permission_to_stop_sessions() {
        let parse_words =
            |words: &[&str]| parse(&words.iter().map(|s| s.to_string()).collect::<Vec<_>>());
        for words in [vec![], vec!["--all"], vec!["--json", "--plan"]] {
            let options = parse_words(&words).unwrap();
            assert!(options.host && options.daemon && options.mcp);
            assert!(!options.stop_sessions);
        }
        let host = parse_words(&["--host"]).unwrap();
        assert!(host.host && !host.daemon && !host.mcp);
        let mcp = parse_words(&["--mcp", "--worker"]).unwrap();
        assert!(mcp.mcp && mcp.worker && !mcp.host && !mcp.daemon);
        for daemon in ["--daemon", "--mux"] {
            let options = parse_words(&[daemon, "--stop-sessions", "--plan"]).unwrap();
            assert!(options.daemon && options.stop_sessions && options.plan);
            assert!(!options.host && !options.mcp);
        }
        assert!(parse_words(&["--host", "--stop-sessions"]).is_err());
        assert!(parse_words(&["--mcp", "--stop-sessions"]).is_err());
        assert!(parse_words(&["--daemno"])
            .unwrap_err()
            .to_string()
            .contains("unknown restart option"));
        let restore = parse_words(&["--daemon", "--restore-workspace"]).unwrap();
        assert!(restore.daemon && restore.restore_workspace && !restore.stop_sessions);
    }
}
