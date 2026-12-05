// SPDX-License-Identifier: MIT
//! Explicit save/restore of all sessions for a complete update.
use super::*;
use serde::{Deserialize, Serialize};

#[derive(Serialize, Deserialize)]
struct Configuration {
    version: u32,
    space: SavedSpace,
    #[serde(default)]
    session_ids: Vec<u64>,
    owners: Vec<(String, Option<String>)>,
    #[serde(default)]
    view: Option<attach_tabs::AttachTabsFile>,
    /// Written for a server of the previous protocol generation: the session
    /// list a live update may keep, with no layouts. Never restored.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    consent_only: bool,
}

pub(super) fn run(paths: &Paths, args: Vec<String>) -> Result<()> {
    if args.iter().any(|arg| arg == "--help" || arg == "-h") {
        println!("pmux session-config save FILE\npmux session-config check FILE\npmux session-config restore FILE\n\nSave all running sessions, directories, commands and layouts.\nCheck verifies that the live sessions still match a saved configuration.\nRestore recreates missing sessions and relaunches their saved commands.\nExisting sessions are left untouched. Restore only a file you trust.");
        return Ok(());
    }
    let [verb, file] = args.as_slice() else {
        bail!("use pmux session-config save|check|restore FILE");
    };
    ensure!(
        matches!(verb.as_str(), "save" | "check" | "restore"),
        "use save, check, or restore"
    );
    if verb != "restore" && super::lifecycle::previous_generation(paths) {
        return previous_generation(verb, paths, Path::new(file));
    }
    let mut client = Client::connect(&paths.socket)?;
    let ControlResponseData::ClientRegistered { client_id } =
        client.request(|request_id| ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id,
        })?
    else {
        bail!("could not register session configuration client");
    };
    match verb.as_str() {
        "save" => save(&mut client, paths, Path::new(file)),
        "check" => check(&mut client, Path::new(file)),
        "restore" => restore(&mut client, client_id, paths, Path::new(file)),
        _ => unreachable!(),
    }
}

fn save(client: &mut Client, paths: &Paths, file: &Path) -> Result<()> {
    let snapshot = take_snapshot(client)?;
    let sessions = snapshot.sessions.iter().collect::<Vec<_>>();
    let config = Configuration {
        version: 1,
        consent_only: false,
        session_ids: sessions.iter().map(|session| session.id).collect(),
        view: attach_tabs::load(&paths.space_view_path()),
        space: from_sessions(&sessions),
        owners: sessions
            .iter()
            .map(|s| (s.name.clone(), s.space_id.clone()))
            .collect(),
    };
    if let Some(parent) = file
        .parent()
        .filter(|p| !p.as_os_str().is_empty() && !p.exists())
    {
        prismattyc_mux::private_fs::create_dir(parent)?;
    }
    let mut output =
        prismattyc_mux::private_fs::open(file, OpenOptions::new().write(true).create_new(true))
            .context(
                "create session configuration; choose a new filename to keep an earlier backup",
            )?;
    output.write_all(&serde_json::to_vec_pretty(&config)?)?;
    output.sync_all()?;
    println!("Saved {} sessions to {}.", sessions.len(), file.display());
    Ok(())
}

/// Save or check the consent for a server one protocol generation behind.
/// Only session ids, names and their spaces can be read from it in a fixed
/// shape, so the file holds those and no layouts: it is consent for a live
/// update, which keeps the sessions as they are, not a backup to restore.
fn previous_generation(verb: &str, paths: &Paths, file: &Path) -> Result<()> {
    let running = super::lifecycle::previous_sessions(paths)?;
    if verb == "check" {
        super::lifecycle::previous_consented(file, &running)?;
        println!("Session configuration is unchanged.");
        return Ok(());
    }
    let config = Configuration {
        version: 1,
        session_ids: running.iter().map(|session| session.id).collect(),
        view: attach_tabs::load(&paths.space_view_path()),
        space: from_sessions(&[]),
        consent_only: true,
        owners: running
            .iter()
            .map(|session| (session.name.clone(), session.space_id.clone()))
            .collect(),
    };
    if let Some(parent) = file
        .parent()
        .filter(|p| !p.as_os_str().is_empty() && !p.exists())
    {
        prismattyc_mux::private_fs::create_dir(parent)?;
    }
    let mut output =
        prismattyc_mux::private_fs::open(file, OpenOptions::new().write(true).create_new(true))
            .context(
                "create session configuration; choose a new filename to keep an earlier backup",
            )?;
    output.write_all(&serde_json::to_vec_pretty(&config)?)?;
    output.sync_all()?;
    println!("Saved {} sessions to {}.", running.len(), file.display());
    Ok(())
}

