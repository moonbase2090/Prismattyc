//! One name creates or renames a session and its mailbox.

use super::*;

#[derive(Clone, Debug)]
enum Target {
    Pane {
        axis: Option<prismattyc_mux::Axis>,
    },
    Layout {
        count: usize,
        quadrants: bool,
    },
    Add {
        space: String,
    },
    Space {
        space: String,
    },
    Rename {
        pane: PaneId,
        session: String,
    },
    /// Window title for a local tab. Sidebar mode does not paint the tab strip.
    LocalTab {
        window: MuxWindowId,
    },
    /// Pane title for a local shell. No attach session, so no mailbox rename.
    LocalPane {
        pane: PaneId,
    },
    /// Space file name. Sidebar mode does not paint the rail's inline editor.
    RenameSpace {
        space: String,
    },
}

pub(super) struct Prompt {
    target: Target,
    action: Option<keybind::Action>,
    pub(super) buffer: String,
    pub(super) selected: bool,
    button: usize,
    anchor: PaneId,
    space: Option<String>,
    pub(super) error: Option<String>,
}

fn suggested(space: &str) -> String {
    let output = prismattyc_process::spawn(
        pmux_capture_command()
            .args(["session", "suggest", "--space", space])
            .stdin(std::process::Stdio::null()),
    )
    .and_then(std::process::Child::wait_with_output);
    if let Ok(output) = output {
        if output.status.success() {
            let name = String::from_utf8_lossy(&output.stdout).trim().to_string();
            if prismattyc_mux::mailbox::AgentId::new(name.clone()).is_ok() {
                return name;
            }
        }
    }
    let names = attach_log::session_names()
        .into_values()
        .collect::<Vec<_>>();
    prismattyc_mux::session_name::suggest(space, &names)
}

fn begin(host: &mut HostState, target: Target, name: String) {
    host.space_rail.leave();
    host.tab_rename = None;
    host.palette = None;
    host.context_menu = None;
    host.context_menu_target = None;
    host.splash = None;
    host.preedit = Preedit::default();
    let action = match &target {
        Target::Pane { axis: None } => Some(keybind::Action::NewTab),
        Target::Pane {
            axis: Some(prismattyc_mux::Axis::Horizontal),
        } => Some(keybind::Action::SplitRight),
        Target::Pane {
            axis: Some(prismattyc_mux::Axis::Vertical),
        } => Some(keybind::Action::SplitDown),
        Target::Layout { count, .. } => Some(keybind::Action::Layout(*count as u8)),
        Target::Rename { .. } | Target::LocalPane { .. } => Some(keybind::Action::RenamePane),
        Target::LocalTab { .. } => Some(keybind::Action::RenameTab),
        Target::Add { .. } | Target::Space { .. } | Target::RenameSpace { .. } => None,
    };
    host.session_prompt = Some(Prompt {
        target,
        action,
        buffer: name,
        selected: true,
        button: 0,
        anchor: host.mux.focused_id(),
        space: host.space_rail.current.clone(),
        error: None,
    });
    host.palette_layout = None;
    host.dirty = true;
    host.window.request_redraw();
}

fn allows_blank(prompt: &Prompt) -> bool {
    matches!(prompt.target, Target::Pane { .. } | Target::Layout { .. })
}

fn button_count(prompt: &Prompt) -> usize {
    if allows_blank(prompt) {
        3
    } else {
        2
    }
}

/// Button row under the pointer for hover cursors. Read-only: selection
/// follows the pointer in [`handle_pointer`]; this only reports the row.
pub(super) fn hover_button(host: &HostState) -> Option<usize> {
    let prompt = host.session_prompt.as_ref()?;
    let (x, y) = host.pointer_px?;
    if !x.is_finite() || !y.is_finite() || x < 0.0 || y < 0.0 {
        return None;
    }
    palette_hit(host.palette_layout.as_ref()?, x as usize, y as usize)
        .filter(|row| *row < button_count(prompt))
}

