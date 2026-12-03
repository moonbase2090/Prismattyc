//! User-facing restart coordinator. Live PTY owners are deferred by default.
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

fn running_sessions(paths: &Paths, previous: bool) -> Result<Vec<(u64, String)>> {
    let deadline = Instant::now() + Duration::from_secs(5);
    let mut delay = Duration::from_millis(25);
    loop {
        let held = prismattyc_mux::daemon_lock::DaemonLock::is_held(&paths.socket)?;
        let result = match probe_socket_liveness(&paths.socket) {
            SocketLiveness::Live if previous => previous_sessions(paths).map(|sessions| {
                sessions
                    .into_iter()
                    .map(|session| (session.id, session.name))
                    .collect()
            }),
            SocketLiveness::Live => list_sessions(paths),
            SocketLiveness::Missing | SocketLiveness::Stale if !held => return Ok(Vec::new()),
            SocketLiveness::Missing | SocketLiveness::Stale => Err(anyhow::anyhow!(
                "the daemon instance lock is occupied but no control peer answers"
            )),
            SocketLiveness::Foreign => bail!("foreign control socket"),
        };
        match result {
            Ok(sessions) => return Ok(sessions),
            Err(error) => {
                let remaining = deadline.saturating_duration_since(Instant::now());
                if !held || remaining.is_zero() {
                    let holder = if held {
                        prismattyc_mux::daemon_lock::DaemonLock::holder_description(&paths.socket)
                    } else {
                        "the daemon".into()
                    };
                    return Err(error).context(format!("Could not read running sessions from {holder}. Wait for the daemon to respond and retry. No sessions were stopped."));
                }
                std::thread::sleep(delay.min(remaining));
                delay = (delay * 2).min(Duration::from_millis(250));
            }
        }
    }
}