fn check(client: &mut Client, file: &Path) -> Result<()> {
    checked_session_ids(client, file)?;
    println!("Session configuration is unchanged.");
    Ok(())
}

pub(super) fn check_for_restart(paths: &Paths, file: &Path) -> Result<(Client, u64, Vec<u64>)> {
    let mut client = Client::connect(&paths.socket)?;
    let ControlResponseData::ClientRegistered { client_id } =
        client.request(|request_id| ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id,
        })?
    else {
        bail!("could not register session configuration client");
    };
    let ids = checked_session_ids(&mut client, file)?;
    Ok((client, client_id, ids))
}

fn checked_session_ids(client: &mut Client, file: &Path) -> Result<Vec<u64>> {
    let config: Configuration =
        serde_json::from_slice(&std::fs::read(file)?).context("read session configuration")?;
    ensure!(
        config.version == 1,
        "unsupported session configuration version"
    );
    ensure!(
        config.session_ids.len() == config.space.sessions.len(),
        "session configuration has no complete consented session list"
    );
    let session_ids = config.session_ids.clone();
    let expected = session_ids
        .iter()
        .copied()
        .zip(config.space.sessions)
        .collect::<Vec<_>>();
    let snapshot = take_snapshot(client)?;
    let sessions = snapshot.sessions.iter().collect::<Vec<_>>();
    let current = from_sessions(&sessions).sessions;
    let current = sessions
        .iter()
        .map(|session| session.id)
        .zip(current)
        .collect::<Vec<_>>();
    ensure!(
        expected == current,
        "The running sessions changed since the configuration was saved. No sessions were stopped."
    );
    Ok(session_ids)
}

