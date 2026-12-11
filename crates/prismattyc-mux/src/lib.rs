//! Session, window, pane, and layout management for Prismattyc (Phase 2 / 2A).
//!
//! Architecture: `docs/architecture.md`; mux domain contract: mux architecture.
//!
//! This crate owns mux topology and the optional long-lived server runtime.
//! Focus and active-tab selection remain **per-client** ([`ClientView`]); the
//! server runtime owns PTYs/emulators without becoming a second compositor.

// `print!` and `println!` in this crate go through `cli_output`, so `pmux`
// can stop quietly when the reader of its output goes away. Unit tests keep
// std's macros, whose output the test harness captures.
#[cfg(not(test))]
macro_rules! print {
    ($($arg:tt)*) => {
        $crate::cli_output::print(format_args!($($arg)*))
    };
}
#[cfg(not(test))]
macro_rules! println {
    () => {
        $crate::cli_output::print(format_args!("\n"))
    };
    ($($arg:tt)*) => {
        $crate::cli_output::print(format_args!("{}\n", format_args!($($arg)*)))
    };
}

pub mod activity;
pub mod activity_config;
pub mod activity_webhook;
pub mod attach_focus;
mod attach_scan;
pub mod attach_tabs;
mod attention;
pub mod child_deadline;
pub mod cli_output;
pub mod compat;
pub mod component_restart;
pub mod config;
mod control;
pub mod crash_record;
pub mod daemon_lock;
pub mod daemon_log;
pub mod default_space;
pub mod dir_list;
mod domain;
pub mod executable;
pub mod fd_budget;
mod float_record;
mod geometry;
pub mod handoff;
pub mod host_register;
pub mod host_render_status;
pub mod host_tabs;
pub mod host_theme;
mod ids;
mod image_paste;
mod inject_submit;
pub mod keys_config;
mod layout;
mod layout_file;
mod live;
pub mod login;
#[cfg(all(target_os = "linux", feature = "logind"))]
pub mod logind_inhibit;
pub mod mail_liveness;
pub mod mailbox;
mod pane_log;
mod pane_log_persist;
pub mod pane_stream;
mod process_lock;
pub mod procinfo;
pub mod program_resume;
pub mod resume_report;
mod rlimit;
#[cfg(unix)]
pub use rlimit::raise_nofile_limit;
pub mod prompt_idle;
pub mod pty_holder;
pub mod pty_holder_frame;
pub mod release_update;
pub mod remote_catalog;
mod remote_size;
#[cfg(windows)]
pub mod session_end;
pub mod session_name;
pub mod shutdown_signals;
pub mod space_autosave;
pub mod space_team;
pub mod space_template;
#[cfg(unix)]
pub mod standby;
pub mod supervisor;
pub mod team_attention;
pub mod uninstall;
pub mod update;
pub mod update_fault;
pub mod update_record;
pub mod walkthrough;
pub mod workspace;
pub mod workspace_snapshots;

pub use attach_scan::{
    attach_targets_session, classify_attach, parse_attach_client, scan_attach_clients,
    AttachClient, AttachKind,
};
pub use control::{
    classify_control_request_id, default_socket_path, diagnose_runtime_dir_miss,
    diagnose_runtime_dir_miss_from_env, live_pmux_sockets_in, next_stale_skip,
    parse_hive_cell_address, probe_socket_liveness, rle_style_runs, systemd_user_runtime_dir,
    ArrangementWire, AxisWire, ColorWire, ControlError, ControlErrorCode, ControlIdMatch,
    ControlPlane, ControlRequest, ControlResponse, ControlResponseBody, ControlResponseData,
    ControlServer, CursorShapeWire, Event, EventBatch, EventEnvelope, EventFilter, LayoutSnapshot,
    MailAttentionState, MailInjectDiagnostic, MailInjectOutcome, MailWake, MutationAck,
    OverlayKind, OverlayRun, PaneContent, PaneEvent, PaneGeometry, PaneInputLedger, PaneInspection,
    PaneLogFrame, PaneOverlay, PaneSnapshot, PaneStyled, PaneWriteSubmit, RuntimeDirMiss,
    SessionSnapshot, ShutdownTrigger, Snapshot, SocketLiveness, SpawnSpec, StyleRun, WindowBounds,
    WindowSnapshot, CONTROL_STALE_SKIP_MAX, MAIL_ATTENTION_CELL, MAIL_INJECT_DIRTY_IDLE_MS,
    MAIL_INJECT_INPUT_IDLE_MS, MAIL_INJECT_NUDGE_DELAY_MS, MAIL_INJECT_PAYLOAD,
    MAX_PANE_STATE_BYTES, PMUX_MAIL_NOTIFICATION, PROTOCOL_VERSION,
};
pub use image_paste::{
    clipboard_image_file_with, clipboard_image_to_png, clipboard_image_to_png_with,
    encode_rgba_png, expand_empty_bracketed_paste, expand_empty_paste, image_path_from_uri_list,
    is_empty_bracketed_or_blank, is_empty_bracketed_paste, parse_file_uri_list, paste_dir,
    paste_reference, write_paste_png, write_paste_png_in,
};
pub use inject_submit::{
    classify_agent_argv0, classify_cmdline, detect_inject_agent, inject_agent_slug, inject_writes,
    pid_in_tree, InjectAgent, CURSOR_SUBMIT,
};
pub use live::PaneExit;