pub(super) fn restart(paths: &Paths, args: Vec<String>) -> Result<()> {
    if args.iter().any(|a| a == "--help" || a == "-h") {
        println!("pmux restart [--all|--host|--daemon|--mcp] [--except-pid PID]... [--plan] [--json] [--progress]\n\nRestart cooperative components. Default: all safe components.\nHost: restore windows and reconnect mux sessions; defer if blank terminals exist.\n--except-pid PID leaves that host alone; the caller restarts itself last.\nMCP: restart supervised adapters without replaying pending operations.\nDaemon: restart only when no sessions exist. --stop-sessions explicitly permits\nstopping every session; the restart then runs from a detached helper.\n--consented-config FILE limits an update restart to the unchanged saved session list.\n--live-only with --consented-config hands the sessions to the new server or stops nothing.\n--restore-workspace starts a down daemon from its saved workspace and does not stop a running one.\nUse --plan to inspect the impact before changing anything.\n--progress reports each daemon restart step as a progress line on stderr.");
        return Ok(());
    }
    let opts = parse(&args)?;
    if opts.progress {
        progress::enable();
    }
    // A server one protocol generation behind is updated with requests in
    // its own generation's shapes (`compat::previous`).
    let previous = previous_generation(paths);
    let sessions = running_sessions(paths, previous)?;
    let mut hosts = components::live_components(&paths.socket, "host");
    hosts.retain(|pid| !opts.except_pids.contains(pid));
    let adapters = components::live_components(&paths.socket, "mcp");
    if opts.plan {
        println!(
            "{}",
            json!({"status":"planned","host_pids":if opts.host{hosts}else{Vec::new()},"mcp_supervisor_pids":if opts.mcp{adapters}else{Vec::new()},"daemon":opts.daemon,"sessions":sessions,"daemon_deferred":opts.daemon&&!sessions.is_empty()&&!opts.stop_sessions,"stops_sessions":opts.stop_sessions})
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
        if sessions.is_empty() || opts.stop_sessions || opts.restore_workspace {
            // Run lifecycle verbs as children so their progress cannot corrupt JSON.
            let executable = prismattyc_mux::release_update::installed_binary("pmux")
                .unwrap_or(std::env::current_exe()?);
            // A kept consent file means the user chose to save the sessions:
            // the new daemon restores them with their layouts and scrollback.
            let mut kept = None;
            let mut live_done = false;
            // `--live-only` and the hand-over did not happen: nothing stopped.
            let mut held_back = false;
            let mut steps = Steps::new(&opts, live_update_binary().is_some());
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
                    let live = match live_update_binary() {
                        Some(binary) => {
                            steps.start("Handing the sessions to the new pmux server");
                            live_update(paths, &mut client, client_id, &binary)
                        }
                        None => LiveUpdate::Off,
                    };
                    drop(client);
                    match live {
                        LiveUpdate::Done { version } => {
                            results.push(json!({"component":"daemon","status":"updated_live","version":version}));
                            live_done = true;
                            kept = Some(workspace.session_names());
                        }
                        LiveUpdate::Off | LiveUpdate::Refused(_) if opts.live_only => {
                            // The caller asks before anything stops. The
                            // sessions keep running on the old server.
                            let detail = match &live {
                                LiveUpdate::Refused(reason) => reason.clone(),
                                _ => "live updates are turned off".to_string(),
                            };
                            results.push(json!({"component":"daemon","status":"deferred","live_only":true,"detail":detail}));
                            held_back = true;
                        }
                        LiveUpdate::Lost(reason)
                            if opts.live_only
                                && prismattyc_mux::daemon_lock::DaemonLock::is_held(
                                    &paths.socket,
                                )
                                .unwrap_or(true) =>
                        {
                            // The hand-over was accepted and did not finish in
                            // time. Whatever holds the lock may be the new
                            // server still taking over the panes: leave it
                            // running, and let the caller ask before a stop.
                            results.push(json!({"component":"daemon","status":"deferred","live_only":true,"detail":format!("{reason}; the server still holds the sessions and was left running")}));
                            held_back = true;
                        }
                        LiveUpdate::Off | LiveUpdate::Refused(_) | LiveUpdate::Lost(_) => {
                            if let LiveUpdate::Refused(reason) | LiveUpdate::Lost(reason) = &live {
                                results.push(json!({"component":"daemon","status":"live_update_skipped","detail":reason}));
                                steps.add(2);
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
                let mut up = Command::new(&executable);
                up.arg("--socket").arg(&paths.socket).arg("up");
                let saved_workspace = prismattyc_mux::workspace::path(&paths.socket).is_file();
                if kept.is_some() || (opts.restore_workspace && saved_workspace) {
                    up.arg("--restore-workspace");
                }
                up.stdout(Stdio::null()).stderr(Stdio::piped());
                if let Some(server) = prismattyc_mux::release_update::installed_binary("pmuxd") {
                    up.env("PMUX_SERVER", server);
                }
                // `up` says why a dead daemon went down and, when the new one
                // fails, why and with which log lines. Pass that on.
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
                results.push(json!({"component":"daemon","status":"restarted"}));
            }
            if let Some(names) = kept {
                steps.start("Checking the restored sessions");
                results.push(restored_sessions(paths, names));
            }
            if !held_back {
                steps.start("Reconciling the official plug-ins");
                results.push(reconciled_plugins(paths));
            }
        } else {
            results.push(json!({"component":"daemon","status":"deferred","detail":"sessions are running; use --stop-sessions only when ready to end them","sessions":sessions}));
            results.push(json!({"component":"plugins","status":"pending","detail":"bundled plug-in migration waits for the daemon restart"}));
        }
    }
    restart_cooperative(paths, &opts, hosts, adapters, &mut results)?;
    println!(
        "{}",
        json!({"status":"restart_results","components":results})
    );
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
    Off,
    /// The new server runs the sessions.
    Done { version: String },
    /// The old server said no and still runs the sessions unchanged.
    Refused(String),
    /// The old server accepted but no new server came up: the sessions ended.
    Lost(String),
}

/// The pmuxd to hand the sessions to, or `None` when live updates are off.
fn live_update_binary() -> Option<PathBuf> {
    if !cfg!(any(unix, windows)) {
        return None;
    }
    let enabled = prismattyc_mux::load_mux_section(&prismattyc_mux::prism_config_path())
        .map(|file| file.live_update())
        .unwrap_or(true);
    if !enabled {
        return None;
    }
    prismattyc_mux::release_update::installed_binary("pmuxd")
        .or_else(|| prismattyc_mux::executable::sibling(&std::env::current_exe().ok()?, &["pmuxd"]))
}

/// Ask the running server to hand its sessions to `binary`, then wait for the
/// new server on the same socket.
fn live_update(paths: &Paths, client: &mut Client, client_id: u64, binary: &Path) -> LiveUpdate {
    let expected = match prismattyc_mux::handoff::probe(binary) {
        Ok(reply) => reply.package_version,
        Err(error) => return LiveUpdate::Refused(error.to_string()),
    };
    let accepted = client.request(|request_id| ControlRequest::HandoffUpgrade {
        version: PROTOCOL_VERSION,
        request_id,
        client_id,
        binary: binary.to_owned(),
    });
    match accepted {
        Ok(ControlResponseData::ShutdownAccepted) => {}
        Ok(other) => return LiveUpdate::Refused(format!("unexpected answer {other:?}")),
        Err(error) => return LiveUpdate::Refused(format!("{error:#}")),
    }
    wait_for_new_server(paths, expected)
}

/// After the old server accepted a live update, wait for the new server of
/// version `expected` on the same socket.
fn wait_for_new_server(paths: &Paths, expected: String) -> LiveUpdate {
    let deadline = Instant::now() + LIVE_UPDATE_WAIT;
    // On Windows the new server takes the instance lock only after the old
    // one exits, so the lock is briefly free during a good update.
    let mut free_since: Option<Instant> = None;
    loop {
        let running = Client::connect(&paths.socket).and_then(|mut client| {
            client.request(|request_id| ControlRequest::ServerInfo {
                version: PROTOCOL_VERSION,
                request_id,
            })
        });
        if let Ok(ControlResponseData::ServerInfo {
            package_version, ..
        }) = running
        {
            if package_version == expected {
                return LiveUpdate::Done {
                    version: package_version,
                };
            }
        }
        let held = prismattyc_mux::daemon_lock::DaemonLock::is_held(&paths.socket).unwrap_or(true);
        if held {
            free_since = None;
        } else if free_since.get_or_insert_with(Instant::now).elapsed() >= LOCK_GAP {
            return LiveUpdate::Lost("the new pmux server did not start".into());
        }
        if Instant::now() >= deadline {
            return LiveUpdate::Lost(format!(
                "the new pmux server did not answer in {LIVE_UPDATE_WAIT:?}"
            ));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
}

/// Whether the running server speaks the protocol generation before this
/// one. Its update requests then go in that generation's shapes; it refuses
/// this generation's.
pub(super) fn previous_generation(paths: &Paths) -> bool {
    use prismattyc_mux::compat::{negotiate, previous, ServerCompat};
    // Before the first bump the previous generation is this one, so tests
    // drive the path against today's server.
    #[cfg(debug_assertions)]
    if std::env::var_os("PMUX_TEST_PREVIOUS_GENERATION").is_some() {
        return probe_socket_liveness(&paths.socket) == SocketLiveness::Live;
    }
    if previous::GENERATION == PROTOCOL_VERSION
        || probe_socket_liveness(&paths.socket) != SocketLiveness::Live
    {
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
    let binary = live_update_binary().context(
        "the pmux server speaks an older protocol and live updates are off, so its sessions \
         cannot be kept across this update; nothing was stopped",
    )?;
    steps.start("Handing the sessions to the new pmux server");
    let names = running.iter().map(|session| session.name.clone()).collect();
    match previous_live_update(paths, &binary) {
        LiveUpdate::Done { version } => {
            results.push(
                json!({"component":"daemon","status":"updated_live","version":version,
                "from_generation":prismattyc_mux::compat::previous::GENERATION}),
            );
            Ok((true, Some(names)))
        }
        LiveUpdate::Off => unreachable!("a binary was found above"),
        LiveUpdate::Refused(reason) => bail!(
            "the pmux server speaks an older protocol and did not hand over its sessions: \
             {reason}. Its sessions keep running; nothing was stopped."
        ),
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
            Ok((false, Some(names)))
        }
    }
}

/// A live update of a previous-generation server, asked in its shapes.
fn previous_live_update(paths: &Paths, binary: &Path) -> LiveUpdate {
    let expected = match prismattyc_mux::handoff::probe(binary) {
        Ok(reply) => reply.package_version,
        Err(error) => return LiveUpdate::Refused(error.to_string()),
    };
    let accepted = (|| -> Result<()> {
        let mut old = prismattyc_mux::compat::previous::Connection::open(
            &paths.socket,
            Duration::from_secs(10),
        )?;
        let client_id = old.register_client()?;
        old.handoff_upgrade(client_id, binary)
    })();
    if let Err(error) = accepted {
        return LiveUpdate::Refused(format!("{error:#}"));
    }
    wait_for_new_server(paths, expected)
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
            json!({"component":"sessions","status":status,"restored":restored,"lost":lost})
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
    fn except_pid_is_collected_and_must_be_a_process_id() {
        let args = |items: &[&str]| items.iter().map(|s| s.to_string()).collect::<Vec<_>>();
        let opts = parse(&args(&["--host", "--except-pid", "7", "--except-pid", "9"])).unwrap();
        assert_eq!(opts.except_pids, vec![7, 9]);
        assert!(parse(&args(&["--host", "--except-pid", "x"])).is_err());
        assert!(parse(&args(&["--host", "--except-pid"])).is_err());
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
