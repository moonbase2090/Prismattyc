//! Optional team details in the existing keyboard-accessible Space menu.

use super::*;
use crate::palette::{RowKind, StatusTone};
use prismattyc_mux::space_team::TeamDetails;
use prismattyc_mux::space_template::TemplatePreview;
use std::sync::mpsc::{self, Receiver};

#[derive(Clone)]
enum Choice {
    FullUpdate(update_flow::Action),
    Maintenance,
    Command(Vec<String>),
    None,
    Settings,
    Plugins,
    Preference(String, String),
    Layout(config::LayoutMode),
    Messages,
    /// One Recent messages row; nothing to do on Enter.
    Message,
    Back,
    Session(String),
    View(String),
    Reopen(String),
    Attention {
        session: String,
        pane: u64,
        revision: u64,
        resolve: bool,
    },
    Role(String),
    LinkLabel,
    LinkTarget(String),
    Link(String),
    SaveTemplate,
    Templates,
    Template(String),
    Create {
        template: String,
        name: String,
        launch: bool,
    },
    Result,
    Retry,
    /// Save every session, then stop the pmux server (asks first).
    StopServer,
    StartServer,
}

#[derive(Clone)]
enum Page {
    Maintenance,
    Settings,
    Layout,
    Team,
    Session(String),
    Templates,
    Preview(String, String),
    Text(String),
    /// A maintenance command's result: status, details and actions.
    Result(Report),
    Update(String, Vec<(String, update_flow::Action)>),
    /// Recent messages (#171): (message, age and state) rows, newest first.
    Messages(Vec<(String, String)>),
}

#[derive(Clone)]
struct Input {
    label: String,
    value: String,
    select_all: bool,
    choice: Choice,
}
struct Row {
    label: String,
    detail: String,
    choice: Choice,
    /// Only actions take focus. Update and restart information is
    /// `Detail` or `Status` and is never selected.
    kind: RowKind,
}
enum Payload {
    Details(TeamDetails),
    Templates(Vec<String>),
    Preview(TemplatePreview),
    Text(String),
    Report(Report),
    Created(String),
}

pub(super) struct Panel {
    space: String,
    maintenance: bool,
    owner: Option<String>,
    details: Option<TeamDetails>,
    page: Page,
    rows: Vec<Row>,
    input: Option<Input>,
    submitted: Option<Input>,
    pending: Option<Receiver<Result<Payload, String>>>,
    update_action: Option<update_flow::Action>,
    pub scroll: usize,
    columns: usize,
    /// Live `layout` while Graphite chrome is on, else None. The Layout rows
    /// are shown only when this is set (#150).
    chrome_layout: Option<config::LayoutMode>,
    /// The pmux server answers: the update menu offers Stop, else Start.
    server_running: bool,
    /// Stop was chosen once; the next Enter on it saves and stops.
    stop_armed: bool,
}

impl Panel {
    fn row(&mut self, label: impl Into<String>, detail: impl Into<String>, choice: Choice) {
        let label = label.into();
        let detail = detail.into();
        // Update and restart pages show information that does nothing when
        // chosen, so it is never focusable there.
        let info = if self.update_pages() {
            RowKind::Detail
        } else {
            RowKind::Action
        };
        if matches!(choice, Choice::None) {
            let text = if detail.is_empty() {
                label
            } else {
                format!("{label}: {detail}")
            };
            for line in wrap_text(&text, self.columns.max(12)) {
                self.rows.push(Row {
                    label: line,
                    detail: String::new(),
                    choice: Choice::None,
                    kind: info,
                });
            }
        } else if space_rail::name_cells(&detail) > self.columns.saturating_sub(36).max(12) {
            self.rows.push(Row {
                label,
                detail: String::new(),
                choice,
                kind: RowKind::Action,
            });
            // On update pages the wrapped description stays in the
            // description column, under its action, as information, so it
            // wraps to that column's width.
            let wrap = if info == RowKind::Detail {
                self.columns.saturating_sub(36).max(12)
            } else {
                self.columns.max(12)
            };
            for line in wrap_text(&detail, wrap) {
                let (label, detail) = if info == RowKind::Detail {
                    (String::new(), line)
                } else {
                    (line, String::new())
                };
                self.rows.push(Row {
                    label,
                    detail,
                    choice: Choice::None,
                    kind: info,
                });
            }
        } else {
            self.rows.push(Row {
                label,
                detail,
                choice,
                kind: RowKind::Action,
            });
        }
    }

    /// The Update and restart menu, its progress pages and its results.
    fn update_pages(&self) -> bool {
        match self.page {
            Page::Maintenance | Page::Update(..) | Page::Result(_) => true,
            Page::Text(_) => self.maintenance,
            _ => false,
        }
    }

    /// A labelled value in the details block. Never focusable.
    fn detail_row(&mut self, label: impl Into<String>, value: impl Into<String>) {
        self.rows.push(Row {
            label: label.into(),
            detail: value.into(),
            choice: Choice::None,
            kind: RowKind::Detail,
        });
    }

    /// Explanation text, wrapped to the panel. Never focusable.
    fn note_rows(&mut self, text: &str) {
        for line in wrap_text(text, self.columns.max(12)) {
            self.rows.push(Row {
                label: line,
                detail: String::new(),
                choice: Choice::None,
                kind: RowKind::Detail,
            });
        }
    }

    /// Indices into `rows` of the rows that take focus, in order. The menu's
    /// selection is a position in this list.
    fn focusable(&self) -> Vec<usize> {
        self.rows
            .iter()
            .enumerate()
            .filter(|(_, row)| row.kind.focusable())
            .map(|(index, _)| index)
            .collect()
    }

    /// The row a menu selection points at.
    fn row_at(&self, selected: usize) -> Option<usize> {
        self.focusable().get(selected).copied()
    }

    /// The menu selection for a row, if that row takes focus.
    fn selection_of(&self, row: usize) -> Option<usize> {
        self.focusable().iter().position(|&index| index == row)
    }

    /// Bars or Sidebar, with the live choice marked. Only for Graphite chrome.
    fn layout_rows(&mut self) {
        let Some(current) = self.chrome_layout else {
            return;
        };
        for (mode, label, detail) in [
            (
                config::LayoutMode::Bars,
                "Layout: Bars",
                "Tabs bar and spaces bar",
            ),
            (
                config::LayoutMode::Sidebar,
                "Layout: Sidebar",
                "One tree of Spaces and their tabs",
            ),
        ] {
            self.row(
                label,
                if current == mode { "Selected" } else { detail },
                Choice::Layout(mode),
            );
        }
    }

    /// Toasts: all, errors, or off, with the saved level marked, then the
    /// way into Recent messages (#171).
    fn toast_rows(&mut self, current: config::ToastLevel) {
        for (level, detail) in [
            (config::ToastLevel::All, "Show every status message"),
            (
                config::ToastLevel::Errors,
                "Show failures only; keep the rest in Recent messages",
            ),
            (
                config::ToastLevel::Off,
                "Hide status messages; keep them in Recent messages",
            ),
        ] {
            self.row(
                format!("Toasts: {}", level.as_str()),
                if current == level { "Selected" } else { detail },
                Choice::Preference("toasts".into(), level.as_str().into()),
            );
        }
        self.row(
            "Recent messages…",
            "Status messages, including hidden ones",
            Choice::Messages,
        );
    }

    /// Focus border animation: mode, head box, and preset sweep speeds.
    /// The complete settings editor keeps the exact millisecond integer.
    fn focus_animation_rows(&mut self, config: &config::ConfigFile) {
        let current = if config.light_cycle() {
            "light-cycle"
        } else {
            "none"
        };
        for (value, label, detail) in [
            (
                "light-cycle",
                "Focus animation: light-cycle",
                "Sweep the focus border on focus change",
            ),
            (
                "none",
                "Focus animation: none",
                "Focus ring appears instantly",
            ),
        ] {
            self.row(
                label,
                if current == value { "Selected" } else { detail },
                Choice::Preference("focus_border_animation".into(), value.into()),
            );
        }
        let head = config.focus_border_animation_head.unwrap_or(true);
        self.row(
            format!("Animation head box: {}", if head { "on" } else { "off" }),
            "Draw the bright vehicle box at the sweep head",
            Choice::Preference("focus_border_animation_head".into(), (!head).to_string()),
        );
        let current_ms = config
            .focus_border_animation_ms
            .unwrap_or(DEFAULT_LIGHT_CYCLE_MS as u64);
        for (ms, name) in [(140_u64, "fast"), (280, "normal"), (560, "slow")] {
            self.row(
                format!("Sweep speed: {name}"),
                if current_ms == ms {
                    "Selected".to_string()
                } else {
                    format!("{ms} ms sweep")
                },
                Choice::Preference("focus_border_animation_ms".into(), ms.to_string()),
            );
        }
    }

    fn link_click_rows(&mut self, current: crate::link_click::Mode) {
        for (mode, value, detail) in [
            (
                crate::link_click::Mode::Plain,
                "plain",
                "Open links with a plain click",
            ),
            (
                crate::link_click::Mode::Modifier,
                "modifier",
                "Require Cmd/Ctrl-click to open links",
            ),
        ] {
            self.row(
                format!("Link clicks: {value}"),
                if current == mode { "Selected" } else { detail },
                Choice::Preference("link_click".into(), value.into()),
            );
        }
    }

    /// Settings pages keep one panel size and scroll inside it.
    pub(super) fn fixed_size(&self) -> bool {
        self.input.is_none()
            && matches!(self.page, Page::Settings | Page::Layout | Page::Messages(_))
    }