fn begin_creation(host: &mut HostState, target: Target, name: String) {
    let mode = config::load(&config::config_path())
        .unwrap_or_default()
        .session_naming
        .map(crate::config::SessionNaming::as_str)
        .unwrap_or("ask");
    begin(host, target, name);
    if mode == "auto" || mode == "blank" {
        finish_choice(host, true, mode == "blank");
        if let Some(prompt) = host.session_prompt.take() {
            if let Some(error) = prompt.error {
                rail_error_toast(host, &format!("Could not create terminal: {error}"));
            }
        }
    }
}

pub(super) fn create_pane(host: &mut HostState, axis: Option<prismattyc_mux::Axis>) {
    if config::load(&config::config_path())
        .unwrap_or_default()
        .session_naming
        .map(crate::config::SessionNaming::as_str)
        == Some("blank")
    {
        direct(host, axis, true);
        return;
    }
    let name = suggested(host.space_rail.current.as_deref().unwrap_or("session"));
    begin_creation(host, Target::Pane { axis }, name);
}

pub(super) fn direct(host: &mut HostState, axis: Option<prismattyc_mux::Axis>, blank: bool) {
    let name = if blank {
        String::new()
    } else {
        suggested(host.space_rail.current.as_deref().unwrap_or("session"))
    };
    begin(host, Target::Pane { axis }, name);
    finish_choice(host, true, blank);
}

pub(super) fn create_layout(host: &mut HostState, count: usize, quadrants: bool) {
    let name = suggested(host.space_rail.current.as_deref().unwrap_or("session"));
    begin_creation(host, Target::Layout { count, quadrants }, name);
}

pub(super) fn add_to_space(host: &mut HostState, space: String) {
    let name = suggested(&space);
    begin(host, Target::Add { space }, name);
}

pub(super) fn create_space(host: &mut HostState, space: String) {
    let name = suggested(&space);
    begin(host, Target::Space { space }, name);
}

pub(super) fn retry_space(host: &mut HostState, space: String, name: String, error: String) {
    begin(host, Target::Space { space }, name);
    host.session_prompt.as_mut().unwrap().error = Some(error);
}

pub(super) fn rename(host: &mut HostState, pane: PaneId, action: keybind::Action) -> bool {
    let Some(session) = host.mux.attach_session_of(pane).map(str::to_string) else {
        return false;
    };
    let name = attach_log::session_names()
        .get(&session)
        .cloned()
        .or_else(|| host.mux.attach_name_of(pane).map(str::to_string))
        .unwrap_or_else(|| session.clone());
    begin(host, Target::Rename { pane, session }, name);
    host.session_prompt.as_mut().unwrap().action = Some(action);
    true
}

/// Rename a local window when the tab strip is not on screen.
pub(super) fn rename_local_tab(host: &mut HostState, window: MuxWindowId, title: String) {
    begin(host, Target::LocalTab { window }, title);
}

/// Rename a local pane title when the tab strip is not on screen.
pub(super) fn rename_local_pane(host: &mut HostState, pane: PaneId, title: String) {
    begin(host, Target::LocalPane { pane }, title);
}

/// Rename a space when the rail editor is not painted.
pub(super) fn rename_space(host: &mut HostState, name: String) {
    begin(
        host,
        Target::RenameSpace {
            space: name.clone(),
        },
        name,
    );
}

fn run(args: &[&str]) -> Result<String> {
    let output = prismattyc_process::spawn(
        pmux_capture_command()
            .args(args)
            .stdin(std::process::Stdio::null()),
    )
    .and_then(std::process::Child::wait_with_output)?;
    if !output.status.success() {
        bail!("{}", String::from_utf8_lossy(&output.stderr).trim());
    }
    Ok(String::from_utf8(output.stdout)?)
}

fn spawn_standalone(
    host: &mut HostState,
    axis: Option<prismattyc_mux::Axis>,
    name: &str,
) -> Result<()> {
    spawn_standalone_in(host, axis, name, None)
}