fn restore(client: &mut Client, client_id: u64, paths: &Paths, file: &Path) -> Result<()> {
    let config: Configuration =
        serde_json::from_slice(&std::fs::read(file)?).context("read session configuration")?;
    ensure!(
        config.version == 1,
        "unsupported session configuration version"
    );
    ensure!(
        !config.consent_only,
        "{} is consent for a live update and holds no session layouts; nothing was restored",
        file.display()
    );
    // Validate every tree before creating anything. Never index an empty layout.
    for saved in &config.space.sessions {
        for window in &saved.windows {
            ensure!(
                window.cols > 0 && window.rows > 0,
                "saved window has no size"
            );
        }
    }
    let mut restored = 0;
    let mut failures = Vec::new();
    for saved in &config.space.sessions {
        let before = take_snapshot(client)?;
        if before.sessions.iter().any(|s| s.name == saved.name) {
            println!("Kept existing session {}.", saved.name);
            continue;
        }
        let result = if saved.windows.is_empty() {
            client
                .request(|request_id| ControlRequest::CreateSession {
                    version: PROTOCOL_VERSION,
                    request_id,
                    name: saved.name.clone(),
                    spawn: default_layout_spawn(None),
                    cols: None,
                    rows: None,
                    agent_id: saved.agent.clone(),
                    derive_agent_id: false,
                    headless: true,
                })
                .map(|_| ApplyResult::Created {
                    windows: 0,
                    panes: 0,
                    agent: saved.agent.clone(),
                })
        } else {
            let layout = SavedLayout {
                version: 1,
                saved_at_unix: config.space.saved_at_unix,
                session: saved.name.clone(),
                windows: saved.windows.clone(),
            };
            apply_saved_layout(
                client,
                &before,
                &layout,
                &saved.name,
                saved.agent.clone(),
                ApplyExisting::Skip,
            )
        };
        let result = match result {
            Ok(result) => result,
            Err(error) => {
                failures.push(format!("{}: {error:#}", saved.name));
                continue;
            }
        };
        let after = take_snapshot(client)?;
        let live = after
            .sessions
            .iter()
            .find(|s| s.name == saved.name)
            .context("restored session missing")?;
        if let Some(owner) = config
            .owners
            .iter()
            .find(|(name, _)| name == &saved.name)
            .and_then(|(_, owner)| owner.clone())
        {
            if live.space_id.as_ref() != Some(&owner) {
                client.request(|request_id| ControlRequest::TransferSpaceSessions {
                    version: PROTOCOL_VERSION,
                    request_id,
                    session_ids: vec![live.id],
                    from: live.space_id.clone(),
                    to: Some(owner),
                })?;
            }
        }
        let one = SavedSpace {
            sessions: vec![saved.clone()],
            ..config.space.clone()
        };
        let applied = vec![(saved.name.clone(), result, 0)];
        restore_saved_pane_titles(client, &after, &one, &applied)?;
        // Only newly created panes receive commands. A retry never replays a
        // command into a session that already exists.
        for (window, live_window) in saved.windows.iter().zip(&live.windows) {
            for (command, pane) in window
                .root
                .leaf_commands()
                .into_iter()
                .zip(live_leaf_ids(&live_window.layout))
            {
                if let Some(command) = command.filter(|value| !value.is_empty()) {
                    // A line break would run as two commands. Skip this one
                    // entry, as Space open does, and still restore the rest.
                    if command_has_line_break(command) {
                        println!(
                            "Skipped the saved command for session {}: it contains a line break.",
                            saved.name
                        );
                        continue;
                    }
                    // The pane was just created for this restore, so nothing in it is a program to protect.
                    // On Windows a new pane's process tree can read as unknown, which skip_if_running
                    // treats as busy, leaving a bare shell.
                    match write_pane_command(client, client_id, pane, command, false)? {
                        WritePaneCommand::Wrote => {}
                        WritePaneCommand::SkipRunning => println!("Kept the program already running in session {}; its saved command was not replayed.", saved.name),
                    }
                }
            }
        }
        restored += 1;
    }
    if let Some(view) = &config.view {
        attach_tabs::save(&paths.space_view_path(), view)?;
    }
    println!("Restored {restored} sessions.");
    ensure!(
        failures.is_empty(),
        "Could not restore {} sessions:\n{}",
        failures.len(),
        failures.join("\n")
    );
    // Every session is back with its Space, so autosave may resume. An
    // earlier failure returns before this and leaves the hold in place.
    release_spaces(
        config
            .owners
            .iter()
            .filter_map(|(_, owner)| owner.as_deref()),
    )?;
    Ok(())
}

/// Keep Space autosave off these Spaces while a restart stops their sessions
/// and `session-config restore` recreates them. Without this, autosave on the
/// old daemon records each stopped session as closed by the user and writes
/// the Space without it, and the restored sessions then belong to a file that
/// no longer lists them. Uses the marker that `pmux space open` sets while it
/// builds a Space; restore, `space open` and `space save` clear it.
pub(super) fn hold_spaces<'a>(ids: impl IntoIterator<Item = &'a str>) -> Result<()> {
    let dir = spaces_dir();
    for id in ids
        .into_iter()
        .filter(|id| prismattyc_mux::valid_space_id(id))
    {
        let marker = prismattyc_mux::space_autosave::restoring_marker(&dir, id);
        std::fs::write(&marker, b"").with_context(|| format!("write {}", marker.display()))?;
    }
    Ok(())
}

fn release_spaces<'a>(ids: impl IntoIterator<Item = &'a str>) -> Result<()> {
    let dir = spaces_dir();
    for id in ids
        .into_iter()
        .filter(|id| prismattyc_mux::valid_space_id(id))
    {
        let marker = prismattyc_mux::space_autosave::restoring_marker(&dir, id);
        match std::fs::remove_file(&marker) {
            Ok(()) => {}
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => {}
            Err(error) => {
                return Err(error).with_context(|| format!("remove {}", marker.display()))
            }
        }
    }
    Ok(())
}