    fn rebuild(&mut self) {
        self.rows.clear();
        match self.page.clone() {
            Page::Maintenance => {
                self.detail_row(
                    "Update source",
                    "Moonbase2090/Prismattyc releases, starting at 0.2.0",
                );
                #[cfg_attr(target_os = "macos", allow(unused_mut))]
                let mut actions = vec![(
                    "Check for updates",
                    "Compare installed and available release versions",
                    vec!["update", "--check"],
                )];
                // macOS replaces Prismattyc.app and deletes the old copy, so there
                // is no previous installation to restore from this menu.
                #[cfg(not(target_os = "macos"))]
                actions.push((
                    "Roll back update",
                    "Restore the previous installed version",
                    vec!["update", "--rollback"],
                ));
                actions.extend([
                    (
                        "Installed and running versions",
                        "See which components need a restart",
                        vec!["versions"],
                    ),
                    (
                        "Restart",
                        "Restart safe components; defer active PTY owners",
                        vec!["restart"],
                    ),
                    (
                        "Restart host",
                        "Restore windows; defer while blank terminals are open",
                        vec!["restart", "--host"],
                    ),
                    (
                        "Restart MCP adapters",
                        "Keep the connection; never replay in-flight operations",
                        vec!["restart", "--mcp"],
                    ),
                    (
                        "Restart daemon",
                        "Restart only if no sessions exist",
                        vec!["restart", "--daemon"],
                    ),
                ]);
                self.row(
                    "Update and restart all components",
                    "Review running sessions and optionally save their configuration",
                    Choice::FullUpdate(update_flow::Action::Start),
                );
                for (label, detail, args) in actions {
                    self.row(
                        label,
                        detail,
                        Choice::Command(args.into_iter().map(str::to_owned).collect()),
                    );
                }
                if self.server_running {
                    self.row(
                        "Stop the pmux server…",
                        "Save every session, then stop; Start brings them back",
                        Choice::StopServer,
                    );
                    if self.stop_armed {
                        let sessions = attach_log::live_snapshot()
                            .map_or(0, |snapshot| snapshot.sessions.len());
                        self.note_rows(&format!(
                            "Enter again saves {sessions} {} and stops the server · Esc cancels",
                            if sessions == 1 { "session" } else { "sessions" }
                        ));
                    }
                } else {
                    self.row(
                        "Start the pmux server",
                        "Start it and restore the saved sessions",
                        Choice::StartServer,
                    );
                }
            }
            Page::Layout => {
                self.layout_rows();
                self.row(
                    "More settings…",
                    "Rail, autosave, and startup",
                    Choice::Settings,
                );
            }
            Page::Settings => {
                self.layout_rows();
                let config = config::load(&config::config_path()).unwrap_or_default();
                self.row(
                    "Enable full settings (preview)",
                    "Configure all preferences with arrow keys",
                    Choice::Preference("settings_panel".into(), "true".into()),
                );
                self.row(
                    "Plug-ins",
                    "Install verified packages and manage activity access",
                    Choice::Plugins,
                );
                for side in ["bottom", "left", "top", "right"] {
                    self.row(
                        format!("Rail: {side}"),
                        if config.space_rail().as_str() == side {
                            "Selected"
                        } else {
                            "Move the rail to this edge"
                        },
                        Choice::Preference("space_rail".into(), side.into()),
                    );
                }
                let restore = config.restore_blank_terminals.unwrap_or(false);
                self.row(
                    format!("Restore blanks: {}", if restore { "on" } else { "off" }),
                    "Recreate fresh shells, working directories, and split layouts on restore",
                    Choice::Preference("restore_blank_terminals".into(), (!restore).to_string()),
                );
                let enabled = config.space_autosave_enabled();
                self.row(
                    format!("Autosave: {}", if enabled { "on" } else { "off" }),
                    "Save the arrangement after a short idle",
                    Choice::Preference("spaces.autosave".into(), (!enabled).to_string()),
                );
                let login = config.start_at_login.unwrap_or_else(|| {
                    host_mux_socket().is_some_and(|socket| {
                        prismattyc_mux::login::enabled(&socket).unwrap_or(false)
                    })
                });
                self.row(
                    format!(
                        "Start at login and restore workspace: {}",
                        if login { "on" } else { "off" }
                    ),
                    "Keep sessions running after login and restore the previous workspace",
                    Choice::Preference("start_at_login".into(), (!login).to_string()),
                );
                for (value, label, detail) in [
                    (
                        "blank",
                        "Session names: blank",
                        "Open a local shell without a popup or session",
                    ),
                    (
                        "ask",
                        "Session names: ask",
                        "Show the naming popup for new panes and tabs",
                    ),
                    (
                        "auto",
                        "Session names: automatic",
                        "Use suggested names without a popup",
                    ),
                ] {
                    self.row(
                        label,
                        if config
                            .session_naming
                            .map(crate::config::SessionNaming::as_str)
                            .unwrap_or("ask")
                            == value
                        {
                            "Selected"
                        } else {
                            detail
                        },
                        Choice::Preference("session_naming".into(), value.into()),
                    );
                }
                for (value, label, detail) in [
                    ("ask", "Startup: ask", "Choose each time"),
                    (
                        "restore",
                        "Startup: restore",
                        "Reconnect live sessions; leave stopped sessions stopped",
                    ),
                    ("fresh", "Startup: fresh", "Open a fresh window"),
                ] {
                    self.row(
                        label,
                        if config
                            .space_startup
                            .map(crate::config::SpaceStartup::as_str)
                            .unwrap_or("ask")
                            == value
                        {
                            "Selected"
                        } else {
                            detail
                        },
                        Choice::Preference("space_startup".into(), value.into()),
                    );
                }
                self.focus_animation_rows(&config);
                self.link_click_rows(config.link_click());
                self.toast_rows(config.toasts());
            }
            Page::Messages(rows) => {
                if rows.is_empty() {
                    self.row("No status messages yet", "", Choice::None);
                }
                // Age and state in the name column; the message gets the wide
                // column so Graphite does not clip it to the name width.
                for (message, detail) in rows {
                    self.rows.push(Row {
                        label: detail,
                        detail: message,
                        choice: Choice::Message,
                        kind: RowKind::Action,
                    });
                }
                self.row("Back to settings", "", Choice::Settings);
            }
            Page::Team => {
                if let Some(details) = self.details.clone() {
                    self.row(
                        format!(
                            "{} · {}",
                            waiting_label(details.sessions_needing_input),
                            count_label(details.letters, "letter")
                        ),
                        if details.source == "live daemon snapshot" {
                            "Up to date"
                        } else {
                            "Offline — last known state"
                        },
                        Choice::None,
                    );
                    for session in details.sessions {
                        let reason = session
                            .attention
                            .iter()
                            .map(|r| r.message.as_str())
                            .collect::<Vec<_>>()
                            .join("; ");
                        self.row(
                            session.name.clone(),
                            format!(
                                "{}{} · {}{}{}",
                                session
                                    .role
                                    .as_ref()
                                    .map(|r| format!("{r} · "))
                                    .unwrap_or_default(),
                                session.state,
                                count_label(session.letters, "letter"),
                                if reason.is_empty() { "" } else { " · " },
                                reason
                            ),
                            Choice::Session(session.name),
                        );
                    }
                    for (label, target) in details.links {
                        self.row(label, target.clone(), Choice::Link(target));
                    }
                }
                self.row(
                    "Last open result",
                    "Read details and recovery actions",
                    Choice::Result,
                );
                self.row(
                    "Add context link",
                    "Repository, design, worktree, or restart note",
                    Choice::LinkLabel,
                );
                self.row(
                    "Save team template",
                    "Save this definition without starting work",
                    Choice::SaveTemplate,
                );
                self.row(
                    "Team templates",
                    "Preview an independent team before creating it",
                    Choice::Templates,
                );
                self.row(
                    "Spaces settings…",
                    "Position, autosave, and startup",
                    Choice::Settings,
                );
            }
            Page::Session(name) => {
                if let Some(session) = self
                    .details
                    .as_ref()
                    .and_then(|d| d.sessions.iter().find(|s| s.name == name))
                    .cloned()
                {
                    if session.state == "running" {
                        self.row(
                            "View session",
                            "Focus its current pane; leave mail unchanged",
                            Choice::View(name.clone()),
                        );
                    } else if session.state == "stopped" {
                        self.row(
                            "Reopen session",
                            "Reopen only this saved session",
                            Choice::Reopen(name.clone()),
                        );
                    } else {
                        self.row("Session unavailable", session.state, Choice::None);
                    }
                    self.row(
                        "Set role",
                        session.role.unwrap_or_default(),
                        Choice::Role(name.clone()),
                    );
                    for request in session.attention {
                        let now = prismattyc_mux::host_render_status::unix_ms();
                        self.row(
                            request.message.clone(),
                            format!(
                                "{} · {}",
                                "Request",
                                if request.needs_input(now) {
                                    "needs input"
                                } else {
                                    "snoozed"
                                }
                            ),
                            Choice::None,
                        );
                        self.row(
                            "Resolve request",
                            "Mail delivery stays unchanged",
                            Choice::Attention {
                                session: name.clone(),
                                pane: request.pane_id,
                                revision: request.revision,
                                resolve: true,
                            },
                        );
                        self.row(
                            "Snooze for 10 minutes",
                            "Keep the request; pause its reminder",
                            Choice::Attention {
                                session: name.clone(),
                                pane: request.pane_id,
                                revision: request.revision,
                                resolve: false,
                            },
                        );
                    }
                }
                self.row("Back to team", "", Choice::Back);
            }
            Page::Update(text, actions) => {
                for line in text.lines() {
                    self.note_rows(line);
                }
                for (label, action) in actions {
                    self.row(label, "", Choice::FullUpdate(action));
                }
            }
            Page::Result(report) => {
                if let Some((tone, badge)) = &report.status {
                    let line = match (&report.update_to, tone) {
                        (Some(version), _) => format!("Prismattyc {version} is ready to install"),
                        (None, StatusTone::Good) if badge == "Up to date" => {
                            "You have the latest release".into()
                        }
                        _ => String::new(),
                    };
                    self.rows.push(Row {
                        label: badge.clone(),
                        detail: line,
                        choice: Choice::None,
                        kind: RowKind::Status(*tone),
                    });
                }
                for line in &report.lines {
                    match line {
                        ReportLine::Detail(label, value) => self.detail_row(label, value),
                        ReportLine::Note(text) => self.note_rows(text),
                    }
                }
                if let Some(version) = &report.update_to {
                    self.row(
                        "Update and restart all components",
                        format!("Install {version}, then restart"),
                        Choice::FullUpdate(update_flow::Action::Start),
                    );
                }
                self.row("Back to update and restart", "", Choice::Maintenance);
            }
            Page::Text(text) => {
                for line in text.lines() {
                    self.row(line, "", Choice::None);
                }
                if self.maintenance {
                    self.row("Back to update and restart", "", Choice::Maintenance);
                } else {
                    self.row("Back to team", "", Choice::Back);
                }
            }
            Page::Templates | Page::Preview(..) => {}
        }
    }
}

pub(super) fn wrap_text(text: &str, width: usize) -> Vec<String> {
    let mut lines = Vec::new();
    let mut line = String::new();
    for word in text.split_whitespace() {
        if !line.is_empty()
            && space_rail::name_cells(&line) + 1 + space_rail::name_cells(word) > width
        {
            lines.push(std::mem::take(&mut line));
        }
        if !line.is_empty() {
            line.push(' ');
        }
        for ch in word.chars() {
            if space_rail::name_cells(&line) + space_rail::name_cells(&ch.to_string()) > width {
                lines.push(std::mem::take(&mut line));
            }
            line.push(ch);
        }
    }
    if !line.is_empty() {
        lines.push(line);
    }
    lines
}

fn count_label(n: u32, noun: &str) -> String {
    format!("{n} {noun}{}", if n == 1 { "" } else { "s" })
}
fn waiting_label(n: usize) -> String {
    match n {
        0 => "No sessions need you".into(),
        1 => "1 session needs you".into(),
        _ => format!("{n} sessions need you"),
    }
}

pub(super) fn keeps_on_focus_loss(host: &HostState) -> bool {
    host.space_panel
        .as_ref()
        .is_some_and(|panel| matches!(panel.page, Page::Update(..)))
}

pub(super) fn take_update_action(host: &mut HostState) -> Option<update_flow::Action> {
    host.space_panel.as_mut()?.update_action.take()
}

pub(super) fn update_page(
    host: &mut HostState,
    text: &str,
    actions: &[(&str, update_flow::Action)],
) {
    if host.space_panel.is_none() {
        open_settings_menu(host);
    }
    let panel = host.space_panel.as_mut().unwrap();
    panel.pending = None;
    panel.maintenance = true;
    panel.page = Page::Update(
        text.into(),
        actions
            .iter()
            .map(|(label, action)| ((*label).into(), *action))
            .collect(),
    );
    panel.scroll = 0;
    panel.rebuild();
    if let Some(menu) = &mut host.context_menu {
        menu.selected = panel
            .rows
            .iter()
            .position(|row| matches!(row.choice, Choice::FullUpdate(_)))
            .and_then(|row| panel.selection_of(row))
            .unwrap_or(0);
    }
    host.dirty = true;
    host.window.request_redraw();
}

fn action_label(panel: &Panel, index: Option<usize>) -> Option<String> {
    let row = panel.rows.get(panel.row_at(index?)?)?;
    (!matches!(row.choice, Choice::None)).then(|| row.label.clone())
}

fn action_index(panel: &Panel, label: Option<&str>) -> Option<usize> {
    let label = label?;
    let row = panel
        .rows
        .iter()
        .position(|row| row.label == label && !matches!(row.choice, Choice::None))?;
    panel.selection_of(row)
}

fn update_columns(
    panel: &mut Panel,
    columns: usize,
    selected: Option<usize>,
    confirm: Option<usize>,
) -> (Option<usize>, Option<usize>) {
    let selected_action = action_label(panel, selected);
    let confirmed_action = action_label(panel, confirm);
    if panel.columns != columns {
        panel.columns = columns;
        if panel.input.is_none() && panel.pending.is_none() {
            panel.rebuild();
        }
    }
    let last = panel.focusable().len().saturating_sub(1);
    (
        action_index(panel, selected_action.as_deref())
            .or_else(|| selected.map(|index| index.min(last))),
        action_index(panel, confirmed_action.as_deref())
            .or_else(|| confirm.map(|index| index.min(last))),
    )
}

/// Rewrap the open Space panel after a physical window resize, even when the
/// terminal grid itself keeps the same number of cells.
pub(super) fn resize(host: &mut HostState, physical_width: u32) {
    let columns = (physical_width as usize / host.font.cell_w.max(1)).saturating_sub(10);
    let (Some(panel), Some(menu)) = (host.space_panel.as_mut(), host.context_menu.as_mut()) else {
        return;
    };
    let (selected, confirm) = update_columns(panel, columns, Some(menu.selected), menu.confirm);
    menu.selected = selected.unwrap_or(0);
    menu.confirm = confirm;
    host.dirty = true;
}

pub(super) fn maintenance(host: &mut HostState) {
    open_settings_menu(host);
    let panel = host.space_panel.as_mut().unwrap();
    panel.maintenance = true;
    panel.page = Page::Maintenance;
    panel.rebuild();
    let first = panel
        .rows
        .iter()
        .position(|r| matches!(r.choice, Choice::Command(_)))
        .and_then(|row| panel.selection_of(row))
        .unwrap_or(0);
    if let Some(menu) = host.context_menu.as_mut() {
        menu.selected = first;
    }
}

/// Open Update and restart on Stop the pmux server, already asking for the
/// confirming Enter (the `stop_server` palette action).
pub(super) fn stop_server(host: &mut HostState) {
    maintenance(host);
    let Some(panel) = host.space_panel.as_mut() else {
        return;
    };
    if !panel.server_running {
        return;
    }
    panel.stop_armed = true;
    panel.rebuild();
    let selection = panel
        .rows
        .iter()
        .position(|row| matches!(row.choice, Choice::StopServer))
        .and_then(|row| panel.selection_of(row));
    if let (Some(selection), Some(menu)) = (selection, host.context_menu.as_mut()) {
        menu.selected = selection;
    }
    host.dirty = true;
    host.window.request_redraw();
}

/// The row that starts Update and restart all components. Its description may
/// wrap onto rows of its own, which do nothing when chosen.
#[cfg(test)]
fn full_update_row(panel: &Panel) -> Option<usize> {
    panel
        .rows
        .iter()
        .position(|r| matches!(r.choice, Choice::FullUpdate(_)))
}

/// Open the Layout page (#150). Graphite chrome only; classic has one layout.
pub(super) fn layout(host: &mut HostState) {
    if host.spacing.chrome_style != config::ChromeStyle::Graphite {
        return;
    }
    open_settings_menu(host);
    let panel = host.space_panel.as_mut().unwrap();
    panel.page = Page::Layout;
    panel.rebuild();
    let current = panel
        .rows
        .iter()
        .position(|r| matches!(r.choice, Choice::Layout(mode) if Some(mode) == panel.chrome_layout))
        .and_then(|row| panel.selection_of(row))
        .unwrap_or(0);
    if let Some(menu) = host.context_menu.as_mut() {
        menu.selected = current;
    }
}