fn spawn_standalone_in(
    host: &mut HostState,
    axis: Option<prismattyc_mux::Axis>,
    name: &str,
    cwd: Option<&std::path::Path>,
) -> Result<()> {
    match cwd.and_then(std::path::Path::to_str) {
        Some(cwd) => run(&["new", "--no-attach", "--cwd", cwd, name])?,
        None => run(&["new", "--no-attach", name])?,
    };
    let snapshot =
        attach_log::live_snapshot().context("session created; daemon snapshot unavailable")?;
    let session = snapshot
        .sessions
        .iter()
        .find(|s| s.name == name)
        .context("created session not found")?;
    let id = session.id.to_string();
    let args = vec!["attach".into(), "--session-id".into(), id.clone()];
    let program = find_mux_bin().to_string_lossy().into_owned();
    let pane = if let Some(axis) = axis {
        host.mux.split_focused(&program, &args, axis, 0.5)?
    } else {
        host.mux.new_tab(&program, &args)?;
        host.mux.focused_id()
    };
    host.mux.mark_attach_session(pane, id.clone(), name.into());
    crate::bind_attach_pane(host, pane, id);
    if axis.is_none() {
        host.mux.rename_window(host.mux.active_window(), name)?;
    }
    Ok(())
}

fn apply(host: &mut HostState, target: &Target, name: &str) -> Result<()> {
    if matches!(target, Target::LocalTab { .. }) {
        // Blank clears a fixed tab label.
    } else if matches!(
        target,
        Target::LocalPane { .. } | Target::RenameSpace { .. }
    ) {
        if name.trim().is_empty() {
            bail!("the name is empty");
        }
        if matches!(target, Target::LocalPane { .. }) {
            let label = name.trim();
            if label.len() > 64 || label.chars().any(char::is_control) {
                bail!("pane name must be 1..=64 bytes without control characters");
            }
        }
    } else {
        let mux = config::load(&config::config_path())
            .unwrap_or_default()
            .mux
            .unwrap_or_default();
        let existing = match target {
            Target::Rename { pane, session } => attach_log::session_names()
                .get(session)
                .cloned()
                .or_else(|| host.mux.attach_name_of(*pane).map(str::to_string)),
            _ => None,
        };
        prismattyc_mux::session_name::DisplayName::with_mixed_case_policy(
            name,
            mux.allow_mixed_case_session_names(),
            existing.as_deref(),
        )
        .map_err(anyhow::Error::msg)?;
    }
    match target {
        Target::Pane { axis } => {
            // A split docks an overlay first. Drop the saved slot even when
            // the spawn fails afterwards, or a later open floats another pane.
            let prior_slot = axis
                .is_some()
                .then(|| host.mux.floated_window_slot())
                .flatten();
            let spawned = if host.space_rail.current.is_some() {
                spawn_owned_space_pane(host, *axis, Some(name))
            } else {
                spawn_standalone(host, *axis, name)
            };
            super::persist_docked_float(host, prior_slot);
            spawned?;
        }
        Target::Layout { count, quadrants } => {
            let prior_slot = host.mux.floated_window_slot();
            let tiled = (|| -> Result<()> {
                let axis = Some(prismattyc_mux::Axis::Horizontal);
                if host.space_rail.current.is_some() {
                    spawn_owned_space_pane(host, axis, Some(name))?;
                } else {
                    spawn_standalone(host, axis, name)?;
                }
                if host.mux.active_pane_count() >= *count {
                    if *quadrants {
                        host.mux.ensure_even_quadrants("/bin/sh", &[])?;
                    } else {
                        host.mux.ensure_even_columns("/bin/sh", &[], *count)?;
                    }
                }
                Ok(())
            })();
            super::persist_docked_float(host, prior_slot);
            tiled?;
        }
        Target::Add { space } => {
            run(&["space", "add", space, "--name", name])?;
            host.last_space_refresh = None;
        }
        Target::Space { space } => {
            host.space_opens.enqueue_named(space, name.into());
            advance_space_opens(host);
        }
        Target::Rename { pane, session } => {
            if host.mux.attach_session_of(*pane) != Some(session.as_str()) {
                bail!("this pane has changed sessions; close and reopen the naming popup");
            }
            run(&["session", "name", name, "--session", session])?;
            host.mux
                .mark_attach_session(*pane, session.clone(), name.into());
            let index = focused_tab_index(host, *pane);
            if host.mux.tab_panes()[index].1.len() == 1 {
                if let Some(window) = host.mux.window_at_tab(index) {
                    host.mux.rename_window(window, name)?;
                }
            }
            host.last_space_refresh = None;
        }
        Target::LocalTab { window } => {
            host.mux.set_fixed_tab_name(*window, Some(name))?;
        }
        Target::LocalPane { pane } => {
            let live = host
                .mux
                .tab_panes()
                .iter()
                .any(|(_, panes)| panes.contains(pane));
            if !live {
                bail!("this pane is gone; close and reopen the naming popup");
            }
            host.mux
                .set_pane_title(*pane, Some(name.trim().to_string()));
        }
        Target::RenameSpace { space } => {
            let name = name.trim();
            if name == space {
                return Ok(());
            }
            prismattyc_mux::validate_layout_name(name)?;
            if host
                .space_rail
                .names
                .iter()
                .any(|existing| existing == name)
            {
                bail!("a space with that name exists");
            }
            space_commands::submit(
                host,
                space_client::Operation::Rename {
                    old: space.clone(),
                    new: name.to_string(),
                },
            )
            .map_err(|error| anyhow::anyhow!(error))?;
        }
    }
    finish_arrangement(host);
    Ok(())
}