pub use config::{
    load_mux_section, merge_mux_section, mux_unknown_key_warnings, prism_config_path,
    render_mux_section, resolve_attach_on_new, resolve_mux_target, resolve_remote_size,
    resolve_space_open_runs_commands, transact_config, write_config_atomic, write_file_atomic,
    ConfigCommit, MuxKeyKind, MuxKeySpec, MuxSection, SpaceOpenRunsCommands, MUX_KEYS,
};
pub use domain::{
    validate_label, ClientView, Domain, DomainError, Pane, Session, Window, LABEL_MAX,
};
pub use float_record::{float_panes_path, load_floats, save_floats, SavedFloat, SavedFloats};
pub use geometry::{
    apply_arrangement, even_horizontal_row, even_two_row_grid, even_vertical_column,
    layout_to_rects, main_horizontal, main_vertical, rects_with_float, subtree_min_cols,
    subtree_min_rows, suggested_focus_after_close, try_subtree_min_cols, try_subtree_min_rows,
    Arrangement, CellRect, GeometryError, DEFAULT_MIN_COLS, DEFAULT_MIN_ROWS,
};
pub use host_register::{
    attach_pty_fallback, confirm_seat_route, host_ack_path_from_socket, host_pane_nested,
    host_pid_path_from_socket, live_host_pid, register_host_pid, route_seat_to_host,
    seat_ownership, should_host_route_seat, touch_host_ack, unregister_host_pid, wait_host_ack,
    SeatOwnership,
};
pub use ids::{ClientId, PaneId, SessionId, WindowId};
pub use layout::{Axis, PaneLayout, Split};
pub use layout_file::{
    clamp_ratio, from_sessions, from_snapshot, from_snapshot_with, layout_path, layouts_dir,
    list_layouts, list_spaces, listed_space_sessions, load_layout, load_space, new_space_id, plan,
    remove_layout, remove_space, rename_space, reorder_spaces, save_layout, save_space,
    space_active_session, space_add_session, space_bind_agent, space_remove_session,
    space_sessions_in_tab_order, spaces_daemon_identity_path, spaces_dir, spaces_dir_for_socket,
    spaces_socket_identity, stub_space_session, valid_space_id, validate_layout_name, CwdSource,
    LayoutListEntry, NodeRef, SavedLayout, SavedNode, SavedSpace, SavedSpaceSession, SavedSpaceTab,
    SavedWindow, SpaceListEntry, SplitOp, OWNED_SPACE_VERSION, SAVED_LAYOUT_VERSION,
    SAVED_SPACE_VERSION,
};
pub use live::{PMUX_SOCKET, PRISMATTYC_PANE_ID};
pub use mail_liveness::{
    agent_transport_error, daemon_exit_report, drive_mail_watch, is_daemon_exit_report,
    judge_mail_wait, observation_from_reply, present_mail_watch, transport_link_lost,
    ConnectedRole, DaemonPresence, MailClock, MailObservation, MailVerdict, MailWatchPresented,
    ManualClock, SystemClock, MAIL_WATCH_GRACE, MAIL_WATCH_SLICE,
};
pub use pane_log::PaneFramePolicy;
pub use pane_log_persist::resolve_pane_log_path;
pub use remote_size::{
    disconnect_decision, record_host_chosen, remember_host_size, remote_size_chip, resize_decision,
    ClientRole, RemoteSizePolicy, SizeOwner, SizeOwnerKind, Viewport,
};
pub use uninstall::run_uninstall;
pub use update::run_update;

pub mod local_socket;

#[cfg(any(target_os = "macos", all(test, unix)))]
pub(crate) mod path_shim;
pub mod platform;
pub mod plugins;
pub mod private_fs;