/// Write `layout` the same way the other settings rows save their keys.
/// Comments and other keys in the file are kept.
fn save_layout(path: &std::path::Path, mode: config::LayoutMode) -> anyhow::Result<()> {
    config::save_preference(path, "layout", toml_edit::value(mode.as_str()))
}

/// Open Recent messages: every status message, shown or hidden (#171).
pub(super) fn messages(host: &mut HostState) {
    open_settings_menu(host);
    show_messages(host);
}

fn show_messages(host: &mut HostState) {
    let rows = status_toasts::rows(&host.status_history, Instant::now());
    let Some(panel) = host.space_panel.as_mut() else {
        return;
    };
    panel.page = Page::Messages(rows);
    panel.scroll = 0;
    panel.rebuild();
}

pub(super) fn settings(host: &mut HostState) {
    if config::load(&config::config_path()).is_ok_and(|file| file.settings_panel.unwrap_or(false)) {
        crate::settings::open(host);
        return;
    }
    open_settings_menu(host);
}

fn open_settings_menu(host: &mut HostState) {
    open(host, host.space_rail.current.clone().unwrap_or_default());
    let panel = host.space_panel.as_mut().unwrap();
    panel.pending = None;
    panel.page = Page::Settings;
    panel.rebuild();
}

pub(super) fn refresh_settings_link_click(host: &mut HostState) {
    let refresh = host
        .space_panel
        .as_mut()
        .filter(|panel| matches!(panel.page, Page::Settings))
        .map(|panel| panel.rebuild())
        .is_some();
    if refresh {
        host.dirty = true;
    }
}

fn command(host: &mut HostState, args: Vec<String>, kind: &'static str) {
    let Some(panel) = host.space_panel.as_mut() else {
        return;
    };
    let (tx, rx) = mpsc::channel();
    panel.pending = Some(rx);
    panel.rows.clear();
    panel.row("Loading…", "Your sessions keep running", Choice::None);
    let socket = host_mux_socket();
    std::thread::spawn(move || {
        let result = (|| -> Result<Payload, String> {
            let mut cmd = pmux_capture_command();
            if let Some(socket) = socket {
                cmd.arg("--socket").arg(socket);
            }
            cmd.args(args);
            if kind == "maintenance" {
                cmd.arg("--json");
            }
            let output = prismattyc_process::spawn(cmd.stdin(std::process::Stdio::null()))
                .and_then(std::process::Child::wait_with_output)
                .map_err(|e| e.to_string())?;
            if !output.status.success() {
                return Err(format!(
                    "{}{}",
                    String::from_utf8_lossy(&output.stdout),
                    String::from_utf8_lossy(&output.stderr)
                )
                .trim()
                .into());
            }
            let text = String::from_utf8_lossy(&output.stdout).into_owned();
            match kind {
                "maintenance" => Ok(Payload::Report(maintenance_report(&text))),
                "details" => serde_json::from_str(&text)
                    .map(Payload::Details)
                    .map_err(|e| e.to_string()),
                "preview" => serde_json::from_str(&text)
                    .map(Payload::Preview)
                    .map_err(|e| e.to_string()),
                "templates" => Ok(Payload::Templates(
                    text.lines().map(str::to_string).collect(),
                )),
                "created" => Ok(Payload::Created(text)),
                _ => Ok(Payload::Text(text)),
            }
        })();
        let _ = tx.send(result);
    });
    host.dirty = true;
    host.window.request_redraw();
}

pub(super) fn open(host: &mut HostState, name: String) {
    host.settings = None;
    let owner = load_space(&spaces_dir(), &name).ok().and_then(|s| s.id);
    host.context_menu = Some(ContextMenu::new(ContextMenuKind::SpaceChip));
    host.context_menu_target = Some(ContextMenuTarget::SpaceChip(0));
    host.palette = None;
    host.space_picker = None;
    host.space_panel = Some(Panel {
        space: name.clone(),
        maintenance: false,
        owner,
        details: None,
        page: Page::Team,
        rows: vec![],
        input: None,
        submitted: None,
        pending: None,
        update_action: None,
        scroll: 0,
        columns: panel_columns(host),
        chrome_layout: (host.spacing.chrome_style == config::ChromeStyle::Graphite)
            .then_some(host.spacing.layout),
        server_running: host.server == crate::server_state::ServerState::Running,
        stop_armed: false,
    });
    command(
        host,
        vec!["space".into(), "details".into(), name, "--json".into()],
        "details",
    );
}

pub(super) fn rows(host: &HostState) -> Option<(String, Vec<PaletteRow>)> {
    let panel = host.space_panel.as_ref()?;
    let header = if let Some(input) = &panel.input {
        format!("{} — {}", panel.space, input.label)
    } else {
        match &panel.page {
            Page::Maintenance => "UPDATE AND RESTART".into(),
            Page::Update(..) => "UPDATE AND RESTART".into(),
            Page::Result(_) => "UPDATE AND RESTART RESULT".into(),
            Page::Text(_) if panel.maintenance => "UPDATE AND RESTART RESULT".into(),
            Page::Settings => "SPACES SETTINGS".into(),
            Page::Layout => "LAYOUT".into(),
            Page::Messages(_) => "RECENT MESSAGES".into(),
            Page::Session(name) => format!("{} — {name}", panel.space),
            Page::Templates => "TEAM TEMPLATES".into(),
            Page::Preview(_, name) => format!("PREVIEW {name}"),
            _ => format!("{} — TEAM DETAILS", panel.space),
        }
    };
    let rows = if let Some(input) = &panel.input {
        vec![PaletteRow::plain(
            input.value.clone(),
            "Enter continue · Escape cancel · Ctrl+A select all".into(),
            String::new(),
        )]
    } else {
        palette_rows(panel)
    };
    Some((header, rows))
}

/// The panel's rows as palette rows. Information keeps its kind, so the
/// palette paints it without ever selecting it.
fn palette_rows(panel: &Panel) -> Vec<PaletteRow> {
    panel
        .rows
        .iter()
        .map(|r| match r.kind {
            RowKind::Action => {
                let mut row = PaletteRow::plain(r.label.clone(), r.detail.clone(), String::new());
                row.full_width = matches!(r.choice, Choice::None);
                row
            }
            RowKind::Detail => PaletteRow::detail(r.label.clone(), r.detail.clone()),
            RowKind::Status(tone) => PaletteRow::status(tone, r.label.clone(), r.detail.clone()),
        })
        .collect()
}

/// The update panel's page and selected row index, for the opt-in UI change
/// lines (see `ui_events`). Only the update panel reports, and only positions.
pub(super) fn update_state(host: &HostState) -> Option<serde_json::Value> {
    let panel = host
        .space_panel
        .as_ref()
        .filter(|panel| panel.maintenance)?;
    let page = match panel.page {
        Page::Maintenance => "maintenance",
        Page::Update(..) => "update",
        Page::Text(_) | Page::Result(_) => "result",
        _ => "other",
    };
    Some(serde_json::json!({
        "page": page,
        "selected": selected_row(host),
        "rows": panel.rows.len(),
        "loading": panel.pending.is_some(),
    }))
}

/// The row the menu selection is on, as an index into the panel's rows.
/// The menu itself counts only focusable rows.
pub(super) fn selected_row(host: &HostState) -> Option<usize> {
    let panel = host.space_panel.as_ref()?;
    panel.row_at(host.context_menu.as_ref()?.selected)
}

pub(super) fn status(host: &HostState) -> Option<serde_json::Value> {
    let (header, rows) = rows(host)?;
    Some(
        serde_json::json!({"header":header,"rows":rows.iter().map(|row| format!("{}: {}", row.name, row.describe)).collect::<Vec<_>>(),
        "loading":host.space_panel.as_ref()?.pending.is_some(),
        "selected":selected_row(host),
        "focusable":rows.iter().enumerate().filter(|(_, row)| row.kind.focusable()).map(|(index, _)| index).collect::<Vec<_>>()}),
    )
}

fn panel_columns(host: &HostState) -> usize {
    let size = host.window.inner_size();
    let geom = raster::palette_geom(
        size.width as usize / host.font.cell_w.max(1),
        size.height as usize / host.font.cell_h.max(1),
        host.font.cell_h,
    );
    geom.width_cells
        .saturating_sub(geom.inset_cells * 2 + 2)
        .max(12)
}

pub(super) fn poll(host: &mut HostState) {
    let columns = panel_columns(host);
    if let Some(panel) = host.space_panel.as_mut() {
        if panel.columns != columns
            && matches!(
                panel.page,
                Page::Text(_) | Page::Result(_) | Page::Update(..) | Page::Maintenance
            )
        {
            panel.columns = columns;
            panel.rebuild();
            host.dirty = true;
        }
    }
    focus_pending(host);
    let Some(panel) = host.space_panel.as_mut() else {
        return;
    };
    let result = panel.pending.as_ref().and_then(|rx| match rx.try_recv() {
        Ok(result) => Some(result),
        Err(mpsc::TryRecvError::Disconnected) => Some(Err("team helper stopped".into())),
        Err(mpsc::TryRecvError::Empty) => None,
    });
    let Some(result) = result else {
        return;
    };
    panel.pending = None;
    panel.scroll = 0;
    let mut open_created = None;
    match result {
        Ok(Payload::Details(details)) => {
            if panel.owner.is_some() && panel.owner != details.space_id {
                panel.page =
                    Page::Text("This Space was replaced. Open its current details again.".into());
            } else {
                panel.details = Some(details);
            }
            panel.rebuild();
        }
        Ok(Payload::Templates(names)) => {
            panel.rows.clear();
            for name in names {
                panel.row(
                    name.clone(),
                    "Choose a new Space name, then preview",
                    Choice::Template(name),
                );
            }
            panel.row("Back to team", "", Choice::Back);
        }
        Ok(Payload::Preview(preview)) => {
            panel.rows.clear();
            for launch in &preview.launches {
                panel.row(launch.session.clone(), "", Choice::None);
                panel.row(
                    "Directory",
                    launch
                        .cwd
                        .as_ref()
                        .map(|p| p.display().to_string())
                        .unwrap_or_else(|| "default directory".into()),
                    Choice::None,
                );
                panel.row(
                    "Program",
                    launch.program.as_deref().unwrap_or("default shell"),
                    Choice::None,
                );
                panel.row(
                    "Command",
                    launch.command.as_deref().unwrap_or("none"),
                    Choice::None,
                );
            }
            for notice in &preview.notices {
                panel.row("Note", notice, Choice::None);
            }
            for conflict in &preview.conflicts {
                panel.row("Conflict", conflict, Choice::None);
            }
            if preview.conflicts.is_empty() {
                if let Page::Preview(template, name) = panel.page.clone() {
                    panel.row(
                        "Create shells only",
                        "Do not start saved commands",
                        Choice::Create {
                            template: template.clone(),
                            name: name.clone(),
                            launch: false,
                        },
                    );
                    panel.row(
                        "Create and launch",
                        "Run the commands shown above in independent sessions",
                        Choice::Create {
                            template,
                            name,
                            launch: true,
                        },
                    );
                }
            }
            if let Page::Preview(template, _) = panel.page.clone() {
                panel.row(
                    "Change Space name",
                    "Return to the name field",
                    Choice::Template(template),
                );
            }
            panel.row("Back to team", "", Choice::Back);
        }
        Ok(Payload::Created(text)) => {
            if let Page::Preview(_, name) = &panel.page {
                open_created = Some(name.clone());
            }
            panel.page = Page::Text(text);
            panel.rebuild();
        }
        Ok(Payload::Text(text)) => {
            panel.submitted = None;
            panel.page = Page::Text(text);
            panel.rebuild();
        }
        Ok(Payload::Report(report)) => {
            panel.submitted = None;
            panel.page = Page::Result(report);
            panel.rebuild();
        }
        Err(text) => {
            if let Some(mut input) = panel.submitted.take() {
                input.label = format!("{} — {text}", input.label);
                panel.input = Some(input);
            } else if panel.maintenance {
                panel.page = Page::Result(Report::failed(&text));
                panel.rebuild();
            } else {
                panel.page = Page::Text(text);
                panel.rebuild();
            }
        }
    }
    if let Some(menu) = &mut host.context_menu {
        menu.selected = 0;
    }
    host.dirty = true;
    host.window.request_redraw();
    if let Some(name) = open_created {
        close_context_menu(host);
        open_space_from_host(host, &name, SpaceOpenMode::Switch);
    }
}