/// Open a terminal in `cwd` as a new tab (`axis` is `None`) or a split, the
/// way a new pane opens but without asking for a name. Without a running
/// pmux server, or with blank session naming, it is a blank terminal;
/// otherwise a named session in the current Space, or on its own.
pub(super) fn create_in(
    host: &mut HostState,
    axis: Option<prismattyc_mux::Axis>,
    cwd: &std::path::Path,
) -> Result<()> {
    let blank = host.server != super::server_state::ServerState::Running
        || config::load(&config::config_path())
            .unwrap_or_default()
            .session_naming
            .map(crate::config::SessionNaming::as_str)
            == Some("blank");
    let prior_slot = axis
        .is_some()
        .then(|| host.mux.floated_window_slot())
        .flatten();
    let spawned = (|| -> Result<()> {
        if blank {
            let command = prismattyc_mux::platform::default_shell_command();
            let pane = if let Some(axis) = axis {
                host.mux
                    .split_focused_in(&command[0], &command[1..], axis, 0.5, Some(cwd))?
            } else {
                host.mux.new_tab_in(&command[0], &command[1..], Some(cwd))?;
                let title = cwd
                    .file_name()
                    .and_then(|name| name.to_str())
                    .unwrap_or("Terminal");
                host.mux.rename_window(host.mux.active_window(), title)?;
                host.mux.focused_id()
            };
            host.mux.retain_local_terminal(pane);
            return Ok(());
        }
        let name = suggested(host.space_rail.current.as_deref().unwrap_or("session"));
        if host.space_rail.current.is_some() {
            spawn_owned_space_pane_in(host, axis, Some(&name), Some(cwd))
        } else {
            spawn_standalone_in(host, axis, &name, Some(cwd))
        }
    })();
    super::persist_docked_float(host, prior_slot);
    spawned?;
    finish_arrangement(host);
    Ok(())
}

fn finish_arrangement(host: &mut HostState) {
    mark_layout_dirty(host);
    App::refit_geom(host, host.window.inner_size(), Some("new terminal"));
    host.app_mouse_button = None;
    host.last_app_mouse_cell = None;
    host.window
        .set_title(&window_title(&host.mux, show_tab_strip(host)));
}

