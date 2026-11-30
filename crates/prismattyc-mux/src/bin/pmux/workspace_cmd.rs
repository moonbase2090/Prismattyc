// SPDX-License-Identifier: MIT
//! `pmux workspace snapshots`: the rolling layout history the daemon keeps
//! beside its saved workspace, and restoring one of them.
use super::*;
use prismattyc_mux::workspace_snapshots;

const HELP: &str = "pmux workspace snapshots [--json]
pmux workspace snapshots restore ID

The server keeps a copy of its saved workspace (sessions, windows, splits and
the app's tabs) at most every 15 minutes, and keeps the newest 48. The first
form lists them, newest first. `restore ID` makes snapshot ID the saved
workspace for the next start; the server must be stopped first (`pmux stop
--save`), and the workspace it replaces is kept as a new snapshot. Then run
`pmux up --restore-workspace` to start with it.";

pub(super) fn run(paths: &Paths, args: Vec<String>) -> Result<()> {
    if args.is_empty() || args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("{HELP}");
        return Ok(());
    }
    let mut args = args.into_iter();
    ensure!(
        args.next().as_deref() == Some("snapshots"),
        "use pmux workspace snapshots (see pmux workspace --help)"
    );
    let rest: Vec<String> = args.collect();
    match rest.first().map(String::as_str) {
        None => list(paths, false),
        Some("--json") if rest.len() == 1 => list(paths, true),
        Some("restore") if rest.len() == 2 => {
            let id: u64 = rest[1]
                .parse()
                .with_context(|| format!("snapshot ID must be a number, not {:?}", rest[1]))?;
            restore(paths, id)
        }
        _ => {
            bail!("usage: pmux workspace snapshots [--json] | pmux workspace snapshots restore ID")
        }
    }
}

fn list(paths: &Paths, json: bool) -> Result<()> {
    let snapshots = workspace_snapshots::list(&paths.socket);
    if json {
        println!("{}", serde_json::to_string_pretty(&snapshots)?);
        return Ok(());
    }
    if snapshots.is_empty() {
        println!("no snapshots yet; the server keeps one at most every 15 minutes");
        return Ok(());
    }
    for snapshot in snapshots {
        let names = snapshot.sessions.join(", ");
        println!(
            "{}  {}  {} sessions  {}",
            snapshot.id,
            prismattyc_mux::crash_record::local_clock(snapshot.id),
            snapshot.sessions.len(),
            names
        );
    }
    Ok(())
}

fn restore(paths: &Paths, id: u64) -> Result<()> {
    ensure!(
        probe_socket_liveness(&paths.socket) != SocketLiveness::Live,
        "the pmux server is running; stop it first with `pmux stop --save`, then restore"
    );
    // Hold off everything that could start a server while the saved
    // workspace changes. A running supervisor may be about to start one
    // (for example a fresh start after a crash, which would ignore the
    // restored file), so its lock must be free; then the instance lock keeps
    // any other start out until the file is written.
    if let Some(dir) = paths.socket.parent() {
        prismattyc_mux::private_fs::create_dir(dir)?;
    }
    let supervisor = prismattyc_mux::platform::private_options()
        .read(true)
        .write(true)
        .create(true)
        .open(paths.socket.with_extension("login.lock"))?;
    // Right after `pmux stop` its supervisor takes up to half a second to
    // notice and exit, so give it a moment before refusing.
    let deadline = std::time::Instant::now() + std::time::Duration::from_secs(3);
    loop {
        match prismattyc_mux::platform::try_lock_exclusive(&supervisor) {
            Ok(()) => break,
            Err(error) if error.kind() == std::io::ErrorKind::WouldBlock => {
                ensure!(
                    std::time::Instant::now() < deadline,
                    "a supervisor is running for this server and may be starting it; stop it first with `pmux stop`, then restore"
                );
                std::thread::sleep(std::time::Duration::from_millis(100));
            }
            Err(error) => return Err(error.into()),
        }
    }
    let _instance = prismattyc_mux::daemon_lock::DaemonLock::acquire(&paths.socket).map_err(|error| {
        anyhow::anyhow!(
            "the pmux server is starting or running ({error}); stop it first with `pmux stop --save`, then restore"
        )
    })?;
    let now = prismattyc_mux::crash_record::unix_now();
    let kept = workspace_snapshots::restore(&paths.socket, id, now)?;
    println!("restored snapshot {id} as the saved workspace");
    if let Some(kept) = kept {
        println!("  the workspace it replaced is snapshot {kept}");
    }
    println!("  start with it: pmux up --restore-workspace");
    Ok(())
}