pub(super) fn activate(host: &mut HostState, index: usize) {
    let Some(panel) = host.space_panel.as_mut() else {
        return;
    };
    let choice = panel
        .row_at(index)
        .and_then(|row| panel.rows.get(row))
        .map(|r| r.choice.clone())
        .unwrap_or(Choice::None);
    let name = panel.space.clone();
    match choice {
        Choice::Maintenance => {
            panel.page = Page::Maintenance;
            panel.rebuild();
        }
        Choice::FullUpdate(action) => {
            panel.update_action = Some(action);
        }
        Choice::Command(args) => {
            command(host, args, "maintenance");
        }
        Choice::StopServer if !panel.stop_armed => {
            panel.stop_armed = true;
            panel.rebuild();
            host.dirty = true;
            host.window.request_redraw();
            // Keep the selection on Stop for the confirming Enter.
            return;
        }
        Choice::StopServer => {
            host.server_card_request = Some(crate::server_state::CardAction::Stop);
            close_context_menu(host);
            return;
        }
        Choice::StartServer => {
            host.server_card_request = Some(crate::server_state::CardAction::Start);
            close_context_menu(host);
            return;
        }
        Choice::None | Choice::Message => return,
        Choice::Settings => {
            panel.page = Page::Settings;
            panel.rebuild();
        }
        Choice::Plugins => crate::settings::open_plugins(host),
        Choice::Messages => show_messages(host),
        Choice::Preference(key, value) => {
            let saved = if key == "spaces.autosave" {
                config::save_spaces_autosave(&config::config_path(), value == "true")
            } else {
                let item = if key == "settings_panel"
                    || key == "space_autosave"
                    || key == "restore_blank_terminals"
                    || key == "start_at_login"
                    || key == "focus_border_animation_head"
                {
                    toml_edit::value(value == "true")
                } else if key == "focus_border_animation_ms" {
                    match value.parse::<i64>() {
                        Ok(ms) => toml_edit::value(ms),
                        Err(_) => toml_edit::value(value.as_str()),
                    }
                } else {
                    toml_edit::value(value.as_str())
                };
                config::save_preference(&config::config_path(), &key, item)
            };
            match saved {
                Ok(()) if key == "settings_panel" => {
                    crate::settings::open(host);
                }
                Ok(()) if key == "toasts" => {
                    panel.rebuild();
                    // Apply now; the config watcher confirms it shortly.
                    apply_toast_level(host, &value);
                }
                Ok(()) if key == "link_click" => {
                    panel.rebuild();
                    host.link_click_mode = if value == "modifier" {
                        crate::link_click::Mode::Modifier
                    } else {
                        crate::link_click::Mode::Plain
                    };
                }
                Ok(()) if key == "focus_border_animation" => {
                    panel.rebuild();
                    // Apply now; the config watcher confirms it shortly.
                    host.light_cycle = value == "light-cycle";
                    if !host.light_cycle {
                        host.border_anim = None;
                    }
                    host.dirty = true;
                }
                Ok(()) if key == "focus_border_animation_head" => {
                    panel.rebuild();
                    host.light_cycle_head = value == "true";
                    host.dirty = true;
                }
                Ok(()) if key == "focus_border_animation_ms" => {
                    panel.rebuild();
                    if let Ok(ms) = value.parse::<u128>() {
                        host.light_cycle_ms = ms;
                    }
                }
                Ok(()) => panel.rebuild(),
                Err(error) => {
                    panel.page = Page::Text(format!("Could not save preference: {error}"));
                    panel.rebuild();
                }
            }
        }
        Choice::Layout(mode) => {
            if let Err(error) = save_layout(&config::config_path(), mode) {
                panel.page = Page::Text(format!("Could not save preference: {error}"));
                panel.rebuild();
            } else {
                panel.chrome_layout = Some(mode);
                panel.rebuild();
                apply_chrome_layout(host, mode);
            }
        }
        Choice::Back => {
            panel.page = Page::Team;
            command(
                host,
                vec!["space".into(), "details".into(), name, "--json".into()],
                "details",
            );
        }
        Choice::Session(session) => {
            panel.page = Page::Session(session);
            panel.rebuild();
        }
        Choice::Role(session) => {
            panel.input = Some(Input {
                label: "Role".into(),
                value: String::new(),
                select_all: true,
                choice: Choice::Role(session),
            })
        }
        Choice::LinkLabel => {
            panel.input = Some(Input {
                label: "Link label".into(),
                value: String::new(),
                select_all: true,
                choice: Choice::LinkLabel,
            })
        }
        Choice::SaveTemplate => {
            panel.input = Some(Input {
                label: "Template name".into(),
                value: name,
                select_all: true,
                choice: Choice::SaveTemplate,
            })
        }
        Choice::Template(template) => {
            panel.input = Some(Input {
                label: "New Space name".into(),
                value: format!("{template}-team"),
                select_all: true,
                choice: Choice::Template(template),
            })
        }
        Choice::Templates => {
            panel.page = Page::Templates;
            command(
                host,
                vec!["space".into(), "template".into(), "ls".into()],
                "templates",
            );
        }
        Choice::Attention {
            session,
            pane,
            revision,
            resolve,
        } => command(
            host,
            vec![
                "space".into(),
                "attention".into(),
                if resolve { "resolve" } else { "snooze" }.into(),
                name,
                session,
                pane.to_string(),
                revision.to_string(),
            ],
            "text",
        ),
        Choice::Reopen(session) => command(
            host,
            vec![
                "session".into(),
                "reopen".into(),
                session,
                "--space".into(),
                name,
            ],
            "text",
        ),
        Choice::Link(target) => {
            if !hyperlink::spawn_open(&target) {
                panel.page = Page::Text(format!("Could not open {target}"));
                panel.rebuild();
            }
        }
        Choice::Result => {
            let text = host
                .last_space_open
                .as_ref()
                .filter(|r| r.name == name)
                .and_then(|r| serde_json::to_value(r).ok())
                .map(|r| prismattyc_mux::space_team::result_text(&r));
            let Some(text) = text else {
                command(host, vec!["space".into(), "result".into(), name], "text");
                return;
            };
            panel.page = Page::Text(text);
            panel.rebuild();
            panel.row(
                "Retry opening this Space",
                "Reuse existing sessions; do not repeat their commands",
                Choice::Retry,
            );
        }
        Choice::Retry => {
            close_context_menu(host);
            host.space_opens.enqueue(&name, SpaceOpenMode::Switch);
            advance_space_opens(host);
        }
        Choice::View(session) => {
            // Refresh ownership before selecting a live local replica.
            let snapshot = attach_log::live_snapshot();
            let live = snapshot.as_ref().and_then(|s| {
                s.sessions
                    .iter()
                    .find(|s| s.name == session && s.space_id == panel.owner)
            });
            if let Some(live) = live {
                let target = host
                    .attach_pane_sessions
                    .iter()
                    .find(|(_, id)| **id == live.id.to_string())
                    .map(|(p, _)| *p);
                if let Some(target) = target {
                    let tab = host
                        .mux
                        .tab_panes()
                        .iter()
                        .position(|(_, panes)| panes.contains(&target));
                    close_context_menu(host);
                    if let Some(tab) = tab {
                        let _ = host.mux.seed_tab_and_focus(tab, Some(target));
                    }
                    mark_layout_dirty(host);
                } else if let Some(owner) = panel.owner.clone() {
                    host.space_team_focus = Some((owner, live.id, Instant::now()));
                    close_context_menu(host);
                    host.space_opens.enqueue(&name, SpaceOpenMode::Switch);
                    advance_space_opens(host);
                }
            } else {
                panel.page =
                    Page::Text("Session moved or stopped. Refresh the team details.".into());
                panel.rebuild();
            }
        }
        Choice::Create {
            template,
            name,
            launch,
        } => {
            let mut args = vec![
                "space".into(),
                "template".into(),
                "create".into(),
                template,
                name,
                "--prepare-only".into(),
            ];
            if launch {
                args.push("--launch".into());
            }
            command(host, args, "created");
        }
        Choice::LinkTarget(_) => return,
    }
    if let Some(menu) = &mut host.context_menu {
        menu.selected = 0;
    }
    host.dirty = true;
    host.window.request_redraw();
}

/// `winit::event::KeyEvent` cannot be built outside winit: its platform
/// field is crate-private. The event loop calls this; tests call
/// [`input_key_logical`] with the same logical key.
/// True when the panel's text field has the keyboard.
pub(super) fn field_open(host: &HostState) -> bool {
    host.space_panel
        .as_ref()
        .is_some_and(|panel| panel.input.is_some())
}

pub(super) fn input_key(host: &mut HostState, event: &winit::event::KeyEvent) -> bool {
    let action = crate::overlay_action(host, crate::keybind::Context::SpaceField, event);
    input_key_resolved(host, &event.logical_key, action)
}

/// Handle a key under the default keymap (Linux panel tests).
#[cfg(all(test, target_os = "linux"))]
pub(super) fn input_key_logical(host: &mut HostState, logical_key: &Key) -> bool {
    let action = crate::keybind::default_overlay_action(
        crate::keybind::Context::SpaceField,
        logical_key,
        host.modifiers,
    );
    input_key_resolved(host, logical_key, action)
}

/// Handle a key in the panel's text field. `action` is the space_field
/// context's action for it; other keys type.
fn input_key_resolved(host: &mut HostState, logical_key: &Key, action: Option<&str>) -> bool {
    let Some(panel) = host.space_panel.as_mut() else {
        return false;
    };
    let Some(input) = panel.input.as_mut() else {
        return false;
    };
    match action {
        Some("cancel") => {
            panel.input = None;
        }
        Some("delete_back") => {
            if input.select_all {
                input.value.clear();
                input.select_all = false;
            } else {
                input.value.pop();
            }
        }
        Some("select_all") => input.select_all = true,
        Some("paste") => {
            if let Ok(text) = arboard::Clipboard::new().and_then(|mut c| c.get_text()) {
                if input.select_all {
                    input.value.clear();
                    input.select_all = false;
                }
                for ch in text.chars().filter(|c| !c.is_control()) {
                    if input.value.len() + ch.len_utf8() > 4096 {
                        break;
                    }
                    input.value.push(ch);
                }
            }
        }
        Some("submit") => {
            if panel.pending.is_some() {
                return true;
            }
            panel.submitted = panel.input.clone();
            let Input { value, choice, .. } = panel.input.take().unwrap();
            let name = panel.space.clone();
            match choice {
                Choice::Role(session) => command(
                    host,
                    vec!["space".into(), "role".into(), name, session, value],
                    "text",
                ),
                Choice::LinkLabel => {
                    panel.input = Some(Input {
                        label: "HTTP(S) link or absolute path".into(),
                        value: String::new(),
                        select_all: true,
                        choice: Choice::LinkTarget(value),
                    })
                }
                Choice::LinkTarget(label) => command(
                    host,
                    vec!["space".into(), "link".into(), name, label, value],
                    "text",
                ),
                Choice::SaveTemplate => command(
                    host,
                    vec![
                        "space".into(),
                        "template".into(),
                        "save".into(),
                        value,
                        "--space".into(),
                        name,
                    ],
                    "text",
                ),
                Choice::Template(template) => {
                    panel.page = Page::Preview(template.clone(), value.clone());
                    command(
                        host,
                        vec![
                            "space".into(),
                            "template".into(),
                            "preview".into(),
                            template,
                            value,
                            "--json".into(),
                        ],
                        "preview",
                    );
                }
                _ => {}
            }
        }
        // Everything else types. Ctrl, Alt and Super never do.
        _ => {
            if let Key::Character(text) = logical_key {
                if !host.modifiers.control_key()
                    && !host.modifiers.alt_key()
                    && !host.modifiers.super_key()
                {
                    if input.select_all {
                        input.value.clear();
                        input.select_all = false;
                    }
                    if input.value.len() + text.len() <= 4096 && !text.chars().any(char::is_control)
                    {
                        input.value.push_str(text);
                    }
                }
            }
        }
    }
    host.dirty = true;
    host.window.request_redraw();
    true
}

#[derive(Default)]
pub(super) struct AttentionFeed {
    pending: Option<Receiver<Vec<prismattyc_mux::team_attention::AttentionRequest>>>,
    last: Option<Instant>,
    requests: Vec<prismattyc_mux::team_attention::AttentionRequest>,
}

pub(super) fn attention_requests(
    host: &mut HostState,
) -> Vec<prismattyc_mux::team_attention::AttentionRequest> {
    let feed = &mut host.team_attention_feed;
    if let Some(rx) = &feed.pending {
        match rx.try_recv() {
            Ok(requests) => {
                feed.requests = requests;
                feed.pending = None;
            }
            Err(mpsc::TryRecvError::Disconnected) => {
                feed.requests.clear();
                feed.pending = None;
            }
            Err(mpsc::TryRecvError::Empty) => {}
        }
    }
    if feed.pending.is_none()
        && feed
            .last
            .is_none_or(|last| last.elapsed() >= Duration::from_secs(1))
    {
        feed.last = Some(Instant::now());
        let (tx, rx) = mpsc::channel();
        feed.pending = Some(rx);
        let socket = host_mux_socket();
        std::thread::spawn(move || {
            let requests = socket
                .and_then(|s| prismattyc_mux::space_team::TeamClient::connect(&s).ok())
                .and_then(|mut c| c.requests().ok())
                .unwrap_or_default();
            let _ = tx.send(requests);
        });
    }
    feed.requests.clone()
}

/// Wait for the requested view, then recheck ownership before focusing it.
fn focus_pending(host: &mut HostState) {
    let Some((owner, session, started)) = host.space_team_focus.clone() else {
        return;
    };
    if started.elapsed() > Duration::from_secs(15) {
        host.space_team_focus = None;
        rail_error_toast(host, " Session unavailable; refresh its team details ");
        return;
    }
    if host.space_opens.busy() || host.mux.space_id.as_ref() != Some(&owner) {
        return;
    }
    let Some(snapshot) = attach_log::live_snapshot() else {
        return;
    };
    if !snapshot
        .sessions
        .iter()
        .any(|s| s.id == session && s.space_id.as_ref() == Some(&owner))
    {
        host.space_team_focus = None;
        rail_error_toast(host, " Session moved or stopped; refresh its team details ");
        return;
    }
    let target = host
        .attach_pane_sessions
        .iter()
        .find(|(_, id)| **id == session.to_string())
        .map(|(p, _)| *p);
    if let Some(target) = target {
        if let Some(tab) = host
            .mux
            .tab_panes()
            .iter()
            .position(|(_, panes)| panes.contains(&target))
        {
            let _ = host.mux.seed_tab_and_focus(tab, Some(target));
            host.space_team_focus = None;
            mark_layout_dirty(host);
        }
    }
}