fn apply_blank(host: &mut HostState, target: &Target) -> Result<()> {
    let axis = match target {
        Target::Pane { axis } => *axis,
        Target::Layout { .. } => Some(prismattyc_mux::Axis::Horizontal),
        _ => bail!("blank terminals are available for new panes and tabs"),
    };
    let prior_slot = axis
        .is_some()
        .then(|| host.mux.floated_window_slot())
        .flatten();
    let command = prismattyc_mux::platform::default_shell_command();
    let shell = command[0].clone();
    let args = command[1..].to_vec();
    let spawned = (|| -> Result<()> {
        let pane = if let Some(axis) = axis {
            host.mux.split_focused(&shell, &args, axis, 0.5)?
        } else {
            host.mux.new_tab(&shell, &args)?;
            host.mux
                .rename_window(host.mux.active_window(), "Terminal")?;
            host.mux.focused_id()
        };
        host.mux.retain_local_terminal(pane);
        if let Target::Layout { count, quadrants } = target {
            if host.mux.active_pane_count() >= *count {
                if *quadrants {
                    host.mux.ensure_even_quadrants(&shell, &args)?;
                } else {
                    host.mux.ensure_even_columns(&shell, &args, *count)?;
                }
            }
        }
        Ok(())
    })();
    super::persist_docked_float(host, prior_slot);
    spawned?;
    finish_arrangement(host);
    Ok(())
}

pub(super) fn activate(host: &mut HostState, index: usize) {
    let Some(prompt) = &host.session_prompt else {
        return;
    };
    if index >= button_count(prompt) {
        return;
    }
    let blank = allows_blank(prompt) && index == 1;
    finish_choice(host, index == 0 || blank, blank);
}

pub(super) fn finish(host: &mut HostState, accept: bool) {
    finish_choice(host, accept, false);
}

fn finish_choice(host: &mut HostState, accept: bool, blank: bool) {
    let Some(mut prompt) = host.session_prompt.take() else {
        return;
    };
    if accept {
        let anchored = !matches!(prompt.target, Target::Pane { .. } | Target::Layout { .. })
            || (host.mux.focused_id() == prompt.anchor && host.space_rail.current == prompt.space);
        let result = if anchored {
            if blank {
                apply_blank(host, &prompt.target)
            } else {
                apply(host, &prompt.target, prompt.buffer.trim())
            }
        } else {
            Err(anyhow::anyhow!(
                "the active pane changed; close and reopen the naming popup"
            ))
        };
        match result {
            Ok(()) => {
                if !blank && matches!(prompt.target, Target::Pane { .. }) {
                    observe_walkthrough(
                        host,
                        walkthrough::Detected::CommandEvent {
                            command: "pmux_new".into(),
                            result: "ok".into(),
                        },
                    );
                }
                if let Target::Layout { count, quadrants } = prompt.target {
                    if host.mux.active_pane_count() < count {
                        create_layout(host, count, quadrants);
                    }
                }
                if host.session_prompt.is_none() {
                    if let Some(action) = prompt.action {
                        observe_host_action(host, action, true);
                    }
                }
            }
            Err(error) => {
                prompt.error = Some(error.to_string());
                host.session_prompt = Some(prompt);
            }
        }
    }
    host.palette_layout = None;
    host.dirty = true;
    host.window.request_redraw();
}

/// Handle a key under the default keymap (Linux window tests).
#[cfg(all(test, target_os = "linux"))]
pub(super) fn dispatch_key(host: &mut HostState, key: &Key, repeat: bool) {
    use crate::keybind::{default_overlay_action_with, Context, Fact, Facts};
    let facts = Facts::default().with(Fact::Repeat, repeat);
    let overlay = default_overlay_action_with(Context::Prompt, key, host.modifiers, facts)
        .or_else(|| default_overlay_action_with(Context::Text, key, host.modifiers, facts));
    dispatch_resolved(host, key, overlay);
}

