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
    let now = prismattyc_mux::crash_record::unix_now();
    let kept = workspace_snapshots::restore(&paths.socket, id, now)?;
    println!("restored snapshot {id} as the saved workspace");
    if let Some(kept) = kept {
        println!("  the workspace it replaced is snapshot {kept}");
    }
    println!("  start with it: pmux up --restore-workspace");
    Ok(())
}