/// One line of a maintenance result: a labelled value, or a sentence.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) enum ReportLine {
    Detail(String, String),
    Note(String),
}

/// A maintenance result as information: an optional status badge, the lines
/// in order, and the release an update would install.
#[derive(Clone, Debug, PartialEq, Eq)]
pub(super) struct Report {
    pub(super) status: Option<(StatusTone, String)>,
    pub(super) lines: Vec<ReportLine>,
    pub(super) update_to: Option<String>,
}

impl Report {
    fn failed(text: &str) -> Self {
        Report {
            status: Some((StatusTone::Failed, "Failed".into())),
            lines: text
                .lines()
                .map(|line| ReportLine::Note(line.into()))
                .collect(),
            update_to: None,
        }
    }

    /// The plain-text form used by toasts and the update flow.
    pub(super) fn to_text(&self) -> String {
        self.lines
            .iter()
            .map(|line| match line {
                ReportLine::Detail(label, value) => format!("{label}: {value}"),
                ReportLine::Note(text) => text.clone(),
            })
            .collect::<Vec<_>>()
            .join("\n")
    }
}

pub(super) fn maintenance_result(text: &str) -> String {
    maintenance_report(text).to_text()
}

pub(super) fn maintenance_report(text: &str) -> Report {
    let mut report = Report {
        status: None,
        lines: Vec::new(),
        update_to: None,
    };
    let Ok(value) = serde_json::from_str::<serde_json::Value>(text) else {
        report.lines.push(ReportLine::Note(text.to_owned()));
        return report;
    };
    let lines = &mut report.lines;
    if let Some(components) = value["components"].as_array() {
        let mut worst: Option<StatusTone> = None;
        let mut raise = |tone: StatusTone| {
            worst = Some(match (worst, tone) {
                (Some(StatusTone::Failed), _) | (_, StatusTone::Failed) => StatusTone::Failed,
                (Some(StatusTone::Notice), _) | (_, StatusTone::Notice) => StatusTone::Notice,
                _ => StatusTone::Good,
            });
        };
        for component in components {
            let result = component.get("response").unwrap_or(component);
            let name = component["component"].as_str().unwrap_or("Component");
            let label = match name {
                "daemon" => "Session daemon",
                "host" => "Prismattyc app",
                "mcp" => "MCP server",
                other => other,
            };
            let status = result["status"].as_str().unwrap_or("");
            let message = match status {
                "restarted" => "restarted successfully",
                "not_registered" if name == "mcp" => "not running, nothing to restart",
                "not_registered" => {
                    "no restart connection found; reopen the app manually if it is running"
                }
                "deferred" => "still running the previous version; restart postponed",
                "pending" => {
                    "restart has not been confirmed; check running versions before retrying"
                }
                "failed" => "restart failed",
                _ => "could not confirm the restart; check running versions",
            };
            match status {
                "restarted" => raise(StatusTone::Good),
                "not_registered" if name == "mcp" => {}
                "failed" => raise(StatusTone::Failed),
                _ => raise(StatusTone::Notice),
            }
            let detail = result["detail"].as_str().unwrap_or("");
            lines.push(ReportLine::Detail(label.into(), format!("{message}.")));
            if !detail.is_empty() && result["status"] != "not_registered" {
                lines.push(ReportLine::Note(detail.into()));
            }
        }
        report.status = worst.map(|tone| {
            let badge = match tone {
                StatusTone::Good => "Restarted",
                StatusTone::Notice => "Restart incomplete",
                StatusTone::Failed => "Restart failed",
            };
            (tone, badge.into())
        });
    } else if let Some(installed) = value["installed"].as_array() {
        for component in installed {
            let Some(version) = component["version"].as_str() else {
                continue;
            };
            lines.push(ReportLine::Detail(
                format!(
                    "Installed {}",
                    component["component"].as_str().unwrap_or("component")
                ),
                version.into(),
            ));
        }
        let daemon = if value["daemon"]["status"] == "not_running" {
            "not running"
        } else {
            value["daemon"]["version"]
                .as_str()
                .unwrap_or("version cannot be read; restart to update it")
        };
        lines.push(ReportLine::Detail("Running daemon".into(), daemon.into()));
        if let Some(running) = value["running"].as_array() {
            for component in running {
                lines.push(ReportLine::Detail(
                    format!(
                        "Running {}",
                        component["component"].as_str().unwrap_or("component")
                    ),
                    component["version"]
                        .as_str()
                        .unwrap_or("version cannot be read")
                        .into(),
                ));
            }
        }
    } else if value["status"] == "checked" {
        let installed = value["installed"].as_str().unwrap_or("unknown");
        let available = value["available"].as_str().unwrap_or("unknown");
        lines.push(ReportLine::Detail(
            "Installed release".into(),
            installed.into(),
        ));
        lines.push(ReportLine::Detail(
            "Latest release".into(),
            available.into(),
        ));
        if value["update_available"] == true {
            report.status = Some((StatusTone::Notice, "Update available".into()));
            report.update_to = Some(available.into());
            lines.push(ReportLine::Note(
                "An update is available. Choose Update and restart all components to install it."
                    .into(),
            ));
        } else {
            report.status = Some((StatusTone::Good, "Up to date".into()));
            lines.push(ReportLine::Note(
                "The installed release is up to date. Check installed and running versions to see whether a restart is needed."
                    .into(),
            ));
        }
    } else {
        let version = value["version"].as_str().unwrap_or("");
        let status = value["status"].as_str().unwrap_or("");
        report.status = match status {
            "installed" | "updated" => Some((StatusTone::Good, "Installed".into())),
            "rolled_back" => Some((StatusTone::Good, "Rolled back".into())),
            "scheduled" => Some((StatusTone::Notice, "Restart scheduled".into())),
            _ => None,
        };
        lines.push(ReportLine::Note(match status {
            "installed" | "updated" => format!("Prismattyc {version} was installed. Running components must restart to use it."),
            "rolled_back" => format!("Prismattyc was restored to {version}. Restart running components to use it."),
            "scheduled" => "The restart is running in the background. Check running versions to confirm it finished.".into(),
            _ => "The operation returned no recognized result. Check installed and running versions.".into(),
        }));
        if let Some(message) = value["message"].as_str() {
            lines.push(ReportLine::Note(message.into()));
        }
    }
    report
}

#[cfg(test)]
mod maintenance_tests {
    use super::*;

    fn update_panel(page: Page, columns: usize) -> Panel {
        let mut panel = Panel {
            space: "demo".into(),
            maintenance: true,
            owner: None,
            details: None,
            page,
            rows: vec![],
            input: None,
            submitted: None,
            pending: None,
            update_action: None,
            scroll: 0,
            columns,
            chrome_layout: None,
            server_running: true,
            stop_armed: false,
        };
        panel.rebuild();
        panel
    }

    /// Every row the menu can land on, by label.
    fn focusable_labels(panel: &Panel) -> Vec<String> {
        panel
            .focusable()
            .into_iter()
            .map(|row| panel.rows[row].label.clone())
            .collect()
    }