/// Handle a key in the session name prompt. `overlay` is the prompt or
/// text-field context's action for it; other keys edit the name. Held
/// Enter and Escape do nothing: their bindings need `!repeat`.
pub(super) fn dispatch_resolved(host: &mut HostState, key: &Key, overlay: Option<&str>) {
    match overlay {
        Some("paste") => {
            if host.clipboard.is_none() {
                host.clipboard = arboard::Clipboard::new().ok();
            }
            if let Some(text) = host.clipboard.as_mut().and_then(|c| c.get_text().ok()) {
                let prompt = host.session_prompt.as_mut().unwrap();
                for ch in text.trim().chars() {
                    apply_rename_stroke(
                        &mut prompt.buffer,
                        &mut prompt.selected,
                        RenameStroke::Insert(ch),
                    );
                }
                prompt.error = None;
            }
        }
        Some("submit") => {
            let index = host.session_prompt.as_ref().map_or(0, |p| p.button);
            activate(host, index);
        }
        Some(step @ ("next_button" | "prev_button")) => {
            if let Some(prompt) = host.session_prompt.as_mut() {
                let count = button_count(prompt);
                let back = step == "prev_button";
                prompt.button = (prompt.button + if back { count - 1 } else { 1 }) % count;
            }
        }
        Some("cancel") => finish(host, false),
        Some("select_all") => {
            if let Some(prompt) = host.session_prompt.as_mut() {
                prompt.selected = true;
                prompt.error = None;
            }
        }
        Some("delete_back") => {
            if let Some(prompt) = host.session_prompt.as_mut() {
                apply_rename_stroke(
                    &mut prompt.buffer,
                    &mut prompt.selected,
                    RenameStroke::Backspace,
                );
                prompt.error = None;
            }
        }
        _ => {
            if let Some(prompt) = host.session_prompt.as_mut() {
                let command = host.modifiers.control_key() || host.modifiers.super_key();
                if let Key::Character(text) = key {
                    if !command {
                        for ch in text.chars() {
                            apply_rename_stroke(
                                &mut prompt.buffer,
                                &mut prompt.selected,
                                RenameStroke::Insert(ch),
                            );
                        }
                    }
                } else if let Some(stroke) = rename_stroke_from_logical(key) {
                    // Submit and cancel are the prompt's own keys; a held
                    // Enter or Escape lands here and does nothing.
                    if !matches!(stroke, RenameStroke::Commit | RenameStroke::Cancel) {
                        apply_rename_stroke(&mut prompt.buffer, &mut prompt.selected, stroke);
                    }
                }
                prompt.error = None;
            }
        }
    }
    host.dirty = true;
    host.window.request_redraw();
}

pub(super) fn handle_pointer(host: &mut HostState, event: &WindowEvent) -> bool {
    if host.session_prompt.is_none() {
        return false;
    }
    match event {
        WindowEvent::CursorMoved { position, .. } => {
            host.pointer_px = Some((position.x, position.y));
            host.cursor_cell = None;
            if let Some(row) = host
                .palette_layout
                .as_ref()
                .and_then(|layout| palette_hit(layout, position.x as usize, position.y as usize))
            {
                if row < button_count(host.session_prompt.as_ref().unwrap()) {
                    host.session_prompt.as_mut().unwrap().button = row;
                }
            }
            sync_chrome_hover(host);
        }
        WindowEvent::CursorLeft { .. } => host.pointer_px = None,
        WindowEvent::MouseInput {
            state: ElementState::Pressed,
            button: MouseButton::Left,
            ..
        } => {
            if let Some((x, y)) = host.pointer_px {
                if let Some(row) = host
                    .palette_layout
                    .as_ref()
                    .and_then(|layout| palette_hit(layout, x as usize, y as usize))
                {
                    if row < button_count(host.session_prompt.as_ref().unwrap()) {
                        activate(host, row);
                        host.suppress_left_release = true;
                    }
                }
            }
        }
        WindowEvent::Ime(winit::event::Ime::Commit(text)) => {
            let prompt = host.session_prompt.as_mut().unwrap();
            for ch in text.chars() {
                apply_rename_stroke(
                    &mut prompt.buffer,
                    &mut prompt.selected,
                    RenameStroke::Insert(ch),
                );
            }
            prompt.error = None;
        }
        WindowEvent::MouseInput { .. } | WindowEvent::MouseWheel { .. } | WindowEvent::Ime(_) => {}
        _ => return false,
    }
    host.dirty = true;
    host.window.request_redraw();
    true
}