    fn row<'a>(panel: &'a Panel, label: &str) -> &'a Row {
        panel
            .rows
            .iter()
            .find(|row| row.label == label)
            .unwrap_or_else(|| panic!("no row {label}"))
    }

    #[test]
    fn the_update_menu_offers_stop_with_a_second_enter_or_start_when_stopped() {
        let mut panel = update_panel(Page::Maintenance, 100);
        let stop = panel
            .rows
            .iter()
            .position(|row| matches!(row.choice, Choice::StopServer))
            .expect("Stop while the server runs");
        assert_eq!(panel.rows[stop].label, "Stop the pmux server…");
        assert!(panel.rows[stop].kind.focusable());
        assert!(!panel
            .rows
            .iter()
            .any(|row| row.label.starts_with("Enter again")));
        // The first Enter only arms it: a non-focusable line asks again.
        panel.stop_armed = true;
        panel.rebuild();
        let note = &panel.rows[stop + 1];
        assert!(
            note.label.starts_with("Enter again saves"),
            "{}",
            note.label
        );
        assert!(!note.kind.focusable());
        assert!(!panel
            .rows
            .iter()
            .any(|row| matches!(row.choice, Choice::StartServer)));
        // Stopped: Start takes Stop's place.
        panel.server_running = false;
        panel.stop_armed = false;
        panel.rebuild();
        assert!(!panel
            .rows
            .iter()
            .any(|row| matches!(row.choice, Choice::StopServer)));
        let start = panel
            .rows
            .iter()
            .find(|row| matches!(row.choice, Choice::StartServer))
            .expect("Start while the server is stopped");
        assert_eq!(start.label, "Start the pmux server");
    }

    #[test]
    fn update_source_is_detail_text_and_only_actions_take_focus() {
        let panel = update_panel(Page::Maintenance, 100);
        assert_eq!(row(&panel, "Update source").kind, RowKind::Detail);
        for row in &panel.rows {
            assert_eq!(
                row.kind.focusable(),
                !matches!(row.choice, Choice::None),
                "{} focusable mismatch",
                row.label
            );
        }
        let focusable = focusable_labels(&panel);
        assert_eq!(
            focusable.first().map(String::as_str),
            Some("Update and restart all components")
        );
        assert!(focusable.contains(&"Restart daemon".to_string()));
        assert!(!focusable.contains(&"Update source".to_string()));
    }

    #[test]
    fn arrow_keys_cycle_through_actions_and_never_reach_information() {
        let panel = update_panel(Page::Maintenance, 100);
        // The count the key handler passes: focusable rows only.
        let count = panel.focusable().len();
        assert!(count < panel.rows.len(), "the page has information rows");
        let mut menu = ContextMenu::new(ContextMenuKind::SpaceChip);
        let mut seen = Vec::new();
        for _ in 0..count * 2 {
            let _ = menu.key(
                &Key::Named(NamedKey::ArrowDown),
                ModifiersState::empty(),
                count,
            );
            let row = panel.row_at(menu.selected).expect("selection is on a row");
            seen.push(panel.rows[row].label.clone());
            assert!(
                panel.rows[row].kind.focusable(),
                "landed on {}",
                panel.rows[row].label
            );
        }
        assert!(!seen.iter().any(|label| label == "Update source"));
        let _ = menu.key(&Key::Named(NamedKey::End), ModifiersState::empty(), count);
        let last = panel.row_at(menu.selected).unwrap();
        assert_eq!(panel.rows[last].label, "Stop the pmux server…");
    }

    #[test]
    fn wrapped_action_descriptions_stay_visible_but_not_focusable() {
        let panel = update_panel(Page::Maintenance, 60);
        let start = panel
            .rows
            .iter()
            .position(|row| row.label == "Update and restart all components")
            .unwrap();
        let wrapped: Vec<_> = panel.rows[start + 1..]
            .iter()
            .take_while(|row| matches!(row.choice, Choice::None))
            .collect();
        assert!(!wrapped.is_empty(), "the description wraps at 60 columns");
        assert!(wrapped.iter().all(|row| row.kind == RowKind::Detail));
        assert!(wrapped.iter().all(|row| row.label.is_empty()));
        let text: Vec<_> = wrapped.iter().map(|row| row.detail.as_str()).collect();
        assert_eq!(
            text.join(" "),
            "Review running sessions and optionally save their configuration"
        );
    }

    #[test]
    fn up_to_date_result_shows_status_and_details_with_back_as_the_only_action() {
        let report = maintenance_report(
            r#"{"status":"checked","installed":"0.3.41","available":"0.3.41","update_available":false}"#,
        );
        let panel = update_panel(Page::Result(report), 100);
        assert_eq!(panel.rows[0].kind, RowKind::Status(StatusTone::Good));
        assert_eq!(panel.rows[0].label, "Up to date");
        assert_eq!(row(&panel, "Installed release").detail, "0.3.41");
        assert_eq!(row(&panel, "Installed release").kind, RowKind::Detail);
        assert_eq!(row(&panel, "Latest release").kind, RowKind::Detail);
        assert_eq!(focusable_labels(&panel), vec!["Back to update and restart"]);
        let back = panel.row_at(0).unwrap();
        assert!(matches!(panel.rows[back].choice, Choice::Maintenance));
    }

    #[test]
    fn update_available_result_offers_the_update_first_then_back() {
        let report = maintenance_report(
            r#"{"status":"checked","installed":"0.3.38","available":"0.3.41","update_available":true}"#,
        );
        let panel = update_panel(Page::Result(report), 100);
        assert_eq!(panel.rows[0].kind, RowKind::Status(StatusTone::Notice));
        assert_eq!(panel.rows[0].label, "Update available");
        assert_eq!(
            focusable_labels(&panel),
            vec![
                "Update and restart all components",
                "Back to update and restart"
            ]
        );
        let primary = panel.row_at(0).unwrap();
        assert!(matches!(
            panel.rows[primary].choice,
            Choice::FullUpdate(update_flow::Action::Start)
        ));
        assert_eq!(panel.rows[primary].detail, "Install 0.3.41, then restart");
    }

    #[test]
    fn restart_results_take_the_worst_component_status() {
        let deferred = maintenance_report(
            r#"{"components":[{"component":"daemon","response":{"status":"deferred","detail":"live sessions"}},{"component":"host","status":"restarted","detail":"ready"}]}"#,
        );
        assert_eq!(
            deferred.status,
            Some((StatusTone::Notice, "Restart incomplete".into()))
        );
        let failed = maintenance_report(
            r#"{"components":[{"component":"host","status":"restarted"},{"component":"daemon","status":"failed"}]}"#,
        );
        assert_eq!(
            failed.status,
            Some((StatusTone::Failed, "Restart failed".into()))
        );
        let restarted = maintenance_report(
            r#"{"components":[{"component":"host","status":"restarted"},{"component":"mcp","status":"not_registered"}]}"#,
        );
        assert_eq!(
            restarted.status,
            Some((StatusTone::Good, "Restarted".into()))
        );
    }

    #[test]
    fn a_failed_command_shows_a_failed_status_and_its_message() {
        let panel = update_panel(
            Page::Result(Report::failed("pmux: connection refused")),
            100,
        );
        assert_eq!(panel.rows[0].kind, RowKind::Status(StatusTone::Failed));
        assert!(panel
            .rows
            .iter()
            .any(|row| row.label == "pmux: connection refused" && !row.kind.focusable()));
        assert_eq!(focusable_labels(&panel), vec!["Back to update and restart"]);
    }

    /// Writes every Update and restart state, as the palette paints it, when
    /// `UPDATE_DIALOG_FRAMES_DIR` is set: Graphite dark and light, and the
    /// classic chrome. Without it the test only checks that each state paints.
    #[test]
    fn update_dialog_states_paint_in_both_themes() {
        use crate::raster::{OverlaySurface, PaletteFrame, PaletteLayoutMode, PaletteSection};
        let Ok(font) = FontMetrics::load(14.0) else {
            return;
        };
        let dir = std::env::var_os("UPDATE_DIALOG_FRAMES_DIR").map(std::path::PathBuf::from);
        let states = [
            ("menu", "UPDATE AND RESTART", Page::Maintenance, 0),
            (
                "update-progress",
                "UPDATE AND RESTART",
                Page::Update("Checking for updates.".into(), vec![]),
                0,
            ),
            (
                "update-error",
                "UPDATE AND RESTART",
                Page::Update(
                    "The pmux server was not set to restart later.\nThe idle restart file could not be written.".into(),
                    vec![("Check again".into(), update_flow::Action::Start)],
                ),
                0,
            ),
            (
                "result-up-to-date",
                "UPDATE AND RESTART RESULT",
                Page::Result(maintenance_report(
                    r#"{"status":"checked","installed":"0.3.73","available":"0.3.73","update_available":false}"#,
                )),
                0,
            ),
            (
                "result-update-available",
                "UPDATE AND RESTART RESULT",
                Page::Result(maintenance_report(
                    r#"{"status":"checked","installed":"0.3.72","available":"0.3.73","update_available":true}"#,
                )),
                0,
            ),
            (
                "result-versions",
                "UPDATE AND RESTART RESULT",
                Page::Result(maintenance_report(
                    r#"{"installed":[{"component":"pmux","version":"0.3.73"},{"component":"host","version":"0.3.73"}],"daemon":{"version":"0.3.72"},"running":[{"component":"host","pid":1,"version":"0.3.73"}]}"#,
                )),
                0,
            ),
            (
                "result-restart-deferred",
                "UPDATE AND RESTART RESULT",
                Page::Result(maintenance_report(
                    r#"{"components":[{"component":"host","status":"restarted"},{"component":"daemon","response":{"status":"deferred","detail":"2 sessions are running"}},{"component":"mcp","status":"not_registered"}]}"#,
                )),
                0,
            ),
            (
                "result-failed",
                "UPDATE AND RESTART RESULT",
                Page::Result(Report::failed("pmux: could not reach the release server")),
                0,
            ),
        ];
        let classic_light = crate::theme::builtins()
            .iter()
            .find(|theme| theme.variant == crate::theme::ThemeVariant::Light)
            .expect("a light theme");
        let width = 120 * font.cell_w;
        let height = 40 * font.cell_h;
        for (name, header, page, selected) in states {
            let panel = update_panel(page, 96);
            let rows = palette_rows(&panel);
            let sections = [PaletteSection {
                header,
                subtitle: "",
                rows: &rows,
            }];
            let frame = PaletteFrame {
                layout_mode: PaletteLayoutMode::ContentFit,
                query: None,
                query_focused: false,
                chips: None,
                sections: &sections,
                selected,
                scroll: 0,
                detail: None,
                footer: "Enter select · Esc close · ↑↓ move",
            };
            let chrome = crate::mux::ChromeGeom {
                graphite: true,
                scale_milli: 1_000,
            };
            for (variant, tok) in [("dark", &graphite::DARK), ("light", &graphite::LIGHT)] {
                let ground = 0xff00_0000
                    | u32::from(tok.ground[0]) << 16
                    | u32::from(tok.ground[1]) << 8
                    | u32::from(tok.ground[2]);
                let mut buffer = vec![ground; width * height];
                crate::graphite_overlays::palette(
                    &font,
                    tok,
                    chrome,
                    [98, 168, 255],
                    &frame,
                    OverlaySurface::default(),
                    &mut buffer,
                    width,
                    height,
                    None,
                    None,
                )
                .expect("state paints");
                assert!(
                    buffer.iter().any(|pixel| *pixel != ground),
                    "{name} painted"
                );
                if let Some(dir) = &dir {
                    write_frame(
                        &dir.join(format!("graphite-{name}-{variant}.png")),
                        &buffer,
                        width,
                        height,
                    );
                }
            }
            for (variant, theme) in [
                ("dark", crate::theme::default_theme()),
                ("light", classic_light),
            ] {
                let ground = 0xff00_0000
                    | u32::from(theme.default_bg[0]) << 16
                    | u32::from(theme.default_bg[1]) << 8
                    | u32::from(theme.default_bg[2]);
                let mut buffer = vec![ground; width * height];
                crate::raster::rasterize_palette(
                    &font,
                    &frame,
                    theme,
                    OverlaySurface::default(),
                    &mut buffer,
                    width,
                    height,
                    [98, 168, 255],
                )
                .expect("classic state paints");
                if let Some(dir) = &dir {
                    write_frame(
                        &dir.join(format!("classic-{name}-{variant}.png")),
                        &buffer,
                        width,
                        height,
                    );
                }
            }
        }
    }

    fn write_frame(path: &std::path::Path, pixels: &[u32], width: usize, height: usize) {
        let file = std::fs::File::create(path).expect("create frame");
        let mut encoder = png::Encoder::new(file, width as u32, height as u32);
        encoder.set_color(png::ColorType::Rgb);
        encoder.set_depth(png::BitDepth::Eight);
        let mut writer = encoder.write_header().expect("frame header");
        let rgb: Vec<u8> = pixels
            .iter()
            .flat_map(|pixel| {
                [
                    ((pixel >> 16) & 0xff) as u8,
                    ((pixel >> 8) & 0xff) as u8,
                    (pixel & 0xff) as u8,
                ]
            })
            .collect();
        writer.write_image_data(&rgb).expect("frame pixels");
    }

    #[test]
    fn settings_pages_keep_their_rows_focusable() {
        let mut panel = update_panel(Page::Text("Saved.".into()), 100);
        panel.maintenance = false;
        panel.rebuild();
        assert!(panel.rows.iter().all(|row| row.kind == RowKind::Action));
    }

    #[test]
    fn maintenance_uses_plain_language_for_absent_mcp_and_update_availability() {
        assert_eq!(
            maintenance_result(
                r#"{"components":[{"component":"mcp","status":"not_registered","detail":"no cooperative component found"}]}"#
            ),
            "MCP server: not running, nothing to restart."
        );
        assert_eq!(maintenance_result(r#"{"status":"checked","installed":"0.3.38","available":"0.3.41","update_available":true}"#), "Installed release: 0.3.38\nLatest release: 0.3.41\nAn update is available. Choose Update and restart all components to install it.");
        assert_eq!(
            maintenance_result(
                r#"{"installed":[{"component":"pmux","version":"0.3.41"},{"component":"pmux-mcp","version":null}],"daemon":{"status":"not_running"}}"#
            ),
            "Installed pmux: 0.3.41\nRunning daemon: not running"
        );
    }

    #[test]
    fn maintenance_summary_keeps_deferred_restarts_and_version_mismatches_visible() {
        assert_eq!(
            maintenance_result("connection refused"),
            "connection refused"
        );
        assert_eq!(
            maintenance_result(
                r#"{"components":[{"component":"daemon","response":{"status":"deferred","detail":"live sessions"}},{"component":"host","status":"restarted","detail":"ready"}]}"#
            ),
            "Session daemon: still running the previous version; restart postponed.\nlive sessions\nPrismattyc app: restarted successfully.\nready"
        );
        assert_eq!(
            maintenance_result(
                r#"{"installed":[{"component":"host","version":"0.2.1"}],"daemon":{"version":"0.2.0"},"running":[{"component":"host","pid":123,"version":"0.2.0"}]}"#
            ),
            "Installed host: 0.2.1\nRunning daemon: 0.2.0\nRunning host: 0.2.0"
        );
        assert_eq!(
            maintenance_result(r#"{"status":"updated","version":"0.2.1"}"#),
            "Prismattyc 0.2.1 was installed. Running components must restart to use it."
        );
    }
}

#[cfg(test)]
mod layout_tests {
    use super::*;
    use crate::config::LayoutMode;

    fn panel(page: Page, chrome_layout: Option<LayoutMode>) -> Panel {
        let mut panel = Panel {
            space: "demo".into(),
            maintenance: false,
            owner: None,
            details: None,
            page,
            rows: vec![],
            input: None,
            submitted: None,
            pending: None,
            update_action: None,
            scroll: 0,
            columns: 100,
            chrome_layout,
            server_running: true,
            stop_armed: false,
        };
        panel.rebuild();
        panel
    }

    fn labels(panel: &Panel) -> Vec<(String, String)> {
        panel
            .rows
            .iter()
            .map(|r| (r.label.clone(), r.detail.clone()))
            .collect()
    }

    #[test]
    fn layout_page_offers_bars_and_sidebar_and_marks_the_live_choice() {
        let bars = panel(Page::Layout, Some(LayoutMode::Bars));
        assert_eq!(
            labels(&bars),
            [
                ("Layout: Bars".into(), "Selected".into()),
                (
                    "Layout: Sidebar".into(),
                    "One tree of Spaces and their tabs".into()
                ),
                (
                    "More settings…".into(),
                    "Rail, autosave, and startup".into()
                ),
            ]
        );
        assert!(matches!(
            bars.rows[1].choice,
            Choice::Layout(LayoutMode::Sidebar)
        ));
        let sidebar = panel(Page::Layout, Some(LayoutMode::Sidebar));
        assert_eq!(sidebar.rows[0].detail, "Tabs bar and spaces bar");
        assert_eq!(sidebar.rows[1].detail, "Selected");
    }

    #[test]
    fn settings_menu_lists_layout_first_only_for_graphite() {
        let graphite = panel(Page::Settings, Some(LayoutMode::Sidebar));
        assert_eq!(graphite.rows[0].label, "Layout: Bars");
        assert_eq!(graphite.rows[1].label, "Layout: Sidebar");
        assert_eq!(graphite.rows[1].detail, "Selected");
        assert_eq!(graphite.rows[2].label, "Enable full settings (preview)");
        assert!(
            matches!(&graphite.rows[2].choice,Choice::Preference(key,value)if key=="settings_panel"&&value=="true")
        );
        assert_eq!(graphite.rows[3].label, "Plug-ins");
        assert!(graphite.rows[4].label.starts_with("Rail: "));
        let classic = panel(Page::Settings, None);
        assert_eq!(classic.rows[0].label, "Enable full settings (preview)");
        assert!(
            matches!(&classic.rows[0].choice,Choice::Preference(key,value)if key=="settings_panel"&&value=="true")
        );
        assert_eq!(classic.rows[1].label, "Plug-ins");
        assert!(classic.rows[2].label.starts_with("Rail: "));
        assert!(!classic
            .rows
            .iter()
            .any(|r| matches!(r.choice, Choice::Layout(_))));
    }

    #[test]
    fn settings_offer_plain_and_modifier_link_click_modes() {
        let mut settings = panel(Page::Settings, None);
        settings.rows.clear();
        settings.link_click_rows(crate::link_click::Mode::Plain);
        assert_eq!(
            labels(&settings),
            [
                ("Link clicks: plain".into(), "Selected".into()),
                (
                    "Link clicks: modifier".into(),
                    "Require Cmd/Ctrl-click to open links".into()
                ),
            ]
        );
        assert!(matches!(
            &settings.rows[1].choice,
            Choice::Preference(key, value) if key == "link_click" && value == "modifier"
        ));
    }

    /// #171: three Toasts rows mark the saved level, and Recent messages
    /// opens the history page.
    #[test]
    fn settings_offer_toast_levels_and_recent_messages() {
        let mut settings = panel(Page::Settings, None);
        settings.rows.clear();
        settings.toast_rows(config::ToastLevel::Errors);
        assert_eq!(
            labels(&settings),
            [
                ("Toasts: all".into(), "Show every status message".into()),
                ("Toasts: errors".into(), "Selected".into()),
                (
                    "Toasts: off".into(),
                    "Hide status messages; keep them in Recent messages".into()
                ),
                (
                    "Recent messages…".into(),
                    "Status messages, including hidden ones".into()
                ),
            ]
        );
        for (row, value) in settings.rows.iter().zip(["all", "errors", "off"]) {
            assert!(
                matches!(&row.choice, Choice::Preference(key, v) if key == "toasts" && v == value),
                "{}",
                row.label
            );
        }
        assert!(matches!(settings.rows[3].choice, Choice::Messages));
        let full = panel(Page::Settings, None);
        assert!(full.rows.iter().any(|r| r.label == "Toasts: off"));
        assert!(full
            .rows
            .iter()
            .any(|r| matches!(r.choice, Choice::Messages)));
    }

    #[test]
    fn settings_offer_focus_animation_controls() {
        let mut settings = panel(Page::Settings, None);
        settings.rows.clear();
        settings.focus_animation_rows(&config::ConfigFile {
            focus_border_animation: Some(config::FocusBorderAnimation::None),
            focus_border_animation_ms: Some(560),
            focus_border_animation_head: Some(false),
            ..Default::default()
        });
        assert_eq!(
            labels(&settings),
            [
                (
                    "Focus animation: light-cycle".into(),
                    "Sweep the focus border on focus change".into()
                ),
                ("Focus animation: none".into(), "Selected".into()),
                (
                    "Animation head box: off".into(),
                    "Draw the bright vehicle box at the sweep head".into()
                ),
                ("Sweep speed: fast".into(), "140 ms sweep".into()),
                ("Sweep speed: normal".into(), "280 ms sweep".into()),
                ("Sweep speed: slow".into(), "Selected".into()),
            ]
        );
        let expected: [(&str, &str); 6] = [
            ("focus_border_animation", "light-cycle"),
            ("focus_border_animation", "none"),
            ("focus_border_animation_head", "true"),
            ("focus_border_animation_ms", "140"),
            ("focus_border_animation_ms", "280"),
            ("focus_border_animation_ms", "560"),
        ];
        for (row, (key, value)) in settings.rows.iter().zip(expected) {
            assert!(
                matches!(&row.choice, Choice::Preference(k, v) if k == key && v == value),
                "{}",
                row.label
            );
        }
        // An unset config resolves to the shipped defaults in the rows.
        settings.rows.clear();
        settings.focus_animation_rows(&config::ConfigFile::default());
        assert_eq!(
            settings.rows[0].detail, "Selected",
            "light-cycle by default"
        );
        assert_eq!(settings.rows[2].label, "Animation head box: on");
        assert_eq!(
            settings.rows[4].detail, "Selected",
            "normal speed by default"
        );
        let full = panel(Page::Settings, None);
        assert!(full
            .rows
            .iter()
            .any(|r| r.label == "Focus animation: light-cycle"));
        assert!(full.rows.iter().any(|r| r.label == "Sweep speed: slow"));
    }

    /// The focus animation rows on the Space settings page, through the
    /// app painters for Graphite and classic chrome. Set
    /// `PRISMATTYC_DUMP_FOCUS_ANIMATION_SETTING=<dir>` for PNGs.
    #[test]
    fn focus_animation_settings_paint_in_both_chromes() {
        let Ok(font) = FontMetrics::load(14.0) else {
            return;
        };
        let theme = theme::shipped_default();
        let mut settings = panel(Page::Settings, None);
        let first = settings
            .rows
            .iter()
            .position(|r| r.label.starts_with("Focus animation: "))
            .expect("Settings lists the focus animation rows");
        settings.rows.truncate(first);
        settings.focus_animation_rows(&config::ConfigFile::default());
        let (width, height) = (1200, 800);
        let paint = |panel: &Panel, selected: usize, graphite: bool| {
            let rows: Vec<PaletteRow> = panel
                .rows
                .iter()
                .map(|r| {
                    let mut row =
                        PaletteRow::plain(r.label.clone(), r.detail.clone(), String::new());
                    row.full_width = matches!(r.choice, Choice::None);
                    row
                })
                .collect();
            let sections = [PaletteSection {
                header: "SPACES SETTINGS",
                subtitle: "",
                rows: &rows,
            }];
            let frame = PaletteFrame {
                layout_mode: PaletteLayoutMode::FixedSize,
                query: None,
                query_focused: false,
                chips: None,
                sections: &sections,
                selected,
                scroll: 0,
                detail: None,
                footer: "Enter select · Esc close · ↑↓ move",
            };
            let mut buffer = vec![crate::raster::pack_argb(255, theme.default_bg); width * height];
            let layout = paint_palette_overlay(
                &font,
                &theme,
                mux::ChromeGeom {
                    graphite,
                    scale_milli: 1_000,
                },
                [0x5b, 0x9b, 0xff],
                &frame,
                OverlaySurface::default(),
                &mut buffer,
                width,
                height,
            )
            .expect("panel paints");
            (layout, buffer)
        };
        // Select the last animation row so every animation row is on screen.
        let last = settings.rows.len() - 1;
        for graphite in [true, false] {
            let (layout, _) = paint(&settings, last, graphite);
            assert!(
                layout.rows.iter().any(|laid| laid.global == first)
                    && layout.rows.iter().any(|laid| laid.global == last),
                "the focus animation rows scroll into view"
            );
        }
        let Some(dir) = std::env::var_os("PRISMATTYC_DUMP_FOCUS_ANIMATION_SETTING") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (graphite, chrome) in [(true, "graphite"), (false, "classic")] {
            let (_, buffer) = paint(&settings, last, graphite);
            write_present_png(
                &dir.join(format!("{chrome}-settings-focus-animation.png")),
                &buffer,
                width as u32,
                height as u32,
            )
            .unwrap();
        }
    }

    #[test]
    fn recent_messages_page_lists_history_newest_first_with_a_way_back() {
        let page = panel(
            Page::Messages(vec![
                ("Save failed".into(), "2m ago · error · hidden".into()),
                ("cairn: view applied".into(), "3m ago · hidden".into()),
            ]),
            None,
        );
        assert_eq!(
            labels(&page),
            [
                ("2m ago · error · hidden".into(), "Save failed".into()),
                ("3m ago · hidden".into(), "cairn: view applied".into()),
                ("Back to settings".into(), String::new()),
            ]
        );
        assert!(matches!(page.rows[0].choice, Choice::Message));
        assert!(matches!(page.rows[2].choice, Choice::Settings));
        assert!(page.fixed_size());
        let empty = panel(Page::Messages(vec![]), None);
        assert_eq!(empty.rows[0].label, "No status messages yet");
    }

    /// #171 proof: the Toasts rows, Recent messages, and the error toast
    /// that `errors` still shows, through the app painters for Graphite and
    /// classic chrome. Set `PRISMATTYC_DUMP_TOASTS_SETTING=<dir>` for PNGs.
    #[test]
    fn toast_settings_and_recent_messages_paint_in_both_chromes() {
        let Ok(font) = FontMetrics::load(14.0) else {
            return;
        };
        let theme = theme::shipped_default();
        let mut settings = panel(Page::Settings, None);
        let first = settings
            .rows
            .iter()
            .position(|r| r.label.starts_with("Toasts: "))
            .expect("Settings lists the Toasts rows");
        settings.rows.truncate(first);
        settings.toast_rows(config::ToastLevel::Errors);
        let start = Instant::now();
        let mut history = status_toasts::History::default();
        for (secs, level, kind, text) in [
            (0, config::ToastLevel::All, ToastKind::Info, " opening space cairn "),
            (
                2,
                config::ToastLevel::All,
                ToastKind::Info,
                " cairn: view applied; 3 reused sessions (live layouts retained), 1 unavailable session ",
            ),
            (95, config::ToastLevel::Errors, ToastKind::Info, " Saved "),
            (
                140,
                config::ToastLevel::Errors,
                ToastKind::Error,
                " Save failed — use Save current space to retry ",
            ),
            (
                150,
                config::ToastLevel::Errors,
                ToastKind::Info,
                " moved to review · Undo: Spaces menu ",
            ),
        ] {
            history.record(level, kind, text, start + Duration::from_secs(secs));
        }
        let messages = panel(
            Page::Messages(status_toasts::rows(
                &history,
                start + Duration::from_secs(170),
            )),
            None,
        );
        let (width, height) = (1200, 800);
        let paint = |panel: &Panel, header: &str, selected: usize, graphite: bool| {
            let rows: Vec<PaletteRow> = panel
                .rows
                .iter()
                .map(|r| {
                    let mut row =
                        PaletteRow::plain(r.label.clone(), r.detail.clone(), String::new());
                    row.full_width = matches!(r.choice, Choice::None);
                    row
                })
                .collect();
            let sections = [PaletteSection {
                header,
                subtitle: "",
                rows: &rows,
            }];
            let frame = PaletteFrame {
                layout_mode: PaletteLayoutMode::FixedSize,
                query: None,
                query_focused: false,
                chips: None,
                sections: &sections,
                selected,
                scroll: 0,
                detail: None,
                footer: "Enter select · Esc close · ↑↓ move",
            };
            let mut buffer = vec![crate::raster::pack_argb(255, theme.default_bg); width * height];
            let layout = paint_palette_overlay(
                &font,
                &theme,
                mux::ChromeGeom {
                    graphite,
                    scale_milli: 1_000,
                },
                [0x5b, 0x9b, 0xff],
                &frame,
                OverlaySurface::default(),
                &mut buffer,
                width,
                height,
            )
            .expect("panel paints");
            (layout, buffer)
        };
        // Select the last row so every Toasts row is on screen.
        let errors_row = settings.rows.len() - 1;
        for graphite in [true, false] {
            let (layout, _) = paint(&settings, "SPACES SETTINGS", errors_row, graphite);
            assert!(
                layout.rows.iter().any(|laid| laid.global == errors_row),
                "the Toasts rows scroll into view"
            );
            let (layout, _) = paint(&messages, "RECENT MESSAGES", 0, graphite);
            assert!(layout.rows.iter().any(|laid| laid.global == 0));
        }
        let Some(dir) = std::env::var_os("PRISMATTYC_DUMP_TOASTS_SETTING") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (graphite, chrome) in [(true, "graphite"), (false, "classic")] {
            let (_, buffer) = paint(&settings, "SPACES SETTINGS", errors_row, graphite);
            write_present_png(
                &dir.join(format!("{chrome}-settings-toasts.png")),
                &buffer,
                width as u32,
                height as u32,
            )
            .unwrap();
            let (_, buffer) = paint(&messages, "RECENT MESSAGES", 0, graphite);
            write_present_png(
                &dir.join(format!("{chrome}-recent-messages.png")),
                &buffer,
                width as u32,
                height as u32,
            )
            .unwrap();
            let (w, h) = (900, 120);
            let mut pane = vec![crate::raster::pack_argb(255, theme.default_bg); w * h];
            let fill = [0x5b, 0x9b, 0xff];
            paint_bell_toast_for_style(
                &font,
                mux::ChromeGeom {
                    graphite,
                    scale_milli: 1_000,
                },
                &theme,
                " Save failed — use Save current space to retry ",
                &mut pane,
                w,
                0,
                0,
                w,
                h,
                fill,
                contrast_ink(fill),
            );
            write_present_png(
                &dir.join(format!("{chrome}-error-toast.png")),
                &pane,
                w as u32,
                h as u32,
            )
            .unwrap();
        }
    }

    #[test]
    fn settings_pages_are_fixed_size_and_other_pages_fit_content() {
        assert!(panel(Page::Layout, Some(LayoutMode::Bars)).fixed_size());
        assert!(panel(Page::Settings, None).fixed_size());
        assert!(!panel(Page::Team, None).fixed_size());
        assert!(!panel(Page::Maintenance, None).fixed_size());
        let mut editing = panel(Page::Settings, None);
        editing.input = Some(Input {
            label: "Role".into(),
            value: String::new(),
            select_all: false,
            choice: Choice::None,
        });
        assert!(!editing.fixed_size(), "a text field keeps its own prompt");
    }

    #[test]
    fn choosing_a_layout_writes_the_layout_key_and_keeps_the_file() {
        let dir = std::env::temp_dir().join(format!("prism-layout-setting-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();
        let path = dir.join("config.toml");
        std::fs::write(
            &path,
            "# my settings\nchrome_style = \"graphite\"\nbar_color = \"moss\"\n",
        )
        .unwrap();
        save_layout(&path, LayoutMode::Sidebar).unwrap();
        let raw = std::fs::read_to_string(&path).unwrap();
        assert!(raw.contains("# my settings"), "{raw}");
        assert!(raw.contains("layout = \"sidebar\""), "{raw}");
        let loaded = config::load(&path).unwrap();
        assert_eq!(loaded.layout(), LayoutMode::Sidebar);
        assert_eq!(loaded.bar_color, Some(config::BarColor::Moss));
        save_layout(&path, LayoutMode::Bars).unwrap();
        assert_eq!(config::load(&path).unwrap().layout(), LayoutMode::Bars);
        let _ = std::fs::remove_dir_all(&dir);
    }

    /// The panel goes through the same Graphite palette painter as the app.
    /// Settings, layout, and messages share one card; every option row is a
    /// pointer target (the hand cursor).
    #[test]
    fn layout_panel_paints_at_the_settings_size_with_pointer_rows() {
        let Ok(font) = FontMetrics::load(14.0) else {
            return;
        };
        let chrome = mux::ChromeGeom {
            graphite: true,
            scale_milli: 1_000,
        };
        let (width, height) = (1200, 800);
        let paint = |panel: &Panel, variant: theme::ThemeVariant| {
            let rows: Vec<PaletteRow> = panel
                .rows
                .iter()
                .map(|r| PaletteRow::plain(r.label.clone(), r.detail.clone(), String::new()))
                .collect();
            let header = match panel.page {
                Page::Layout => "LAYOUT",
                _ => "SPACES SETTINGS",
            };
            let sections = [PaletteSection {
                header,
                subtitle: "",
                rows: &rows,
            }];
            let frame = PaletteFrame {
                layout_mode: PaletteLayoutMode::FixedSize,
                query: None,
                query_focused: false,
                chips: None,
                sections: &sections,
                selected: 1,
                scroll: 0,
                detail: None,
                footer: "Enter select · Esc close · ↑↓ move",
            };
            let mut buffer = vec![crate::raster::pack_argb(255, [32, 36, 44]); width * height];
            let layout = graphite_overlays::palette(
                &font,
                crate::graphite::tokens(variant),
                chrome,
                [0x5b, 0x9b, 0xff],
                &frame,
                OverlaySurface::default(),
                &mut buffer,
                width,
                height,
                None,
                None,
            )
            .expect("layout panel paints");
            (layout, buffer)
        };
        let layout_page = panel(Page::Layout, Some(LayoutMode::Bars));
        let settings_page = panel(Page::Settings, Some(LayoutMode::Bars));
        let messages_page = panel(
            Page::Messages(vec![("Queued".into(), "agent · just now".into())]),
            None,
        );
        let (layout_card, _) = paint(&layout_page, theme::ThemeVariant::Dark);
        let (settings_card, _) = paint(&settings_page, theme::ThemeVariant::Dark);
        let (messages_card, _) = paint(&messages_page, theme::ThemeVariant::Dark);
        let card = (
            layout_card.panel_x,
            layout_card.panel_y,
            layout_card.panel_w,
            layout_card.panel_h,
        );
        assert_eq!(
            (
                settings_card.panel_x,
                settings_card.panel_y,
                settings_card.panel_w,
                settings_card.panel_h
            ),
            card,
            "settings must keep the layout card"
        );
        assert_eq!(
            (
                messages_card.panel_x,
                messages_card.panel_y,
                messages_card.panel_w,
                messages_card.panel_h
            ),
            card,
            "messages must keep the layout card"
        );
        let small = layout_card;
        // Pointing at each option hits that row, and a context-menu row
        // shows the pointing hand.
        for row in 0..2 {
            let laid = small
                .rows
                .iter()
                .find(|laid| laid.global == row)
                .expect("option row is laid out");
            let x = small.panel_x + small.panel_w / 2;
            let hit = crate::raster::palette_hit(&small, x, laid.y + 1);
            assert_eq!(hit, Some(row));
            let hover = hit.map(HoverTarget::ContextMenuRow);
            assert_eq!(
                cursor_for_hover(hover, false, false, false, None, false),
                CursorIcon::Pointer
            );
        }
        let Some(dir) = std::env::var_os("PRISMATTYC_DUMP_LAYOUT_SETTING") else {
            return;
        };
        let dir = std::path::PathBuf::from(dir);
        std::fs::create_dir_all(&dir).unwrap();
        for (panel, variant, name) in [
            (
                &layout_page,
                theme::ThemeVariant::Dark,
                "graphite-layout-dark.png",
            ),
            (
                &layout_page,
                theme::ThemeVariant::Light,
                "graphite-layout-light.png",
            ),
            (
                &settings_page,
                theme::ThemeVariant::Dark,
                "graphite-settings-layout-dark.png",
            ),
        ] {
            let (_, buffer) = paint(panel, variant);
            write_present_png(&dir.join(name), &buffer, width as u32, height as u32).unwrap();
        }
    }
}

#[cfg(test)]
mod resize_tests {
    use super::*;

    #[test]
    fn result_text_rewraps_at_new_width_and_keeps_the_back_action_selected() {
        let mut panel = Panel {
            space: "demo".into(),
            maintenance: true,
            owner: None,
            details: None,
            page: Page::Text(
                "Installed host: 0.3.45\nRunning daemon: 0.3.44 with a long explanation about the active version"
                    .into(),
            ),
            rows: vec![],
            input: None,
            submitted: None,
            pending: None,
            update_action: None,
            scroll: 0,
            columns: 80,
            chrome_layout: None,
            server_running: true,
            stop_armed: false,
        };
        panel.rebuild();
        let back = panel
            .rows
            .iter()
            .position(|row| matches!(row.choice, Choice::Maintenance))
            .expect("back action exists");
        let selected = panel.selection_of(back).expect("back action is focusable");
        assert!(panel
            .rows
            .iter()
            .any(|row| space_rail::name_cells(&row.label) > 24));

        let (selected, confirm) = update_columns(&mut panel, 24, Some(selected), Some(selected));

        let selected = selected.expect("selection remains present");
        let row = panel.row_at(selected).expect("selection is on a row");
        assert!(matches!(panel.rows[row].choice, Choice::Maintenance));
        assert_eq!(confirm, Some(selected));
        assert!(panel
            .rows
            .iter()
            .filter(|row| matches!(row.choice, Choice::None))
            .all(|row| space_rail::name_cells(&row.label) <= 24));
    }

    #[test]
    fn restart_now_selects_the_full_update_row_not_its_wrapped_description() {
        let mut panel = Panel {
            space: "demo".into(),
            maintenance: true,
            owner: None,
            details: None,
            page: Page::Maintenance,
            rows: vec![],
            input: None,
            submitted: None,
            pending: None,
            update_action: None,
            scroll: 0,
            columns: 60,
            chrome_layout: None,
            server_running: true,
            stop_armed: false,
        };
        panel.rebuild();
        let full = full_update_row(&panel).expect("the full update row exists");
        let row = &panel.rows[full];
        assert_eq!(row.label, "Update and restart all components");
        assert!(matches!(
            row.choice,
            Choice::FullUpdate(update_flow::Action::Start)
        ));
        // At this width the description sits on the next row, in the
        // description column, which is inert and never takes focus.
        let next = &panel.rows[full + 1];
        assert!(next.detail.starts_with("Review running sessions"));
        assert!(matches!(next.choice, Choice::None));
        assert!(!next.kind.focusable());
    }
}

// cargo-mutants 27.1 does not recognize nested cfg(all(test, ...)).
// Keep cfg(test) separate so mutation targets exclude the test fixture.
#[cfg(test)]
#[cfg(target_os = "linux")]
#[path = "space_panel_input_tests.rs"]
mod input_tests;

#[cfg(all(test, target_os = "linux"))]
mod pt68_palette_width_tests {
    use super::*;
    use winit::platform::x11::EventLoopBuilderExtX11;

    const TEST_NAME: &str =
        "space_panel::pt68_palette_width_tests::palette_width_counts_horizontal_inset_once";
    const WIDTH: u32 = 1000;
    const HEIGHT: u32 = 700;

    fn cells(text: &str) -> usize {
        text.chars()
            .map(|ch| prismattyc_core::char_display_width(ch).max(1))
            .sum()
    }

    fn row_cells(row: &PaletteRow) -> usize {
        let mut width = cells(&row.name);
        if !row.full_width {
            if !row.describe.is_empty() {
                width = width.saturating_add(2 + cells(&row.describe));
            }
            if !row.chord_label.is_empty() {
                width = width.saturating_add(2 + cells(&row.chord_label));
            }
        }
        width
    }

    #[test]
    fn palette_width_counts_horizontal_inset_once() {
        if std::env::var_os("PRISMATTYC_RENDER_TEST_CHILD").is_none() {
            render_window_tests::run_in_private_display(TEST_NAME);
            return;
        }
        let event_loop = EventLoop::<UserAction>::with_user_event()
            .with_x11()
            .with_any_thread(true)
            .build()
            .unwrap();
        let cli = Cli::parse(["--no-splash", "/bin/cat"].into_iter().map(String::from)).unwrap();
        let config = config::ConfigFile {
            chrome_style: Some(config::ChromeStyle::Graphite),
            ..config::ConfigFile::default()
        };
        let app = App::new(cli, config, None, event_loop.create_proxy()).unwrap();
        let proof_out = std::env::var_os("PRISMATTYC_PT68_PROOF_DIR").map(PathBuf::from);
        let source_sha = std::env::var("PRISMATTYC_PROOF_SOURCE_SHA").ok();
        if proof_out.is_some() {
            assert!(
                source_sha.is_some(),
                "proof output requires an exact source SHA"
            );
        }
        let mut proof = Proof {
            app,
            proof_out,
            source_sha,
            window: None,
            done: false,
        };
        event_loop.run_app(&mut proof).unwrap();
        assert!(proof.done, "palette width proof did not finish");
        std::fs::write(
            std::env::var_os("PRISMATTYC_RENDER_TEST_RESULT").unwrap(),
            b"complete",
        )
        .unwrap();
    }

    struct Proof {
        app: App,
        proof_out: Option<PathBuf>,
        source_sha: Option<String>,
        window: Option<WindowId>,
        done: bool,
    }

    impl ApplicationHandler<UserAction> for Proof {
        fn resumed(&mut self, event_loop: &ActiveEventLoop) {
            let id = self.app.open_window(event_loop, false).unwrap();
            self.window = Some(id);
            let _ = self
                .app
                .windows
                .get(&id)
                .unwrap()
                .window
                .request_inner_size(PhysicalSize::new(WIDTH, HEIGHT));
            event_loop.set_control_flow(ControlFlow::WaitUntil(
                Instant::now() + Duration::from_secs(5),
            ));
        }

        fn window_event(&mut self, event_loop: &ActiveEventLoop, id: WindowId, event: WindowEvent) {
            let resized = match &event {
                WindowEvent::Resized(size) => Some(*size),
                _ => None,
            };
            self.app.window_event(event_loop, id, event);
            let Some(size) = resized.filter(|size| size.width == WIDTH && size.height == HEIGHT)
            else {
                return;
            };
            let host = self.app.windows.get_mut(&id).unwrap();
            let mut palette = Palette::default();
            palette.query = "preset_single".into();
            palette.show_graphite = true;
            let view = palette.view(&host.keymap);
            let rows: Vec<_> = view.recent.iter().chain(&view.matches).collect();
            assert!(!rows.is_empty(), "palette query returns rows");
            let (selected, longest, longest_width) = rows
                .iter()
                .enumerate()
                .map(|(index, row)| (index, row, row_cells(row)))
                .max_by_key(|(_, _, width)| *width)
                .unwrap();
            let longest_name = longest.name.clone();
            palette.selected = selected;
            let query = palette.query.clone();
            host.palette = Some(palette);
            host.dirty = true;
            App::paint(host).unwrap();

            let layout = host.palette_layout.as_ref().expect("palette was painted");
            let panel_width_cells = layout.geom.width_cells;
            let panel_width_px = layout.panel_w;
            let inset_cells = layout.geom.inset_cells;
            let visible_rows: Vec<String> = layout
                .rows
                .iter()
                .filter_map(|row| {
                    view.row(row.global)
                        .map(|palette_row| palette_row.name.clone())
                })
                .collect();
            assert!(
                visible_rows.contains(&longest_name),
                "longest row is visible"
            );

            let sections = [
                PaletteSection {
                    header: "RECENT",
                    subtitle: "",
                    rows: &view.recent,
                },
                PaletteSection {
                    header: "MATCHES",
                    subtitle: &query,
                    rows: &view.matches,
                },
            ];
            let header_width = sections
                .iter()
                .map(|section| cells(section.header) + cells(section.subtitle) + 2)
                .max()
                .unwrap();
            let footer_width = cells("Enter run · Esc close · ↑↓/wheel move · C-←/→ filter");
            let content_width = longest_width
                .max(header_width)
                .max(cells(&query) + 10)
                .max(footer_width)
                .max(20);
            let screen_width = (size.width as usize / host.font.cell_w)
                .saturating_sub(4)
                .max(20);
            assert!(content_width + inset_cells * 2 < screen_width);
            let expected_width_cells = content_width + inset_cells * 2;
            assert_eq!(panel_width_cells, expected_width_cells);

            if let Some(out) = &self.proof_out {
                std::fs::create_dir_all(out).unwrap();
                let mut pixels = vec![0; size.width as usize * size.height as usize];
                rasterize_frame(host, &mut pixels, size.width, size.height, false);
                write_present_png(&out.join("palette.png"), &pixels, size.width, size.height)
                    .unwrap();
                let result = serde_json::json!({
                    "fixture_result": "PASS",
                    "source_sha": self.source_sha,
                    "physical_window_width_px": size.width,
                    "physical_window_height_px": size.height,
                    "terminal_columns": host.mux.cols(),
                    "panel_width_px": panel_width_px,
                    "panel_width_cells": panel_width_cells,
                    "horizontal_inset_cells": inset_cells,
                    "longest_visible_row": longest_name,
                    "longest_row_content_cells": longest_width,
                    "expected_panel_width_cells": expected_width_cells,
                    "visible_rows": visible_rows,
                    "selected_row": selected,
                    "frame": "palette.png",
                });
                std::fs::write(
                    out.join("FIXTURE_RESULT"),
                    serde_json::to_vec_pretty(&result).unwrap(),
                )
                .unwrap();
            }
            self.done = true;
            event_loop.exit();
        }
    }
}