pub(super) fn paint(host: &mut HostState, buffer: &mut [u32], width: usize, height: usize) {
    let Some(prompt) = &host.session_prompt else {
        return;
    };
    let renaming = is_rename(&prompt.target);
    let header = prompt_header(&prompt.target);
    let action = if renaming { "Rename" } else { "Create" };
    let subtitle = match &prompt.target {
        Target::Space { space } => format!("Space: {space} · Name its first session"),
        Target::Add { space } => format!("Space: {space} · One mailbox for this pane"),
        Target::Rename { .. } => "Pending mail stays. The old address forwards here.".into(),
        Target::LocalTab { .. } => "Window title. A solo sidebar row shows it.".into(),
        Target::LocalPane { .. } => "Pane title shown on the sidebar row.".into(),
        Target::RenameSpace { .. } => "Space name shown on the sidebar.".into(),
        Target::Pane { .. } => "One name for the session and mailbox".into(),
        Target::Layout { count, .. } => format!(
            "Name the next session · {} of {count} panes",
            host.mux.active_pane_count() + 1
        ),
    };
    let renaming_session = matches!(prompt.target, Target::Rename { .. });
    let hint_label = if renaming_session {
        "Mailbox"
    } else if matches!(
        prompt.target,
        Target::LocalTab { .. } | Target::LocalPane { .. } | Target::RenameSpace { .. }
    ) {
        "Name"
    } else {
        "Agent ID"
    };
    let hint_value = if renaming_session {
        prismattyc_mux::session_name::agent_id_from_label(prompt.buffer.trim())
    } else {
        prompt.buffer.trim().to_string()
    };
    let hint = prompt
        .error
        .clone()
        .unwrap_or_else(|| format!("{hint_label}: {hint_value}"));
    let mut rows = vec![PaletteRow::plain(action.into(), hint, "Enter".into())];
    if allows_blank(prompt) {
        rows.push(PaletteRow::plain(
            "Blank terminal".into(),
            "Local shell; no session or mailbox".into(),
            String::new(),
        ));
    }
    rows.push(PaletteRow::plain(
        "Cancel".into(),
        "Keep the current arrangement".into(),
        "Esc".into(),
    ));
    let sections = [PaletteSection {
        header,
        subtitle: &subtitle,
        rows: &rows,
    }];
    let frame = PaletteFrame {
        layout_mode: PaletteLayoutMode::FixedHeight,
        query: Some(&prompt.buffer),
        query_focused: true,
        chips: None,
        sections: &sections,
        selected: prompt.button,
        scroll: 0,
        detail: None,
        footer: "Type to replace · Tab choose · Enter accept · Esc cancel",
    };
    host.palette_layout = paint_palette_overlay(
        &host.font,
        &host.theme,
        host.mux.geom().chrome,
        focus_border_rgb(host.focus_border),
        &frame,
        host_overlay_surface(host),
        buffer,
        width,
        height,
    );
}

fn is_rename(target: &Target) -> bool {
    matches!(
        target,
        Target::Rename { .. }
            | Target::LocalTab { .. }
            | Target::LocalPane { .. }
            | Target::RenameSpace { .. }
    )
}

fn prompt_header(target: &Target) -> &'static str {
    match target {
        Target::LocalTab { .. } => "Rename tab",
        Target::LocalPane { .. } => "Rename pane",
        Target::Rename { .. } => "Rename session",
        Target::RenameSpace { .. } => "Rename space",
        _ => "New session",
    }
}

pub(super) fn accessibility(prompt: &Prompt) -> a11y::OverlayKind {
    a11y::OverlayKind::SessionPrompt {
        name: prompt.buffer.clone(),
        header: prompt_header(&prompt.target).to_string(),
        renaming: is_rename(&prompt.target),
        allow_blank: allows_blank(prompt),
        selected: prompt.button,
    }
}

#[cfg(test)]
mod tests {
    #[test]
    #[cfg(target_os = "linux")]
    fn real_window_session_naming() {
        crate::render_window_tests::session_naming_in_private_window();
    }
}
