//! Versioned local control plane for Prismattyc's in-process mux (PRD §2.8.7).
//!
//! The wire format is one bounded JSON object per line. Each connection owns a
//! monotonically increasing request-id space. State-changing requests append to
//! one domain-wide sequence so clients can take a snapshot and replay ordered
//! events, or explicitly resnapshot when the bounded replay window has a gap.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::fmt;
use std::fs;
use std::io::{self, BufRead, BufReader, Write};

use crate::local_socket::{UnixListener, UnixStream};
#[cfg(unix)]
use std::os::unix::fs::{FileTypeExt, MetadataExt, PermissionsExt};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, Mutex};
use std::thread;
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

use prismattyc_emulator::EmulatorStateV1;
use serde::{Deserialize, Serialize};

use crate::live::{LiveRuntime, LiveWriteError};
use crate::pane_log::{CatchUp, PaneLogWatch};
pub use crate::pane_log::{PaneEvent, PaneLogFrame};
use crate::pane_log_persist::{
    read_persist, write_persist, EmulatorStateCodec, PendingPane, PersistFile, PersistWorker,
    ScreenCodec, PERSIST_CADENCE,
};
use crate::remote_size::{
    disconnect_decision, record_host_chosen, resize_decision, ClientRole, RemoteSizePolicy,
    SizeOwner, SizeOwnerKind, Viewport,
};
use crate::supervisor::{read_operator_lease, SupervisorSink};
use crate::{
    apply_arrangement, layout_to_rects, Arrangement, Axis, CellRect, ClientId, Domain, DomainError,
    GeometryError, PaneId, PaneLayout, SessionId, WindowId, DEFAULT_MIN_COLS, DEFAULT_MIN_ROWS,
};

/// The control protocol's generation. Within a generation requests and
/// replies only grow, so clients and servers of different releases still
/// connect; a request from another generation is refused. See [`crate::compat`].
/// The `test-next-generation` feature (never in a release) builds one ahead,
/// to prove updating a server of this generation.
pub const PROTOCOL_VERSION: u16 = if cfg!(feature = "test-next-generation") {
    2
} else {
    1
};
const DEFAULT_EVENT_CAPACITY: usize = 1024;
const MAX_EVENT_CAPACITY: usize = 4096;
const MAX_EVENT_BATCH: usize = 256;
pub(crate) const MAX_REQUEST_BYTES: usize = 1024 * 1024;
/// Holds a plug-in frame at its largest: base64 of `MAX_FRAME_BYTES` plus the envelope.
pub(crate) const MAX_RESPONSE_BYTES: usize = 9 * 1024 * 1024;
const _: () = assert!(
    pmux_plugin_api::MAX_FRAME_BYTES.div_ceil(3) * 4 + 64 * 1024 <= MAX_RESPONSE_BYTES,
    "a plug-in frame must fit one control response"
);
/// Pane-state recovery is streamed in bounded response frames.
const PANE_STATE_CHUNK_BYTES: usize = 128 * 1024;
pub const MAX_PANE_STATE_BYTES: usize = 256 * 1024 * 1024;
mod event_stream;
mod pane_stream;
mod pane_write;
pub use event_stream::{EventFilter, PaneInspection};
use event_stream::{EventHistoryEntry, EventWatch, HistoryEvent};
pub use pane_write::PaneWriteSubmit;

const MAX_SPAWN_BYTES: usize = 64 * 1024;
/// One thread and two descriptors each. Every agent's mail watcher and every
/// attached window holds one, so a busy desktop passed 64. pmuxd raises its
/// open-file limit to 8192 at start, which leaves room for panes.
const MAX_CLIENTS: usize = 256;
const IO_TIMEOUT: Duration = Duration::from_millis(500);

/// Wire-safe split orientation.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum AxisWire {
    Horizontal,
    Vertical,
}

impl From<AxisWire> for Axis {
    fn from(axis: AxisWire) -> Self {
        match axis {
            AxisWire::Horizontal => Self::Horizontal,
            AxisWire::Vertical => Self::Vertical,
        }
    }
}

impl From<Axis> for AxisWire {
    fn from(axis: Axis) -> Self {
        match axis {
            Axis::Horizontal => Self::Horizontal,
            Axis::Vertical => Self::Vertical,
        }
    }
}

/// Wire-safe named arrangement.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum ArrangementWire {
    #[serde(rename = "main-vertical")]
    MainVertical,
    #[serde(rename = "main-horizontal")]
    MainHorizontal,
    #[serde(rename = "even-h")]
    EvenH,
    #[serde(rename = "even-v")]
    EvenV,
    #[serde(rename = "grid")]
    Grid,
}

impl ArrangementWire {
    pub fn parse_name(name: &str) -> Option<Self> {
        match name {
            "main-vertical" => Some(Self::MainVertical),
            "main-horizontal" => Some(Self::MainHorizontal),
            "even-h" => Some(Self::EvenH),
            "even-v" => Some(Self::EvenV),
            "grid" => Some(Self::Grid),
            _ => None,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::MainVertical => "main-vertical",
            Self::MainHorizontal => "main-horizontal",
            Self::EvenH => "even-h",
            Self::EvenV => "even-v",
            Self::Grid => "grid",
        }
    }

    pub const ALL: [Self; 5] = [
        Self::EvenH,
        Self::EvenV,
        Self::Grid,
        Self::MainVertical,
        Self::MainHorizontal,
    ];
}

impl From<ArrangementWire> for Arrangement {
    fn from(kind: ArrangementWire) -> Self {
        match kind {
            ArrangementWire::MainVertical => Self::MainVertical,
            ArrangementWire::MainHorizontal => Self::MainHorizontal,
            ArrangementWire::EvenH => Self::EvenHorizontal,
            ArrangementWire::EvenV => Self::EvenVertical,
            ArrangementWire::Grid => Self::Grid,
        }
    }
}

/// Structured child launch metadata. There is intentionally no shell-command field.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct SpawnSpec {
    pub program: String,
    #[serde(default)]
    pub argv: Vec<String>,
    pub cwd: Option<PathBuf>,
    #[serde(default)]
    pub env: BTreeMap<String, String>,
}

impl SpawnSpec {
    fn validate(&self) -> Result<(), ControlError> {
        if self.program.trim().is_empty() || self.program.contains('\0') {
            return Err(ControlError::new(
                ControlErrorCode::InvalidRequest,
                "spawn program must be non-empty and contain no NUL",
            ));
        }
        if self.argv.len() > 4096
            || self
                .argv
                .iter()
                .any(|arg| arg.len() > 64 * 1024 || arg.contains('\0'))
        {
            return Err(ControlError::new(
                ControlErrorCode::InvalidRequest,
                "spawn argv exceeds limits or contains NUL",
            ));
        }
        if self.cwd.as_ref().is_some_and(|cwd| !cwd.is_absolute()) {
            return Err(ControlError::new(
                ControlErrorCode::InvalidRequest,
                "spawn cwd must be absolute",
            ));
        }
        if self.cwd.as_ref().is_some_and(|cwd| {
            cwd.to_str().is_none() || cwd.as_os_str().as_encoded_bytes().contains(&0)
        }) {
            return Err(ControlError::new(
                ControlErrorCode::InvalidRequest,
                "spawn cwd must be UTF-8 and contain no NUL",
            ));
        }
        if self.env.len() > 4096
            || self.env.iter().any(|(key, value)| {
                key.is_empty()
                    || key.contains('=')
                    || key.contains('\0')
                    || value.contains('\0')
                    || key.len() > 64 * 1024
                    || value.len() > 64 * 1024
            })
        {
            return Err(ControlError::new(
                ControlErrorCode::InvalidRequest,
                "spawn env exceeds limits or contains an invalid key/value",
            ));
        }
        let total_bytes = self
            .argv
            .iter()
            .map(String::len)
            .chain(
                self.env
                    .iter()
                    .flat_map(|(key, value)| [key.len(), value.len()]),
            )
            .chain(
                self.cwd
                    .as_ref()
                    .map(|cwd| cwd.as_os_str().as_encoded_bytes().len()),
            )
            .fold(self.program.len(), usize::saturating_add);
        if total_bytes > MAX_SPAWN_BYTES {
            return Err(ControlError::new(
                ControlErrorCode::InvalidRequest,
                format!("structured spawn data exceeds {MAX_SPAWN_BYTES} bytes"),
            ));
        }
        Ok(())
    }
}

/// One attach client's last reported window size plus optional cell pixels.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
struct ClientViewport {
    cols: u32,
    rows: u32,
    cell_width_px: Option<u32>,
    cell_height_px: Option<u32>,
}

impl From<ClientViewport> for Viewport {
    fn from(view: ClientViewport) -> Self {
        Self {
            cols: view.cols,
            rows: view.rows,
            cell_width_px: view.cell_width_px,
            cell_height_px: view.cell_height_px,
        }
    }
}

impl From<Viewport> for ClientViewport {
    fn from(view: Viewport) -> Self {
        Self {
            cols: view.cols,
            rows: view.rows,
            cell_width_px: view.cell_width_px,
            cell_height_px: view.cell_height_px,
        }
    }
}

/// Authoritative cell bounds for one window.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct WindowBounds {
    pub window_id: u64,
    pub cols: u32,
    pub rows: u32,
}

/// Wake honesty for `pane.mail` (ADR-0039). Stored, not computed here.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailWake {
    Unarmed,
    Armed,
    DeferredFocused,
    DeferredBusy,
    Rung,
    Stuck,
    Exhausted,
    McpDead,
}

/// Sticky mail attention for one pane. Depth>0 lights `pane.mail`.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailAttentionState {
    pub pane_id: u64,
    pub cell: String,
    pub gen: u64,
    pub queue_rev: u64,
    pub depth: u32,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub wake: Option<MailWake>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bound_pid: Option<u32>,
}

/// Hive cell address for `MailAttentionSet`.
///
/// Accepts lossless `1b@1` / `12@1` or padded `cell:<32 hex>@<generation>`.
/// Labels such as `cli` are not addresses and must not be stored: Clear peeks
/// this string, and Hive rejects anything that is not an address.
pub fn parse_hive_cell_address(raw: &str) -> Result<String, String> {
    let raw = raw.trim();
    const MSG: &str = "mail cell must be a Hive address (1b@1 or cell:<32 hex digits>@generation)";
    if raw.is_empty() || raw.len() > 128 || raw.contains('\0') {
        return Err(MSG.to_string());
    }
    if let Some(rest) = raw.strip_prefix("cell:") {
        let Some((hex, gen)) = rest.rsplit_once('@') else {
            return Err(MSG.to_string());
        };
        if hex.len() != 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
            return Err(MSG.to_string());
        }
        if !valid_hive_generation(gen) {
            return Err(MSG.to_string());
        }
        return Ok(raw.to_string());
    }
    let Some((hex, gen)) = raw.rsplit_once('@') else {
        return Err(MSG.to_string());
    };
    if hex.is_empty() || hex.len() > 32 || !hex.bytes().all(|b| b.is_ascii_hexdigit()) {
        return Err(MSG.to_string());
    }
    if !valid_hive_generation(gen) {
        return Err(MSG.to_string());
    }
    Ok(raw.to_string())
}

fn valid_hive_generation(gen: &str) -> bool {
    !gen.is_empty()
        && gen.len() <= 20
        && gen.bytes().all(|b| b.is_ascii_digit())
        && gen.parse::<u64>().is_ok()
}

/// Exact inject text. Body is never written.
/// Submit bytes depend on the guest CLI ([`crate::inject_writes`]).
///
/// `HIVE_MAIL` and `SWITCHBOARD_MAIL` are retired.
pub const PMUX_MAIL_NOTIFICATION: &str = "PMUX_MAIL";
/// Default submit (Claude / Grok / unknown): text plus CR.
pub const MAIL_INJECT_PAYLOAD: &str = "PMUX_MAIL\r";
/// Sticky attention label for mux-native mail. `switchboard` is retired.
pub const MAIL_ATTENTION_CELL: &str = "mail";
/// Rolling window for the inject busy gate.
pub const MAIL_INJECT_QUIET_MS: u64 = 3_000;
/// PTY bytes inside [`MAIL_INJECT_QUIET_MS`] that count as busy.
/// Idle TUI spinner/clock ticks stay under this; streamed replies do not.
pub const MAIL_INJECT_BUSY_BYTES: usize = 8_192;
/// After a write that moved epoch, hide ordinary retries for this long.
pub const MAIL_INJECT_HIDE_MS: u64 = 60_000;
/// Verify a Wrote doorbell promptly, without waiting for the ordinary hide window.
pub const MAIL_INJECT_VERIFY_MS: u64 = 8_000;
/// Delay before a lit, unread mail attention retries its doorbell.
pub const MAIL_INJECT_NUDGE_DELAY_MS: u64 = 3_000;
/// Defer inject while a controller write landed inside this window.
pub const MAIL_INJECT_INPUT_IDLE_MS: u64 = 10_000;
/// Clear a leftover dirty composer after this long with no write and no output.
pub const MAIL_INJECT_DIRTY_IDLE_MS: u64 = 60_000;
/// A pane with output history counts as quiet after this long with no PTY
/// output. The idle trigger fires once per quiet episode; new
/// output re-arms it.
pub const PANE_IDLE_TRIGGER_MS: u64 = 60_000;
const ACTIVITY_STUCK_AFTER_MS: u64 = 5 * 60 * 1000;
const MAIL_INJECT_EPOCH_WAIT_MS: u64 = 250;
const MAIL_INJECT_EPOCH_SLICE_MS: u64 = 10;
const PROGRAM_STATUS_EVENT_INTERVAL: Duration = Duration::from_millis(250);

/// How long one read of seat panes' processes serves activity reads.
const ACTIVITY_PROCESS_TTL: Duration = Duration::from_secs(2);

/// One read of seat panes' processes and the panes it covered.
struct CachedPaneProcesses {
    at: Instant,
    roots: Vec<u32>,
    processes: Arc<crate::procinfo::PaneProcesses>,
}

fn activity_project_name(cwd: &Path) -> Option<String> {
    let root = cwd.ancestors().find(|path| path.join(".git").exists())?;
    let name = root.file_name()?.to_str()?;
    if name.is_empty() || name.len() > 128 || name.chars().any(char::is_control) {
        return None;
    }
    Some(name.to_owned())
}

fn activity_session_state(
    live: bool,
    foreground: crate::procinfo::TerminalForeground,
    last_output_at_ms: Option<u64>,
    observed_at_ms: u64,
) -> prismattyc_core::activity::ActivitySessionState {
    use crate::procinfo::TerminalForeground;
    use prismattyc_core::activity::ActivitySessionState;

    if !live {
        ActivitySessionState::Stopped
    } else if foreground == TerminalForeground::Shell {
        ActivitySessionState::Idle
    } else if foreground == TerminalForeground::Agent
        && last_output_at_ms
            .is_some_and(|at| observed_at_ms.saturating_sub(at) >= ACTIVITY_STUCK_AFTER_MS)
    {
        ActivitySessionState::Stuck
    } else if last_output_at_ms
        .is_some_and(|at| observed_at_ms.saturating_sub(at) < PANE_IDLE_TRIGGER_MS)
    {
        ActivitySessionState::Working
    } else {
        ActivitySessionState::Waiting
    }
}

fn program_status_view(
    record: &prismattyc_emulator::program_status::ProgramRecord,
) -> prismattyc_core::activity::ProgramStatusView {
    use prismattyc_emulator::program_status::{BlockKind, ProgramState};
    prismattyc_core::activity::ProgramStatusView {
        state: match record.state {
            ProgramState::Idle => "idle",
            ProgramState::Working => "working",
            ProgramState::Done => "done",
            ProgramState::Blocked => "blocked",
            ProgramState::Error => "error",
        }
        .into(),
        kind: record.kind.map(|kind| {
            match kind {
                BlockKind::Permission => "permission",
                BlockKind::Question => "question",
                BlockKind::Auth => "auth",
            }
            .into()
        }),
        progress: record.progress,
        app: record
            .app
            .as_deref()
            .and_then(prismattyc_core::activity::safe_program_status_text),
        title: record
            .title
            .as_deref()
            .and_then(prismattyc_core::activity::safe_program_status_text),
        msg: record
            .msg
            .as_deref()
            .and_then(prismattyc_core::activity::safe_program_status_text),
    }
}

fn program_status_update_allowed(last_update: Option<Instant>, now: Instant) -> bool {
    last_update.is_none_or(|last| now.duration_since(last) >= PROGRAM_STATUS_EVENT_INTERVAL)
}

#[cfg(test)]
mod program_status_text_tests {
    use super::program_status_update_allowed;
    use prismattyc_core::activity::safe_program_status_text;
    use std::time::{Duration, Instant};

    #[test]
    fn display_text_removes_controls_and_bidi_overrides() {
        assert_eq!(
            safe_program_status_text("build\u{202e} complete\u{1b}[31m"),
            Some("build complete[31m".into())
        );
        assert_eq!(safe_program_status_text("\u{200b}\n\t"), None);
    }

    #[test]
    fn one_thousand_changes_per_second_are_coalesced_to_four() {
        let start = Instant::now();
        let mut last_update = None;
        let mut updates = 0;
        for millis in 0..1000 {
            let now = start + Duration::from_millis(millis);
            if program_status_update_allowed(last_update, now) {
                updates += 1;
                last_update = Some(now);
            }
        }
        assert_eq!(updates, 4);
    }
}

/// Same-step inject result. Defer/skip is success, not an Error — the
/// caller must not count those as attempts.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum MailInjectOutcome {
    Wrote,
    Stuck,
    DeferredFocused,
    DeferredLease,
    DeferredBusy,
    DeferredDirty,
    DeferredTyping,
    /// The pane's foreground is not a known agent CLI (a plain shell):
    /// nothing was written. Attention stays lit. The nudge does not retry
    /// until an agent CLI is the foreground.
    DeferredNoAgent,
    DeferredHide,
    SkippedNoMail,
    SkippedExhausted,
    SkippedStuck,
    /// A verification found that the notice has left the composer.
    Submitted,
}

#[derive(Clone, Copy)]
struct MailInjectRecord {
    staged_notice: bool,
    queue_rev: u64,
    stuck: bool,
    hide_until_ms: u64,
    hide_revision: u64,
    writes: u32,
}

#[derive(Clone, Copy)]
struct MailNudge {
    queue_rev: u64,
    due_at_ms: u64,
    /// A post-write check. Only the current queue revision may retry.
    verification: bool,
}

/// How often a pane with no agent is checked again after inject stopped.
const MAIL_AGENT_POLL_MS: u64 = 5_000;
/// Unchanged deferred injects log again after this many repeats, with the count.
const MAIL_INJECT_LOG_REPEAT: u32 = 20;
/// Or after this long, whichever comes first.
const MAIL_INJECT_LOG_WINDOW_MS: u64 = 60_000;

#[derive(Clone, Copy)]
struct MailInjectLog {
    queue_rev: u64,
    outcome: MailInjectOutcome,
    suppressed: u32,
    logged_at_ms: u64,
}

/// Whether this attempt should be written to the daemon log.
///
/// Ordinary injects are quiet. An anomaly (stuck, or skipped because it is
/// stuck or exhausted) is logged, and an unchanged anomaly for the same pane
/// and queue revision stays quiet until it has repeated or the window has
/// passed. The next line then carries how many were skipped.
fn next_mail_inject_log(
    previous: Option<MailInjectLog>,
    queue_rev: u64,
    outcome: MailInjectOutcome,
    now: u64,
) -> (bool, u32, MailInjectLog) {
    let anomaly = matches!(
        outcome,
        MailInjectOutcome::Stuck
            | MailInjectOutcome::SkippedStuck
            | MailInjectOutcome::SkippedExhausted
    );
    if !anomaly {
        let state = previous.unwrap_or(MailInjectLog {
            queue_rev,
            outcome,
            suppressed: 0,
            logged_at_ms: now,
        });
        return (false, 0, state);
    }
    if let Some(previous) = previous {
        if previous.queue_rev == queue_rev && previous.outcome == outcome {
            let suppressed = previous.suppressed.saturating_add(1);
            let due = suppressed >= MAIL_INJECT_LOG_REPEAT
                || now.saturating_sub(previous.logged_at_ms) >= MAIL_INJECT_LOG_WINDOW_MS;
            if due {
                return (
                    true,
                    suppressed,
                    MailInjectLog {
                        queue_rev,
                        outcome,
                        suppressed: 0,
                        logged_at_ms: now,
                    },
                );
            }
            return (
                false,
                0,
                MailInjectLog {
                    suppressed,
                    ..previous
                },
            );
        }
    }
    (
        true,
        0,
        MailInjectLog {
            queue_rev,
            outcome,
            suppressed: 0,
            logged_at_ms: now,
        },
    )
}

/// Last mail doorbell attempt for operator diagnostics.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailInjectDiagnostic {
    pub agent: String,
    pub queue_rev: u64,
    pub outcome: MailInjectOutcome,
    pub nbytes: usize,
    pub at_ms: u64,
}

/// Per-pane inject-gate facts. `dirty_input` is derived.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneInputLedger {
    pub last_output_at_ms: Option<u64>,
    pub focused: bool,
    pub controller_id: Option<u64>,
    pub last_controller_write_at_ms: Option<u64>,
    pub last_write_ended_with_cr: bool,
    pub dirty_input: bool,
    /// Last `WritePane` (unix ms). Inject defers while this is recent.
    pub last_input_at_ms: Option<u64>,
}

pub(crate) fn now_unix_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|elapsed| u64::try_from(elapsed.as_millis()).unwrap_or(u64::MAX))
        .unwrap_or(0)
}

fn dirty_input_still_open(
    last_controller_write_at_ms: Option<u64>,
    last_write_ended_with_cr: bool,
    last_output_at_ms: Option<u64>,
    now: u64,
) -> bool {
    let Some(write_at) = last_controller_write_at_ms else {
        return false;
    };
    if last_write_ended_with_cr {
        return false;
    }
    let write_idle = now.saturating_sub(write_at) >= MAIL_INJECT_DIRTY_IDLE_MS;
    let output_idle = last_output_at_ms
        .map(|at| now.saturating_sub(at) >= MAIL_INJECT_DIRTY_IDLE_MS)
        .unwrap_or(true);
    !(write_idle && output_idle)
}

/// Versioned request envelope. Request IDs are monotonic per connection.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ControlRequest {
    Plugin {
        version: u16,
        request_id: u64,
        plugin_api: String,
        operation: crate::plugins::Request,
    },
    PublishActivity {
        version: u16,
        request_id: u64,
        event: crate::activity::ActivityInput,
    },
    ReadActivity {
        version: u16,
        request_id: u64,
        cursor: Option<crate::activity::ActivityCursor>,
        limit: usize,
    },
    ServerInfo {
        version: u16,
        request_id: u64,
    },
    /// The bootstrap question: the server's generation, release and features.
    /// Always framed as generation 1 and answered whatever the client's
    /// generation, so any client can learn which server it reached.
    Hello {
        version: u16,
        request_id: u64,
    },
    /// A pane's working directory, for the go-to-directory picker.
    PaneDirectory {
        version: u16,
        request_id: u64,
        pane_id: u64,
    },
    Ping {
        version: u16,
        request_id: u64,
    },
    Snapshot {
        version: u16,
        request_id: u64,
    },
    Events {
        version: u16,
        request_id: u64,
        after_sequence: u64,
        limit: Option<usize>,
    },
    SubscribeEvents {
        version: u16,
        request_id: u64,
        stream_version: u16,
        #[serde(default)]
        after_sequence: Option<u64>,
        #[serde(default)]
        filters: EventFilter,
        #[serde(default)]
        timeout_ms: u32,
    },
    InspectPane {
        version: u16,
        request_id: u64,
        pane_id: u64,
    },
    ListPanes {
        version: u16,
        request_id: u64,
        session_id: Option<u64>,
    },
    /// Stream pane-log frames on this connection. Served on the
    /// client thread like `MailWait`. `from_seq` is "I have through this
    /// seq". Older than the ring yields a snapshot then new events.
    SubscribePane {
        version: u16,
        request_id: u64,
        client_id: u64,
        pane_id: u64,
        from_seq: u64,
        /// Idle wait after catch-up. Zero returns catch-up and ends.
        #[serde(default)]
        timeout_ms: u32,
    },
    /// Open a binary pane stream on this connection (see `crate::pane_stream`).
    /// After a successful reply the connection carries only binary frames.
    OpenPaneStream {
        version: u16,
        request_id: u64,
        pane_id: u64,
        /// The last pane-log event the client has; 0 starts from a snapshot.
        from_seq: u64,
        cols: u16,
        rows: u16,
    },
    /// Stream a pane's complete emulator snapshot for a fresh host replica.
    ReadPaneState {
        version: u16,
        request_id: u64,
        client_id: u64,
        pane_id: u64,
    },
    Split {
        version: u16,
        request_id: u64,
        window_id: u64,
        target_pane_id: u64,
        axis: AxisWire,
        ratio: f64,
        spawn: SpawnSpec,
        /// When set, caller must hold the target pane controller lease.
        #[serde(default)]
        client_id: Option<u64>,
    },
    Close {
        version: u16,
        request_id: u64,
        window_id: u64,
        pane_id: u64,
        prior_focus_id: u64,
        /// When set, caller must hold the closed pane controller lease.
        #[serde(default)]
        client_id: Option<u64>,
    },
    Resize {
        version: u16,
        request_id: u64,
        window_id: u64,
        cols: u32,
        rows: u32,
        /// Viewer cell size in pixels. Omit to keep the pane's current size
        /// (nominal 10×20 at spawn). Attach sends outer `TIOCGWINSZ` / cols.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cell_width_px: Option<u32>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cell_height_px: Option<u32>,
        /// When set, this viewer's size is tracked so a smaller second
        /// attach cannot shrink a shared pane.
        #[serde(default)]
        client_id: Option<u64>,
        /// Apply this size even when the caller does not hold the lease
        /// (`C-\ z` / `pmux attach --fit`).
        #[serde(default)]
        fit: bool,
        /// True when this size is the desktop host window.
        #[serde(default)]
        host: bool,
    },
    SuggestFocus {
        version: u16,
        request_id: u64,
        window_id: u64,
        pane_id: u64,
        /// Advisory reason (`mail`). Never steals focus.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Operator reports the pane this client is looking at (ledger).
    ReportFocus {
        version: u16,
        request_id: u64,
        client_id: u64,
        window_id: u64,
        pane_id: u64,
    },
    /// Raise a validated agent-attention message without writing to the pane PTY.
    RaiseAttention {
        version: u16,
        request_id: u64,
        client_id: u64,
        pane_id: u64,
        message: String,
    },
    /// Inspect explicit attention requests without touching mailbox delivery.
    AttentionRequests {
        version: u16,
        request_id: u64,
        client_id: u64,
    },
    /// Resolve or snooze only the request that the operator inspected.
    UpdateAttention {
        version: u16,
        request_id: u64,
        client_id: u64,
        pane_id: u64,
        revision: u64,
        expected_space: String,
        expected_session: u64,
        action: crate::team_attention::AttentionAction,
    },
    /// Publish sticky mail attention for a pane.
    ///
    /// Registered client identity (controller leases). Not a cell token. Not a lease.
    /// Idempotent on `(pane_id, queue_rev)`. `depth == 0` clears.
    MailAttentionSet {
        version: u16,
        request_id: u64,
        client_id: u64,
        pane_id: u64,
        cell: String,
        gen: u64,
        queue_rev: u64,
        depth: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wake: Option<MailWake>,
        /// Adopted agent pid (ADR-0039 join key). Optional on the mux verb;
        /// the supervisor bridge maps pid to `pane_id`.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        bound_pid: Option<u32>,
    },
    /// Clear `pane.mail` attention for one pane (same as Set with depth=0).
    ///
    /// `queue_rev` is the ordering key: a stale rev must not erase a newer one.
    MailAttentionClear {
        version: u16,
        request_id: u64,
        client_id: u64,
        pane_id: u64,
        queue_rev: u64,
    },
    /// Gated doorbell inject. Writes only the fixed doorbell token
    /// ([`PMUX_MAIL_NOTIFICATION`]) plus guest submit bytes.
    /// Never TakeoverLease. Defer outcomes are Ok, not errors.
    InjectMail {
        version: u16,
        request_id: u64,
        client_id: u64,
        pane_id: u64,
        queue_rev: u64,
        /// Remaining attempts for this rev. Zero is exhausted.
        remaining_attempts: u32,
    },
    /// Bind an agent identity to this connection's client.
    ///
    /// Client-asserted, same trust model as the mailbox `hello`:
    /// acceptable while every client is a same-uid local agent. Repeat
    /// binds across connections are fine (reconnect-per-op clients);
    /// one client may rebind its own agent.
    MailHello {
        version: u16,
        request_id: u64,
        client_id: u64,
        agent: String,
    },
    /// Deliver a letter. `to` is an agent id or alias — never a
    /// seat. Unknown recipients still queue (FR-1). The sender identity
    /// is the connection's `MailHello` agent; there is no `from` field.
    MailSend {
        version: u16,
        request_id: u64,
        client_id: u64,
        to: String,
        summary: String,
        body: String,
    },
    /// Fetch this agent's uncommitted letters: open become held,
    /// already-held are re-listed (reconnect recovery).
    MailClaim {
        version: u16,
        request_id: u64,
        client_id: u64,
    },
    /// Acknowledge held letters: gone for good.
    MailCommit {
        version: u16,
        request_id: u64,
        client_id: u64,
        ids: Vec<String>,
    },
    /// Return held letters to open.
    MailRelease {
        version: u16,
        request_id: u64,
        client_id: u64,
        ids: Vec<String>,
    },
    /// Peek at mailbox depth without claiming.
    MailInbox {
        version: u16,
        request_id: u64,
        client_id: u64,
    },
    /// Block until this agent has open mail or the (capped) timeout
    /// elapses. Handled on the client thread; never parks while holding
    /// the control-plane mutex. Replies `MailDepth` either way.
    MailWait {
        version: u16,
        request_id: u64,
        client_id: u64,
        timeout_ms: u32,
    },
    /// List live agent-bound sessions. An agent is not listed
    /// until its session exists; queued mail for unknown agents is
    /// durable regardless.
    MailWho {
        version: u16,
        request_id: u64,
        client_id: u64,
    },
    /// Bind a shorthand to this connection's agent (self-serve).
    MailAlias {
        version: u16,
        request_id: u64,
        client_id: u64,
        name: String,
    },
    /// One letter to every live agent-bound session except the caller's
    /// agent. Single transaction: everyone or nobody.
    MailBroadcast {
        version: u16,
        request_id: u64,
        client_id: u64,
        summary: String,
        body: String,
    },
    /// Removed with rich mode. Still parsed for one release, ignoring the
    /// old pane and focus fields, so an older attach gets a clear error
    /// instead of an unknown-request failure.
    RichFocusToggle {
        version: u16,
        request_id: u64,
        client_id: u64,
    },
    /// Removed with rich mode; see [`ControlRequest::RichFocusToggle`].
    RichInput {
        version: u16,
        request_id: u64,
        client_id: u64,
    },
    /// Removed with rich mode; see [`ControlRequest::RichFocusToggle`].
    CopySemantic {
        version: u16,
        request_id: u64,
        client_id: u64,
    },
    /// Mint a durable client identity for lease and write authorization.
    RegisterClient {
        version: u16,
        request_id: u64,
    },
    /// Acquire a free controller lease (fails if held by another client).
    AcquireLease {
        version: u16,
        request_id: u64,
        client_id: u64,
        pane_id: u64,
    },
    /// Release the caller's controller lease.
    ReleaseLease {
        version: u16,
        request_id: u64,
        client_id: u64,
        pane_id: u64,
    },
    /// Explicit takeover of a pane controller lease.
    TakeoverLease {
        version: u16,
        request_id: u64,
        client_id: u64,
        pane_id: u64,
    },
    /// Clear every lease held by `client_id` (connection drop / logout).
    DisconnectClient {
        version: u16,
        request_id: u64,
        client_id: u64,
    },
    /// Raw terminal input. A clean, unleased pane permits lease-free writes.
    /// Sync input may fan these bytes out to sibling panes.
    WritePane {
        version: u16,
        request_id: u64,
        client_id: u64,
        pane_id: u64,
        /// UTF-8 payload for tests and control clients (no shell string evaluation).
        data: String,
    },
    /// Intentional text for exactly one pane. Never takes over a controller.
    PaneWrite {
        version: u16,
        request_id: u64,
        client_id: u64,
        pane_id: u64,
        expected_child_pid: u32,
        data: String,
        #[serde(default)]
        submit: PaneWriteSubmit,
    },
    /// Read the latest server-owned visible grid for one pane.
    ReadPane {
        version: u16,
        request_id: u64,
        client_id: u64,
        pane_id: u64,
    },
    /// Read the visible grid plus RLE style runs. `ReadPane` stays
    /// the text-only projection so JSON dumps remain byte-stable.
    ///
    /// `view_offset` is rows back from the live tail. Absent/`null`
    /// is the live tail. Old servers that reject the field fail this verb;
    /// the attach client then falls back to `ReadPane` and hides scroll mode.
    ReadPaneStyled {
        version: u16,
        request_id: u64,
        client_id: u64,
        pane_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        view_offset: Option<u32>,
    },
    /// Create a named session with one window and one leaf pane.
    /// `headless` skips the window/pane; mail still queues.
    CreateSession {
        version: u16,
        request_id: u64,
        name: String,
        spawn: SpawnSpec,
        #[serde(default)]
        cols: Option<u32>,
        #[serde(default)]
        rows: Option<u32>,
        /// Opt-in mailbox address. Absent/`null` means no agent.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
        /// Derive a valid, unique mailbox address from the display name.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        derive_agent_id: bool,
        /// No window, no pane, no PTY.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        headless: bool,
    },
    /// Bind a host writer to one Space for the life of this connection.
    SetClientSpace {
        version: u16,
        request_id: u64,
        client_id: u64,
        space_id: String,
    },
    /// Compare and transfer exclusive Space ownership as one daemon mutation.
    TransferSpaceSessions {
        version: u16,
        request_id: u64,
        session_ids: Vec<u64>,
        from: Option<String>,
        to: Option<String>,
    },
    /// Move one live pane across Spaces without recreating its PTY.
    TransferSpacePane {
        version: u16,
        request_id: u64,
        pane_id: u64,
        to_session_id: u64,
        from_space: String,
        to_space: String,
    },
    /// List live names and retained mailbox addresses for the naming popup.
    SessionNames {
        version: u16,
        request_id: u64,
    },
    /// Set the human session name and mailbox address together. Keep the live seat.
    NameSession {
        version: u16,
        request_id: u64,
        session_id: u64,
        name: String,
        /// Optional mailbox chosen by the CLI after checking saved Spaces.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        agent_id: Option<String>,
    },
    /// Client-local session selection (PRD §2.8.3). Does not destroy others.
    SwitchSession {
        version: u16,
        request_id: u64,
        client_id: u64,
        session_id: u64,
    },
    /// Destroy a named session and all of its windows/panes. The server stays up.
    DestroySession {
        version: u16,
        request_id: u64,
        session_id: u64,
    },
    /// Terminate the long-lived server (control protocol). Not detach.
    ShutdownServer {
        version: u16,
        request_id: u64,
        /// Registered client identity; same tier as session verbs (no pane lease).
        client_id: u64,
    },
    /// Live update: hand every pane to `binary`, a newer pmuxd, which this
    /// server then execs in its own process. The programs keep running.
    /// Refused, with the server carrying on unchanged, when `binary` cannot
    /// read this server's record or a pane does not stop in time. Unix only.
    HandoffUpgrade {
        version: u16,
        request_id: u64,
        client_id: u64,
        binary: PathBuf,
    },
    /// Atomically stop an empty daemon and reject later mutations.
    /// Separate verb so older daemons fail closed instead of ignoring a flag.
    ShutdownIdle {
        version: u16,
        request_id: u64,
        client_id: u64,
    },
    /// Atomically stop the daemon only while it runs exactly these sessions
    /// and panes, then reject later mutations. A restart that saved them
    /// first cannot stop a session or pane it did not save. Older daemons
    /// fail closed on the unknown verb.
    ShutdownCovered {
        version: u16,
        request_id: u64,
        client_id: u64,
        session_ids: Vec<u64>,
        pane_ids: Vec<u64>,
    },
    /// Create a window (tab) with one leaf pane in an existing session.
    CreateWindow {
        version: u16,
        request_id: u64,
        session_id: u64,
        title: String,
        spawn: SpawnSpec,
        #[serde(default)]
        cols: Option<u32>,
        #[serde(default)]
        rows: Option<u32>,
    },
    /// Destroy a window. Empty-session policy applies (mux architecture).
    DestroyWindow {
        version: u16,
        request_id: u64,
        window_id: u64,
    },
    /// Move a pane between windows. One `PaneMoved` event; never Closed+Split.
    MovePane {
        version: u16,
        request_id: u64,
        from_window_id: u64,
        to_window_id: u64,
        pane_id: u64,
        target_pane_id: u64,
        axis: AxisWire,
        ratio: f64,
        /// When set, caller must hold the moved pane's controller lease.
        #[serde(default)]
        client_id: Option<u64>,
    },
    /// Rebuild the window split tree from a named arrangement.
    /// Does not spawn or close panes.
    ApplyArrangement {
        version: u16,
        request_id: u64,
        window_id: u64,
        kind: ArrangementWire,
        /// Becomes the main pane for main-vertical / main-horizontal.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        focused_pane_id: Option<u64>,
    },
    /// Client-local window (tab) selection (PRD §2.8.3). No topology mutation.
    SwitchWindow {
        version: u16,
        request_id: u64,
        client_id: u64,
        window_id: u64,
    },
    /// Set a window title in place. No lease.
    RenameWindow {
        version: u16,
        request_id: u64,
        window_id: u64,
        title: String,
    },
    /// Fan typed input out to every pane in the window. No pane lease.
    SetSyncInput {
        version: u16,
        request_id: u64,
        client_id: u64,
        window_id: u64,
        enabled: bool,
    },
    /// Guest-driven pane status text. No lease. `None` or empty clears.
    SetPaneStatus {
        version: u16,
        request_id: u64,
        pane_id: u64,
        text: Option<String>,
    },
    /// Set a pane's title; an empty title clears it. No lease:
    /// any registered client may rename. Shown by `pmux ls`, the attach
    /// chrome, and saved into space files.
    RenamePane {
        version: u16,
        request_id: u64,
        pane_id: u64,
        title: String,
    },
    /// Set a pane's label, or clear it with `None`. No lease: any registered
    /// client may label. A bad or taken label is `InvalidRequest` and names
    /// the holder; nothing is taken over.
    SetPaneLabel {
        version: u16,
        request_id: u64,
        pane_id: u64,
        label: Option<String>,
    },
    /// `pmux resume-run`: the one-time handoff the server typed into a
    /// restored pane asks for the program to resume. `pid` must be a process
    /// in that pane; it becomes the record's owner.
    ResumeStart {
        version: u16,
        request_id: u64,
        handoff: String,
        pid: u32,
    },
    /// The resume from `ResumeStart` could not start; drop the record.
    ResumeFailed {
        version: u16,
        request_id: u64,
        handoff: String,
    },
}

impl ControlRequest {
    fn header(&self) -> (u16, u64) {
        match self {
            Self::Plugin {
                version,
                request_id,
                ..
            }
            | Self::PublishActivity {
                version,
                request_id,
                ..
            }
            | Self::ReadActivity {
                version,
                request_id,
                ..
            }
            | Self::ServerInfo {
                version,
                request_id,
            }
            | Self::Hello {
                version,
                request_id,
            }
            | Self::PaneDirectory {
                version,
                request_id,
                ..
            }
            | Self::Ping {
                version,
                request_id,
            }
            | Self::Snapshot {
                version,
                request_id,
            }
            | Self::Events {
                version,
                request_id,
                ..
            }
            | Self::SubscribeEvents {
                version,
                request_id,
                ..
            }
            | Self::InspectPane {
                version,
                request_id,
                ..
            }
            | Self::ListPanes {
                version,
                request_id,
                ..
            }
            | Self::SubscribePane {
                version,
                request_id,
                ..
            }
            | Self::ReadPaneState {
                version,
                request_id,
                ..
            }
            | Self::OpenPaneStream {
                version,
                request_id,
                ..
            }
            | Self::RegisterClient {
                version,
                request_id,
            }
            | Self::AcquireLease {
                version,
                request_id,
                ..
            }
            | Self::ReleaseLease {
                version,
                request_id,
                ..
            }
            | Self::TakeoverLease {
                version,
                request_id,
                ..
            }
            | Self::DisconnectClient {
                version,
                request_id,
                ..
            }
            | Self::PaneWrite {
                version,
                request_id,
                ..
            }
            | Self::WritePane {
                version,
                request_id,
                ..
            }
            | Self::ReadPane {
                version,
                request_id,
                ..
            }
            | Self::ReadPaneStyled {
                version,
                request_id,
                ..
            }
            | Self::Split {
                version,
                request_id,
                ..
            }
            | Self::Close {
                version,
                request_id,
                ..
            }
            | Self::Resize {
                version,
                request_id,
                ..
            }
            | Self::SuggestFocus {
                version,
                request_id,
                ..
            }
            | Self::SessionNames {
                version,
                request_id,
            }
            | Self::NameSession {
                version,
                request_id,
                ..
            }
            | Self::CreateSession {
                version,
                request_id,
                ..
            }
            | Self::SwitchSession {
                version,
                request_id,
                ..
            }
            | Self::TransferSpaceSessions {
                version,
                request_id,
                ..
            }
            | Self::TransferSpacePane {
                version,
                request_id,
                ..
            }
            | Self::SetClientSpace {
                version,
                request_id,
                ..
            }
            | Self::DestroySession {
                version,
                request_id,
                ..
            }
            | Self::ShutdownIdle {
                version,
                request_id,
                ..
            }
            | Self::ShutdownCovered {
                version,
                request_id,
                ..
            }
            | Self::ShutdownServer {
                version,
                request_id,
                ..
            }
            | Self::HandoffUpgrade {
                version,
                request_id,
                ..
            }
            | Self::CreateWindow {
                version,
                request_id,
                ..
            }
            | Self::DestroyWindow {
                version,
                request_id,
                ..
            }
            | Self::MovePane {
                version,
                request_id,
                ..
            }
            | Self::ApplyArrangement {
                version,
                request_id,
                ..
            }
            | Self::SwitchWindow {
                version,
                request_id,
                ..
            }
            | Self::RenameWindow {
                version,
                request_id,
                ..
            }
            | Self::RenamePane {
                version,
                request_id,
                ..
            }
            | Self::SetPaneLabel {
                version,
                request_id,
                ..
            }
            | Self::SetSyncInput {
                version,
                request_id,
                ..
            }
            | Self::SetPaneStatus {
                version,
                request_id,
                ..
            }
            | Self::ResumeStart {
                version,
                request_id,
                ..
            }
            | Self::ResumeFailed {
                version,
                request_id,
                ..
            }
            | Self::ReportFocus {
                version,
                request_id,
                ..
            }
            | Self::RaiseAttention {
                version,
                request_id,
                ..
            }
            | Self::AttentionRequests {
                version,
                request_id,
                ..
            }
            | Self::UpdateAttention {
                version,
                request_id,
                ..
            }
            | Self::MailAttentionSet {
                version,
                request_id,
                ..
            }
            | Self::MailAttentionClear {
                version,
                request_id,
                ..
            }
            | Self::InjectMail {
                version,
                request_id,
                ..
            }
            | Self::MailHello {
                version,
                request_id,
                ..
            }
            | Self::MailSend {
                version,
                request_id,
                ..
            }
            | Self::MailClaim {
                version,
                request_id,
                ..
            }
            | Self::MailCommit {
                version,
                request_id,
                ..
            }
            | Self::MailRelease {
                version,
                request_id,
                ..
            }
            | Self::MailInbox {
                version,
                request_id,
                ..
            }
            | Self::MailWait {
                version,
                request_id,
                ..
            }
            | Self::MailWho {
                version,
                request_id,
                ..
            }
            | Self::MailAlias {
                version,
                request_id,
                ..
            }
            | Self::MailBroadcast {
                version,
                request_id,
                ..
            }
            | Self::RichFocusToggle {
                version,
                request_id,
                ..
            }
            | Self::RichInput {
                version,
                request_id,
                ..
            }
            | Self::CopySemantic {
                version,
                request_id,
                ..
            } => (*version, *request_id),
        }
    }

    fn claimed_client_id(&self) -> Option<u64> {
        match self {
            Self::AcquireLease { client_id, .. }
            | Self::ReleaseLease { client_id, .. }
            | Self::TakeoverLease { client_id, .. }
            | Self::DisconnectClient { client_id, .. }
            | Self::WritePane { client_id, .. }
            | Self::PaneWrite { client_id, .. }
            | Self::SetClientSpace { client_id, .. }
            | Self::ReadPane { client_id, .. }
            | Self::ReadPaneStyled { client_id, .. }
            | Self::SubscribePane { client_id, .. }
            | Self::ReadPaneState { client_id, .. }
            | Self::SwitchSession { client_id, .. }
            | Self::ShutdownIdle { client_id, .. }
            | Self::ShutdownCovered { client_id, .. }
            | Self::ShutdownServer { client_id, .. }
            | Self::HandoffUpgrade { client_id, .. }
            | Self::SwitchWindow { client_id, .. }
            | Self::ReportFocus { client_id, .. }
            | Self::RaiseAttention { client_id, .. }
            | Self::AttentionRequests { client_id, .. }
            | Self::UpdateAttention { client_id, .. }
            | Self::MailAttentionSet { client_id, .. }
            | Self::MailAttentionClear { client_id, .. }
            | Self::InjectMail { client_id, .. }
            | Self::MailHello { client_id, .. }
            | Self::MailSend { client_id, .. }
            | Self::MailClaim { client_id, .. }
            | Self::MailCommit { client_id, .. }
            | Self::MailRelease { client_id, .. }
            | Self::MailInbox { client_id, .. }
            | Self::MailWait { client_id, .. }
            | Self::MailWho { client_id, .. }
            | Self::MailAlias { client_id, .. }
            | Self::MailBroadcast { client_id, .. }
            | Self::RichFocusToggle { client_id, .. }
            | Self::RichInput { client_id, .. }
            | Self::CopySemantic { client_id, .. }
            | Self::SetSyncInput { client_id, .. } => Some(*client_id),
            Self::Split { client_id, .. }
            | Self::Close { client_id, .. }
            | Self::MovePane { client_id, .. }
            | Self::Resize { client_id, .. } => *client_id,
            Self::Plugin { .. }
            | Self::PublishActivity { .. }
            | Self::ReadActivity { .. }
            | Self::ServerInfo { .. }
            | Self::Hello { .. }
            | Self::OpenPaneStream { .. }
            | Self::PaneDirectory { .. }
            | Self::Ping { .. }
            | Self::Snapshot { .. }
            | Self::Events { .. }
            | Self::SubscribeEvents { .. }
            | Self::ListPanes { .. }
            | Self::InspectPane { .. }
            | Self::SuggestFocus { .. }
            | Self::RegisterClient { .. }
            | Self::SessionNames { .. }
            | Self::NameSession { .. }
            | Self::CreateSession { .. }
            | Self::TransferSpaceSessions { .. }
            | Self::TransferSpacePane { .. }
            | Self::DestroySession { .. }
            | Self::CreateWindow { .. }
            | Self::DestroyWindow { .. }
            | Self::RenameWindow { .. }
            | Self::ApplyArrangement { .. }
            | Self::SetPaneStatus { .. }
            | Self::ResumeStart { .. }
            | Self::ResumeFailed { .. }
            | Self::RenamePane { .. }
            | Self::SetPaneLabel { .. } => None,
        }
    }
}

/// Response envelope; protocol errors remain machine-readable.
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct ControlResponse {
    pub version: u16,
    pub request_id: u64,
    #[serde(flatten)]
    pub body: ControlResponseBody,
}

/// How a queued control reply relates to the request we are waiting for.
/// A stale id is an earlier reply that was never consumed.
/// An ahead id skipped the awaited one and is a protocol error.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ControlIdMatch {
    Awaited,
    Stale,
    Ahead,
}

/// Give up after this many lower-id replies while waiting for one request.
/// The live attach failure was two behind; this bound fails a broken
/// stream instead of spinning.
pub const CONTROL_STALE_SKIP_MAX: u32 = 32;

pub fn classify_control_request_id(got: u64, awaited: u64) -> ControlIdMatch {
    match got.cmp(&awaited) {
        std::cmp::Ordering::Equal => ControlIdMatch::Awaited,
        std::cmp::Ordering::Less => ControlIdMatch::Stale,
        std::cmp::Ordering::Greater => ControlIdMatch::Ahead,
    }
}

/// Count one skipped stale reply. `None` means the bound was exceeded.
pub fn next_stale_skip(skipped: u32) -> Option<u32> {
    let next = skipped.saturating_add(1);
    (next <= CONTROL_STALE_SKIP_MAX).then_some(next)
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "status", rename_all = "snake_case")]
#[allow(clippy::large_enum_variant)]
pub enum ControlResponseBody {
    Ok { response: ControlResponseData },
    Error { error: ControlError },
}

/// One `MailWho` presence entry: a live agent-bound session.
/// No seat addresses — `N@G` is dropped.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct MailPeer {
    /// The session's bound agent id.
    pub agent_id: String,
    /// Session name.
    pub session: String,
    /// At least one pane in the session has a live child process.
    pub pane_live: bool,
    /// Aliases bound to this agent.
    pub aliases: Vec<String>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
// Plug-in replies are the largest variant. Each response is built once per
// request and sent, so boxing it would only add an allocation. The styled pane
// variant was larger still until it lost its rich fields.
#[allow(clippy::large_enum_variant)]
pub enum ControlResponseData {
    EventStream {
        frames: Vec<serde_json::Value>,
        done: bool,
    },
    PaneInspection {
        pane: PaneInspection,
    },
    PaneList {
        panes: Vec<PaneInspection>,
    },
    Plugin {
        reply: crate::plugins::Reply,
    },
    ActivityPublished {
        ack: crate::activity::ActivityAck,
    },
    Activity {
        page: crate::activity::ActivityPage,
    },
    ServerInfo {
        package_version: String,
        pid: u32,
    },
    /// A pane stream is open; binary frames follow on this connection.
    PaneStreamOpened {
        /// The pane-log event the first frames continue after.
        seq: u64,
        cols: u16,
        rows: u16,
        /// Who holds the pane's input lease, if anyone.
        lease: Option<u64>,
        /// This connection's client, registered when the stream opened.
        client_id: u64,
    },
    /// The answer to `hello`. A client ignores feature names it does not know.
    Hello {
        generation: u16,
        package_version: String,
        features: Vec<String>,
    },
    PaneDirectory {
        directory: crate::dir_list::PaneDirectory,
    },
    AttentionRequests {
        requests: Vec<crate::team_attention::AttentionRequest>,
    },
    SessionNames {
        names: Vec<String>,
    },
    Pong,
    /// The command a restored pane resumes, for `pmux resume-run`.
    ResumeCommand {
        argv: Vec<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cwd: Option<PathBuf>,
        /// The verified executable to run, with `argv[0]` as its name.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        program: Option<PathBuf>,
    },
    ResumeDropped,
    Snapshot {
        snapshot: Snapshot,
    },
    Events {
        batch: EventBatch,
    },
    /// One SubscribePane stream frame. `done` ends the long-lived response.
    PaneSubscribe {
        pane_id: u64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        gap: bool,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        snapshot: Option<PaneStyled>,
        events: Vec<PaneLogFrame>,
        through_seq: u64,
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        done: bool,
    },
    /// One bounded chunk of a stable emulator snapshot.
    PaneStateChunk {
        pane_id: u64,
        through_seq: u64,
        offset: u64,
        total_bytes: u64,
        data: Vec<u8>,
        done: bool,
    },
    Mutation {
        ack: MutationAck,
    },
    ClientRegistered {
        client_id: u64,
    },
    /// Lease mutation result.
    Lease {
        pane_id: u64,
        controller_id: Option<u64>,
        previous_controller_id: Option<u64>,
    },
    /// Multiple leases cleared (disconnect).
    LeasesReleased {
        client_id: u64,
        pane_ids: Vec<u64>,
    },
    /// Input was queued to the live server-owned pane PTY.
    WriteQueued {
        pane_id: u64,
        nbytes: usize,
    },
    /// Queue receipt, not an application acknowledgement. A partial result
    /// must not be retried automatically.
    PaneWriteResult {
        pane_id: u64,
        child_pid: u32,
        nbytes: usize,
        total_bytes: usize,
        complete: bool,
        submit: PaneWriteSubmit,
        error: Option<ControlError>,
    },
    /// Latest visible server-owned emulator state for one pane.
    PaneContent {
        content: PaneContent,
    },
    /// Text projection plus per-line style runs.
    PaneStyled {
        content: PaneStyled,
    },
    /// Session create or client-local switch result.
    Session {
        session_id: u64,
        name: String,
        window_id: u64,
        pane_id: u64,
    },
    /// Server accepted termination; written before teardown (control protocol).
    ShutdownAccepted,
    /// Window create, destroy ack, or client-local switch result.
    Window {
        session_id: u64,
        window_id: u64,
        pane_id: u64,
        title: String,
    },
    /// Mail attention + input ledger after Set/Clear/ReportFocus.
    MailAttention {
        pane_id: u64,
        attention: Option<MailAttentionState>,
        ledger: PaneInputLedger,
    },
    /// Gated inject result. `wrote`/`stuck` are attempts; defer is not.
    MailInject {
        pane_id: u64,
        queue_rev: u64,
        outcome: MailInjectOutcome,
        nbytes: usize,
        ledger: PaneInputLedger,
    },
    /// Agent identity bound to this connection's client.
    MailSeated {
        agent: String,
    },
    /// Letter accepted for delivery.
    MailSent {
        id: String,
        /// Recipient's open depth after this send (depth readback).
        depth: u32,
    },
    /// Claim result: letters now held by this agent, oldest first.
    MailLetters {
        letters: Vec<crate::mailbox::Letter>,
    },
    /// Commit result.
    MailCommitted {
        committed: u32,
    },
    /// Release result.
    MailReleased {
        released: u32,
    },
    /// Inbox peek, or `MailWait` reply (`open > 0` means mail arrived).
    MailDepth {
        open: u32,
        held: u32,
    },
    /// Presence reply: every live agent-bound session.
    MailPeers {
        peers: Vec<MailPeer>,
    },
    /// Alias registered (or already held by this agent).
    MailAliased {
        name: String,
        agent: String,
    },
    /// Broadcast fanned out. `recipients` are agent ids only.
    MailBroadcasted {
        delivered: u32,
        recipients: Vec<String>,
    },
    /// Mail verb refused in English. Not a protocol error:
    /// unknown identity, bad alias, or an invalid recipient charset.
    MailRefused {
        reason: String,
    },
}

impl ControlResponse {
    fn ok(request_id: u64, response: ControlResponseData) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            request_id,
            body: ControlResponseBody::Ok { response },
        }
    }

    fn error(request_id: u64, error: ControlError) -> Self {
        Self {
            version: PROTOCOL_VERSION,
            request_id,
            body: ControlResponseBody::Error { error },
        }
    }
}

fn activity_disabled() -> ControlError {
    ControlError::new(
        ControlErrorCode::ActivityDisabled,
        "activity feed is disabled",
    )
}

/// Stable error vocabulary for clients and test harnesses.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ControlErrorCode {
    InvalidJson,
    FrameTooLarge,
    InvalidRequest,
    /// The optional activity feed is not enabled on this daemon.
    ActivityDisabled,
    IncompatibleVersion,
    StaleRequestId,
    StaleId,
    StaleSequence,
    EventGap,
    SnapshotRequired,
    TooSmall,
    LastPane,
    SequenceExhausted,
    /// Writable controller lease held by another client.
    LeaseHeld,
    /// Caller is not the writable controller (observer while a holder exists).
    NotController,
    /// Lease-free write refused: the pane holds unsubmitted input (a partial
    /// line, `ledger.dirty_input`). Take the lease — `pmux send --force` —
    /// to write over it.
    InputDirty,
    /// Intentional text refused while typing or streaming output.
    InputBusy,
    /// Authority is valid, but no lossless control-to-PTY route is bound yet.
    InputRouteUnavailable,
    /// The bounded PTY input queue is full; caller may retry later.
    Backpressure,
    Internal,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ControlError {
    pub code: ControlErrorCode,
    pub message: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub resnapshot_required: bool,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub oldest_available_sequence: Option<u64>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub current_sequence: Option<u64>,
    /// Set on `LeaseHeld` and `NotController`. Wire-additive; old clients ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub holder: Option<u64>,
}

impl ControlError {
    pub(crate) fn new(code: ControlErrorCode, message: impl Into<String>) -> Self {
        Self {
            code,
            message: message.into(),
            resnapshot_required: false,
            oldest_available_sequence: None,
            current_sequence: None,
            holder: None,
        }
    }

    fn with_holder(mut self, holder: u64) -> Self {
        self.holder = Some(holder);
        self
    }

    fn resnapshot(
        code: ControlErrorCode,
        message: impl Into<String>,
        oldest_available_sequence: u64,
        current_sequence: u64,
    ) -> Self {
        Self {
            code,
            message: message.into(),
            resnapshot_required: true,
            oldest_available_sequence: Some(oldest_available_sequence),
            current_sequence: Some(current_sequence),
            holder: None,
        }
    }
}

impl std::fmt::Display for ControlError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{:?}: {}", self.code, self.message)
    }
}

impl std::error::Error for ControlError {}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct Snapshot {
    pub sequence: u64,
    pub sessions: Vec<SessionSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct SessionSnapshot {
    pub id: u64,
    pub name: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub agent_id: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space_id: Option<String>,
    pub windows: Vec<WindowSnapshot>,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct WindowSnapshot {
    pub id: u64,
    pub title: String,
    pub bounds: WindowBounds,
    pub layout: LayoutSnapshot,
    pub panes: Vec<PaneSnapshot>,
    #[serde(default)]
    pub sync_input: bool,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum LayoutSnapshot {
    Leaf {
        pane_id: u64,
    },
    Split {
        axis: AxisWire,
        ratio: f64,
        first: Box<LayoutSnapshot>,
        second: Box<LayoutSnapshot>,
    },
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneSnapshot {
    /// Latest intentional input queue receipt, never proof of execution.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pane_write: Option<PaneWriteReceipt>,
    pub id: u64,
    pub title: String,
    /// True after `pmux rename-pane` with a non-empty title.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub title_pinned: bool,
    /// Script address, unique per session ignoring case. Additive; old clients ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub label: Option<String>,
    pub controller_id: Option<u64>,
    pub geometry: PaneGeometry,
    pub spawn: Option<SpawnSpec>,
    /// Live PTY child, when the pane is running. Additive; old clients ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_pid: Option<u32>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail: Option<MailAttentionState>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub status: Option<String>,
    /// Untrusted display-only root program status. Never an automation input.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_status: Option<prismattyc_core::activity::ProgramStatusView>,
    /// Latest generic agent-attention message for this pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub attention: Option<String>,
    /// Last in-process mail doorbell attempt for this pane.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub mail_inject: Option<MailInjectDiagnostic>,
    pub ledger: PaneInputLedger,
    /// Client that last set this window's size. Shared by every
    /// pane in the window. Old clients ignore the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_owner: Option<SizeOwner>,
    /// What a program in the pane asked to be resumed as after a restart
    /// (OSC 7577). Old clients ignore the field.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume: Option<crate::program_resume::ResumeRecord>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneWriteReceipt {
    pub child_pid: u32,
    pub queued_at_ms: u64,
    pub nbytes: usize,
    pub total_bytes: usize,
    pub complete: bool,
    pub submit: PaneWriteSubmit,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneGeometry {
    pub pane_id: u64,
    pub col: u32,
    pub row: u32,
    pub cols: u32,
    pub rows: u32,
}

/// Bounded visible-grid projection used by local attach clients.
///
/// The authoritative full emulator and scrollback remain server-owned.
/// exposes enough state for attach clients to establish a live view without
/// transferring process or emulator ownership.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneContent {
    pub pane_id: u64,
    pub revision: u64,
    pub cols: u32,
    pub rows: u32,
    pub cursor_row: u32,
    pub cursor_col: u32,
    pub cursor_visible: bool,
    pub alt_active: bool,
    pub child_alive: bool,
    /// Diagnostic process identity for local detach durability checks.
    pub child_pid: Option<u32>,
    pub lines: Vec<String>,
    /// Child DECSCUSR shape. `None` on old snapshots — attach must not emit.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub cursor_shape: Option<CursorShapeWire>,
    /// Child window title from OSC 0 or OSC 2.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub window_title: Option<String>,
    /// Child icon label from OSC 0 or OSC 1.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub icon_title: Option<String>,
    /// Child mouse pointer override from OSC 22.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pointer_shape: Option<prismattyc_emulator::PointerShape>,
}

/// Wire DECSCUSR shape. Ghostty/xterm: block, underline, bar.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum CursorShapeWire {
    Block,
    Underline,
    Bar,
}

impl CursorShapeWire {
    pub fn from_emulator(shape: prismattyc_emulator::CursorShape) -> Self {
        match shape {
            prismattyc_emulator::CursorShape::Block => Self::Block,
            prismattyc_emulator::CursorShape::Underline => Self::Underline,
            prismattyc_emulator::CursorShape::Bar => Self::Bar,
        }
    }

    /// Steady `CSI Ps SP q` for the outer terminal.
    pub const fn decscusr_bytes(self) -> &'static [u8] {
        match self {
            Self::Block => b"\x1b[2 q",
            Self::Underline => b"\x1b[4 q",
            Self::Bar => b"\x1b[6 q",
        }
    }
}

/// Wire color for styled attach. Compact tag so RLE stays small.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(tag = "t", rename_all = "snake_case")]
pub enum ColorWire {
    #[default]
    Default,
    Ansi {
        n: u8,
    },
    Indexed {
        n: u8,
    },
    Rgb {
        r: u8,
        g: u8,
        b: u8,
    },
}

impl ColorWire {
    fn is_default(&self) -> bool {
        matches!(self, Self::Default)
    }

    pub fn from_core(color: prismattyc_core::Color) -> Self {
        match color {
            prismattyc_core::Color::Default => Self::Default,
            prismattyc_core::Color::Ansi(n) => Self::Ansi { n },
            prismattyc_core::Color::Indexed(n) => Self::Indexed { n },
            prismattyc_core::Color::Rgb { r, g, b } => Self::Rgb { r, g, b },
        }
    }
}

/// One run of identically styled text on a visible row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct StyleRun {
    pub text: String,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bold: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub italic: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub underline: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inverse: bool,
    #[serde(default, skip_serializing_if = "ColorWire::is_default")]
    pub fg: ColorWire,
    #[serde(default, skip_serializing_if = "ColorWire::is_default")]
    pub bg: ColorWire,
}

impl StyleRun {
    fn key(&self) -> (bool, bool, bool, bool, ColorWire, ColorWire) {
        (
            self.bold,
            self.italic,
            self.underline,
            self.inverse,
            self.fg,
            self.bg,
        )
    }

    fn from_cell(cell: prismattyc_core::CellView<'_>) -> Self {
        let style = cell.style;
        let mut text = String::new();
        cell.write_grapheme_into(&mut text);
        Self {
            text,
            bold: style.bold,
            italic: style.italic,
            underline: style.underline,
            inverse: style.inverse,
            fg: ColorWire::from_core(style.foreground),
            bg: ColorWire::from_core(style.background),
        }
    }
}

/// How an attach overlay is anchored: to grid cells, or to the viewport.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum OverlayKind {
    CellRect,
    Viewport,
}

/// One styled run inside an attach overlay. Palette indexes match the wire.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct OverlayRun {
    pub text: String,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fg: Option<u8>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub bg: Option<u8>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub bold: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub italic: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub underline: bool,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub inverse: bool,
}

/// One overlay attach paints over the pane, such as its toasts.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneOverlay {
    pub id: u32,
    pub kind: OverlayKind,
    pub row: i32,
    pub col: u16,
    pub rows: u16,
    pub cols: u16,
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub text: String,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub runs: Vec<OverlayRun>,
}

/// `PaneContent` plus RLE style runs, one inner vec per visible row.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneStyled {
    #[serde(flatten)]
    pub content: PaneContent,
    pub runs: Vec<Vec<StyleRun>>,
    /// Effective rows back from the live tail after clamp.
    /// Absent on pre-servers — clients must hide scroll mode.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub view_offset: Option<u32>,
    /// Server `max_view_scroll` for this pane (0 on the alternate screen).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub max_view_scroll: Option<u32>,
    /// Child DECSET 1000/1002/1003 is on. Absent on older servers.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_mouse_tracking: Option<bool>,
    /// Child prefers SGR mouse encoding (DECSET 1006).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub child_mouse_sgr: Option<bool>,
}

/// Collapse adjacent same-style cells into runs. Wide continuations add no text.
pub fn rle_style_runs<'a>(
    cells: impl IntoIterator<Item = prismattyc_core::CellView<'a>>,
) -> Vec<StyleRun> {
    let mut runs: Vec<StyleRun> = Vec::new();
    for cell in cells {
        if cell.wide_cont {
            continue;
        }
        let next = StyleRun::from_cell(cell);
        if next.text.is_empty() {
            continue;
        }
        if let Some(last) = runs.last_mut() {
            if last.key() == next.key() {
                last.text.push_str(&next.text);
                continue;
            }
        }
        runs.push(next);
    }
    runs
}

impl StyleRun {
    pub fn plain(text: impl Into<String>) -> Self {
        Self {
            text: text.into(),
            bold: false,
            italic: false,
            underline: false,
            inverse: false,
            fg: ColorWire::Default,
            bg: ColorWire::Default,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventEnvelope {
    pub sequence: u64,
    pub event: Event,
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Event {
    PaneSplit {
        window_id: u64,
        target_pane_id: u64,
        new_pane_id: u64,
        axis: AxisWire,
        ratio: f64,
        spawn: SpawnSpec,
        geometry: Vec<PaneGeometry>,
    },
    PaneClosed {
        window_id: u64,
        pane_id: u64,
        suggested_focus_id: u64,
        geometry: Vec<PaneGeometry>,
    },
    GeometryChanged {
        window_id: u64,
        bounds: WindowBounds,
        geometry: Vec<PaneGeometry>,
    },
    /// Who owns the window size. Not a geometry change.
    SizeOwnerChanged {
        window_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        owner: Option<SizeOwner>,
    },
    FocusSuggested {
        window_id: u64,
        pane_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        reason: Option<String>,
    },
    /// Operator-reported pane focus. Not server topology.
    FocusReported {
        client_id: u64,
        window_id: u64,
        pane_id: u64,
    },
    /// Sticky mail attention changed. `depth == 0` means cleared.
    MailAttentionChanged {
        pane_id: u64,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        cell: Option<String>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        gen: Option<u64>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        queue_rev: Option<u64>,
        depth: u32,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        wake: Option<MailWake>,
    },
    /// Generic agent attention raised for a pane.
    PaneAttention {
        pane_id: u64,
        message: String,
    },
    /// Generic agent attention cleared after successful pane input.
    PaneAttentionCleared {
        pane_id: u64,
    },
    /// A pane with output history went quiet: no PTY output for at least
    /// [`PANE_IDLE_TRIGGER_MS`]. Fires once per quiet episode; new output
    /// re-arms it. `idle_ms` is the quiet duration when the trigger fired.
    PaneIdle {
        pane_id: u64,
        idle_ms: u64,
    },
    LeaseChanged {
        pane_id: u64,
        controller_id: Option<u64>,
        previous_controller_id: Option<u64>,
    },
    SpaceOwnershipChanged {
        session_ids: Vec<u64>,
        from: Option<String>,
        to: Option<String>,
    },
    SessionCreated {
        session_id: u64,
        name: String,
        /// `0` when the session is headless (no window). Snapshot never
        /// contains window 0; clients must not chase it.
        window_id: u64,
        /// `0` when the session is headless (no pane).
        pane_id: u64,
        bounds: WindowBounds,
        spawn: SpawnSpec,
    },
    SessionNamed {
        session_id: u64,
        name: String,
    },
    SessionSwitched {
        client_id: u64,
        session_id: u64,
        window_id: u64,
        pane_id: u64,
    },
    SessionDestroyed {
        session_id: u64,
        name: String,
    },
    /// Coalesced live-pane output (at most one ring entry per pane).
    OutputActivity {
        pane_id: u64,
        revision: u64,
        child_alive: bool,
    },
    WindowCreated {
        session_id: u64,
        window_id: u64,
        pane_id: u64,
        title: String,
        bounds: WindowBounds,
        spawn: SpawnSpec,
    },
    WindowDestroyed {
        session_id: u64,
        window_id: u64,
        session_destroyed: bool,
    },
    WindowSwitched {
        client_id: u64,
        session_id: u64,
        window_id: u64,
        pane_id: u64,
    },
    WindowRenamed {
        window_id: u64,
        title: String,
    },
    PaneStatusChanged {
        pane_id: u64,
        status: Option<String>,
    },
    /// The display-only program status for a pane changed.
    ProgramStatusChanged {
        pane_id: u64,
    },
    /// A pane title changed; empty means cleared.
    PaneRenamed {
        pane_id: u64,
        title: String,
    },
    /// A pane label was set or cleared (`None`).
    PaneLabelChanged {
        pane_id: u64,
        label: Option<String>,
    },
    SyncInputChanged {
        window_id: u64,
        enabled: bool,
    },
    /// Single two-window move. Never a Closed+Split pair (tabs-design).
    PaneMoved {
        from_window_id: u64,
        to_window_id: u64,
        pane_id: u64,
        source_suggested_focus_id: Option<u64>,
        geometry: Vec<PaneGeometry>,
    },
}

#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub struct EventBatch {
    pub after_sequence: u64,
    /// Last sequence examined, including lifecycle records omitted from this protocol.
    pub through_sequence: u64,
    pub current_sequence: u64,
    pub has_more: bool,
    pub events: Vec<EventEnvelope>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub struct MutationAck {
    pub sequence: u64,
}

/// Capture at most one pane per maintenance tick, releasing the control lock
/// between panes. Restore keys are revalidated before submission; mutations
/// after submission are captured on the next normal cadence.
struct CheckpointCapture {
    keys: std::collections::VecDeque<(u64, String, usize)>,
    restore_keys: Vec<(u64, String, usize)>,
    panes: Vec<PendingPane>,
    captured: std::collections::HashMap<u64, (u64, String, usize)>,
    mark: u64,
}

struct SessionAgentBinding {
    explicit: Option<String>,
    derive: bool,
}

/// Display-free owner of control-visible mux topology and event history.
///
/// `new_live` additionally binds one server-owned PTY/emulator per pane. The
/// windowed client remains a compositor, never the process-lifetime owner.
pub struct ControlPlane {
    activity: Option<crate::activity::ActivityFeed>,
    shutdown_pending: bool,
    /// Panes given up for a live update, waiting for the exec.
    #[cfg(any(unix, windows))]
    pending_handoff: Option<crate::handoff::PreparedHandoff>,
    /// A live update took the panes. The pane-log checkpoint written just
    /// before must not be replaced by the now empty runtime.
    handed_over: bool,
    domain: Domain,
    active_clients: HashSet<ClientId>,
    client_spaces: HashMap<ClientId, String>,
    /// Client-local selected session (PRD §2.8.3). Topology is not mutated.
    client_views: HashMap<ClientId, SessionId>,
    /// Client-local selected window (tab). Topology is not mutated.
    client_window_views: HashMap<ClientId, WindowId>,
    bounds: HashMap<u64, WindowBounds>,
    spawn: HashMap<u64, SpawnSpec>,
    sequence: u64,
    events: VecDeque<EventHistoryEntry>,
    event_watch: Arc<EventWatch>,
    event_epoch: String,
    event_capacity: usize,
    live: Option<LiveRuntime>,
    /// Wakes SubscribePane waiters. Shared with `LiveRuntime`.
    pane_log_watch: std::sync::Arc<PaneLogWatch>,
    /// Bind path stamped into each guest as `PMUX_SOCKET`.
    /// Known before `ControlServer::bind`; the file may not exist yet.
    mux_socket: Option<PathBuf>,
    /// Optional Hive supervisor sink (ADR-0037). When set, liveness-edge notices for
    /// Hive-seated panes are best-effort enqueued for `supervisor.cell_exited`.
    supervisor: Option<SupervisorSink>,
    /// Sticky mail attention keyed by pane.
    mail_attention: HashMap<u64, MailAttentionState>,
    /// Latest generic agent-attention message keyed by pane.
    attention: HashMap<u64, String>,
    team_attention: HashMap<u64, crate::team_attention::AttentionRequest>,
    /// Guest-set status text keyed by pane.
    pane_status: HashMap<u64, String>,
    /// Whether untrusted program reports are exposed to display consumers.
    program_status_display: bool,
    /// Rate-limited root reports exposed to display-only consumers.
    program_status_cache: HashMap<u64, prismattyc_core::activity::ProgramStatusView>,
    /// Last cache update time per pane, used to coalesce report bursts.
    program_status_last_update: HashMap<u64, Instant>,
    /// Changed panes waiting for their rate-limit window or a later refresh.
    program_status_deferred: HashSet<u64>,
    /// One-time program resume handoffs typed into restored panes, not yet
    /// claimed, keyed by handoff id.
    resume_handoffs: HashMap<String, (u64, PathBuf)>,
    /// Claimed handoffs whose program may still report that it failed.
    resume_claimed: HashMap<String, u64>,
    /// Last applied `queue_rev` per pane. Survives Clear so a delayed older
    /// Set cannot resurrect attention.
    mail_rev: HashMap<u64, u64>,
    /// Last successful controller write per pane (inject ledger).
    write_ledger: HashMap<u64, (u64, bool)>,
    /// Last WritePane timestamp per pane (unix ms). Survives lease release.
    last_input_at_ms: HashMap<u64, u64>,
    pane_write_receipts: HashMap<u64, PaneWriteReceipt>,
    /// Tests run `/bin/sh` children; this stands in for the agent classifier.
    #[cfg(test)]
    inject_agent_override: Option<crate::InjectAgent>,
    /// The latest read of seat panes' processes, shared by activity reads.
    activity_processes: Mutex<Option<CachedPaneProcesses>>,
    /// Last OutputActivity timestamp per pane (unix ms).
    last_output_at_ms: HashMap<u64, u64>,
    /// Panes whose idle trigger already fired for the current quiet episode.
    /// New output removes the pane (re-arm); pane removal drops it too.
    pane_idle_fired: HashSet<u64>,
    /// PTY bytes per pane in the quiet window `(unix_ms, nbytes)`.
    output_bytes: HashMap<u64, VecDeque<(u64, usize)>>,
    /// Last reported focused pane per client. Not topology.
    client_pane_focus: HashMap<ClientId, u64>,
    /// Last Resize size per client per window.
    client_viewports: HashMap<ClientId, HashMap<u64, ClientViewport>>,
    /// Last host-chosen size per window (seeded from bootstrap bounds).
    /// Applied bounds live in `bounds`; do not overwrite this with a
    /// remote-applied echo.
    host_viewports: HashMap<u64, ClientViewport>,
    /// Most recently active client per window.
    latest_client: HashMap<u64, ClientId>,
    /// Clients that sent `Resize { host: true }`.
    host_clients: HashSet<ClientId>,
    /// Clients that opened a pane stream, least recently sized first.
    stream_clients: Vec<ClientId>,
    /// `[mux] remote_size` policy.
    remote_size: RemoteSizePolicy,
    /// Per-pane inject hide/stuck watermark.
    mail_inject: HashMap<u64, MailInjectRecord>,
    /// Last inject attempt for operator diagnostics.
    mail_inject_last: HashMap<u64, MailInjectDiagnostic>,
    /// Last inject line written to the log, so an unchanged deferral stays quiet.
    mail_inject_log: HashMap<u64, MailInjectLog>,
    /// Panes whose inject stopped because no agent is in the foreground.
    /// The value is the queue revision to retry once an agent appears.
    mail_awaiting_agent: HashMap<u64, u64>,
    /// Last time those panes were checked. Zero means not yet.
    mail_agent_poll_at_ms: u64,
    /// Delayed doorbell retries for unread native mail attention.
    mail_nudges: HashMap<u64, MailNudge>,
    /// Durable mailbox. In-memory until pmuxd binds the
    /// real path via [`ControlPlane::set_mail_store`].
    mail_store: crate::mailbox::Store,
    /// Mail-arrival signal shared with client threads. Ringed
    /// after the plane lock drops, never while holding it.
    mail_watch: std::sync::Arc<crate::mailbox::MailboxWatch>,
    /// Daemon-lifetime aliases: shorthand → agent id.
    mail_aliases: HashMap<String, String>,
    /// Connection client → asserted agent identity.
    client_agents: HashMap<ClientId, String>,
    /// Internal identity the in-process doorbell uses for attention and
    /// inject lease bookkeeping. Never registered on the wire,
    /// never in `active_clients`.
    doorbell_client: ClientId,
    /// Instance-keyed persist file. `None` disables persist (tests, ad-hoc `--socket`).
    pane_log_path: Option<PathBuf>,
    last_pane_log_persist: Option<Instant>,
    pane_log_persist_mark: u64,
    pane_log_worker: Option<PersistWorker>,
    pane_log_pending_mark: Option<u64>,
    pane_log_captured: std::collections::HashMap<u64, (u64, String, usize)>,
    pane_log_capture: Option<CheckpointCapture>,
    /// Panes this server took over live, with their programs and screens.
    /// The pane-log restore is for programs started again, so it leaves
    /// these alone.
    taken_over_panes: HashSet<u64>,
}

impl ControlPlane {
    pub fn new(
        domain: Domain,
        window_bounds: impl IntoIterator<Item = WindowBounds>,
        event_capacity: Option<usize>,
    ) -> Result<Self, ControlError> {
        let event_capacity = event_capacity.unwrap_or(DEFAULT_EVENT_CAPACITY);
        if !(1..=MAX_EVENT_CAPACITY).contains(&event_capacity) {
            return Err(ControlError::new(
                ControlErrorCode::InvalidRequest,
                format!("event capacity must be in 1..={MAX_EVENT_CAPACITY}"),
            ));
        }
        let mut bounds = HashMap::new();
        for bound in window_bounds {
            validate_bounds(bound)?;
            if domain.window(window_id(bound.window_id)?).is_none() {
                return Err(stale_id("window", bound.window_id));
            }
            if bounds.insert(bound.window_id, bound).is_some() {
                return Err(ControlError::new(
                    ControlErrorCode::InvalidRequest,
                    format!("duplicate bounds for window {}", bound.window_id),
                ));
            }
        }
        for session in domain.sessions() {
            for id in &session.windows {
                let bound = bounds
                    .get(&id.get())
                    .copied()
                    .ok_or_else(|| stale_id("window geometry", id.get()))?;
                let layout = &domain.window(*id).expect("session window exists").layout;
                layout_to_rects(layout, rect_for(bound), DEFAULT_MIN_COLS, DEFAULT_MIN_ROWS)
                    .map_err(control_geometry_error)?;
            }
        }
        let mut domain = domain;
        let doorbell_client = domain.mint_client().map_err(control_domain_error)?;
        let host_viewports = bounds
            .values()
            .map(|bound| {
                (
                    bound.window_id,
                    ClientViewport {
                        cols: bound.cols,
                        rows: bound.rows,
                        cell_width_px: None,
                        cell_height_px: None,
                    },
                )
            })
            .collect();
        Ok(Self {
            activity: None,
            shutdown_pending: false,
            #[cfg(any(unix, windows))]
            pending_handoff: None,
            handed_over: false,
            domain,
            active_clients: HashSet::new(),
            client_spaces: HashMap::new(),
            client_views: HashMap::new(),
            client_window_views: HashMap::new(),
            bounds,
            spawn: HashMap::new(),
            sequence: 0,
            events: VecDeque::with_capacity(event_capacity),
            event_watch: Arc::default(),
            event_epoch: event_stream::new_epoch()?,
            event_capacity,
            live: None,
            pane_log_watch: PaneLogWatch::new(),
            mux_socket: None,
            supervisor: None,
            mail_attention: HashMap::new(),
            attention: HashMap::new(),
            team_attention: HashMap::new(),
            pane_status: HashMap::new(),
            program_status_display: true,
            program_status_cache: HashMap::new(),
            program_status_last_update: HashMap::new(),
            program_status_deferred: HashSet::new(),
            resume_handoffs: HashMap::new(),
            resume_claimed: HashMap::new(),
            mail_rev: HashMap::new(),
            write_ledger: HashMap::new(),
            last_input_at_ms: HashMap::new(),
            pane_write_receipts: HashMap::new(),
            #[cfg(test)]
            inject_agent_override: None,
            activity_processes: Mutex::new(None),
            last_output_at_ms: HashMap::new(),
            pane_idle_fired: HashSet::new(),
            output_bytes: HashMap::new(),
            client_pane_focus: HashMap::new(),
            client_viewports: HashMap::new(),
            host_viewports,
            latest_client: HashMap::new(),
            host_clients: HashSet::new(),
            stream_clients: Vec::new(),
            remote_size: RemoteSizePolicy::Latest,
            mail_inject: HashMap::new(),
            mail_inject_last: HashMap::new(),
            mail_inject_log: HashMap::new(),
            mail_awaiting_agent: HashMap::new(),
            mail_agent_poll_at_ms: 0,
            mail_nudges: HashMap::new(),
            mail_store: crate::mailbox::Store::open_in_memory().map_err(|error| {
                ControlError::new(
                    ControlErrorCode::Internal,
                    format!("open in-memory mailbox: {error}"),
                )
            })?,
            mail_watch: std::sync::Arc::new(crate::mailbox::MailboxWatch::new()),
            mail_aliases: HashMap::new(),
            client_agents: HashMap::new(),
            doorbell_client,
            pane_log_path: None,
            last_pane_log_persist: None,
            pane_log_persist_mark: 0,
            pane_log_worker: None,
            pane_log_pending_mark: None,
            pane_log_captured: std::collections::HashMap::new(),
            pane_log_capture: None,
            taken_over_panes: HashSet::new(),
        })
    }

    /// Enable the process-local activity feed. Repeated calls preserve its epoch.
    pub fn enable_activity(&mut self) -> Result<(), ControlError> {
        if self.activity.is_none() {
            self.activity = Some(
                crate::activity::ActivityFeed::new()
                    .map_err(|message| ControlError::new(ControlErrorCode::Internal, message))?,
            );
        }
        Ok(())
    }

    /// Stop the activity feed and drop its ring. Later publishes and reads
    /// get `activity_disabled`; sessions and mail are untouched.
    pub fn disable_activity(&mut self) {
        self.activity = None;
    }

    /// Whether the activity feed is on.
    pub fn activity_enabled(&self) -> bool {
        self.activity.is_some()
    }

    pub(crate) fn plugin_activity_epoch(&self) -> Option<String> {
        self.activity.as_ref().map(|feed| feed.epoch().to_owned())
    }

    pub(crate) fn plugin_activity_page(
        &self,
        cursor: Option<crate::activity::ActivityCursor>,
        limit: u16,
    ) -> Result<crate::activity::ActivityPage, pmux_plugin_api::host::pmux::activity::read::Error>
    {
        use pmux_plugin_api::host::pmux::activity::read::Error;
        let mut page = self
            .activity
            .as_ref()
            .ok_or(Error::FeedDisabled)?
            .read(cursor, usize::from(limit))
            .map_err(|_| Error::InvalidRequest)?;
        page.sessions = Some(self.activity_sessions());
        Ok(page)
    }

    /// Remove an agent session only when no pane currently has a live child.
    /// The check and destruction share the control-plane lock, so a session
    /// cannot become live between the safety check and topology removal.
    pub(crate) fn plugin_remove_stopped_session(
        &mut self,
        session_raw: u64,
    ) -> Result<pmux_plugin_api::host::pmux::activity::manage::Removal, String> {
        use pmux_plugin_api::host::pmux::activity::manage::Removal;

        let session = session_id(session_raw).map_err(|error| error.to_string())?;
        let Some(tracked) = self.domain.session(session) else {
            return Ok(Removal::Missing);
        };
        if tracked.agent_id.is_none() {
            return Err("stopped-session cleanup is limited to agent sessions".into());
        }
        let live = tracked
            .windows
            .iter()
            .filter_map(|id| self.domain.window(*id))
            .flat_map(|window| window.layout.panes())
            .any(|pane| {
                self.live
                    .as_ref()
                    .is_some_and(|live| live.child_pid(pane.get()).is_some())
            });
        if live {
            return Ok(Removal::Live);
        }
        self.destroy_session(session_raw)
            .map(|_| Removal::Removed)
            .map_err(|error| error.to_string())
    }

    /// Process facts for `roots`, read at most once per
    /// [`ACTIVITY_PROCESS_TTL`] for the same set of panes. Every activity read
    /// shares it: native and plug-in reads, paged reads, a monitor's polls and
    /// the session projection's feed reads. The projection's run-identity
    /// check takes its own batched read once per tick instead.
    fn activity_pane_processes(&self, mut roots: Vec<u32>) -> Arc<crate::procinfo::PaneProcesses> {
        roots.sort_unstable();
        roots.dedup();
        let mut cached = self
            .activity_processes
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        if let Some(cached) = cached
            .as_ref()
            .filter(|cached| cached.roots == roots && cached.at.elapsed() < ACTIVITY_PROCESS_TTL)
        {
            return Arc::clone(&cached.processes);
        }
        let processes = Arc::new(crate::procinfo::PaneProcesses::read(&roots));
        *cached = Some(CachedPaneProcesses {
            at: Instant::now(),
            roots,
            processes: Arc::clone(&processes),
        });
        processes
    }

    fn activity_sessions(&self) -> prismattyc_core::activity::ActivitySessions {
        use prismattyc_core::activity::{ActivityProgramStatus, ActivitySession, ActivitySessions};
        let observed_at_ms = now_unix_ms();
        let child_pid = |pane: &PaneId| {
            self.live
                .as_ref()
                .and_then(|live| live.child_pid(pane.get()))
        };
        let seat_panes = self
            .domain
            .sessions()
            .filter_map(|session| {
                let seat = crate::mailbox::AgentId::new(session.agent_id.clone()?).ok()?;
                let panes = session
                    .windows
                    .iter()
                    .filter_map(|id| self.domain.window(*id))
                    .flat_map(|window| window.layout.panes())
                    .collect::<Vec<_>>();
                Some((session, seat, panes))
            })
            .collect::<Vec<_>>();
        let processes = self.activity_pane_processes(
            seat_panes
                .iter()
                .flat_map(|(_, _, panes)| panes.iter().filter_map(child_pid))
                .collect(),
        );
        let seats = seat_panes
            .into_iter()
            .map(|(session, seat, panes)| {
                let last_output_at_ms = panes
                    .iter()
                    .filter_map(|pane| self.last_output_at_ms.get(&pane.get()).copied())
                    .max();
                let roots = panes.iter().filter_map(child_pid).collect::<Vec<_>>();
                let live = !roots.is_empty();
                let foregrounds = roots
                    .iter()
                    .map(|root| processes.get(*root).foreground)
                    .collect::<Vec<_>>();
                let foreground = [
                    crate::procinfo::TerminalForeground::Agent,
                    crate::procinfo::TerminalForeground::Other,
                    crate::procinfo::TerminalForeground::Shell,
                ]
                .into_iter()
                .find(|candidate| foregrounds.contains(candidate))
                .unwrap_or(crate::procinfo::TerminalForeground::Unknown);
                let state =
                    activity_session_state(live, foreground, last_output_at_ms, observed_at_ms);
                let agents = roots
                    .iter()
                    .map(|root| processes.get(*root))
                    .filter(|process| crate::inject_agent_slug(process.agent).is_some())
                    .collect::<Vec<_>>();
                let harnesses = agents
                    .iter()
                    .filter_map(|process| crate::inject_agent_slug(process.agent))
                    .collect::<HashSet<_>>();
                let harness = (harnesses.len() == 1)
                    .then(|| harnesses.into_iter().next().map(str::to_owned))
                    .flatten();
                let project_names = agents
                    .iter()
                    .map(|process| process.cwd.as_deref().and_then(activity_project_name))
                    .collect::<Option<Vec<_>>>()
                    .map(|names| names.into_iter().collect::<HashSet<_>>());
                let project = project_names
                    .filter(|names| !agents.is_empty() && names.len() == 1)
                    .and_then(|mut names| names.drain().next());
                let model = self
                    .activity
                    .as_ref()
                    .and_then(|feed| feed.latest_model_for_seat(&seat));
                ActivitySession {
                    seat,
                    session_id: session.id.get(),
                    state,
                    last_output_at_ms,
                    harness,
                    model,
                    quota: None,
                    project,
                    program_statuses: if self.program_status_display {
                        panes
                            .iter()
                            .filter_map(|pane| {
                                self.program_status_cache
                                    .get(&pane.get())
                                    .cloned()
                                    .map(|program| ActivityProgramStatus {
                                        pane_id: pane.get(),
                                        program,
                                    })
                            })
                            .collect()
                    } else {
                        Vec::new()
                    },
                }
            })
            .collect();
        ActivitySessions {
            observed_at_ms,
            seats,
        }
    }

    /// `[mux] remote_size` policy. Default is [`RemoteSizePolicy::Latest`].
    pub fn set_remote_size(&mut self, policy: RemoteSizePolicy) {
        self.remote_size = policy;
    }

    /// Show or hide program reports without restarting panes or changing activity state.
    pub fn set_program_status_display(&mut self, enabled: bool) {
        if self.program_status_display != enabled {
            let cached_panes = self
                .program_status_cache
                .keys()
                .copied()
                .collect::<Vec<_>>();
            self.program_status_display = enabled;
            self.program_status_cache.clear();
            self.program_status_last_update.clear();
            self.program_status_deferred.clear();
            if enabled {
                let (_, live_panes) = self.live_session_and_pane_ids();
                self.program_status_deferred.extend(live_panes);
            } else {
                for pane_id in cached_panes {
                    let _ = self.emit(Event::ProgramStatusChanged { pane_id });
                }
            }
        }
    }

    pub fn program_status_display(&self) -> bool {
        self.program_status_display
    }

    /// Build the long-lived Phase 2B server state.
    ///
    /// Every existing pane must have one structured spawn specification. All
    /// children are started before the plane is returned, so callers never
    /// publish a socket for a partially initialized domain.
    ///
    /// `mux_socket` is the intended bind path. Guests receive it as
    /// `PMUX_SOCKET` at spawn, before the listener exists.
    ///
    /// When `HIVE_SOCKET` is set in the server environment, a supervisor sink is
    /// armed: Hive-seated panes (those whose `SpawnSpec.env` carries `HIVE_CELL`)
    /// will best-effort emit `supervisor.cell_exited` on the child liveness edge
    /// (ADR-0037 §3). Absent `HIVE_SOCKET`, no supervisor traffic is attempted.
    pub fn new_live(
        domain: Domain,
        window_bounds: impl IntoIterator<Item = WindowBounds>,
        event_capacity: Option<usize>,
        pane_spawns: impl IntoIterator<Item = (u64, SpawnSpec)>,
        mux_socket: Option<PathBuf>,
    ) -> Result<Self, ControlError> {
        let mut plane = Self::new(domain, window_bounds, event_capacity)?;
        if let Some(ref path) = mux_socket {
            if !path.is_absolute() {
                return Err(ControlError::new(
                    ControlErrorCode::InvalidRequest,
                    "mux socket must be an absolute path",
                ));
            }
            if path.to_str().is_none() {
                return Err(ControlError::new(
                    ControlErrorCode::InvalidRequest,
                    "mux socket must be UTF-8",
                ));
            }
        }
        plane.mux_socket = mux_socket;
        let mut spawns = HashMap::new();
        for (pane_raw, spawn) in pane_spawns {
            spawn.validate()?;
            let pane = pane_id(pane_raw)?;
            if plane.domain.pane(pane).is_none() {
                return Err(stale_id("pane", pane_raw));
            }
            if spawns.insert(pane_raw, spawn).is_some() {
                return Err(ControlError::new(
                    ControlErrorCode::InvalidRequest,
                    format!("duplicate spawn spec for pane {pane_raw}"),
                ));
            }
        }
        let geometry = plane.all_geometry()?;
        if geometry
            .iter()
            .any(|pane| !spawns.contains_key(&pane.pane_id))
        {
            return Err(ControlError::new(
                ControlErrorCode::InvalidRequest,
                "every live pane requires one spawn spec",
            ));
        }
        let live = LiveRuntime::spawn_with_watch(
            &geometry,
            &spawns,
            plane.mux_socket.clone(),
            std::sync::Arc::clone(&plane.pane_log_watch),
        )
        .map_err(live_internal_error)?;
        plane.spawn = spawns;
        plane.live = Some(live);
        plane.supervisor = hive_supervisor_from_env();
        Ok(plane)
    }

    /// The plane a live update hands over: the previous server's sessions,
    /// with each pane's running program adopted from `panes`. A pane that
    /// cannot be adopted starts its launch command again, as after a restart;
    /// its id is returned so its program resume can run.
    #[cfg(any(unix, windows))]
    pub(crate) fn new_adopted(
        domain: Domain,
        window_bounds: impl IntoIterator<Item = WindowBounds>,
        pane_spawns: impl IntoIterator<Item = (u64, SpawnSpec)>,
        mux_socket: PathBuf,
        panes: Vec<crate::handoff::KeptPane>,
    ) -> Result<(Self, Vec<u64>), ControlError> {
        let mut plane = Self::new(domain, window_bounds, None)?;
        plane.mux_socket = Some(mux_socket);
        let mut spawns = HashMap::new();
        for (pane_raw, spawn) in pane_spawns {
            spawn.validate()?;
            spawns.insert(pane_raw, spawn);
        }
        let (mut live, failed) = LiveRuntime::adopt_handoff(
            panes,
            plane.mux_socket.clone(),
            std::sync::Arc::clone(&plane.pane_log_watch),
        );
        for (id, error) in failed {
            eprintln!("pmuxd: pane {id} was not taken over ({error:#}); starting it again");
        }
        let mut respawned = Vec::new();
        for pane in plane.all_geometry()? {
            if live.has_pane(pane.pane_id) {
                plane.taken_over_panes.insert(pane.pane_id);
                continue;
            }
            let spawn = spawns
                .get(&pane.pane_id)
                .ok_or_else(|| stale_id("pane", pane.pane_id))?;
            live.spawn_pane(pane, spawn, None, None)
                .map_err(live_internal_error)?;
            respawned.push(pane.pane_id);
        }
        plane.spawn = spawns;
        plane.live = Some(live);
        plane.supervisor = hive_supervisor_from_env();
        Ok((plane, respawned))
    }

    pub fn is_live(&self) -> bool {
        self.live.is_some()
    }

    pub(crate) fn pane_log_watch(&self) -> std::sync::Arc<PaneLogWatch> {
        std::sync::Arc::clone(&self.pane_log_watch)
    }

    #[cfg(test)]
    pub(crate) fn shrink_pane_log_for_test(&mut self, pane_id: u64, cap: usize) {
        if let Some(live) = self.live.as_mut() {
            live.shrink_pane_log(pane_id, cap);
        }
    }

    #[cfg(test)]
    pub(crate) fn drain_for_test(&mut self) {
        self.drain_live();
    }

    #[cfg(test)]
    pub(crate) fn stamp_last_output_at_ms(&mut self, pane_raw: u64, ms: u64) {
        self.last_output_at_ms.insert(pane_raw, ms);
    }

    #[cfg(test)]
    pub(crate) fn stamp_last_input_at_ms(&mut self, pane_raw: u64, ms: u64) {
        self.last_input_at_ms.insert(pane_raw, ms);
    }

    #[cfg(test)]
    pub(crate) fn stamp_write_ledger(&mut self, pane_raw: u64, at_ms: u64, ended_cr: bool) {
        self.write_ledger.insert(pane_raw, (at_ms, ended_cr));
    }

    #[cfg(test)]
    pub(crate) fn record_output_bytes(&mut self, pane_raw: u64, nbytes: usize) {
        self.note_output_bytes(pane_raw, nbytes, now_unix_ms());
    }

    #[cfg(test)]
    pub(crate) fn clear_output_bytes(&mut self, pane_raw: u64) {
        self.output_bytes.remove(&pane_raw);
    }

    #[cfg(test)]
    pub(crate) fn mail_inject_writes(&self, pane_raw: u64) -> u32 {
        self.mail_inject
            .get(&pane_raw)
            .map(|record| record.writes)
            .unwrap_or(0)
    }

    /// Fire one [`Event::PaneIdle`] per pane whose last PTY output is older
    /// than [`PANE_IDLE_TRIGGER_MS`]. Edge-triggered: a pane fires once per
    /// quiet episode and new output (via [`emit_output_activity`]) re-arms
    /// it. Panes with no output history never fire. Called from the
    /// maintenance tick; tests call it directly.
    pub(crate) fn check_pane_idle(&mut self) {
        let now = now_unix_ms();
        let mut quiet = Vec::new();
        for (&pane_id, &at_ms) in self.last_output_at_ms.iter() {
            if self.pane_idle_fired.contains(&pane_id) {
                continue;
            }
            let idle_ms = now.saturating_sub(at_ms);
            if idle_ms >= PANE_IDLE_TRIGGER_MS {
                quiet.push((pane_id, idle_ms));
            }
        }
        for (pane_id, idle_ms) in quiet {
            self.pane_idle_fired.insert(pane_id);
            self.emit(Event::PaneIdle { pane_id, idle_ms });
        }
    }

    pub(crate) fn retry_mail_nudges(&mut self) {
        self.poll_mail_awaiting_agent();
        let now = now_unix_ms();
        let due: Vec<(u64, MailNudge)> = self
            .mail_nudges
            .iter()
            .filter_map(|(&pane_raw, &nudge)| (nudge.due_at_ms <= now).then_some((pane_raw, nudge)))
            .collect();
        for (pane_raw, nudge) in due {
            self.mail_nudges.remove(&pane_raw);
            let current = self.mail_attention.get(&pane_raw);
            if current.is_none_or(|attention| {
                attention.depth == 0
                    || attention.queue_rev != nudge.queue_rev
                    || attention.wake != Some(MailWake::Armed)
            }) {
                continue;
            }
            let result = self.gated_mail_inject(
                self.doorbell_client,
                pane_raw,
                nudge.queue_rev,
                1,
                nudge.verification,
            );
            let retry = match result {
                Ok(ControlResponseData::MailInject {
                    outcome: MailInjectOutcome::DeferredNoAgent,
                    ..
                }) => {
                    // A shell with no agent stays lit, but it is not retried
                    // on every tick. poll_mail_awaiting_agent resumes once an
                    // agent CLI is the foreground.
                    self.mail_awaiting_agent.insert(pane_raw, nudge.queue_rev);
                    false
                }
                Ok(ControlResponseData::MailInject { outcome, .. }) => {
                    matches!(
                        outcome,
                        MailInjectOutcome::DeferredBusy
                            | MailInjectOutcome::DeferredDirty
                            | MailInjectOutcome::DeferredTyping
                            | MailInjectOutcome::DeferredLease
                            | MailInjectOutcome::DeferredFocused
                    ) || (nudge.verification && outcome == MailInjectOutcome::DeferredHide)
                }
                Err(_) => true,
                Ok(_) => false,
            };
            let still_lit = self.mail_attention.get(&pane_raw).is_some_and(|attention| {
                attention.depth > 0
                    && attention.queue_rev == nudge.queue_rev
                    && attention.wake == Some(MailWake::Armed)
            });
            if retry && still_lit {
                let due_at_ms = now.saturating_add(MAIL_INJECT_NUDGE_DELAY_MS);
                self.mail_nudges.insert(
                    pane_raw,
                    MailNudge {
                        queue_rev: nudge.queue_rev,
                        due_at_ms,
                        verification: nudge.verification,
                    },
                );
            }
        }
    }

    /// Resume inject for panes that were waiting on an agent CLI, once one
    /// is the foreground. Unchanged "no agent" outcomes are not retried.
    fn poll_mail_awaiting_agent(&mut self) {
        if self.mail_awaiting_agent.is_empty() {
            return;
        }
        let now = now_unix_ms();
        if self.mail_agent_poll_at_ms != 0
            && now.saturating_sub(self.mail_agent_poll_at_ms) < MAIL_AGENT_POLL_MS
        {
            return;
        }
        self.mail_agent_poll_at_ms = now;
        let waiting: Vec<(u64, u64)> = self
            .mail_awaiting_agent
            .iter()
            .map(|(&pane, &queue_rev)| (pane, queue_rev))
            .collect();
        for (pane_raw, queue_rev) in waiting {
            let still_lit = self.mail_attention.get(&pane_raw).is_some_and(|attention| {
                attention.depth > 0
                    && attention.queue_rev == queue_rev
                    && attention.wake == Some(MailWake::Armed)
            });
            if !still_lit {
                self.mail_awaiting_agent.remove(&pane_raw);
                continue;
            }
            if self.foreground_agent_for(pane_raw) == crate::InjectAgent::Unknown {
                continue;
            }
            self.mail_awaiting_agent.remove(&pane_raw);
            self.mail_nudges.insert(
                pane_raw,
                MailNudge {
                    queue_rev,
                    due_at_ms: now,
                    verification: false,
                },
            );
        }
    }

    fn drain_live(&mut self) -> bool {
        let (notices, activity, more) = match self.live.as_mut() {
            Some(live) => live.drain(),
            None => return false,
        };
        if let Some(sink) = self.supervisor.as_ref() {
            for notice in notices {
                sink.try_emit(notice);
            }
        }
        let mut active_panes = activity
            .iter()
            .map(|tick| tick.pane_id)
            .collect::<HashSet<_>>();
        active_panes.extend(std::mem::take(&mut self.program_status_deferred));
        for tick in activity {
            if let Some(exit) = tick.child_exit {
                self.record_event(HistoryEvent::ChildExited {
                    pane_id: tick.pane_id,
                    exit,
                });
            }
            if let Some(message) = tick.attention {
                self.attention.insert(tick.pane_id, message.clone());
                let _ = self.emit(Event::PaneAttention {
                    pane_id: tick.pane_id,
                    message,
                });
            }
            self.emit_output_activity(tick.pane_id, tick.revision, tick.child_alive, tick.nbytes);
        }
        self.sync_program_status_cache(active_panes);
        more
    }

    fn sync_program_status_cache(&mut self, pane_ids: HashSet<u64>) {
        let now = Instant::now();
        for pane_id in pane_ids {
            let current = self
                .program_status_display
                .then(|| self.live.as_ref()?.program_status(pane_id))
                .flatten()
                .map(program_status_view);
            if self.program_status_cache.get(&pane_id) == current.as_ref() {
                continue;
            }
            if !program_status_update_allowed(
                self.program_status_last_update.get(&pane_id).copied(),
                now,
            ) {
                self.program_status_deferred.insert(pane_id);
                continue;
            }
            match current {
                Some(program) => {
                    self.program_status_cache.insert(pane_id, program);
                }
                None => {
                    self.program_status_cache.remove(&pane_id);
                }
            }
            self.program_status_last_update.insert(pane_id, now);
            let _ = self.emit(Event::ProgramStatusChanged { pane_id });
        }
    }

    pub fn sequence(&self) -> u64 {
        self.sequence
    }

    fn require_client_space(&self, client: ClientId, pane: PaneId) -> Result<(), ControlError> {
        let Some(expected) = self.client_spaces.get(&client) else {
            return Ok(());
        };
        let window = self
            .domain
            .pane_owner(pane)
            .ok_or_else(|| stale_id("pane", pane.get()))?;
        let owner = self
            .domain
            .sessions()
            .find(|s| s.windows.contains(&window))
            .and_then(|s| s.space_id.as_ref());
        if owner != Some(expected) {
            return Err(ControlError::new(
                ControlErrorCode::InputRouteUnavailable,
                "pane moved to another Space; refresh this view",
            ));
        }
        Ok(())
    }

    /// Every running session's id and every pane's id.
    fn live_session_and_pane_ids(&self) -> (BTreeSet<u64>, BTreeSet<u64>) {
        let mut sessions = BTreeSet::new();
        let mut panes = BTreeSet::new();
        for session in self.domain.sessions() {
            sessions.insert(session.id.get());
            for window in session
                .windows
                .iter()
                .filter_map(|id| self.domain.window(*id))
            {
                panes.extend(window.layout.panes().into_iter().map(PaneId::get));
            }
        }
        (sessions, panes)
    }

    fn require_active_client(&self, raw: u64) -> Result<ClientId, ControlError> {
        let client = client_id(raw)?;
        if self.active_clients.contains(&client) {
            Ok(client)
        } else {
            Err(stale_id("client", raw))
        }
    }

    fn pane_is_focused(&self, pane_raw: u64) -> bool {
        self.client_pane_focus
            .values()
            .any(|focused| *focused == pane_raw)
    }

    fn pane_ledger(&self, pane_raw: u64) -> PaneInputLedger {
        let controller_id = pane_id(pane_raw)
            .ok()
            .and_then(|pane| self.domain.pane(pane))
            .and_then(|pane| pane.controller)
            .map(|id| id.get());
        let (last_controller_write_at_ms, last_write_ended_with_cr) = self
            .write_ledger
            .get(&pane_raw)
            .copied()
            .map(|(at, cr)| (Some(at), cr))
            .unwrap_or((None, false));
        let last_output_at_ms = self.last_output_at_ms.get(&pane_raw).copied();
        let last_input_at_ms = self.last_input_at_ms.get(&pane_raw).copied();
        let now = now_unix_ms();
        PaneInputLedger {
            last_output_at_ms,
            focused: self.pane_is_focused(pane_raw),
            controller_id,
            last_controller_write_at_ms,
            last_write_ended_with_cr,
            // Lease release does not clear this. A 750 ms idle is not a CR.
            dirty_input: dirty_input_still_open(
                last_controller_write_at_ms,
                last_write_ended_with_cr,
                last_output_at_ms,
                now,
            ),
            last_input_at_ms,
        }
    }

    fn mail_attention_response(&self, pane_raw: u64) -> ControlResponseData {
        ControlResponseData::MailAttention {
            pane_id: pane_raw,
            attention: self.mail_attention.get(&pane_raw).cloned(),
            ledger: self.pane_ledger(pane_raw),
        }
    }

    fn raise_attention(
        &mut self,
        client_raw: u64,
        pane_raw: u64,
        message: String,
    ) -> Result<ControlResponseData, ControlError> {
        let _ = self.require_active_client(client_raw)?;
        let pane = pane_id(pane_raw)?;
        if self.domain.pane(pane).is_none() {
            return Err(stale_id("pane", pane_raw));
        }
        validate_attention_message(&message)?;
        if self
            .team_attention
            .get(&pane_raw)
            .is_some_and(|request| request.message == message)
        {
            return Ok(ControlResponseData::Mutation {
                ack: MutationAck {
                    sequence: self.sequence,
                },
            });
        }
        // Do not reuse a request revision when a daemon restarts and IDs recycle.
        // Thirteen hex digits also round-trip exactly through JSON number clients.
        let random = crate::new_space_id()
            .map_err(|error| ControlError::new(ControlErrorCode::Internal, error.to_string()))?;
        let revision = u64::from_str_radix(&random[..13], 16)
            .map_err(|error| ControlError::new(ControlErrorCode::Internal, error.to_string()))?;
        self.ensure_sequence_capacity()?;
        self.attention.insert(pane_raw, message.clone());
        let sequence = self.emit(Event::PaneAttention {
            pane_id: pane_raw,
            message: message.clone(),
        });
        self.team_attention.insert(
            pane_raw,
            crate::team_attention::AttentionRequest {
                pane_id: pane_raw,
                revision,
                message,
                source: "explicit attention request".into(),
                raised_at_ms: now_unix_ms(),
                snoozed_until_ms: 0,
            },
        );
        Ok(ControlResponseData::Mutation {
            ack: MutationAck { sequence },
        })
    }

    pub fn set_mail_store(&mut self, store: crate::mailbox::Store) {
        self.mail_store = store;
    }

    fn update_team_attention(
        &mut self,
        client: u64,
        pane: u64,
        revision: u64,
        expected_space: String,
        expected_session: u64,
        action: crate::team_attention::AttentionAction,
    ) -> Result<ControlResponseData, ControlError> {
        self.require_active_client(client)?;
        if !self.snapshot()?.sessions.iter().any(|session| {
            session.id == expected_session
                && session.space_id.as_deref() == Some(expected_space.as_str())
                && session
                    .windows
                    .iter()
                    .flat_map(|window| &window.panes)
                    .any(|p| p.id == pane)
        }) {
            return Err(ControlError::new(
                ControlErrorCode::StaleId,
                "session moved or changed; refresh its owning Space",
            ));
        }
        if self.domain.pane(pane_id(pane)?).is_none() {
            return Err(stale_id("pane", pane));
        }
        let current = self
            .team_attention
            .get(&pane)
            .filter(|r| r.revision == revision)
            .ok_or_else(|| {
                ControlError::new(
                    ControlErrorCode::StaleRequestId,
                    "attention changed; refresh the session details",
                )
            })?;
        match action {
            crate::team_attention::AttentionAction::Resolve => {
                let message = current.message.clone();
                self.ensure_sequence_capacity()?;
                self.team_attention.remove(&pane);
                // A mail notification may have replaced the generic hint.
                if self.attention.get(&pane) == Some(&message) {
                    self.attention.remove(&pane);
                    self.emit(Event::PaneAttentionCleared { pane_id: pane });
                }
            }
            crate::team_attention::AttentionAction::Snooze { seconds } => {
                if !(1..=86_400).contains(&seconds) {
                    return Err(ControlError::new(
                        ControlErrorCode::InvalidRequest,
                        "snooze must be between 1 and 86400 seconds",
                    ));
                }
                self.team_attention.get_mut(&pane).unwrap().snoozed_until_ms =
                    now_unix_ms().saturating_add(u64::from(seconds) * 1000);
            }
        }
        Ok(ControlResponseData::AttentionRequests {
            requests: self.team_attention.values().cloned().collect(),
        })
    }

    /// Enable pane-log persist at `path` and restore if a file is already there.
    pub fn set_pane_log_path(&mut self, path: PathBuf) -> std::io::Result<()> {
        crate::private_fs::repair_if_exists(&path)?;
        let worker = PersistWorker::start()?;
        self.pane_log_worker.take();
        self.pane_log_pending_mark = None;
        self.pane_log_captured.clear();
        self.pane_log_capture = None;
        self.pane_log_path = Some(path);
        self.restore_pane_logs();
        self.pane_log_worker = Some(worker);
        Ok(())
    }

    /// End every live pane at daemon shutdown. Call after `flush_pane_logs`,
    /// which records the scrollback the next daemon restores.
    pub(crate) fn close_live_panes(&mut self) {
        if let Some(live) = self.live.as_mut() {
            live.close_all();
        }
    }

    pub(crate) fn flush_pane_logs(&mut self) {
        // Shutdown must finish the older write before publishing the final state.
        self.pane_log_worker.take();
        if self.handed_over {
            return;
        }
        self.pane_log_pending_mark = None;
        self.pane_log_capture = None;
        let Some(path) = self.pane_log_path.clone() else {
            return;
        };
        let keys = self.persist_keys();
        let Some(live) = self.live.as_ref() else {
            return;
        };
        let file = PersistFile::from_panes(
            live.export_persist(&keys, &EmulatorStateCodec),
            ScreenCodec::id(&EmulatorStateCodec),
        );
        if write_persist(&path, &file).is_ok() {
            self.last_pane_log_persist = Some(Instant::now());
            self.pane_log_persist_mark = live.persist_mark(&keys);
        }
    }

    /// `(pane_id, session name, pane_index)` in session order. Restore keys on this.
    fn persist_keys(&self) -> Vec<(u64, String, usize)> {
        let mut keys = Vec::new();
        for session in self.domain.sessions() {
            let mut pane_index = 0usize;
            for window_id in &session.windows {
                let Some(window) = self.domain.window(*window_id) else {
                    continue;
                };
                for pane in window.layout.panes() {
                    keys.push((pane.get(), session.name.clone(), pane_index));
                    pane_index += 1;
                }
            }
        }
        keys
    }

    fn maybe_persist_pane_logs(&mut self) {
        let Some(worker) = self.pane_log_worker.as_ref() else {
            return;
        };
        if let Some((success, compact)) = worker.completed() {
            if let Some(mark) = self.pane_log_pending_mark.take() {
                if success {
                    self.pane_log_persist_mark = mark;
                }
                if !success || compact {
                    self.pane_log_captured.clear();
                }
            }
        }
        if self.pane_log_pending_mark.is_some() {
            return;
        }
        let Some(live) = self.live.as_ref() else {
            return;
        };
        if self.pane_log_capture.is_none() {
            let keys = self.persist_keys();
            let mark = live.persist_mark(&keys);
            if mark == self.pane_log_persist_mark
                || self
                    .last_pane_log_persist
                    .is_some_and(|at| at.elapsed() < PERSIST_CADENCE)
            {
                return;
            }
            self.pane_log_capture = Some(CheckpointCapture {
                keys: keys.clone().into(),
                restore_keys: keys,
                panes: Vec::new(),
                captured: std::collections::HashMap::new(),
                mark,
            });
            self.last_pane_log_persist = Some(Instant::now());
        }
        let Some(path) = self.pane_log_path.clone() else {
            return;
        };
        let current_keys = self.persist_keys();
        if self
            .pane_log_capture
            .as_ref()
            .is_some_and(|capture| capture.restore_keys != current_keys)
        {
            self.pane_log_capture = None;
            return;
        }
        let capture = self.pane_log_capture.as_mut().unwrap();
        if let Some(key) = capture.keys.pop_front() {
            let (panes, captured) = live.capture_persist(&[key], &self.pane_log_captured);
            capture.panes.extend(panes);
            capture.captured.extend(captured);
        }
        if !capture.keys.is_empty() {
            return;
        }
        let capture = self.pane_log_capture.take().unwrap();
        // Rate-limit failed writes as well as successful ones. A slow writer
        // cannot queue unbounded snapshots or hold up incoming keystrokes.
        if worker.submit(path, capture.panes) {
            self.pane_log_pending_mark = Some(capture.mark);
            self.pane_log_captured = capture.captured;
        }
    }

    fn restore_pane_logs(&mut self) {
        let Some(path) = self.pane_log_path.clone() else {
            return;
        };
        if !path.exists() {
            return;
        }
        // A pane taken over live brought its screen, newer than the last
        // checkpoint, and its program is still running: restoring the
        // checkpoint over it would drop that output and start the program's
        // screen on a new line, as if the program had been started again.
        let taken_over = std::mem::take(&mut self.taken_over_panes);
        let keys: Vec<_> = self
            .persist_keys()
            .into_iter()
            .filter(|(pane, _, _)| !taken_over.contains(pane))
            .collect();
        let Some(live) = self.live.as_mut() else {
            return;
        };
        match read_persist(&path) {
            Ok(file) => {
                match file.validate(
                    crate::pane_log_persist::PERSIST_FORMAT,
                    ScreenCodec::id(&EmulatorStateCodec),
                ) {
                    Ok(()) => live.restore_persist(&file.panes, &keys, &EmulatorStateCodec),
                    // The reset notice replaces a screen: never a live one.
                    Err(_) if !taken_over.is_empty() => {}
                    Err(fail) => live.reset_first_pane_log(fail.log_reason()),
                }
            }
            Err(_) if !taken_over.is_empty() => {}
            Err(_) => live.reset_first_pane_log("corrupt persist"),
        }
    }

    /// The shared mail-arrival signal. Client threads clone this to park
    /// on `MailWait` without holding the plane lock.
    pub fn mail_watch(&self) -> std::sync::Arc<crate::mailbox::MailboxWatch> {
        std::sync::Arc::clone(&self.mail_watch)
    }

    /// The connection's asserted agent identity.
    fn mail_agent(&self, client_raw: u64) -> Result<String, ControlError> {
        let client = self.require_active_client(client_raw)?;
        let agent = self.client_agents.get(&client).cloned().ok_or_else(|| {
            ControlError::new(
                ControlErrorCode::InvalidRequest,
                "no agent identity: send MailHello first (pmux mail --as <agent>)",
            )
        })?;
        self.mail_store
            .resolve(&agent)
            .map_err(Self::mail_store_error)
    }

    /// Depth for `agent`, for the `MailWait` predicate. Runs under the
    /// plane lock, briefly, inside `MailboxWatch::wait_until`.
    pub fn mail_depth_for(&self, agent: &str) -> Result<(u32, u32), ControlError> {
        let agent = self
            .mail_store
            .resolve(agent)
            .map_err(Self::mail_store_error)?;
        let agent = crate::mailbox::AgentId::new(agent).map_err(|error| {
            ControlError::new(ControlErrorCode::InvalidRequest, error.to_string())
        })?;
        self.mail_store.depth(&agent).map_err(|error| {
            ControlError::new(
                ControlErrorCode::Internal,
                format!("mailbox depth: {error}"),
            )
        })
    }

    fn mail_store_error(error: rusqlite::Error) -> ControlError {
        ControlError::new(
            ControlErrorCode::Internal,
            format!("mailbox store: {error}"),
        )
    }

    fn mail_hello(
        &mut self,
        client_raw: u64,
        agent: String,
    ) -> Result<ControlResponseData, ControlError> {
        let client = self.require_active_client(client_raw)?;
        let agent = crate::mailbox::AgentId::new(agent)
            .map_err(|error| {
                ControlError::new(ControlErrorCode::InvalidRequest, error.to_string())
            })?
            .to_string();
        let agent = self
            .mail_store
            .resolve(&agent)
            .map_err(Self::mail_store_error)?;
        self.client_agents.insert(client, agent.clone());
        Ok(ControlResponseData::MailSeated { agent })
    }

    /// Resolve `to` (agent id or alias) to an agent id. Unknown agents
    /// are fine — their mail queues (FR-1).
    fn mail_resolve_recipient(&self, to: &str) -> Result<crate::mailbox::AgentId, ControlError> {
        let resolved = self
            .mail_aliases
            .get(to)
            .cloned()
            .unwrap_or_else(|| to.to_string());
        let resolved = self
            .mail_store
            .resolve(&resolved)
            .map_err(Self::mail_store_error)?;
        crate::mailbox::AgentId::new(resolved).map_err(|error| {
            ControlError::new(
                ControlErrorCode::InvalidRequest,
                format!("recipient {to:?}: {error}"),
            )
        })
    }

    fn mail_send(
        &mut self,
        client_raw: u64,
        to: String,
        summary: String,
        body: String,
    ) -> Result<ControlResponseData, ControlError> {
        let from = self.mail_agent(client_raw)?;
        let to = self.mail_resolve_recipient(&to)?;
        let (id, depth) = self
            .mail_store
            .send(&from, &to, &summary, &body)
            .map_err(Self::mail_store_error)?;
        self.record_stored_mail(to.as_str(), &from, &id, depth);
        self.on_mail_stored(to.as_str(), depth);
        Ok(ControlResponseData::MailSent { id, depth })
    }

    fn mail_claim(&mut self, client_raw: u64) -> Result<ControlResponseData, ControlError> {
        let agent = self.mail_agent(client_raw)?;
        let agent = crate::mailbox::AgentId::new(agent)
            .map_err(|error| ControlError::new(ControlErrorCode::Internal, error.to_string()))?;
        let letters = self
            .mail_store
            .claim(&agent)
            .map_err(Self::mail_store_error)?;
        self.refresh_mail_attention(agent.as_str());
        Ok(ControlResponseData::MailLetters { letters })
    }

    fn mail_commit(
        &mut self,
        client_raw: u64,
        ids: Vec<String>,
    ) -> Result<ControlResponseData, ControlError> {
        let agent = self.mail_agent(client_raw)?;
        let agent = crate::mailbox::AgentId::new(agent)
            .map_err(|error| ControlError::new(ControlErrorCode::Internal, error.to_string()))?;
        let committed = self
            .mail_store
            .commit(&agent, &ids)
            .map_err(Self::mail_store_error)?;
        self.refresh_mail_attention(agent.as_str());
        Ok(ControlResponseData::MailCommitted { committed })
    }

    fn mail_release(
        &mut self,
        client_raw: u64,
        ids: Vec<String>,
    ) -> Result<ControlResponseData, ControlError> {
        let agent = self.mail_agent(client_raw)?;
        let agent = crate::mailbox::AgentId::new(agent)
            .map_err(|error| ControlError::new(ControlErrorCode::Internal, error.to_string()))?;
        let released = self
            .mail_store
            .release(&agent, &ids)
            .map_err(Self::mail_store_error)?;
        self.refresh_mail_attention(agent.as_str());
        Ok(ControlResponseData::MailReleased { released })
    }

    fn mail_inbox(&mut self, client_raw: u64) -> Result<ControlResponseData, ControlError> {
        let agent = self.mail_agent(client_raw)?;
        let (open, held) = self.mail_depth_for(&agent)?;
        self.cancel_mail_nudge_for_agent(&agent);
        Ok(ControlResponseData::MailDepth { open, held })
    }

    fn mail_who(&mut self, client_raw: u64) -> Result<ControlResponseData, ControlError> {
        let _ = self.require_active_client(client_raw)?;
        let mut peers = Vec::new();
        for session in self.domain.sessions() {
            let Some(agent_id) = session.agent_id.clone() else {
                continue;
            };
            let pane_live = self.live.as_ref().is_some_and(|live| {
                session.windows.iter().any(|window| {
                    self.domain.window(*window).is_some_and(|w| {
                        w.layout
                            .panes()
                            .iter()
                            .any(|p| live.child_pid(p.get()).is_some())
                    })
                })
            });
            let mut aliases: Vec<String> = self
                .mail_aliases
                .iter()
                .filter(|(_, owner)| **owner == agent_id)
                .map(|(name, _)| name.clone())
                .collect();
            aliases.extend(
                self.mail_store
                    .forwards(&agent_id)
                    .map_err(Self::mail_store_error)?,
            );
            aliases.sort();
            aliases.dedup();
            peers.push(MailPeer {
                agent_id,
                session: session.name.clone(),
                pane_live,
                aliases,
            });
        }
        peers.sort_by(|a, b| a.agent_id.cmp(&b.agent_id));
        Ok(ControlResponseData::MailPeers { peers })
    }

    fn mail_alias(
        &mut self,
        client_raw: u64,
        name: String,
    ) -> Result<ControlResponseData, ControlError> {
        let agent = self.mail_agent(client_raw)?;
        let name = crate::mailbox::AgentId::new(&name)
            .map_err(|error| {
                ControlError::new(
                    ControlErrorCode::InvalidRequest,
                    format!("alias {name:?} is not an agent-id charset name: {error}"),
                )
            })?
            .to_string();
        if self
            .domain
            .sessions()
            .any(|session| session.agent_id.as_deref() == Some(name.as_str()))
        {
            return Ok(ControlResponseData::MailRefused {
                reason: format!("alias {name} is a bound agent id"),
            });
        }
        let canonical = self
            .mail_store
            .resolve(&name)
            .map_err(Self::mail_store_error)?;
        if canonical != name && canonical != agent {
            return Ok(ControlResponseData::MailRefused {
                reason: format!("alias {name} is a retained mailbox address"),
            });
        }
        match self.mail_aliases.get(&name) {
            Some(owner) if *owner != agent => {
                return Ok(ControlResponseData::MailRefused {
                    reason: format!("alias {name} is taken"),
                });
            }
            _ => {}
        }
        self.mail_aliases.insert(name.clone(), agent.clone());
        Ok(ControlResponseData::MailAliased { name, agent })
    }

    fn mail_broadcast(
        &mut self,
        client_raw: u64,
        summary: String,
        body: String,
    ) -> Result<ControlResponseData, ControlError> {
        let from = self.mail_agent(client_raw)?;
        let mut recipients: Vec<crate::mailbox::AgentId> = Vec::new();
        let mut names = Vec::new();
        for session in self.domain.sessions() {
            let Some(agent_id) = session.agent_id.as_deref() else {
                continue;
            };
            if agent_id == from {
                continue;
            }
            let agent = crate::mailbox::AgentId::new(agent_id).map_err(|error| {
                ControlError::new(ControlErrorCode::Internal, error.to_string())
            })?;
            recipients.push(agent);
            names.push(agent_id.to_string());
        }
        let stored = self
            .mail_store
            .broadcast(&from, &recipients, &summary, &body)
            .map_err(Self::mail_store_error)?;
        for (agent, (id, depth)) in recipients.iter().zip(stored.iter()) {
            self.record_stored_mail(agent.as_str(), &from, id, *depth);
            self.on_mail_stored(agent.as_str(), *depth);
        }
        Ok(ControlResponseData::MailBroadcasted {
            delivered: u32::try_from(stored.len()).unwrap_or(u32::MAX),
            recipients: names,
        })
    }

    /// Validate a `MailWait` and hand the client thread what it needs to
    /// park off-lock: the caller's agent and the shared watch.
    pub fn mail_wait_prepare(
        &self,
        client_raw: u64,
    ) -> Result<(String, std::sync::Arc<crate::mailbox::MailboxWatch>), ControlError> {
        let agent = self.mail_agent(client_raw)?;
        Ok((agent, self.mail_watch()))
    }

    /// The pane the in-process doorbell nudges for `agent`: the
    /// first pane of the session's first window. Agent sessions are
    /// single-pane in practice (`pmux new --agent`); multi-pane sessions
    /// get the nudge on the first pane. `None` when the agent has no
    /// live session (mail queues silently) or the session is headless.
    fn doorbell_pane(&self, agent: &str) -> Option<u64> {
        let session = self.domain.session_by_agent(agent)?;
        let session = self.domain.session(session)?;
        let window = self.domain.window(*session.windows.first()?)?;
        window.layout.panes().first().map(|pane| pane.get())
    }

    fn cancel_mail_nudge_for_agent(&mut self, agent: &str) {
        if let Some(pane_raw) = self.doorbell_pane(agent) {
            self.mail_nudges.remove(&pane_raw);
        }
    }

    /// Metadata-only activity when the feed is on. The letter body and
    /// summary are not arguments, so they cannot be copied into the event.
    fn record_stored_mail(
        &mut self,
        recipient: &str,
        sender: &str,
        letter_id: &str,
        open_count: u32,
    ) {
        if self.activity.is_none() {
            return;
        }
        let Ok(seat) = prismattyc_core::AgentId::new(recipient) else {
            return;
        };
        let Ok(event) = prismattyc_core::activity::ActivityInput::arrival(
            seat,
            prismattyc_core::activity::ActivityKind::MailReceived,
            letter_id,
            None,
            Some(sender),
            Some(open_count),
        ) else {
            return;
        };
        if let Some(feed) = self.activity.as_mut() {
            let _ = feed.publish(event);
        }
    }

    /// In-process doorbell: one synchronous call after a letter
    /// is stored for `recipient`. Arms sticky `mail` attention on
    /// the recipient's pane and injects the `PMUX_MAIL` token
    /// plus submit bytes through the gates. Focused panes still get the
    /// token: the occupant is the agent. Busy output and unsubmitted
    /// composer text still defer. Retries continue until peek or claim.
    fn on_mail_stored(&mut self, recipient: &str, depth: u32) {
        let Some(pane_raw) = self.doorbell_pane(recipient) else {
            return; // headless or unknown — mail queues
        };
        let queue_rev = self.mail_rev.get(&pane_raw).copied().unwrap_or(0) + 1;
        if self
            .arm_mail_attention(
                pane_raw,
                MAIL_ATTENTION_CELL.into(),
                0,
                queue_rev,
                depth,
                Some(MailWake::Armed),
                None,
            )
            .is_err()
        {
            return;
        }
        let _ = self.gated_mail_inject(self.doorbell_client, pane_raw, queue_rev, 1, false);
    }

    /// After a session is created and bound to `agent`, fire the
    /// doorbell for mail that queued while no live pane existed
    /// (gone-pane placeholder recreate). No-op when depth is zero or
    /// the session is headless.
    fn rearm_queued_mail_for_agent(&mut self, agent: &str) {
        let Ok((open, _)) = self.mail_depth_for(agent) else {
            return;
        };
        if open == 0 {
            return;
        }
        self.on_mail_stored(agent, open);
    }

    /// Keep the sticky indicator truthful after the agent reads or
    /// re-queues mail: re-arm with the current open depth, or
    /// clear when nothing is open. Never injects — the agent is already
    /// at the keyboard.
    fn refresh_mail_attention(&mut self, agent: &str) {
        let Some(pane_raw) = self.doorbell_pane(agent) else {
            return;
        };
        self.mail_nudges.remove(&pane_raw);
        let Ok((open, _)) = self.mail_depth_for(agent) else {
            return;
        };
        let queue_rev = self.mail_rev.get(&pane_raw).copied().unwrap_or(0) + 1;
        if open == 0 {
            let _ = self.clear_mail_attention(pane_raw, queue_rev);
        } else {
            let _ = self.arm_mail_attention(
                pane_raw,
                MAIL_ATTENTION_CELL.into(),
                0,
                queue_rev,
                open,
                None,
                None,
            );
        }
    }

    fn emit_mail_attention_changed(
        &mut self,
        state: Option<&MailAttentionState>,
        pane_raw: u64,
        clear_queue_rev: Option<u64>,
    ) {
        let depth = state.map(|attention| attention.depth).unwrap_or(0);
        if let Some(live) = self.live.as_mut() {
            live.log_mail_depth(pane_raw, depth);
        }
        match state {
            Some(attention) => {
                let _ = self.emit(Event::MailAttentionChanged {
                    pane_id: pane_raw,
                    cell: Some(attention.cell.clone()),
                    gen: Some(attention.gen),
                    queue_rev: Some(attention.queue_rev),
                    depth: attention.depth,
                    wake: attention.wake,
                });
            }
            None => {
                let _ = self.emit(Event::MailAttentionChanged {
                    pane_id: pane_raw,
                    cell: None,
                    gen: None,
                    queue_rev: clear_queue_rev,
                    depth: 0,
                    wake: None,
                });
            }
        }
    }

    fn forget_pane_mail(&mut self, pane_raw: u64) {
        self.pane_write_receipts.remove(&pane_raw);
        let had = self.mail_attention.remove(&pane_raw).is_some();
        self.attention.remove(&pane_raw);
        self.mail_rev.remove(&pane_raw);
        self.mail_nudges.remove(&pane_raw);
        self.write_ledger.remove(&pane_raw);
        self.last_input_at_ms.remove(&pane_raw);
        self.last_output_at_ms.remove(&pane_raw);
        self.pane_idle_fired.remove(&pane_raw);
        self.output_bytes.remove(&pane_raw);
        self.mail_inject.remove(&pane_raw);
        self.mail_inject_last.remove(&pane_raw);
        self.mail_inject_log.remove(&pane_raw);
        self.mail_awaiting_agent.remove(&pane_raw);
        self.client_pane_focus
            .retain(|_, focused| *focused != pane_raw);
        if had {
            self.emit_mail_attention_changed(None, pane_raw, None);
        }
        if self.pane_status.remove(&pane_raw).is_some() {
            let _ = self.emit(Event::PaneStatusChanged {
                pane_id: pane_raw,
                status: None,
            });
        }
    }

    fn mail_rev_is_stale(&self, pane_raw: u64, queue_rev: u64) -> bool {
        self.mail_rev
            .get(&pane_raw)
            .is_some_and(|watermark| queue_rev <= *watermark)
    }

    fn validate_mail_cell(cell: &str) -> Result<(), ControlError> {
        let cell = cell.trim();
        if cell.is_empty() || cell.len() > 128 || cell.contains('\0') {
            return Err(ControlError::new(
                ControlErrorCode::InvalidRequest,
                "mail cell must be a non-empty label",
            ));
        }
        Ok(())
    }

    fn mail_inject_response(
        &mut self,
        pane_raw: u64,
        queue_rev: u64,
        outcome: MailInjectOutcome,
        nbytes: usize,
    ) -> ControlResponseData {
        let agent =
            crate::inject_agent_slug(self.foreground_agent_for(pane_raw)).unwrap_or("unknown");
        let at_ms = now_unix_ms();
        let (emit, repeated, logged) = next_mail_inject_log(
            self.mail_inject_log.get(&pane_raw).copied(),
            queue_rev,
            outcome,
            at_ms,
        );
        self.mail_inject_log.insert(pane_raw, logged);
        if emit {
            if repeated > 0 {
                eprintln!(
                    "INFO pmux_mail_inject agent={agent} pane={pane_raw} queue_rev={queue_rev} outcome={outcome:?} nbytes={nbytes} repeated={repeated}"
                );
            } else {
                eprintln!(
                    "INFO pmux_mail_inject agent={agent} pane={pane_raw} queue_rev={queue_rev} outcome={outcome:?} nbytes={nbytes}"
                );
            }
        }
        self.mail_inject_last.insert(
            pane_raw,
            MailInjectDiagnostic {
                agent: agent.to_string(),
                queue_rev,
                outcome,
                nbytes,
                at_ms,
            },
        );
        ControlResponseData::MailInject {
            pane_id: pane_raw,
            queue_rev,
            outcome,
            nbytes,
            ledger: self.pane_ledger(pane_raw),
        }
    }

    fn pane_revision(&self, pane_raw: u64) -> Option<u64> {
        self.live
            .as_ref()
            .and_then(|live| live.content(pane_raw))
            .map(|content| content.revision)
    }

    fn apply_mail_inject(
        &mut self,
        client_raw: u64,
        pane_raw: u64,
        queue_rev: u64,
        remaining_attempts: u32,
    ) -> Result<ControlResponseData, ControlError> {
        let client = self.require_active_client(client_raw)?;
        let pane = pane_id(pane_raw)?;
        if self.domain.pane(pane).is_none() {
            return Err(stale_id("pane", pane_raw));
        }
        self.gated_mail_inject(client, pane_raw, queue_rev, remaining_attempts, false)
    }

    /// Gated inject core (gates in-process doorbell).
    /// Caller has validated the client is active and the pane exists.
    fn gated_mail_inject(
        &mut self,
        client: ClientId,
        pane_raw: u64,
        queue_rev: u64,
        remaining_attempts: u32,
        verification_retry: bool,
    ) -> Result<ControlResponseData, ControlError> {
        let pane = pane_id(pane_raw)?;

        let attention = self.mail_attention.get(&pane_raw).cloned();
        let Some(attention) = attention.filter(|a| a.depth > 0 && a.queue_rev == queue_rev) else {
            return Ok(self.mail_inject_response(
                pane_raw,
                queue_rev,
                MailInjectOutcome::SkippedNoMail,
                0,
            ));
        };
        if remaining_attempts == 0 || attention.wake == Some(MailWake::Exhausted) {
            return Ok(self.mail_inject_response(
                pane_raw,
                queue_rev,
                MailInjectOutcome::SkippedExhausted,
                0,
            ));
        }
        let prior = self.mail_inject.get(&pane_raw).copied();
        if prior.is_some_and(|r| r.queue_rev == queue_rev && r.stuck)
            || attention.wake == Some(MailWake::Stuck)
        {
            return Ok(self.mail_inject_response(
                pane_raw,
                queue_rev,
                MailInjectOutcome::SkippedStuck,
                0,
            ));
        }
        let agent = self.foreground_agent_for(pane_raw);
        let guarded = agent == crate::InjectAgent::Codex;
        if guarded {
            // Include queued repaints before inspecting the cursor, draft and busy state.
            self.drain_live();
        }
        let ledger = self.pane_ledger(pane_raw);
        if ledger.dirty_input {
            return Ok(self.mail_inject_response(
                pane_raw,
                queue_rev,
                MailInjectOutcome::DeferredDirty,
                0,
            ));
        }
        let now = now_unix_ms();
        if ledger
            .last_input_at_ms
            .is_some_and(|at| now.saturating_sub(at) < MAIL_INJECT_INPUT_IDLE_MS)
        {
            return Ok(self.mail_inject_response(
                pane_raw,
                queue_rev,
                MailInjectOutcome::DeferredTyping,
                0,
            ));
        }
        if self.output_bytes_in_quiet_window(pane_raw, now) >= MAIL_INJECT_BUSY_BYTES {
            return Ok(self.mail_inject_response(
                pane_raw,
                queue_rev,
                MailInjectOutcome::DeferredBusy,
                0,
            ));
        }
        if let Some(record) = prior.filter(|r| r.queue_rev == queue_rev && !r.stuck) {
            let still_hidden = now < record.hide_until_ms
                && self
                    .pane_revision(pane_raw)
                    .is_some_and(|rev| rev == record.hide_revision);
            if still_hidden && !verification_retry {
                return Ok(self.mail_inject_response(
                    pane_raw,
                    queue_rev,
                    MailInjectOutcome::DeferredHide,
                    0,
                ));
            }
        }
        if agent == crate::InjectAgent::Unknown {
            return Ok(self.mail_inject_response(
                pane_raw,
                queue_rev,
                MailInjectOutcome::DeferredNoAgent,
                0,
            ));
        }
        let previous_writes = prior
            .filter(|r| r.queue_rev == queue_rev)
            .map_or(0, |r| r.writes);
        let max_writes = if guarded { 3 } else { 2 };
        if previous_writes > 0 && (!verification_retry || previous_writes >= max_writes) {
            return Ok(self.mail_inject_response(
                pane_raw,
                queue_rev,
                MailInjectOutcome::SkippedExhausted,
                0,
            ));
        }
        let chunks = if guarded {
            use crate::inject_submit::{mail_composer, MailComposer};
            let composer = self
                .live
                .as_ref()
                .and_then(|live| live.content(pane_raw))
                .map(|content| mail_composer(&content))
                .unwrap_or(MailComposer::Draft);
            let input = match composer {
                MailComposer::Notices => Ok(&b"\r"[..]),
                MailComposer::Empty if !verification_retry => Ok(PMUX_MAIL_NOTIFICATION.as_bytes()),
                MailComposer::Empty if prior.is_some_and(|record| record.staged_notice) => {
                    Err(MailInjectOutcome::DeferredHide)
                }
                MailComposer::Empty => Err(MailInjectOutcome::Submitted),
                MailComposer::Busy => Err(MailInjectOutcome::DeferredBusy),
                MailComposer::Draft => Err(MailInjectOutcome::DeferredDirty),
            };
            match input {
                Ok(bytes) => vec![bytes.to_vec()],
                Err(outcome) => {
                    return Ok(self.mail_inject_response(pane_raw, queue_rev, outcome, 0))
                }
            }
        } else {
            crate::inject_submit::inject_writes_for_mode(
                agent,
                self.guest_keyboard_flags_for(pane_raw),
            )
        };

        let held = self.domain.controller(pane).ok() == Some(Some(client));
        match self.domain.acquire_controller(pane, client) {
            Ok(()) => {}
            Err(DomainError::LeaseHeld { .. }) => {
                return Ok(self.mail_inject_response(
                    pane_raw,
                    queue_rev,
                    MailInjectOutcome::DeferredLease,
                    0,
                ));
            }
            Err(error) => return Err(control_domain_error(error)),
        }
        let acquired_now = !held;

        let before = self.pane_revision(pane_raw);
        let nbytes = match self.write_inject_chunks(pane_raw, &chunks) {
            Ok(n) => n,
            Err(LiveWriteError::Backpressure) => {
                if acquired_now {
                    let _ = self.domain.release_controller(pane, client);
                }
                return Err(ControlError::new(
                    ControlErrorCode::Backpressure,
                    "pane input queue is full; retry later",
                ));
            }
            Err(LiveWriteError::UnknownPane | LiveWriteError::Disconnected) => {
                if acquired_now {
                    let _ = self.domain.release_controller(pane, client);
                }
                return Err(ControlError::new(
                    ControlErrorCode::InputRouteUnavailable,
                    "live PTY input route is unavailable",
                ));
            }
        };
        let staged_notice = guarded && chunks[0] == PMUX_MAIL_NOTIFICATION.as_bytes();
        if !staged_notice {
            self.write_ledger.insert(pane_raw, (now_unix_ms(), true));
        }

        let deadline = Instant::now() + Duration::from_millis(MAIL_INJECT_EPOCH_WAIT_MS);
        let mut bumped = false;
        // Start below the 10 ms send budget. A fixed 10 ms sleep makes
        // every reply that arrives after the first drain miss that budget.
        // Back off for slow readers while keeping the existing deadline.
        let mut pause = Duration::from_millis(1);
        while Instant::now() < deadline {
            self.drain_live();
            if self.pane_revision(pane_raw) != before {
                bumped = true;
                break;
            }
            thread::sleep(pause.min(deadline.saturating_duration_since(Instant::now())));
            pause = (pause * 2).min(Duration::from_millis(MAIL_INJECT_EPOCH_SLICE_MS));
        }
        if acquired_now {
            let _ = self.domain.release_controller(pane, client);
        }

        // Staging and submit share a budget for this queue revision. Other
        // guests retain their existing per-pane write count.
        let writes = if guarded {
            previous_writes
        } else {
            prior.map_or(0, |record| record.writes)
        }
        .saturating_add(1);
        let after = self.pane_revision(pane_raw).unwrap_or(0);
        if bumped || guarded {
            let hide_until_ms = now_unix_ms().saturating_add(MAIL_INJECT_HIDE_MS);
            self.mail_inject.insert(
                pane_raw,
                MailInjectRecord {
                    staged_notice,
                    queue_rev,
                    stuck: false,
                    hide_until_ms,
                    hide_revision: after,
                    writes,
                },
            );
            if writes < max_writes {
                let delay = if guarded && writes == 1 {
                    MAIL_INJECT_NUDGE_DELAY_MS
                } else {
                    MAIL_INJECT_VERIFY_MS
                };
                self.mail_nudges.insert(
                    pane_raw,
                    MailNudge {
                        queue_rev,
                        due_at_ms: now_unix_ms().saturating_add(delay),
                        verification: true,
                    },
                );
            }
            Ok(self.mail_inject_response(pane_raw, queue_rev, MailInjectOutcome::Wrote, nbytes))
        } else {
            self.mail_inject.insert(
                pane_raw,
                MailInjectRecord {
                    staged_notice,
                    queue_rev,
                    stuck: true,
                    hide_until_ms: 0,
                    hide_revision: after,
                    writes,
                },
            );
            Ok(self.mail_inject_response(pane_raw, queue_rev, MailInjectOutcome::Stuck, nbytes))
        }
    }

    #[cfg(test)]
    pub(crate) fn set_inject_agent_override(&mut self, agent: Option<crate::InjectAgent>) {
        self.inject_agent_override = agent;
    }

    /// Agent CLI in the pane's terminal foreground process group. `Unknown`
    /// when the foreground is a shell prompt, a non-agent command, or cannot
    /// be read (fail closed). Uses the same detection as `space save`.
    fn foreground_agent_for(&self, pane_raw: u64) -> crate::InjectAgent {
        #[cfg(test)]
        if let Some(agent) = self.inject_agent_override {
            return agent;
        }
        let Some(root) = self.live.as_ref().and_then(|live| live.child_pid(pane_raw)) else {
            return crate::InjectAgent::Unknown;
        };
        crate::procinfo::foreground_agent(root)
    }

    fn guest_keyboard_flags_for(&self, pane_raw: u64) -> u16 {
        self.live
            .as_ref()
            .and_then(|live| live.keyboard_flags(pane_raw))
            .unwrap_or_default()
    }

    fn write_inject_chunks(
        &self,
        pane_raw: u64,
        chunks: &[Vec<u8>],
    ) -> Result<usize, LiveWriteError> {
        let live = self.live.as_ref().ok_or(LiveWriteError::Disconnected)?;
        let mut n = 0usize;
        for (i, chunk) in chunks.iter().enumerate() {
            live.write(pane_raw, chunk.clone())?;
            n = n.saturating_add(chunk.len());
            if i + 1 < chunks.len() {
                // Let the guest process a paste before sending its submit chord.
                thread::sleep(Duration::from_millis(80));
            }
        }
        Ok(n)
    }

    #[allow(clippy::too_many_arguments)]
    fn apply_mail_attention_set(
        &mut self,
        client_raw: u64,
        pane_raw: u64,
        cell: String,
        gen: u64,
        queue_rev: u64,
        depth: u32,
        wake: Option<MailWake>,
        bound_pid: Option<u32>,
    ) -> Result<ControlResponseData, ControlError> {
        let _ = self.require_active_client(client_raw)?;
        let pane = pane_id(pane_raw)?;
        if self.domain.pane(pane).is_none() {
            return Err(stale_id("pane", pane_raw));
        }
        if depth == 0 {
            return self.apply_mail_attention_clear(client_raw, pane_raw, queue_rev);
        }
        self.arm_mail_attention(pane_raw, cell, gen, queue_rev, depth, wake, bound_pid)
    }

    /// Arm sticky mail attention on a pane (set path
    /// in-process doorbell). Caller has validated the pane exists.
    #[allow(clippy::too_many_arguments)]
    fn arm_mail_attention(
        &mut self,
        pane_raw: u64,
        cell: String,
        gen: u64,
        queue_rev: u64,
        depth: u32,
        wake: Option<MailWake>,
        bound_pid: Option<u32>,
    ) -> Result<ControlResponseData, ControlError> {
        Self::validate_mail_cell(&cell)?;
        let next = MailAttentionState {
            pane_id: pane_raw,
            cell: cell.trim().to_string(),
            gen,
            queue_rev,
            depth,
            wake,
            bound_pid,
        };
        if self.mail_rev_is_stale(pane_raw, queue_rev) {
            return Ok(self.mail_attention_response(pane_raw));
        }
        self.ensure_sequence_capacity()?;
        self.mail_rev.insert(pane_raw, queue_rev);
        self.mail_attention.insert(pane_raw, next.clone());
        self.emit_mail_attention_changed(Some(&next), pane_raw, None);
        self.mail_awaiting_agent.remove(&pane_raw);
        if next.wake == Some(MailWake::Armed) {
            // A second letter can arrive before the first notice is painted.
            // Keep its pending verification instead of staging another token.
            if let (Some(record), Some(nudge)) = (
                self.mail_inject.get_mut(&pane_raw),
                self.mail_nudges.get_mut(&pane_raw),
            ) {
                if record.staged_notice && nudge.verification && record.queue_rev == nudge.queue_rev
                {
                    record.queue_rev = queue_rev;
                    nudge.queue_rev = queue_rev;
                    return Ok(self.mail_attention_response(pane_raw));
                }
            }
            self.mail_nudges.insert(
                pane_raw,
                MailNudge {
                    queue_rev,
                    due_at_ms: now_unix_ms().saturating_add(MAIL_INJECT_NUDGE_DELAY_MS),
                    verification: false,
                },
            );
        } else {
            self.mail_nudges.remove(&pane_raw);
        }
        Ok(self.mail_attention_response(pane_raw))
    }

    fn apply_mail_attention_clear(
        &mut self,
        client_raw: u64,
        pane_raw: u64,
        queue_rev: u64,
    ) -> Result<ControlResponseData, ControlError> {
        let _ = self.require_active_client(client_raw)?;
        let pane = pane_id(pane_raw)?;
        if self.domain.pane(pane).is_none() {
            return Err(stale_id("pane", pane_raw));
        }
        self.clear_mail_attention(pane_raw, queue_rev)
    }

    /// Clear sticky mail attention on a pane (clear path
    /// doorbell refresh). Caller has validated the pane exists.
    fn clear_mail_attention(
        &mut self,
        pane_raw: u64,
        queue_rev: u64,
    ) -> Result<ControlResponseData, ControlError> {
        if self.mail_rev_is_stale(pane_raw, queue_rev) {
            return Ok(self.mail_attention_response(pane_raw));
        }
        let had = self.mail_attention.contains_key(&pane_raw);
        if had {
            self.ensure_sequence_capacity()?;
        }
        self.mail_rev.insert(pane_raw, queue_rev);
        self.mail_attention.remove(&pane_raw);
        self.mail_nudges.remove(&pane_raw);
        self.mail_awaiting_agent.remove(&pane_raw);
        if had {
            self.emit_mail_attention_changed(None, pane_raw, Some(queue_rev));
        }
        Ok(self.mail_attention_response(pane_raw))
    }

    /// First live pane whose PTY tree contains `bound_pid` (ADR-0039 join).
    pub(crate) fn pane_for_bound_pid(&self, bound: u32) -> Option<u64> {
        if bound == 0 {
            return None;
        }
        let live = self.live.as_ref()?;
        for &pane_raw in self.spawn.keys() {
            let Some(root) = live.child_pid(pane_raw) else {
                continue;
            };
            if crate::pid_in_tree(root, bound) || crate::pid_in_tree(bound, root) {
                return Some(pane_raw);
            }
        }
        None
    }

    /// Lit mail panes that name a Hive cell (join key for `attention.peek`).
    pub(crate) fn lit_mail_cells(&self) -> Vec<(u64, String)> {
        self.mail_attention
            .values()
            .filter(|state| state.depth > 0 && !state.cell.trim().is_empty())
            .map(|state| (state.pane_id, state.cell.clone()))
            .collect()
    }

    /// Hive drained this pane's inbox (`depth == 0` / peek not found).
    /// Advances the watermark so a stale Set cannot resurrect the letter.
    pub(crate) fn clear_mail_after_hive_drain(&mut self, pane_raw: u64) -> bool {
        let Some(state) = self.mail_attention.get(&pane_raw) else {
            return false;
        };
        let queue_rev = state.queue_rev.saturating_add(1);
        if pane_id(pane_raw)
            .ok()
            .is_none_or(|pane| self.domain.pane(pane).is_none())
        {
            return false;
        }
        if self.mail_rev_is_stale(pane_raw, queue_rev) {
            return false;
        }
        if self.ensure_sequence_capacity().is_err() {
            return false;
        }
        self.mail_rev.insert(pane_raw, queue_rev);
        self.mail_attention.remove(&pane_raw);
        self.mail_nudges.remove(&pane_raw);
        self.mail_awaiting_agent.remove(&pane_raw);
        self.emit_mail_attention_changed(None, pane_raw, Some(queue_rev));
        true
    }

    /// Space ids that have owned a session since this daemon started.
    pub fn spaces_owned(&self) -> std::collections::HashSet<String> {
        self.domain.spaces_owned().clone()
    }

    /// Internal checkpoints include resume records for all panes.
    pub fn snapshot(&self) -> Result<Snapshot, ControlError> {
        self.snapshot_with_records(|_| true)
    }

    fn snapshot_with_records(
        &self,
        include_resume: impl Fn(Option<u64>) -> bool,
    ) -> Result<Snapshot, ControlError> {
        let mut sessions = Vec::new();
        for session in self.domain.sessions() {
            let mut windows = Vec::new();
            for window_id in &session.windows {
                let window = self
                    .domain
                    .window(*window_id)
                    .ok_or_else(|| stale_id("window", window_id.get()))?;
                let bound = self
                    .bounds
                    .get(&window_id.get())
                    .copied()
                    .ok_or_else(|| stale_id("window geometry", window_id.get()))?;
                let geometry = self.window_geometry(*window_id)?;
                let geometry_by_pane: HashMap<_, _> = geometry
                    .into_iter()
                    .map(|geometry| (geometry.pane_id, geometry))
                    .collect();
                let mut panes = Vec::new();
                for pane_id in window.layout.panes() {
                    let pane = self
                        .domain
                        .pane(pane_id)
                        .ok_or_else(|| stale_id("pane", pane_id.get()))?;
                    panes.push(PaneSnapshot {
                        pane_write: self.pane_write_receipts.get(&pane_id.get()).cloned(),
                        id: pane_id.get(),
                        title: pane.title.clone(),
                        title_pinned: pane.title_pinned,
                        label: pane.label.clone(),
                        controller_id: pane.controller.map(|id| id.get()),
                        geometry: *geometry_by_pane
                            .get(&pane_id.get())
                            .ok_or_else(|| stale_id("pane geometry", pane_id.get()))?,
                        spawn: self.spawn.get(&pane_id.get()).cloned(),
                        child_pid: self
                            .live
                            .as_ref()
                            .and_then(|live| live.child_pid(pane_id.get())),
                        mail: self.mail_attention.get(&pane_id.get()).cloned(),
                        status: self.pane_status.get(&pane_id.get()).cloned(),
                        program_status: self.program_status_cache.get(&pane_id.get()).cloned(),
                        attention: self.attention.get(&pane_id.get()).cloned(),
                        mail_inject: self.mail_inject_last.get(&pane_id.get()).cloned(),
                        ledger: self.pane_ledger(pane_id.get()),
                        size_owner: self.size_owner_for(window_id.get()),
                        resume: self
                            .live
                            .as_ref()
                            .filter(|_| include_resume(pane.controller.map(|id| id.get())))
                            .and_then(|live| live.resume_record(pane_id.get())),
                    });
                }
                windows.push(WindowSnapshot {
                    id: window.id.get(),
                    title: window.title.clone(),
                    bounds: bound,
                    layout: layout_snapshot(&window.layout),
                    panes,
                    sync_input: window.sync_input,
                });
            }
            sessions.push(SessionSnapshot {
                id: session.id.get(),
                name: session.name.clone(),
                agent_id: session.agent_id.clone(),
                space_id: session.space_id.clone(),
                windows,
            });
        }
        Ok(Snapshot {
            sequence: self.sequence,
            sessions,
        })
    }

    /// Called only during restore, before clients can connect. Bypass sync
    /// input fan-out: each restored pane has its own saved foreground job.
    pub(crate) fn resume_workspace_command(
        &mut self,
        pane: u64,
        command: &str,
    ) -> anyhow::Result<()> {
        let live = self
            .live
            .as_ref()
            .ok_or_else(|| anyhow::anyhow!("restore requires a live runtime"))?;
        if live.spawn_failed(pane) {
            eprintln!("pmuxd: pane {pane} did not start; its saved command was not replayed");
            return Ok(());
        }
        live.write(pane, format!("{command}\r").into_bytes())
            .map_err(|error| anyhow::anyhow!("resume pane {pane}: {error:?}"))
    }

    /// Give restored `pane` its saved program resume record. When `resume`
    /// is set, register a one-time handoff and return the fixed command to
    /// type into the pane's shell: `pmux resume-run ID`. The record's command
    /// never becomes shell text; `pmux resume-run` fetches it as data and
    /// starts it directly. Returns None when no handoff could be made.
    pub(crate) fn restore_resume(
        &mut self,
        pane: u64,
        record: crate::program_resume::ResumeRecord,
        verified: Option<PathBuf>,
        not_resumed: Option<&str>,
    ) -> Option<String> {
        // A record reported as another user is discarded, not kept (the spec
        // says a restore must discard it).
        if crate::program_resume::server_uid().is_some_and(|uid| uid != record.uid) {
            eprintln!(
                "pmuxd: pane {pane}: discarding a program resume record reported as another user"
            );
            return None;
        }
        let command = verified.and_then(|program| {
            let pmux = crate::program_resume::pmux_executable()?;
            let id = crate::program_resume::new_token().ok()?;
            Some((
                crate::program_resume::handoff_command(&pmux, &id)?,
                id,
                program,
            ))
        });
        let live = self.live.as_mut()?;
        if live.spawn_failed(pane) {
            return None;
        }
        live.restore_resume_record(pane, record, command.is_some(), not_resumed);
        let (command, id, program) = command?;
        self.resume_handoffs.insert(id, (pane, program));
        Some(command)
    }

    fn resume_start(
        &mut self,
        handoff: &str,
        pid: u32,
    ) -> Result<ControlResponseData, ControlError> {
        let unknown = || {
            ControlError::new(
                ControlErrorCode::InvalidRequest,
                "unknown or already used program resume",
            )
        };
        let (pane, program) = self
            .resume_handoffs
            .get(handoff)
            .cloned()
            .ok_or_else(unknown)?;
        let live = self.live.as_mut().ok_or_else(unknown)?;
        if !live.resume_started(pane, pid) {
            return Err(ControlError::new(
                ControlErrorCode::InvalidRequest,
                "a program resume starts only from its own pane",
            ));
        }
        let record = live.resume_record(pane).ok_or_else(unknown)?;
        self.resume_handoffs.remove(handoff);
        self.resume_claimed.insert(handoff.to_string(), pane);
        Ok(ControlResponseData::ResumeCommand {
            argv: record.argv,
            cwd: record.cwd,
            program: Some(program),
        })
    }

    fn resume_failed(&mut self, handoff: &str) -> Result<ControlResponseData, ControlError> {
        let pane = self.resume_claimed.remove(handoff).ok_or_else(|| {
            ControlError::new(ControlErrorCode::InvalidRequest, "unknown program resume")
        })?;
        if let Some(live) = self.live.as_mut() {
            live.resume_failed(pane);
        }
        Ok(ControlResponseData::ResumeDropped)
    }

    /// See [`LiveRuntime::settle_resume_reports`].
    pub(crate) fn settle_resume_reports(&mut self) {
        if let Some(live) = self.live.as_mut() {
            live.settle_resume_reports();
        }
    }

    pub(crate) fn saved_workspace(&self) -> anyhow::Result<crate::workspace::Workspace> {
        crate::workspace::Workspace::capture(self, self.domain.next_ids())
    }

    /// Stop every pane and give it up for a live update to `binary`. On any
    /// failure the panes keep running here and the error says why.
    #[cfg(any(unix, windows))]
    fn prepare_handoff(&mut self, binary: &Path) -> Result<(), ControlError> {
        self.prepare_handoff_within(binary, crate::handoff::ENCODE_LIMIT)
    }

    /// [`Self::prepare_handoff`], refused once encoding the panes for the
    /// record takes longer than `encode_limit`.
    #[cfg(any(unix, windows))]
    fn prepare_handoff_within(
        &mut self,
        binary: &Path,
        encode_limit: Duration,
    ) -> Result<(), ControlError> {
        let refuse = |message: String| ControlError::new(ControlErrorCode::InvalidRequest, message);
        if self.live.is_none() {
            return Err(refuse("this server has no live panes to hand over".into()));
        }
        let probe = crate::handoff::probe(binary)
            .map_err(|error| refuse(format!("live update refused: {error}")))?;
        let Some(format) = crate::handoff::record_format(&probe.handoff_formats) else {
            return Err(refuse(format!(
                "live update refused: pmuxd {} cannot read this server's record",
                probe.package_version
            )));
        };
        let live = self.live.as_mut().expect("checked above");
        if let Err(error) = live.quiesce_for_handoff(crate::handoff::QUIESCE_TIMEOUT) {
            let resumed = live.resume_after_handoff();
            return Err(refuse(format!(
                "live update refused: {error}{}",
                resumed
                    .err()
                    .map(|error| format!("; reading did not resume: {error}"))
                    .unwrap_or_default()
            )));
        }
        let workspace = match self.saved_workspace() {
            Ok(workspace) => workspace,
            Err(error) => {
                let _ = self.live.as_mut().map(LiveRuntime::resume_after_handoff);
                return Err(refuse(format!("live update refused: {error:#}")));
            }
        };
        // The last checkpoint of every pane, written while the runtime still
        // has them: if the new server never starts, the restore brings back
        // this scrollback.
        self.flush_pane_logs();
        let live = self.live.as_mut().expect("checked above");
        // Encoded before any pane is given up: if that is too slow, the
        // update is refused and the panes carry on here.
        let exported = live.export_handoff(|panes| {
            crate::handoff::encode_panes(panes, format, encode_limit).map_err(anyhow::Error::from)
        });
        let (panes, encoded) = match exported {
            Ok(exported) => exported,
            Err(error) => {
                let _ = live.resume_after_handoff();
                // The flush above stopped the checkpoint worker; the panes stay
                // here, so start it again (without reading the file back).
                if self.pane_log_path.is_some() {
                    self.pane_log_captured.clear();
                    match PersistWorker::start() {
                        Ok(worker) => self.pane_log_worker = Some(worker),
                        Err(restart) => {
                            eprintln!("pmuxd: pane-log checkpoints did not restart: {restart}")
                        }
                    }
                }
                return Err(refuse(format!("live update refused: {error:#}")));
            }
        };
        self.handed_over = true;
        self.pending_handoff = Some(crate::handoff::PreparedHandoff {
            binary: binary.to_owned(),
            workspace,
            panes,
            format,
            encoded,
        });
        Ok(())
    }

    #[cfg(not(any(unix, windows)))]
    fn prepare_handoff(&mut self, _binary: &Path) -> Result<(), ControlError> {
        Err(ControlError::new(
            ControlErrorCode::InvalidRequest,
            "live updates are not available on this platform",
        ))
    }

    /// The panes given up by an accepted live update, once.
    #[cfg(any(unix, windows))]
    pub(crate) fn take_handoff(&mut self) -> Option<crate::handoff::PreparedHandoff> {
        self.pending_handoff.take()
    }

    pub fn handle(&mut self, request: ControlRequest) -> ControlResponse {
        self.handle_for_connection(request, None)
    }

    fn handle_for_connection(
        &mut self,
        request: ControlRequest,
        connection_client: Option<u64>,
    ) -> ControlResponse {
        let (version, request_id) = request.header();
        if request_id == 0 {
            return ControlResponse::error(
                request_id,
                ControlError::new(
                    ControlErrorCode::InvalidRequest,
                    "request_id must be non-zero",
                ),
            );
        }
        // Hello is answered across generations: it is how a client learns
        // which side to update.
        if let ControlRequest::Hello { .. } = request {
            return ControlResponse::ok(request_id, crate::compat::hello());
        }
        if version != PROTOCOL_VERSION {
            return ControlResponse::error(
                request_id,
                ControlError::new(
                    ControlErrorCode::IncompatibleVersion,
                    format!("protocol {version} is incompatible with {PROTOCOL_VERSION}"),
                ),
            );
        }
        if self.shutdown_pending {
            return ControlResponse::error(
                request_id,
                ControlError::new(ControlErrorCode::InvalidRequest, "daemon is shutting down"),
            );
        }
        match self.handle_compatible(request, connection_client) {
            Ok(response) => ControlResponse::ok(request_id, response),
            Err(error) => ControlResponse::error(request_id, error),
        }
    }

    fn handle_compatible(
        &mut self,
        request: ControlRequest,
        connection_client: Option<u64>,
    ) -> Result<ControlResponseData, ControlError> {
        match request {
            ControlRequest::Plugin { .. } => Err(ControlError::new(
                ControlErrorCode::InvalidRequest,
                "plug-in operations require a frontend connection",
            )),
            ControlRequest::PublishActivity { event, .. } => {
                let feed = self.activity.as_mut().ok_or_else(activity_disabled)?;
                let ack = feed.publish(event).map_err(|message| {
                    ControlError::new(ControlErrorCode::InvalidRequest, message)
                })?;
                Ok(ControlResponseData::ActivityPublished { ack })
            }
            ControlRequest::ReadActivity { cursor, limit, .. } => {
                let feed = self.activity.as_ref().ok_or_else(activity_disabled)?;
                let mut page = feed.read(cursor, limit).map_err(|message| {
                    ControlError::new(ControlErrorCode::InvalidRequest, message)
                })?;
                page.sessions = Some(self.activity_sessions());
                Ok(ControlResponseData::Activity { page })
            }
            ControlRequest::ServerInfo { .. } => Ok(ControlResponseData::ServerInfo {
                package_version: env!("CARGO_PKG_VERSION").into(),
                pid: std::process::id(),
            }),
            ControlRequest::Hello { .. } => Ok(crate::compat::hello()),
            ControlRequest::Ping { .. } => {
                // Status asks with a ping. Sampling here is not on the input path.
                if let Some(socket) = &self.mux_socket {
                    crate::fd_budget::note(socket);
                }
                Ok(ControlResponseData::Pong)
            }
            ControlRequest::PaneDirectory { pane_id, .. } => {
                let directory = self
                    .live
                    .as_ref()
                    .and_then(|live| live.pane_directory(pane_id))
                    .ok_or_else(|| stale_id("pane", pane_id))?;
                Ok(ControlResponseData::PaneDirectory { directory })
            }
            ControlRequest::Snapshot { .. } => Ok(ControlResponseData::Snapshot {
                snapshot: self
                    .snapshot_with_records(|owner| owner.is_some() && owner == connection_client)?,
            }),
            ControlRequest::Events {
                after_sequence,
                limit,
                ..
            } => Ok(ControlResponseData::Events {
                batch: self.events_after(after_sequence, limit)?,
            }),
            ControlRequest::SubscribeEvents { .. }
            | ControlRequest::InspectPane { .. }
            | ControlRequest::ListPanes { .. } => Err(ControlError::new(
                ControlErrorCode::InvalidRequest,
                "request requires a control connection",
            )),
            ControlRequest::SubscribePane { .. } => Err(ControlError::new(
                ControlErrorCode::Internal,
                "SubscribePane is served on the client thread, never under the plane lock",
            )),
            ControlRequest::ReadPaneState { .. } => Err(ControlError::new(
                ControlErrorCode::Internal,
                "ReadPaneState is served on the client thread, never under the plane lock",
            )),
            ControlRequest::OpenPaneStream { .. } => Err(ControlError::new(
                ControlErrorCode::Internal,
                "a pane stream is served on the client thread, never under the plane lock",
            )),
            ControlRequest::RegisterClient { .. } => {
                self.ensure_sequence_capacity()?;
                let client = self.domain.mint_client().map_err(control_domain_error)?;
                self.active_clients.insert(client);
                self.record_event(HistoryEvent::ClientConnected {
                    client_id: client.get(),
                });
                if let Some(session) = self.domain.sessions().next() {
                    self.client_views.insert(client, session.id);
                }
                Ok(ControlResponseData::ClientRegistered {
                    client_id: client.get(),
                })
            }
            ControlRequest::AcquireLease {
                client_id: client_raw,
                pane_id: pane_raw,
                ..
            } => {
                self.ensure_sequence_capacity()?;
                let client = self.require_active_client(client_raw)?;
                let pane = pane_id(pane_raw)?;
                self.require_client_space(client, pane)?;
                let previous = self.domain.controller(pane).map_err(control_domain_error)?;
                self.domain
                    .acquire_controller(pane, client)
                    .map_err(control_domain_error)?;
                if let Some(live) = self.live.as_mut() {
                    live.note_controller(pane_raw, Some(client_raw));
                }
                let sequence = self.emit(Event::LeaseChanged {
                    pane_id: pane_raw,
                    controller_id: Some(client_raw),
                    previous_controller_id: previous.map(|id| id.get()),
                });
                let _ = sequence;
                Ok(ControlResponseData::Lease {
                    pane_id: pane_raw,
                    controller_id: Some(client_raw),
                    previous_controller_id: previous.map(|id| id.get()),
                })
            }
            ControlRequest::ReleaseLease {
                client_id: client_raw,
                pane_id: pane_raw,
                ..
            } => {
                self.ensure_sequence_capacity()?;
                let client = self.require_active_client(client_raw)?;
                let pane = pane_id(pane_raw)?;
                let previous = self.domain.controller(pane).map_err(control_domain_error)?;
                self.domain
                    .release_controller(pane, client)
                    .map_err(control_domain_error)?;
                if let Some(live) = self.live.as_mut() {
                    live.note_controller(pane_raw, None);
                }
                let _ = self.emit(Event::LeaseChanged {
                    pane_id: pane_raw,
                    controller_id: None,
                    previous_controller_id: previous.map(|id| id.get()),
                });
                Ok(ControlResponseData::Lease {
                    pane_id: pane_raw,
                    controller_id: None,
                    previous_controller_id: previous.map(|id| id.get()),
                })
            }
            ControlRequest::TakeoverLease {
                client_id: client_raw,
                pane_id: pane_raw,
                ..
            } => {
                self.ensure_sequence_capacity()?;
                let client = self.require_active_client(client_raw)?;
                let pane = pane_id(pane_raw)?;
                self.require_client_space(client, pane)?;
                let previous = self
                    .domain
                    .takeover_controller(pane, client)
                    .map_err(control_domain_error)?;
                if let Some(live) = self.live.as_mut() {
                    live.note_controller(pane_raw, Some(client_raw));
                }
                let _ = self.emit(Event::LeaseChanged {
                    pane_id: pane_raw,
                    controller_id: Some(client_raw),
                    previous_controller_id: previous.map(|id| id.get()),
                });
                Ok(ControlResponseData::Lease {
                    pane_id: pane_raw,
                    controller_id: Some(client_raw),
                    previous_controller_id: previous.map(|id| id.get()),
                })
            }
            ControlRequest::DisconnectClient {
                client_id: client_raw,
                ..
            } => self.disconnect_registered(client_raw, "explicit"),
            ControlRequest::PaneWrite {
                client_id,
                pane_id,
                expected_child_pid,
                data,
                submit,
                ..
            } => self.intentional_pane_write(client_id, pane_id, expected_child_pid, data, submit),
            ControlRequest::WritePane {
                client_id: client_raw,
                pane_id: pane_raw,
                data,
                ..
            } => {
                if data.len() > MAX_SPAWN_BYTES {
                    return Err(ControlError::new(
                        ControlErrorCode::InvalidRequest,
                        format!("write payload exceeds {MAX_SPAWN_BYTES} bytes"),
                    ));
                }
                self.write_pane_bytes(client_raw, pane_raw, data.into_bytes())
            }
            ControlRequest::ReadPane {
                client_id: client_raw,
                pane_id: pane_raw,
                ..
            } => {
                let _ = self.require_active_client(client_raw)?;
                let pane = pane_id(pane_raw)?;
                if self.domain.pane(pane).is_none() {
                    return Err(stale_id("pane", pane_raw));
                }
                let content = self
                    .live
                    .as_ref()
                    .and_then(|live| live.content(pane_raw))
                    .ok_or_else(|| {
                        ControlError::new(
                            ControlErrorCode::InputRouteUnavailable,
                            "server-owned pane content is unavailable",
                        )
                    })?;
                Ok(ControlResponseData::PaneContent { content })
            }
            ControlRequest::ReadPaneStyled {
                client_id: client_raw,
                pane_id: pane_raw,
                view_offset,
                ..
            } => {
                let _ = self.require_active_client(client_raw)?;
                let pane = pane_id(pane_raw)?;
                if self.domain.pane(pane).is_none() {
                    return Err(stale_id("pane", pane_raw));
                }
                let content = self
                    .live
                    .as_ref()
                    .and_then(|live| live.styled(pane_raw, view_offset))
                    .ok_or_else(|| {
                        ControlError::new(
                            ControlErrorCode::InputRouteUnavailable,
                            "server-owned pane content is unavailable",
                        )
                    })?;
                Ok(ControlResponseData::PaneStyled { content })
            }
            ControlRequest::Split {
                window_id: window_raw,
                target_pane_id,
                axis,
                ratio,
                spawn,
                client_id: client_raw,
                ..
            } => {
                self.ensure_sequence_capacity()?;
                spawn.validate()?;
                let window = window_id(window_raw)?;
                let target = pane_id(target_pane_id)?;
                if let Some(raw) = client_raw {
                    let client = self.require_active_client(raw)?;
                    self.domain
                        .require_controller(target, client)
                        .map_err(control_domain_error)?;
                }
                let bound = self.window_bounds(window)?;
                let split_agent_id = self.agent_id_for_window(window);
                let new_pane = self
                    .domain
                    .split_pane(
                        window,
                        target,
                        axis.into(),
                        ratio,
                        Some((
                            bound.cols as usize,
                            bound.rows as usize,
                            DEFAULT_MIN_COLS,
                            DEFAULT_MIN_ROWS,
                        )),
                    )
                    .map_err(control_domain_error)?;
                self.spawn.insert(new_pane.get(), spawn.clone());
                let geometry = self.window_geometry(window)?;
                if let Some(live) = self.live.as_mut() {
                    let new_geometry = geometry
                        .iter()
                        .find(|pane| pane.pane_id == new_pane.get())
                        .copied()
                        .ok_or_else(|| stale_id("new pane geometry", new_pane.get()))?;
                    let live_result = live
                        .spawn_pane(
                            new_geometry,
                            &spawn,
                            Some(target.get()),
                            split_agent_id.as_deref(),
                        )
                        .and_then(|()| live.apply_geometry(&geometry, None, None));
                    if let Err(error) = live_result {
                        live.remove_pane(new_pane.get());
                        self.spawn.remove(&new_pane.get());
                        if let Err(rollback) = self.domain.close_pane(window, new_pane, target) {
                            return Err(ControlError::new(
                                ControlErrorCode::Internal,
                                format!(
                                    "live split failed ({error:#}) and topology rollback failed ({rollback})"
                                ),
                            ));
                        }
                        return Err(live_internal_error(error));
                    }
                }
                let sequence = self.emit(Event::PaneSplit {
                    window_id: window_raw,
                    target_pane_id,
                    new_pane_id: new_pane.get(),
                    axis,
                    ratio,
                    spawn,
                    geometry,
                });
                Ok(ControlResponseData::Mutation {
                    ack: MutationAck { sequence },
                })
            }
            ControlRequest::Close {
                window_id: window_raw,
                pane_id: pane_raw,
                prior_focus_id,
                client_id: client_raw,
                ..
            } => {
                self.ensure_sequence_capacity()?;
                let window = window_id(window_raw)?;
                let pane = pane_id(pane_raw)?;
                let prior_focus = pane_id(prior_focus_id)?;
                if let Some(raw) = client_raw {
                    let client = self.require_active_client(raw)?;
                    self.domain
                        .require_controller(pane, client)
                        .map_err(control_domain_error)?;
                }
                let layout = &self
                    .domain
                    .window(window)
                    .ok_or_else(|| stale_id("window", window_raw))?
                    .layout;
                if !layout.contains_pane(prior_focus) {
                    return Err(stale_id("prior focus pane", prior_focus_id));
                }
                let prior_domain = self.domain.clone();
                let suggested_focus = self
                    .domain
                    .close_pane(window, pane, prior_focus)
                    .map_err(control_domain_error)?;
                let geometry = self.window_geometry(window)?;
                if let Some(live) = self.live.as_mut() {
                    if let Err(error) = live.apply_geometry(&geometry, None, None) {
                        self.domain = prior_domain;
                        return Err(live_internal_error(error));
                    }
                    live.remove_pane(pane_raw);
                }
                self.spawn.remove(&pane_raw);
                self.forget_pane_mail(pane_raw);
                self.program_status_cache.remove(&pane_raw);
                self.program_status_last_update.remove(&pane_raw);
                self.program_status_deferred.remove(&pane_raw);
                let sequence = self.emit(Event::PaneClosed {
                    window_id: window_raw,
                    pane_id: pane_raw,
                    suggested_focus_id: suggested_focus.get(),
                    geometry,
                });
                Ok(ControlResponseData::Mutation {
                    ack: MutationAck { sequence },
                })
            }
            ControlRequest::Resize {
                window_id: window_raw,
                cols,
                rows,
                cell_width_px,
                cell_height_px,
                client_id: client_raw,
                fit,
                host,
                ..
            } => {
                self.ensure_sequence_capacity()?;
                let window = window_id(window_raw)?;
                if let Some(raw) = client_raw {
                    let client = self.require_active_client(raw)?;
                    if let Some(window) = self.domain.window(window) {
                        for pane in window.layout.panes() {
                            self.require_client_space(client, pane)?;
                        }
                    }
                }
                let cell_width_px = cell_width_px.filter(|w| *w > 0);
                let cell_height_px = cell_height_px.filter(|h| *h > 0);
                let reported = Viewport {
                    cols,
                    rows,
                    cell_width_px,
                    cell_height_px,
                };
                let current = self
                    .bounds
                    .get(&window_raw)
                    .map(|bound| (bound.cols, bound.rows));
                let owner_before = self.size_owner_for(window_raw);
                let (cols, rows, cell_width_px, cell_height_px) = if let Some(raw) = client_raw {
                    let client = self.require_active_client(raw)?;
                    self.client_viewports
                        .entry(client)
                        .or_default()
                        .insert(window_raw, reported.into());
                    let latest_is_remote = self
                        .latest_client
                        .get(&window_raw)
                        .is_some_and(|latest| !self.host_clients.contains(latest));
                    if host {
                        self.host_clients.insert(client);
                        if record_host_chosen(
                            (reported.cols, reported.rows),
                            current,
                            latest_is_remote,
                        ) {
                            self.host_viewports.insert(window_raw, reported.into());
                        }
                    }
                    self.latest_client.insert(window_raw, client);
                    let role = if host || self.host_clients.contains(&client) {
                        ClientRole::Host
                    } else {
                        ClientRole::Remote
                    };
                    let host_size = self.host_viewport(window_raw);
                    match resize_decision(self.remote_size, role, reported, fit, host_size, current)
                    {
                        Some(view) => (
                            view.cols,
                            view.rows,
                            view.cell_width_px,
                            view.cell_height_px,
                        ),
                        None => {
                            let sequence = self
                                .publish_size_owner(window_raw, owner_before)
                                .unwrap_or(self.sequence);
                            return Ok(ControlResponseData::Mutation {
                                ack: MutationAck { sequence },
                            });
                        }
                    }
                } else if current == Some((cols, rows)) {
                    return Ok(ControlResponseData::Mutation {
                        ack: MutationAck {
                            sequence: self.sequence,
                        },
                    });
                } else {
                    (cols, rows, cell_width_px, cell_height_px)
                };
                let bound = WindowBounds {
                    window_id: window_raw,
                    cols,
                    rows,
                };
                validate_bounds(bound)?;
                let layout = &self
                    .domain
                    .window(window)
                    .ok_or_else(|| stale_id("window", window_raw))?
                    .layout;
                layout_to_rects(layout, rect_for(bound), DEFAULT_MIN_COLS, DEFAULT_MIN_ROWS)
                    .map_err(control_geometry_error)?;
                let previous_bound = self.bounds.insert(window_raw, bound);
                let geometry = match self.window_geometry(window) {
                    Ok(geometry) => geometry,
                    Err(error) => {
                        if let Some(previous) = previous_bound {
                            self.bounds.insert(window_raw, previous);
                        }
                        return Err(error);
                    }
                };
                let owner = self.size_owner_for(window_raw);
                if let Some(live) = self.live.as_mut() {
                    live.set_pending_size_owner(owner);
                    if let Err(error) =
                        live.apply_geometry(&geometry, cell_width_px, cell_height_px)
                    {
                        if let Some(previous) = previous_bound {
                            self.bounds.insert(window_raw, previous);
                        }
                        return Err(live_internal_error(error));
                    }
                }
                let sequence = self.emit(Event::GeometryChanged {
                    window_id: window_raw,
                    bounds: bound,
                    geometry,
                });
                let sequence = self
                    .publish_size_owner(window_raw, owner_before)
                    .unwrap_or(sequence);
                Ok(ControlResponseData::Mutation {
                    ack: MutationAck { sequence },
                })
            }
            ControlRequest::SuggestFocus {
                window_id: window_raw,
                pane_id: pane_raw,
                reason,
                ..
            } => {
                self.ensure_sequence_capacity()?;
                let window = window_id(window_raw)?;
                let pane = pane_id(pane_raw)?;
                let layout = &self
                    .domain
                    .window(window)
                    .ok_or_else(|| stale_id("window", window_raw))?
                    .layout;
                if !layout.contains_pane(pane) {
                    return Err(stale_id("pane", pane_raw));
                }
                let sequence = self.emit(Event::FocusSuggested {
                    window_id: window_raw,
                    pane_id: pane_raw,
                    reason,
                });
                Ok(ControlResponseData::Mutation {
                    ack: MutationAck { sequence },
                })
            }
            ControlRequest::ReportFocus {
                client_id: client_raw,
                window_id: window_raw,
                pane_id: pane_raw,
                ..
            } => {
                let client = self.require_active_client(client_raw)?;
                let window = window_id(window_raw)?;
                let pane = pane_id(pane_raw)?;
                let layout = &self
                    .domain
                    .window(window)
                    .ok_or_else(|| stale_id("window", window_raw))?
                    .layout;
                if !layout.contains_pane(pane) {
                    return Err(stale_id("pane", pane_raw));
                }
                let previous = self.client_pane_focus.insert(client, pane_raw);
                if previous != Some(pane_raw) {
                    self.ensure_sequence_capacity()?;
                    let _ = self.emit(Event::FocusReported {
                        client_id: client_raw,
                        window_id: window_raw,
                        pane_id: pane_raw,
                    });
                }
                Ok(self.mail_attention_response(pane_raw))
            }
            ControlRequest::RaiseAttention {
                client_id: client_raw,
                pane_id: pane_raw,
                message,
                ..
            } => self.raise_attention(client_raw, pane_raw, message),
            ControlRequest::AttentionRequests { client_id, .. } => {
                self.require_active_client(client_id)?;
                self.team_attention.retain(|pane, _| {
                    pane_id(*pane)
                        .ok()
                        .is_some_and(|id| self.domain.pane(id).is_some())
                });
                Ok(ControlResponseData::AttentionRequests {
                    requests: self.team_attention.values().cloned().collect(),
                })
            }
            ControlRequest::UpdateAttention {
                client_id,
                pane_id,
                revision,
                expected_space,
                expected_session,
                action,
                ..
            } => self.update_team_attention(
                client_id,
                pane_id,
                revision,
                expected_space,
                expected_session,
                action,
            ),
            ControlRequest::MailAttentionSet {
                client_id,
                pane_id,
                cell,
                gen,
                queue_rev,
                depth,
                wake,
                bound_pid,
                ..
            } => self.apply_mail_attention_set(
                client_id, pane_id, cell, gen, queue_rev, depth, wake, bound_pid,
            ),
            ControlRequest::MailAttentionClear {
                client_id,
                pane_id,
                queue_rev,
                ..
            } => self.apply_mail_attention_clear(client_id, pane_id, queue_rev),
            ControlRequest::InjectMail {
                client_id,
                pane_id,
                queue_rev,
                remaining_attempts,
                ..
            } => self.apply_mail_inject(client_id, pane_id, queue_rev, remaining_attempts),
            ControlRequest::RichFocusToggle { .. }
            | ControlRequest::RichInput { .. }
            | ControlRequest::CopySemantic { .. } => Err(rich_mode_removed()),
            ControlRequest::SessionNames { .. } => {
                let mut names = self
                    .mail_store
                    .reserved_addresses()
                    .map_err(Self::mail_store_error)?;
                names.extend(
                    self.domain
                        .sessions()
                        .flat_map(|s| std::iter::once(s.name.clone()).chain(s.agent_id.clone())),
                );
                names.extend(self.mail_aliases.keys().cloned());
                names.sort();
                names.dedup();
                Ok(ControlResponseData::SessionNames { names })
            }
            ControlRequest::NameSession {
                session_id,
                name,
                agent_id,
                ..
            } => self.name_session(session_id, name, agent_id),
            ControlRequest::CreateSession {
                name,
                spawn,
                cols,
                rows,
                agent_id,
                derive_agent_id,
                headless,
                ..
            } => self.create_session(
                name,
                spawn,
                cols,
                rows,
                SessionAgentBinding {
                    explicit: agent_id,
                    derive: derive_agent_id,
                },
                headless,
            ),
            ControlRequest::SetClientSpace {
                client_id,
                space_id,
                ..
            } => {
                let client = self.require_active_client(client_id)?;
                if !crate::valid_space_id(&space_id)
                    || self
                        .client_spaces
                        .get(&client)
                        .is_some_and(|prior| prior != &space_id)
                {
                    return Err(ControlError::new(
                        ControlErrorCode::InvalidRequest,
                        "client Space context cannot change",
                    ));
                }
                self.client_spaces.insert(client, space_id);
                Ok(ControlResponseData::Mutation {
                    ack: MutationAck {
                        sequence: self.sequence,
                    },
                })
            }
            ControlRequest::TransferSpacePane {
                pane_id,
                to_session_id,
                from_space,
                to_space,
                ..
            } => self.transfer_space_pane(pane_id, to_session_id, &from_space, &to_space),
            ControlRequest::TransferSpaceSessions {
                session_ids,
                from,
                to,
                ..
            } => {
                self.ensure_sequence_capacity()?;
                let ids = session_ids
                    .iter()
                    .copied()
                    .map(session_id)
                    .collect::<Result<Vec<_>, _>>()?;
                self.domain
                    .transfer_space_sessions(&ids, from.as_deref(), to.as_deref())
                    .map_err(control_domain_error)?;
                let panes: Vec<_> = ids
                    .iter()
                    .filter_map(|id| self.domain.session(*id))
                    .flat_map(|session| &session.windows)
                    .filter_map(|id| self.domain.window(*id))
                    .flat_map(|window| window.layout.panes())
                    .collect();
                for pane in panes {
                    self.revoke_space_controller(pane);
                }
                let sequence = self.emit(Event::SpaceOwnershipChanged {
                    session_ids,
                    from,
                    to,
                });
                Ok(ControlResponseData::Mutation {
                    ack: MutationAck { sequence },
                })
            }
            ControlRequest::SwitchSession {
                client_id: client_raw,
                session_id: session_raw,
                ..
            } => self.switch_session(client_raw, session_raw),
            ControlRequest::DestroySession {
                session_id: session_raw,
                ..
            } => self.destroy_session(session_raw),
            ControlRequest::ShutdownIdle { client_id, .. } => {
                self.require_active_client(client_id)?;
                if self.domain.sessions().next().is_some() {
                    return Err(ControlError::new(
                        ControlErrorCode::InvalidRequest,
                        "sessions are running; daemon restart deferred",
                    ));
                }
                self.shutdown_pending = true;
                Ok(ControlResponseData::ShutdownAccepted)
            }
            ControlRequest::ShutdownCovered {
                client_id,
                session_ids,
                pane_ids,
                ..
            } => {
                self.require_active_client(client_id)?;
                let (live_sessions, live_panes) = self.live_session_and_pane_ids();
                let saved_sessions: BTreeSet<u64> = session_ids.into_iter().collect();
                let saved_panes: BTreeSet<u64> = pane_ids.into_iter().collect();
                if live_sessions != saved_sessions || live_panes != saved_panes {
                    return Err(ControlError::new(
                        ControlErrorCode::InvalidRequest,
                        "the sessions changed after they were saved; the server keeps running",
                    ));
                }
                self.shutdown_pending = true;
                Ok(ControlResponseData::ShutdownAccepted)
            }
            ControlRequest::ShutdownServer {
                client_id: client_raw,
                ..
            } => {
                let _ = self.require_active_client(client_raw)?;
                Ok(ControlResponseData::ShutdownAccepted)
            }
            ControlRequest::HandoffUpgrade {
                client_id, binary, ..
            } => {
                let _ = self.require_active_client(client_id)?;
                self.prepare_handoff(&binary)?;
                // Every later request is refused until the exec.
                self.shutdown_pending = true;
                Ok(ControlResponseData::ShutdownAccepted)
            }
            ControlRequest::CreateWindow {
                session_id,
                title,
                spawn,
                cols,
                rows,
                ..
            } => self.create_window(session_id, title, spawn, cols, rows),
            ControlRequest::DestroyWindow { window_id, .. } => self.destroy_window(window_id),
            ControlRequest::MovePane {
                from_window_id,
                to_window_id,
                pane_id,
                target_pane_id,
                axis,
                ratio,
                client_id,
                ..
            } => self.move_pane(
                from_window_id,
                to_window_id,
                pane_id,
                target_pane_id,
                axis,
                ratio,
                client_id,
            ),
            ControlRequest::ApplyArrangement {
                window_id: window_raw,
                kind,
                focused_pane_id,
                ..
            } => self.apply_arrangement(window_raw, kind, focused_pane_id),
            ControlRequest::SwitchWindow {
                client_id,
                window_id,
                ..
            } => self.switch_window(client_id, window_id),
            ControlRequest::RenameWindow {
                window_id, title, ..
            } => self.rename_window(window_id, title),
            ControlRequest::SetSyncInput {
                client_id: client_raw,
                window_id,
                enabled,
                ..
            } => self.set_sync_input(client_raw, window_id, enabled),
            ControlRequest::SetPaneStatus { pane_id, text, .. } => {
                self.set_pane_status(pane_id, text)
            }
            ControlRequest::RenamePane { pane_id, title, .. } => self.rename_pane(pane_id, title),
            ControlRequest::SetPaneLabel { pane_id, label, .. } => {
                self.set_pane_label(pane_id, label)
            }
            ControlRequest::ResumeStart { handoff, pid, .. } => self.resume_start(&handoff, pid),
            ControlRequest::ResumeFailed { handoff, .. } => self.resume_failed(&handoff),
            ControlRequest::MailHello {
                client_id: client_raw,
                agent,
                ..
            } => self.mail_hello(client_raw, agent),
            ControlRequest::MailSend {
                client_id: client_raw,
                to,
                summary,
                body,
                ..
            } => self.mail_send(client_raw, to, summary, body),
            ControlRequest::MailClaim {
                client_id: client_raw,
                ..
            } => self.mail_claim(client_raw),
            ControlRequest::MailCommit {
                client_id: client_raw,
                ids,
                ..
            } => self.mail_commit(client_raw, ids),
            ControlRequest::MailRelease {
                client_id: client_raw,
                ids,
                ..
            } => self.mail_release(client_raw, ids),
            ControlRequest::MailInbox {
                client_id: client_raw,
                ..
            } => self.mail_inbox(client_raw),
            ControlRequest::MailWait { .. } => Err(ControlError::new(
                ControlErrorCode::Internal,
                "MailWait is served on the client thread, never under the plane lock",
            )),
            ControlRequest::MailWho {
                client_id: client_raw,
                ..
            } => self.mail_who(client_raw),
            ControlRequest::MailAlias {
                client_id: client_raw,
                name,
                ..
            } => self.mail_alias(client_raw, name),
            ControlRequest::MailBroadcast {
                client_id: client_raw,
                summary,
                body,
                ..
            } => self.mail_broadcast(client_raw, summary, body),
        }
    }

    fn name_session(
        &mut self,
        raw: u64,
        name: String,
        requested_agent: Option<String>,
    ) -> Result<ControlResponseData, ControlError> {
        let display = crate::session_name::DisplayName::new(&name)
            .map_err(|error| ControlError::new(ControlErrorCode::InvalidRequest, error))?
            .as_str()
            .to_string();
        let id = session_id(raw)?;
        let old = self
            .domain
            .session(id)
            .ok_or_else(|| stale_id("session", raw))?
            .clone();
        let old_agent = old
            .agent_id
            .clone()
            .unwrap_or_else(|| crate::session_name::agent_id_from_label(&old.name));
        let agent = if let Some(agent) = requested_agent {
            crate::mailbox::AgentId::new(agent)
                .map_err(|error| {
                    ControlError::new(ControlErrorCode::InvalidRequest, error.to_string())
                })?
                .to_string()
        } else {
            crate::session_name::unique_agent_id(
                &crate::session_name::agent_id_from_label(&display),
                |candidate| {
                    self.domain.sessions().any(|session| {
                        session.id != id && session.agent_id.as_deref() == Some(candidate)
                    }) || self.mail_aliases.contains_key(candidate)
                        || self
                            .mail_store
                            .resolve(candidate)
                            .map(|resolved| resolved != candidate && resolved != old_agent)
                            .unwrap_or(true)
                },
            )
            .map_err(|error| ControlError::new(ControlErrorCode::InvalidRequest, error))?
        };
        let agent = crate::mailbox::AgentId::new(agent)
            .map_err(|error| {
                ControlError::new(ControlErrorCode::InvalidRequest, error.to_string())
            })?
            .to_string();
        let resolved = self
            .mail_store
            .resolve(&agent)
            .map_err(Self::mail_store_error)?;
        if (resolved != agent && resolved != old_agent)
            || self.domain.sessions().any(|session| {
                session.id != id && session.agent_id.as_deref() == Some(agent.as_str())
            })
            || self
                .mail_aliases
                .get(&agent)
                .is_some_and(|owner| owner != &old_agent)
        {
            return Err(ControlError::new(
                ControlErrorCode::InvalidRequest,
                format!("mailbox address {agent:?} is already reserved"),
            ));
        }
        // Validate topology first. After the durable mail transaction commits,
        // swapping the validated domain cannot fail.
        let mut domain = self.domain.clone();
        domain
            .name_session(id, &display, &agent)
            .map_err(control_domain_error)?;
        self.ensure_sequence_capacity()?;
        self.mail_store
            .rename(&old_agent, &agent)
            .map_err(Self::mail_store_error)?;
        for owner in self.mail_aliases.values_mut() {
            if owner == &old_agent {
                *owner = agent.clone();
            }
        }
        self.mail_aliases.remove(&agent);
        self.domain = domain;
        crate::mailbox::agents::unbind(&old.name);
        crate::mailbox::agents::bind(&display, &agent);
        self.refresh_mail_attention(&agent);
        self.mail_watch.ring();
        let sequence = self.emit(Event::SessionNamed {
            session_id: raw,
            name: display,
        });
        Ok(ControlResponseData::Mutation {
            ack: MutationAck { sequence },
        })
    }

    fn create_session(
        &mut self,
        name: String,
        spawn: SpawnSpec,
        cols: Option<u32>,
        rows: Option<u32>,
        agent_binding: SessionAgentBinding,
        headless: bool,
    ) -> Result<ControlResponseData, ControlError> {
        self.ensure_sequence_capacity()?;
        if !headless {
            spawn.validate()?;
        }
        let display_name = crate::session_name::DisplayName::new(&name)
            .map_err(|error| ControlError::new(ControlErrorCode::InvalidRequest, error))?;
        let name = display_name.as_str();
        if agent_binding.explicit.is_some() && agent_binding.derive {
            return Err(ControlError::new(
                ControlErrorCode::InvalidRequest,
                "explicit and derived mailbox addresses cannot be combined",
            ));
        }
        let agent_id = if agent_binding.derive {
            let base = crate::session_name::agent_id_from_label(name);
            Some(
                crate::session_name::unique_agent_id(&base, |candidate| {
                    self.domain
                        .sessions()
                        .any(|session| session.agent_id.as_deref() == Some(candidate))
                        || self.mail_aliases.contains_key(candidate)
                        || self
                            .mail_store
                            .resolve(candidate)
                            .map(|resolved| resolved != candidate)
                            .unwrap_or(true)
                })
                .map_err(|error| ControlError::new(ControlErrorCode::InvalidRequest, error))?,
            )
        } else {
            agent_binding.explicit
        };
        if let Some(agent) = &agent_id {
            crate::mailbox::AgentId::new(agent.clone()).map_err(|error| {
                ControlError::new(
                    ControlErrorCode::InvalidRequest,
                    format!("invalid mailbox address {agent:?}: {error}"),
                )
            })?;
            let resolved = self
                .mail_store
                .resolve(agent)
                .map_err(Self::mail_store_error)?;
            if resolved != *agent || self.mail_aliases.contains_key(agent) {
                return Err(ControlError::new(
                    ControlErrorCode::InvalidRequest,
                    format!("mailbox address {agent:?} is already reserved"),
                ));
            }
        }
        if self.domain.sessions().any(|session| session.name == name) {
            return Err(ControlError::new(
                ControlErrorCode::InvalidRequest,
                format!("session name {name:?} already exists"),
            ));
        }
        let cols = cols.unwrap_or_else(|| {
            self.bounds
                .values()
                .next()
                .map(|bound| bound.cols)
                .unwrap_or(80)
        });
        let rows = rows.unwrap_or_else(|| {
            self.bounds
                .values()
                .next()
                .map(|bound| bound.rows)
                .unwrap_or(24)
        });
        let session = self
            .domain
            .create_session(name)
            .map_err(control_domain_error)?;
        if let Err(error) = self.domain.set_agent_id(session, agent_id.clone()) {
            let _ = self.domain.destroy_session(session);
            return Err(control_domain_error(error));
        }
        if let Some(agent_id) = agent_id.as_deref() {
            crate::mailbox::agents::bind(name, agent_id);
        }
        if headless {
            self.emit(Event::SessionCreated {
                session_id: session.get(),
                name: name.to_string(),
                window_id: 0,
                pane_id: 0,
                bounds: WindowBounds {
                    window_id: 0,
                    cols: 80,
                    rows: 24,
                },
                spawn,
            });
            return Ok(ControlResponseData::Session {
                session_id: session.get(),
                name: name.to_string(),
                window_id: 0,
                pane_id: 0,
            });
        }
        let (window, pane) = match self.domain.create_window(session, "main") {
            Ok(ids) => ids,
            Err(error) => {
                let _ = self.domain.destroy_session(session);
                return Err(control_domain_error(error));
            }
        };
        let bounds = WindowBounds {
            window_id: window.get(),
            cols,
            rows,
        };
        if let Err(error) = validate_bounds(bounds) {
            let _ = self.domain.destroy_session(session);
            return Err(error);
        }
        self.bounds.insert(window.get(), bounds);
        if let Err(error) = self.window_geometry(window) {
            self.bounds.remove(&window.get());
            let _ = self.domain.destroy_session(session);
            return Err(error);
        }
        self.spawn.insert(pane.get(), spawn.clone());
        let live_geometry = match self.window_geometry(window) {
            Ok(geometry) => geometry,
            Err(error) => {
                self.spawn.remove(&pane.get());
                self.bounds.remove(&window.get());
                let _ = self.domain.destroy_session(session);
                return Err(error);
            }
        };
        if let Some(live) = self.live.as_mut() {
            let pane_geometry = live_geometry[0];
            if let Err(error) = live.spawn_pane(pane_geometry, &spawn, None, agent_id.as_deref()) {
                live.remove_pane(pane.get());
                self.spawn.remove(&pane.get());
                self.bounds.remove(&window.get());
                let _ = self.domain.destroy_session(session);
                return Err(live_internal_error(error));
            }
        }
        self.emit(Event::SessionCreated {
            session_id: session.get(),
            name: name.to_string(),
            window_id: window.get(),
            pane_id: pane.get(),
            bounds,
            spawn,
        });
        if let Some(agent) = agent_id.as_deref() {
            self.rearm_queued_mail_for_agent(agent);
        }
        Ok(ControlResponseData::Session {
            session_id: session.get(),
            name: name.to_string(),
            window_id: window.get(),
            pane_id: pane.get(),
        })
    }

    fn switch_session(
        &mut self,
        client_raw: u64,
        session_raw: u64,
    ) -> Result<ControlResponseData, ControlError> {
        self.ensure_sequence_capacity()?;
        let client = self.require_active_client(client_raw)?;
        let session = session_id(session_raw)?;
        let (name, window, pane) = {
            let sess = self
                .domain
                .session(session)
                .ok_or_else(|| stale_id("session", session_raw))?;
            let window = *sess
                .windows
                .first()
                .ok_or_else(|| stale_id("session window", session_raw))?;
            let layout = &self
                .domain
                .window(window)
                .ok_or_else(|| stale_id("window", window.get()))?
                .layout;
            let pane = *layout
                .panes()
                .first()
                .ok_or_else(|| stale_id("session pane", session_raw))?;
            (sess.name.clone(), window, pane)
        };
        self.client_pane_focus.remove(&client);
        self.client_views.insert(client, session);
        self.emit(Event::SessionSwitched {
            client_id: client_raw,
            session_id: session_raw,
            window_id: window.get(),
            pane_id: pane.get(),
        });
        Ok(ControlResponseData::Session {
            session_id: session_raw,
            name,
            window_id: window.get(),
            pane_id: pane.get(),
        })
    }

    fn destroy_session(&mut self, session_raw: u64) -> Result<ControlResponseData, ControlError> {
        self.ensure_sequence_capacity()?;
        let session = session_id(session_raw)?;
        let (name, windows, panes, former_space) = {
            let sess = self
                .domain
                .session(session)
                .ok_or_else(|| stale_id("session", session_raw))?;
            let windows = sess.windows.clone();
            let mut panes = Vec::new();
            for window in &windows {
                let layout = &self
                    .domain
                    .window(*window)
                    .ok_or_else(|| stale_id("window", window.get()))?
                    .layout;
                panes.extend(layout.panes());
            }
            (sess.name.clone(), windows, panes, sess.space_id.clone())
        };
        crate::mailbox::agents::unbind(&name);
        self.domain
            .destroy_session(session)
            .map_err(control_domain_error)?;
        for window in &windows {
            self.bounds.remove(&window.get());
            self.client_window_views
                .retain(|_, selected| *selected != *window);
        }
        for pane in &panes {
            self.spawn.remove(&pane.get());
            if let Some(live) = self.live.as_mut() {
                live.remove_pane(pane.get());
            }
            self.forget_pane_mail(pane.get());
        }
        self.client_views.retain(|_, selected| *selected != session);
        let sequence = self.record_event_from_space(
            HistoryEvent::Legacy(Event::SessionDestroyed {
                session_id: session_raw,
                name,
            }),
            former_space,
        );
        Ok(ControlResponseData::Mutation {
            ack: MutationAck { sequence },
        })
    }

    fn create_window(
        &mut self,
        session_raw: u64,
        title: String,
        spawn: SpawnSpec,
        cols: Option<u32>,
        rows: Option<u32>,
    ) -> Result<ControlResponseData, ControlError> {
        self.ensure_sequence_capacity()?;
        spawn.validate()?;
        let title = title.trim();
        if title.is_empty() || title.len() > 64 || title.contains('\0') {
            return Err(ControlError::new(
                ControlErrorCode::InvalidRequest,
                "window title must be 1..=64 bytes and contain no NUL",
            ));
        }
        let session = session_id(session_raw)?;
        if self.domain.session(session).is_none() {
            return Err(stale_id("session", session_raw));
        }
        let cols = cols.unwrap_or_else(|| {
            self.bounds
                .values()
                .next()
                .map(|bound| bound.cols)
                .unwrap_or(80)
        });
        let rows = rows.unwrap_or_else(|| {
            self.bounds
                .values()
                .next()
                .map(|bound| bound.rows)
                .unwrap_or(24)
        });
        let (window, pane) = self
            .domain
            .create_window(session, title)
            .map_err(control_domain_error)?;
        let bounds = WindowBounds {
            window_id: window.get(),
            cols,
            rows,
        };
        if let Err(error) = validate_bounds(bounds) {
            let _ = self.domain.destroy_window(window);
            return Err(error);
        }
        self.bounds.insert(window.get(), bounds);
        if let Err(error) = self.window_geometry(window) {
            self.bounds.remove(&window.get());
            let _ = self.domain.destroy_window(window);
            return Err(error);
        }
        self.spawn.insert(pane.get(), spawn.clone());
        let live_geometry = match self.window_geometry(window) {
            Ok(geometry) => geometry,
            Err(error) => {
                self.spawn.remove(&pane.get());
                self.bounds.remove(&window.get());
                let _ = self.domain.destroy_window(window);
                return Err(error);
            }
        };
        if let Some(live) = self.live.as_mut() {
            let pane_geometry = live_geometry[0];
            let agent_id = self
                .domain
                .session(session)
                .and_then(|session| session.agent_id.clone());
            if let Err(error) = live.spawn_pane(pane_geometry, &spawn, None, agent_id.as_deref()) {
                live.remove_pane(pane.get());
                self.spawn.remove(&pane.get());
                self.bounds.remove(&window.get());
                let _ = self.domain.destroy_window(window);
                return Err(live_internal_error(error));
            }
        }
        self.emit(Event::WindowCreated {
            session_id: session_raw,
            window_id: window.get(),
            pane_id: pane.get(),
            title: title.to_string(),
            bounds,
            spawn,
        });
        Ok(ControlResponseData::Window {
            session_id: session_raw,
            window_id: window.get(),
            pane_id: pane.get(),
            title: title.to_string(),
        })
    }

    fn destroy_window(&mut self, window_raw: u64) -> Result<ControlResponseData, ControlError> {
        self.ensure_sequence_capacity()?;
        let window = window_id(window_raw)?;
        let layout = self
            .domain
            .window(window)
            .ok_or_else(|| stale_id("window", window_raw))?
            .layout
            .clone();
        let panes = layout.panes();
        let (session_raw, former_space) = self
            .domain
            .sessions()
            .find(|session| session.windows.contains(&window))
            .map(|session| (session.id.get(), session.space_id.clone()))
            .ok_or_else(|| stale_id("window session", window_raw))?;
        self.domain
            .destroy_window(window)
            .map_err(control_domain_error)?;
        self.bounds.remove(&window_raw);
        for pane in &panes {
            self.spawn.remove(&pane.get());
            if let Some(live) = self.live.as_mut() {
                live.remove_pane(pane.get());
            }
            self.forget_pane_mail(pane.get());
        }
        self.client_window_views
            .retain(|_, selected| *selected != window);
        let session_destroyed = self.domain.session(session_id(session_raw)?).is_none();
        let sequence = self.record_event_from_space(
            HistoryEvent::Legacy(Event::WindowDestroyed {
                session_id: session_raw,
                window_id: window_raw,
                session_destroyed,
            }),
            former_space,
        );
        Ok(ControlResponseData::Mutation {
            ack: MutationAck { sequence },
        })
    }

    fn apply_arrangement(
        &mut self,
        window_raw: u64,
        kind: ArrangementWire,
        focused_pane_id: Option<u64>,
    ) -> Result<ControlResponseData, ControlError> {
        self.ensure_sequence_capacity()?;
        let window = window_id(window_raw)?;
        let layout = self
            .domain
            .window(window)
            .ok_or_else(|| stale_id("window", window_raw))?
            .layout
            .clone();
        let leaves = layout.panes();
        let main = focused_pane_id.and_then(|raw| pane_id(raw).ok());
        let new_layout =
            apply_arrangement(kind.into(), &leaves, main).map_err(control_geometry_error)?;
        let bound = self.window_bounds(window)?;
        layout_to_rects(
            &new_layout,
            rect_for(bound),
            DEFAULT_MIN_COLS,
            DEFAULT_MIN_ROWS,
        )
        .map_err(control_geometry_error)?;
        let prior = layout;
        self.domain
            .set_layout(window, new_layout)
            .map_err(control_domain_error)?;
        let geometry = match self.window_geometry(window) {
            Ok(geometry) => geometry,
            Err(error) => {
                let _ = self.domain.set_layout(window, prior);
                return Err(error);
            }
        };
        if let Some(live) = self.live.as_mut() {
            if let Err(error) = live.apply_geometry(&geometry, None, None) {
                let _ = self.domain.set_layout(window, prior);
                return Err(live_internal_error(error));
            }
        }
        let sequence = self.emit(Event::GeometryChanged {
            window_id: window_raw,
            bounds: bound,
            geometry,
        });
        Ok(ControlResponseData::Mutation {
            ack: MutationAck { sequence },
        })
    }

    fn revoke_space_controller(&mut self, pane: PaneId) {
        if let Ok(Some(client)) = self.domain.controller(pane) {
            let _ = self.domain.release_controller(pane, client);
            if let Some(live) = self.live.as_mut() {
                live.note_controller(pane.get(), None);
            }
        }
    }

    fn transfer_space_pane(
        &mut self,
        pane_raw: u64,
        target_raw: u64,
        from_space: &str,
        to_space: &str,
    ) -> Result<ControlResponseData, ControlError> {
        self.ensure_sequence_capacity()?;
        let pane = pane_id(pane_raw)?;
        let target = session_id(target_raw)?;
        let source_window = self
            .domain
            .pane_owner(pane)
            .ok_or_else(|| stale_id("pane", pane_raw))?;
        let source = self
            .domain
            .sessions()
            .find(|s| s.windows.contains(&source_window))
            .ok_or_else(|| stale_id("source session", pane_raw))?
            .clone();
        let destination = self
            .domain
            .session(target)
            .ok_or_else(|| stale_id("session", target_raw))?
            .clone();
        if source.space_id.as_deref() != Some(from_space)
            || destination.space_id.as_deref() != Some(to_space)
            || from_space == to_space
        {
            return Err(ControlError::new(
                ControlErrorCode::InvalidRequest,
                "pane transfer Space owner changed",
            ));
        }
        let mail_endpoint = source
            .windows
            .first()
            .and_then(|w| self.domain.window(*w))
            .and_then(|w| w.layout.panes().first().copied());
        let moved_agent = (mail_endpoint == Some(pane))
            .then(|| source.agent_id.clone())
            .flatten();
        if moved_agent.is_some() && destination.agent_id.is_some() {
            return Err(ControlError::new(
                ControlErrorCode::InvalidRequest,
                "destination session already has an agent; move to a new session",
            ));
        }
        let prior_domain = self.domain.clone();
        let prior_bounds = self.bounds.clone();
        let result = if let Some(window) = destination.windows.first() {
            let leaf = self
                .domain
                .window(*window)
                .and_then(|w| w.layout.panes().first().copied())
                .ok_or_else(|| stale_id("destination pane", target_raw))?;
            self.move_pane(
                source_window.get(),
                window.get(),
                pane_raw,
                leaf.get(),
                AxisWire::Horizontal,
                0.5,
                None,
            )
        } else {
            let bound = self.window_bounds(source_window)?;
            let title = self
                .domain
                .pane(pane)
                .map(|p| p.title.clone())
                .filter(|t| !t.is_empty())
                .unwrap_or_else(|| "moved".into());
            let window = self
                .domain
                .open_window_with_pane(target, &title, pane)
                .map_err(control_domain_error)?;
            self.bounds.insert(
                window.get(),
                WindowBounds {
                    window_id: window.get(),
                    ..bound
                },
            );
            if self.domain.window(source_window).is_none() {
                self.bounds.remove(&source_window.get());
            }
            let geometry = match self.moved_geometry(source_window, window) {
                Ok(geometry) => geometry,
                Err(error) => {
                    self.domain = prior_domain;
                    self.bounds = prior_bounds;
                    return Err(error);
                }
            };
            if let Some(live) = self.live.as_mut() {
                if let Err(error) = live.apply_geometry(&geometry, None, None) {
                    self.domain = prior_domain.clone();
                    self.bounds = prior_bounds;
                    return Err(live_internal_error(error));
                }
            }
            let sequence = self.emit(Event::PaneMoved {
                from_window_id: source_window.get(),
                to_window_id: window.get(),
                pane_id: pane_raw,
                source_suggested_focus_id: None,
                geometry,
            });
            Ok(ControlResponseData::Mutation {
                ack: MutationAck { sequence },
            })
        };
        if result.is_ok() {
            self.revoke_space_controller(pane);
            self.client_window_views
                .retain(|_, window| self.domain.window(*window).is_some());
            if let Some(agent) = moved_agent {
                if self.domain.session(source.id).is_some() {
                    self.domain
                        .set_agent_id(source.id, None)
                        .map_err(control_domain_error)?;
                }
                self.domain
                    .set_agent_id(target, Some(agent.clone()))
                    .map_err(control_domain_error)?;
                crate::mailbox::agents::bind(&destination.name, &agent);
            }
        }
        result
    }

    #[allow(clippy::too_many_arguments)]
    fn move_pane(
        &mut self,
        from_raw: u64,
        to_raw: u64,
        pane_raw: u64,
        target_raw: u64,
        axis: AxisWire,
        ratio: f64,
        client_raw: Option<u64>,
    ) -> Result<ControlResponseData, ControlError> {
        self.ensure_sequence_capacity()?;
        let from_window = window_id(from_raw)?;
        let to_window = window_id(to_raw)?;
        let pane = pane_id(pane_raw)?;
        let target = pane_id(target_raw)?;
        if let Some(raw) = client_raw {
            let client = self.require_active_client(raw)?;
            self.domain
                .require_controller(pane, client)
                .map_err(control_domain_error)?;
        }
        let src_probe = self.window_bounds(from_window).ok().map(|bound| {
            (
                bound.cols as usize,
                bound.rows as usize,
                DEFAULT_MIN_COLS,
                DEFAULT_MIN_ROWS,
            )
        });
        let dst_probe = self.window_bounds(to_window).ok().map(|bound| {
            (
                bound.cols as usize,
                bound.rows as usize,
                DEFAULT_MIN_COLS,
                DEFAULT_MIN_ROWS,
            )
        });
        let prior_domain = self.domain.clone();
        let prior_bounds = self.bounds.clone();
        let prior_window_views = self.client_window_views.clone();
        let suggested = self
            .domain
            .move_pane(
                from_window,
                to_window,
                pane,
                target,
                axis.into(),
                ratio,
                src_probe,
                dst_probe,
            )
            .map_err(control_domain_error)?;
        if self.domain.window(from_window).is_none() {
            self.bounds.remove(&from_raw);
            self.client_window_views
                .retain(|_, selected| *selected != from_window);
        }
        let geometry = match self.moved_geometry(from_window, to_window) {
            Ok(geometry) => geometry,
            Err(error) => {
                self.domain = prior_domain;
                self.bounds = prior_bounds;
                self.client_window_views = prior_window_views;
                return Err(error);
            }
        };
        if let Some(live) = self.live.as_mut() {
            if let Err(error) = live.apply_geometry(&geometry, None, None) {
                self.domain = prior_domain;
                self.bounds = prior_bounds;
                self.client_window_views = prior_window_views;
                return Err(live_internal_error(error));
            }
        }
        let sequence = self.emit(Event::PaneMoved {
            from_window_id: from_raw,
            to_window_id: to_raw,
            pane_id: pane_raw,
            source_suggested_focus_id: suggested.map(|id| id.get()),
            geometry,
        });
        Ok(ControlResponseData::Mutation {
            ack: MutationAck { sequence },
        })
    }

    fn switch_window(
        &mut self,
        client_raw: u64,
        window_raw: u64,
    ) -> Result<ControlResponseData, ControlError> {
        self.ensure_sequence_capacity()?;
        let client = self.require_active_client(client_raw)?;
        let window = window_id(window_raw)?;
        let (session_raw, title, pane) = {
            let win = self
                .domain
                .window(window)
                .ok_or_else(|| stale_id("window", window_raw))?;
            let pane = *win
                .layout
                .panes()
                .first()
                .ok_or_else(|| stale_id("window pane", window_raw))?;
            let title = win.title.clone();
            let session_raw = self
                .domain
                .sessions()
                .find(|session| session.windows.contains(&window))
                .map(|session| session.id.get())
                .ok_or_else(|| stale_id("window session", window_raw))?;
            (session_raw, title, pane)
        };
        self.client_pane_focus.remove(&client);
        self.client_window_views.insert(client, window);
        self.emit(Event::WindowSwitched {
            client_id: client_raw,
            session_id: session_raw,
            window_id: window_raw,
            pane_id: pane.get(),
        });
        Ok(ControlResponseData::Window {
            session_id: session_raw,
            window_id: window_raw,
            pane_id: pane.get(),
            title,
        })
    }

    fn rename_window(
        &mut self,
        window_raw: u64,
        title: String,
    ) -> Result<ControlResponseData, ControlError> {
        self.ensure_sequence_capacity()?;
        let window = window_id(window_raw)?;
        let win = self
            .domain
            .window(window)
            .ok_or_else(|| stale_id("window", window_raw))?;
        let pane = *win
            .layout
            .panes()
            .first()
            .ok_or_else(|| stale_id("window pane", window_raw))?;
        let session_raw = self
            .domain
            .sessions()
            .find(|session| session.windows.contains(&window))
            .map(|session| session.id.get())
            .ok_or_else(|| stale_id("window session", window_raw))?;
        self.domain
            .rename_window(window, &title)
            .map_err(control_domain_error)?;
        let title = self
            .domain
            .window(window)
            .map(|win| win.title.clone())
            .unwrap_or_default();
        self.emit(Event::WindowRenamed {
            window_id: window_raw,
            title: title.clone(),
        });
        Ok(ControlResponseData::Window {
            session_id: session_raw,
            window_id: window_raw,
            pane_id: pane.get(),
            title,
        })
    }

    fn set_sync_input(
        &mut self,
        client_raw: u64,
        window_raw: u64,
        enabled: bool,
    ) -> Result<ControlResponseData, ControlError> {
        let _ = self.require_active_client(client_raw)?;
        self.ensure_sequence_capacity()?;
        let window = window_id(window_raw)?;
        self.domain
            .set_sync_input(window, enabled)
            .map_err(control_domain_error)?;
        let sequence = self.emit(Event::SyncInputChanged {
            window_id: window_raw,
            enabled,
        });
        Ok(ControlResponseData::Mutation {
            ack: MutationAck { sequence },
        })
    }

    fn set_pane_status(
        &mut self,
        pane_raw: u64,
        text: Option<String>,
    ) -> Result<ControlResponseData, ControlError> {
        self.ensure_sequence_capacity()?;
        let pane = pane_id(pane_raw)?;
        if self.domain.pane(pane).is_none() {
            return Err(stale_id("pane", pane_raw));
        }
        let stored = match text {
            None => None,
            Some(raw) => {
                let validated = validate_pane_status(&raw)?;
                if validated.is_empty() {
                    None
                } else {
                    Some(validated)
                }
            }
        };
        match &stored {
            Some(status) => {
                self.pane_status.insert(pane_raw, status.clone());
            }
            None => {
                self.pane_status.remove(&pane_raw);
            }
        }
        if let Some(live) = self.live.as_mut() {
            live.log_status(pane_raw, stored.clone());
        }
        let sequence = self.emit(Event::PaneStatusChanged {
            pane_id: pane_raw,
            status: stored,
        });
        Ok(ControlResponseData::Mutation {
            ack: MutationAck { sequence },
        })
    }

    fn rename_pane(
        &mut self,
        pane_raw: u64,
        title: String,
    ) -> Result<ControlResponseData, ControlError> {
        self.ensure_sequence_capacity()?;
        let pane = pane_id(pane_raw)?;
        if self.domain.pane(pane).is_none() {
            return Err(stale_id("pane", pane_raw));
        }
        let title = validate_pane_title(&title)?;
        self.domain
            .rename_pane(pane, &title)
            .map_err(control_domain_error)?;
        let sequence = self.emit(Event::PaneRenamed {
            pane_id: pane_raw,
            title,
        });
        Ok(ControlResponseData::Mutation {
            ack: MutationAck { sequence },
        })
    }

    fn set_pane_label(
        &mut self,
        pane_raw: u64,
        label: Option<String>,
    ) -> Result<ControlResponseData, ControlError> {
        self.ensure_sequence_capacity()?;
        let pane = pane_id(pane_raw)?;
        if self.domain.pane(pane).is_none() {
            return Err(stale_id("pane", pane_raw));
        }
        self.domain
            .set_pane_label(pane, label.as_deref())
            .map_err(control_domain_error)?;
        let sequence = self.emit(Event::PaneLabelChanged {
            pane_id: pane_raw,
            label,
        });
        Ok(ControlResponseData::Mutation {
            ack: MutationAck { sequence },
        })
    }

    fn sync_siblings(&self, pane: PaneId, pane_raw: u64) -> Vec<u64> {
        let Some(owner) = self.domain.pane_owner(pane) else {
            return Vec::new();
        };
        let Some(win) = self.domain.window(owner) else {
            return Vec::new();
        };
        if !win.sync_input {
            return Vec::new();
        }
        win.layout
            .panes()
            .into_iter()
            .map(|id| id.get())
            .filter(|id| *id != pane_raw)
            .collect()
    }

    fn moved_geometry(
        &self,
        from_window: WindowId,
        to_window: WindowId,
    ) -> Result<Vec<PaneGeometry>, ControlError> {
        let mut geometry = Vec::new();
        if self.domain.window(from_window).is_some() {
            geometry.extend(self.window_geometry(from_window)?);
        }
        geometry.extend(self.window_geometry(to_window)?);
        Ok(geometry)
    }

    fn window_bounds(&self, window: WindowId) -> Result<WindowBounds, ControlError> {
        if self.domain.window(window).is_none() {
            return Err(stale_id("window", window.get()));
        }
        self.bounds
            .get(&window.get())
            .copied()
            .ok_or_else(|| stale_id("window geometry", window.get()))
    }

    /// Bound agent of the session that owns `window`, if any. Stamped into
    /// spawned panes as `PMUX_AGENT`.
    fn agent_id_for_window(&self, window: WindowId) -> Option<String> {
        self.domain
            .sessions()
            .find(|session| session.windows.contains(&window))
            .and_then(|session| session.agent_id.clone())
    }

    fn window_geometry(&self, window: WindowId) -> Result<Vec<PaneGeometry>, ControlError> {
        let bound = self.window_bounds(window)?;
        let layout = &self.domain.window(window).expect("checked").layout;
        layout_to_rects(layout, rect_for(bound), DEFAULT_MIN_COLS, DEFAULT_MIN_ROWS)
            .map_err(control_geometry_error)?
            .into_iter()
            .map(|(pane, rect)| pane_geometry(pane, rect))
            .collect()
    }

    fn size_owner_for(&self, window_raw: u64) -> Option<SizeOwner> {
        let client = self.latest_client.get(&window_raw)?;
        let kind = if self.host_clients.contains(client) {
            SizeOwnerKind::Host
        } else {
            SizeOwnerKind::Remote
        };
        Some(SizeOwner {
            client_id: client.get(),
            kind,
        })
    }

    fn publish_size_owner(&mut self, window_raw: u64, previous: Option<SizeOwner>) -> Option<u64> {
        let now = self.size_owner_for(window_raw);
        if now == previous {
            return None;
        }
        let sequence = self.emit(Event::SizeOwnerChanged {
            window_id: window_raw,
            owner: now,
        });
        let panes: Vec<u64> = window_id(window_raw)
            .ok()
            .and_then(|window| self.domain.window(window))
            .map(|win| {
                win.layout
                    .panes()
                    .into_iter()
                    .map(|pane| pane.get())
                    .collect()
            })
            .unwrap_or_default();
        if let Some(live) = self.live.as_mut() {
            for pane_id in panes {
                live.record_size_owner(pane_id, now);
            }
        }
        Some(sequence)
    }

    fn host_viewport(&self, window_raw: u64) -> Option<Viewport> {
        self.host_viewports
            .get(&window_raw)
            .copied()
            .map(Into::into)
    }

    /// The viewport of the page stream that most recently sized this window
    /// and is still connected.
    fn remaining_stream_viewport(&self, window_raw: u64) -> Option<Viewport> {
        self.stream_clients.iter().rev().find_map(|client| {
            self.client_viewports
                .get(client)
                .and_then(|views| views.get(&window_raw))
                .map(|view| (*view).into())
        })
    }

    fn remaining_viewport(&self, window_raw: u64) -> Option<Viewport> {
        if let Some(client) = self.latest_client.get(&window_raw) {
            if let Some(view) = self
                .client_viewports
                .get(client)
                .and_then(|views| views.get(&window_raw))
            {
                return Some((*view).into());
            }
        }
        self.client_viewports
            .values()
            .find_map(|views| views.get(&window_raw).copied().map(Into::into))
    }

    fn mark_host_latest(&mut self, pane: PaneId) {
        for session in self.domain.sessions() {
            for window in &session.windows {
                if self
                    .domain
                    .window(*window)
                    .is_some_and(|win| win.layout.panes().contains(&pane))
                {
                    if let Some(client) = self
                        .host_clients
                        .iter()
                        .find(|client| {
                            self.client_viewports
                                .get(client)
                                .is_some_and(|views| views.contains_key(&window.get()))
                        })
                        .copied()
                    {
                        self.latest_client.insert(window.get(), client);
                    }
                }
            }
        }
    }

    fn apply_disconnect_viewport(&mut self, window_raw: u64) -> Result<(), ControlError> {
        let host_present = self.host_clients.iter().any(|client| {
            self.client_viewports
                .get(client)
                .is_some_and(|views| views.contains_key(&window_raw))
        });
        // A page stream still showing this window keeps its size when another
        // viewer leaves, unless a desktop host shows it too.
        if !host_present {
            if let Some(view) = self.remaining_stream_viewport(window_raw) {
                return self.apply_chosen_viewport(window_raw, view);
            }
        }
        let Some(view) = disconnect_decision(
            self.host_viewport(window_raw),
            self.remaining_viewport(window_raw),
        ) else {
            return Ok(());
        };
        self.apply_chosen_viewport(window_raw, view)
    }

    fn apply_chosen_viewport(
        &mut self,
        window_raw: u64,
        view: Viewport,
    ) -> Result<(), ControlError> {
        let Viewport {
            cols,
            rows,
            cell_width_px,
            cell_height_px,
        } = view;
        let window = window_id(window_raw)?;
        let bound = WindowBounds {
            window_id: window_raw,
            cols,
            rows,
        };
        validate_bounds(bound)?;
        let layout = &self
            .domain
            .window(window)
            .ok_or_else(|| stale_id("window", window_raw))?
            .layout;
        layout_to_rects(layout, rect_for(bound), DEFAULT_MIN_COLS, DEFAULT_MIN_ROWS)
            .map_err(control_geometry_error)?;
        let previous_bound = self.bounds.insert(window_raw, bound);
        if previous_bound.is_some_and(|prev| prev.cols == cols && prev.rows == rows) {
            return Ok(());
        }
        let geometry = match self.window_geometry(window) {
            Ok(geometry) => geometry,
            Err(error) => {
                if let Some(previous) = previous_bound {
                    self.bounds.insert(window_raw, previous);
                }
                return Err(error);
            }
        };
        let owner = self.size_owner_for(window_raw);
        if let Some(live) = self.live.as_mut() {
            live.set_pending_size_owner(owner);
            if let Err(error) = live.apply_geometry(&geometry, cell_width_px, cell_height_px) {
                if let Some(previous) = previous_bound {
                    self.bounds.insert(window_raw, previous);
                }
                return Err(live_internal_error(error));
            }
        }
        let _ = self.emit(Event::GeometryChanged {
            window_id: window_raw,
            bounds: bound,
            geometry,
        });
        Ok(())
    }

    fn all_geometry(&self) -> Result<Vec<PaneGeometry>, ControlError> {
        let mut geometry = Vec::new();
        for session in self.domain.sessions() {
            for window in &session.windows {
                geometry.extend(self.window_geometry(*window)?);
            }
        }
        Ok(geometry)
    }

    fn disconnect_registered(
        &mut self,
        client_raw: u64,
        reason: &'static str,
    ) -> Result<ControlResponseData, ControlError> {
        self.ensure_sequence_capacity()?;
        let client = self.require_active_client(client_raw)?;
        let released = self.domain.release_all_controller_leases(client);
        for pane in &released {
            let _ = self.emit(Event::LeaseChanged {
                pane_id: pane.get(),
                controller_id: None,
                previous_controller_id: Some(client_raw),
            });
        }
        let viewport_windows: Vec<u64> = self
            .client_viewports
            .get(&client)
            .map(|views| views.keys().copied().collect())
            .unwrap_or_default();
        self.active_clients.remove(&client);
        self.record_event(HistoryEvent::ClientDisconnected {
            client_id: client_raw,
            reason,
        });
        self.client_spaces.remove(&client);
        self.client_views.remove(&client);
        self.client_window_views.remove(&client);
        self.client_pane_focus.remove(&client);
        self.client_viewports.remove(&client);
        self.client_agents.remove(&client);
        self.host_clients.remove(&client);
        self.stream_clients.retain(|stream| *stream != client);
        for window_raw in viewport_windows {
            let owner_before = self.size_owner_for(window_raw);
            if self.latest_client.get(&window_raw) == Some(&client) {
                self.latest_client.remove(&window_raw);
                if let Some(host) = self.host_clients.iter().copied().next() {
                    self.latest_client.insert(window_raw, host);
                }
            }
            let _ = self.apply_disconnect_viewport(window_raw);
            self.publish_size_owner(window_raw, owner_before);
        }
        Ok(ControlResponseData::LeasesReleased {
            client_id: client_raw,
            pane_ids: released.iter().map(|id| id.get()).collect(),
        })
    }

    fn events_after(
        &self,
        after_sequence: u64,
        limit: Option<usize>,
    ) -> Result<EventBatch, ControlError> {
        let limit = limit.unwrap_or(MAX_EVENT_BATCH);
        if !(1..=MAX_EVENT_BATCH).contains(&limit) {
            return Err(ControlError::new(
                ControlErrorCode::InvalidRequest,
                format!("event limit must be in 1..={MAX_EVENT_BATCH}"),
            ));
        }
        let oldest = self.oldest_available_sequence();
        if after_sequence > self.sequence {
            return Err(ControlError::resnapshot(
                ControlErrorCode::StaleSequence,
                format!(
                    "sequence {after_sequence} is ahead of current {}",
                    self.sequence
                ),
                oldest,
                self.sequence,
            ));
        }
        if after_sequence.saturating_add(1) < oldest {
            return Err(ControlError::resnapshot(
                ControlErrorCode::EventGap,
                format!("events after {after_sequence} are no longer retained; oldest is {oldest}"),
                oldest,
                self.sequence,
            ));
        }
        let mut through_sequence = after_sequence;
        let events: Vec<_> = self
            .events
            .iter()
            .filter(|entry| entry.sequence > after_sequence)
            .filter_map(|entry| {
                through_sequence = entry.sequence;
                entry.legacy()
            })
            .take(limit)
            .collect();
        Ok(EventBatch {
            after_sequence,
            through_sequence,
            current_sequence: self.sequence,
            has_more: through_sequence < self.sequence,
            events,
        })
    }

    /// Write `bytes` to a pane for `client_raw`, as `WritePane` does: the
    /// lease holder, or anyone when no one holds it and no one is mid-line.
    pub(super) fn write_pane_bytes(
        &mut self,
        client_raw: u64,
        pane_raw: u64,
        bytes: Vec<u8>,
    ) -> Result<ControlResponseData, ControlError> {
        let client = self.require_active_client(client_raw)?;
        let pane = pane_id(pane_raw)?;
        self.require_client_space(client, pane)?;
        if self.host_clients.contains(&client) {
            self.mark_host_latest(pane);
        }
        // Holder, or lease-free when no controller. Observers of a
        // held pane still fail.
        self.domain
            .allow_write(pane, client)
            .map_err(control_domain_error)?;
        // Authoritative dirty gate: a lease-free writer must
        // not land bytes in a partial line someone else is typing.
        // The holder is exempt — its own keystrokes are the dirt.
        let controller = self.domain.controller(pane).map_err(control_domain_error)?;
        if controller.is_none() && self.pane_ledger(pane_raw).dirty_input {
            return Err(ControlError::new(
                ControlErrorCode::InputDirty,
                "pane has unsubmitted input; take the lease (pmux send --force) to write",
            ));
        }
        let siblings = self.sync_siblings(pane, pane_raw);
        let nbytes = bytes.len();
        let ended_cr = bytes.last() == Some(&b'\r');
        let clears_attention = self.attention.contains_key(&pane_raw);
        if clears_attention {
            self.ensure_sequence_capacity()?;
        }
        let live = self.live.as_mut().ok_or_else(|| {
            ControlError::new(
                ControlErrorCode::InputRouteUnavailable,
                "controller authority verified, but this plane has no live PTY runtime",
            )
        })?;
        match live.write(pane_raw, bytes.clone()) {
            Ok(()) => {
                for sibling in siblings {
                    // Sibling fan-out is best-effort. Swallow
                    // Backpressure/Disconnected/UnknownPane; the
                    // focused pane already accepted the write.
                    let _ = live.write(sibling, bytes.clone());
                }
                let now = now_unix_ms();
                self.write_ledger.insert(pane_raw, (now, ended_cr));
                self.last_input_at_ms.insert(pane_raw, now);
                if clears_attention {
                    self.attention.remove(&pane_raw);
                    self.team_attention.remove(&pane_raw);
                    let _ = self.emit(Event::PaneAttentionCleared { pane_id: pane_raw });
                }
                Ok(ControlResponseData::WriteQueued {
                    pane_id: pane_raw,
                    nbytes,
                })
            }
            Err(LiveWriteError::Backpressure) => Err(ControlError::new(
                ControlErrorCode::Backpressure,
                "pane input queue is full; retry later",
            )),
            Err(LiveWriteError::UnknownPane | LiveWriteError::Disconnected) => {
                Err(ControlError::new(
                    ControlErrorCode::InputRouteUnavailable,
                    "live PTY input route is unavailable",
                ))
            }
        }
    }

    fn subscribe_has_work(
        &self,
        client_raw: u64,
        pane_raw: u64,
        through_seq: u64,
    ) -> Result<Option<()>, ControlError> {
        let _ = self.require_active_client(client_raw)?;
        let live = self.live.as_ref().ok_or_else(|| {
            ControlError::new(
                ControlErrorCode::InputRouteUnavailable,
                "server-owned pane content is unavailable",
            )
        })?;
        if live.pane_gone(pane_raw) {
            return Ok(Some(()));
        }
        match live.subscribe_catch_up(pane_raw, through_seq) {
            Some(CatchUp::Events(events)) if events.is_empty() => Ok(None),
            Some(CatchUp::Ahead { .. }) => Ok(None),
            Some(_) => Ok(Some(())),
            None => Ok(Some(())),
        }
    }

    fn subscribe_frame(
        &self,
        client_raw: u64,
        pane_raw: u64,
        from_seq: u64,
        done: bool,
        gone_is_terminal: bool,
    ) -> Result<(std::sync::Arc<PaneLogWatch>, u64, ControlResponseData), ControlError> {
        let _ = self.require_active_client(client_raw)?;
        let pane = pane_id(pane_raw)?;
        let live = self.live.as_ref().ok_or_else(|| {
            ControlError::new(
                ControlErrorCode::InputRouteUnavailable,
                "server-owned pane content is unavailable",
            )
        })?;
        let watch = live.pane_log_watch();
        let gone = self.domain.pane(pane).is_none() || live.pane_gone(pane_raw);
        if gone {
            if gone_is_terminal {
                return Ok((
                    watch,
                    from_seq,
                    ControlResponseData::PaneSubscribe {
                        pane_id: pane_raw,
                        gap: false,
                        snapshot: None,
                        events: Vec::new(),
                        through_seq: from_seq,
                        done: true,
                    },
                ));
            }
            return Err(stale_id("pane", pane_raw));
        }
        let catch = live
            .subscribe_catch_up(pane_raw, from_seq)
            .ok_or_else(|| stale_id("pane", pane_raw))?;
        let (gap, snapshot, events, through_seq) = match catch {
            CatchUp::Ahead { current, oldest } => {
                return Err(ControlError::resnapshot(
                    ControlErrorCode::StaleSequence,
                    format!("pane seq {from_seq} is ahead of current {current}"),
                    oldest.unwrap_or(1),
                    current,
                ));
            }
            CatchUp::Gap { oldest: _, current } => {
                let snapshot = live.styled(pane_raw, None);
                (true, snapshot, Vec::new(), current)
            }
            CatchUp::Events(frames) => {
                let events: Vec<PaneLogFrame> =
                    frames.into_iter().take(MAX_PANE_LOG_BATCH).collect();
                let through = events.last().map_or(from_seq, |frame| frame.seq);
                (false, None, events, through)
            }
        };
        Ok((
            watch,
            through_seq,
            ControlResponseData::PaneSubscribe {
                pane_id: pane_raw,
                gap,
                snapshot,
                events,
                through_seq,
                done,
            },
        ))
    }

    fn pane_state_snapshot(
        &self,
        client_raw: u64,
        pane_raw: u64,
    ) -> Result<(u64, EmulatorStateV1), ControlError> {
        let _ = self.require_active_client(client_raw)?;
        let pane = pane_id(pane_raw)?;
        if self.domain.pane(pane).is_none() {
            return Err(stale_id("pane", pane_raw));
        }
        let (through_seq, state) = self
            .live
            .as_ref()
            .and_then(|live| live.pane_state_snapshot(pane_raw))
            .ok_or_else(|| {
                ControlError::new(
                    ControlErrorCode::InputRouteUnavailable,
                    "server-owned pane content is unavailable",
                )
            })?;
        let state = state.map_err(|error| {
            ControlError::new(
                ControlErrorCode::InputRouteUnavailable,
                format!("pane state is not available at a safe boundary: {error}"),
            )
        })?;
        Ok((through_seq, state))
    }

    fn ensure_sequence_capacity(&self) -> Result<(), ControlError> {
        if self.sequence == u64::MAX {
            Err(ControlError::new(
                ControlErrorCode::SequenceExhausted,
                "event sequence space exhausted",
            ))
        } else {
            Ok(())
        }
    }

    fn oldest_available_sequence(&self) -> u64 {
        self.events
            .front()
            .map_or_else(|| self.sequence.saturating_add(1), |event| event.sequence)
    }

    fn snapshot_required_error(&self) -> ControlError {
        ControlError::resnapshot(
            ControlErrorCode::SnapshotRequired,
            "take a fresh snapshot before reading events on this connection",
            self.oldest_available_sequence(),
            self.sequence,
        )
    }

    fn emit(&mut self, event: Event) -> u64 {
        self.record_event(HistoryEvent::Legacy(event))
    }

    fn record_event(&mut self, event: HistoryEvent) -> u64 {
        self.record_event_from_space(event, None)
    }

    fn record_event_from_space(
        &mut self,
        event: HistoryEvent,
        former_space: Option<String>,
    ) -> u64 {
        self.sequence += 1;
        if self.events.len() == self.event_capacity {
            self.events.pop_front();
        }
        self.events.push_back(EventHistoryEntry::new(
            self.sequence,
            event,
            &self.domain,
            former_space,
        ));
        self.event_watch.publish(self.sequence);
        self.sequence
    }

    fn note_output_bytes(&mut self, pane_id: u64, nbytes: usize, now: u64) {
        if nbytes == 0 {
            return;
        }
        let queue = self.output_bytes.entry(pane_id).or_default();
        queue.push_back((now, nbytes));
        while queue
            .front()
            .is_some_and(|(at, _)| now.saturating_sub(*at) >= MAIL_INJECT_QUIET_MS)
        {
            queue.pop_front();
        }
    }

    fn output_bytes_in_quiet_window(&mut self, pane_id: u64, now: u64) -> usize {
        let Some(queue) = self.output_bytes.get_mut(&pane_id) else {
            return 0;
        };
        while queue
            .front()
            .is_some_and(|(at, _)| now.saturating_sub(*at) >= MAIL_INJECT_QUIET_MS)
        {
            queue.pop_front();
        }
        let total = queue.iter().map(|(_, n)| *n).sum();
        if queue.is_empty() {
            self.output_bytes.remove(&pane_id);
        }
        total
    }

    /// Coalesce `OutputActivity` while the pane keeps its session and Space. Busy PTYs must not
    /// evict topology events (control protocol sequence is for mutations; activity is
    /// a coalesced rising-edge hint — use `ReadPane` for content).
    fn emit_output_activity(
        &mut self,
        pane_id: u64,
        revision: u64,
        child_alive: bool,
        nbytes: usize,
    ) {
        let now = now_unix_ms();
        self.last_output_at_ms.insert(pane_id, now);
        // New output ends the quiet episode: re-arm the idle trigger.
        self.pane_idle_fired.remove(&pane_id);
        self.note_output_bytes(pane_id, nbytes, now);
        if let Some(existing) = self
            .events
            .iter_mut()
            .rev()
            .find(|envelope| {
                matches!(
                    &envelope.event,
                    HistoryEvent::Legacy(Event::OutputActivity {
                        pane_id: id,
                        ..
                    }) if *id == pane_id
                )
            })
            .filter(|entry| entry.still_owns_pane(&self.domain, PaneId::from_raw(pane_id)))
        {
            if let HistoryEvent::Legacy(Event::OutputActivity {
                revision: last_revision,
                child_alive: last_alive,
                ..
            }) = &mut existing.event
            {
                *last_revision = revision;
                *last_alive = child_alive;
            }
            return;
        }
        if self.ensure_sequence_capacity().is_ok() {
            self.emit(Event::OutputActivity {
                pane_id,
                revision,
                child_alive,
            });
        }
    }
}

const MAX_ATTENTION_BYTES: usize = 512;

fn validate_attention_message(message: &str) -> Result<(), ControlError> {
    if message.len() > MAX_ATTENTION_BYTES || message.chars().any(char::is_control) {
        return Err(ControlError::new(
            ControlErrorCode::InvalidRequest,
            "attention message must be valid text without control characters and no larger than 512 bytes",
        ));
    }
    Ok(())
}
fn layout_snapshot(layout: &PaneLayout) -> LayoutSnapshot {
    match layout {
        PaneLayout::Leaf(pane) => LayoutSnapshot::Leaf {
            pane_id: pane.get(),
        },
        PaneLayout::Split(split) => LayoutSnapshot::Split {
            axis: match split.axis {
                Axis::Horizontal => AxisWire::Horizontal,
                Axis::Vertical => AxisWire::Vertical,
            },
            ratio: split.ratio,
            first: Box::new(layout_snapshot(&split.first)),
            second: Box::new(layout_snapshot(&split.second)),
        },
    }
}

fn validate_bounds(bounds: WindowBounds) -> Result<(), ControlError> {
    if bounds.cols == 0 || bounds.rows == 0 {
        return Err(ControlError::new(
            ControlErrorCode::TooSmall,
            "window bounds must be non-zero",
        ));
    }
    Ok(())
}

fn live_internal_error(error: anyhow::Error) -> ControlError {
    ControlError::new(
        ControlErrorCode::Internal,
        format!("live pane runtime failed: {error:#}"),
    )
}

/// Arm a Hive supervisor sink from the server environment when `HIVE_SOCKET` is set.
/// Missing/empty socket ⇒ `None` (no Hive traffic). Lease file is optional best-effort.
fn hive_supervisor_from_env() -> Option<SupervisorSink> {
    let path = std::env::var_os("HIVE_SOCKET").map(PathBuf::from)?;
    if path.as_os_str().is_empty() {
        return None;
    }
    let lease = read_operator_lease(&path);
    Some(SupervisorSink::spawn(path, lease))
}

fn rect_for(bounds: WindowBounds) -> CellRect {
    CellRect {
        col: 0,
        row: 0,
        cols: bounds.cols as usize,
        rows: bounds.rows as usize,
    }
}

fn pane_geometry(pane: PaneId, rect: CellRect) -> Result<PaneGeometry, ControlError> {
    Ok(PaneGeometry {
        pane_id: pane.get(),
        col: u32::try_from(rect.col).map_err(|_| geometry_overflow())?,
        row: u32::try_from(rect.row).map_err(|_| geometry_overflow())?,
        cols: u32::try_from(rect.cols).map_err(|_| geometry_overflow())?,
        rows: u32::try_from(rect.rows).map_err(|_| geometry_overflow())?,
    })
}

fn geometry_overflow() -> ControlError {
    ControlError::new(
        ControlErrorCode::InvalidRequest,
        "geometry exceeds wire limits",
    )
}

fn session_id(raw: u64) -> Result<SessionId, ControlError> {
    if raw == 0 {
        Err(stale_id("session", raw))
    } else {
        Ok(SessionId::from_raw(raw))
    }
}

fn window_id(raw: u64) -> Result<WindowId, ControlError> {
    if raw == 0 {
        Err(stale_id("window", raw))
    } else {
        Ok(WindowId::from_raw(raw))
    }
}

fn pane_id(raw: u64) -> Result<PaneId, ControlError> {
    if raw == 0 {
        Err(stale_id("pane", raw))
    } else {
        Ok(PaneId::from_raw(raw))
    }
}

fn client_id(raw: u64) -> Result<ClientId, ControlError> {
    if raw == 0 {
        Err(stale_id("client", raw))
    } else {
        Ok(ClientId::from_raw(raw))
    }
}

/// Answer to a request that only rich mode served. Old attach clients may
/// still send one for a release.
fn rich_mode_removed() -> ControlError {
    ControlError::new(
        ControlErrorCode::InvalidRequest,
        "rich mode was removed from pmuxd; this request is no longer supported",
    )
}

fn stale_id(kind: &str, raw: u64) -> ControlError {
    ControlError::new(
        ControlErrorCode::StaleId,
        format!("unknown or stale {kind} id {raw}"),
    )
}

fn control_geometry_error(error: GeometryError) -> ControlError {
    match error {
        GeometryError::TooSmall => ControlError::new(ControlErrorCode::TooSmall, error.to_string()),
        GeometryError::LastPane => ControlError::new(ControlErrorCode::LastPane, error.to_string()),
        GeometryError::UnknownPane(pane) => stale_id("pane", pane.get()),
        GeometryError::InvalidRatio | GeometryError::Overflow => {
            ControlError::new(ControlErrorCode::InvalidRequest, error.to_string())
        }
    }
}

/// Pane titles share the status rules: trimmed, at most 64 bytes, no
/// control characters. Empty (after trim) clears the title.
fn validate_pane_title(text: &str) -> Result<String, ControlError> {
    let trimmed = text.trim();
    if trimmed.len() > 64 {
        return Err(ControlError::new(
            ControlErrorCode::InvalidRequest,
            "pane title must be at most 64 bytes",
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ControlError::new(
            ControlErrorCode::InvalidRequest,
            "pane title must not contain control characters",
        ));
    }
    Ok(trimmed.to_string())
}

fn validate_pane_status(text: &str) -> Result<String, ControlError> {
    let trimmed = text.trim();
    if trimmed.len() > 64 {
        return Err(ControlError::new(
            ControlErrorCode::InvalidRequest,
            "pane status must be at most 64 bytes",
        ));
    }
    if trimmed.chars().any(char::is_control) {
        return Err(ControlError::new(
            ControlErrorCode::InvalidRequest,
            "pane status must not contain control characters",
        ));
    }
    Ok(trimmed.to_string())
}

fn control_domain_error(error: DomainError) -> ControlError {
    match error {
        DomainError::UnknownSession(id) => stale_id("session", id.get()),
        DomainError::UnknownWindow(id) => stale_id("window", id.get()),
        DomainError::UnknownPane(id) => stale_id("pane", id.get()),
        DomainError::Geometry(error) => control_geometry_error(error),
        DomainError::LastLeafRefused => {
            ControlError::new(ControlErrorCode::LastPane, error.to_string())
        }
        DomainError::EmptyName
        | DomainError::InvalidName
        | DomainError::InvalidLabel
        | DomainError::LabelTaken { .. }
        | DomainError::DuplicatePane(_)
        | DomainError::PaneOwnedElsewhere { .. } => {
            ControlError::new(ControlErrorCode::InvalidRequest, error.to_string())
        }
        DomainError::LeaseHeld { holder } => ControlError::new(
            ControlErrorCode::LeaseHeld,
            format!("controller lease held by {holder}"),
        )
        .with_holder(holder.get()),
        DomainError::NotController { holder } => {
            let mapped = ControlError::new(ControlErrorCode::NotController, error.to_string());
            match holder {
                Some(id) => mapped.with_holder(id.get()),
                None => mapped,
            }
        }
        DomainError::IdSpaceExhausted => {
            ControlError::new(ControlErrorCode::Internal, error.to_string())
        }
        DomainError::AgentIdInUse { .. } | DomainError::SpaceOwnerMismatch { .. } => {
            ControlError::new(ControlErrorCode::InvalidRequest, error.to_string())
        }
    }
}

/// Liveness of a candidate control-socket path.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SocketLiveness {
    /// Path does not exist.
    Missing,
    /// Same-uid socket with an answering peer or a verified live instance lock owner.
    Live,
    /// Same-uid Unix socket leftover (no listener). Safe to replace.
    Stale,
    /// Non-socket, symlink to something else, or foreign uid. Never unlink.
    Foreign,
}

fn is_stale_connect_error(error: &io::Error) -> bool {
    matches!(
        error.kind(),
        io::ErrorKind::ConnectionRefused
            | io::ErrorKind::NotFound
            | io::ErrorKind::ConnectionReset
            | io::ErrorKind::BrokenPipe
            | io::ErrorKind::UnexpectedEof
    ) || matches!(error.raw_os_error(), Some(111 | 2 | 104 | 32))
}

/// Probe a control-socket path without unlinking it.
pub fn probe_socket_liveness(path: impl AsRef<Path>) -> SocketLiveness {
    let path = path.as_ref();
    let Ok(metadata) = fs::symlink_metadata(path) else {
        return SocketLiveness::Missing;
    };
    if !owned_socket(path, &metadata) {
        return SocketLiveness::Foreign;
    }
    match connect_control(path) {
        // A successful connect is not proof of a live server: macOS keeps a
        // crashed server's socket connectable while its accept queue drains, so
        // connect lands in a backlog no one will ever accept. Require an
        // answering peer or a verified process that still owns the instance lock.
        Ok(stream) if control_peer_answers(&stream) => SocketLiveness::Live,
        Ok(_) if crate::daemon_lock::DaemonLock::other_owner_pid(path).is_some() => {
            SocketLiveness::Live
        }
        Ok(_) => SocketLiveness::Stale,
        // A full accept backlog never completes connect. That server is not
        // running for a caller that has to decide within IO_TIMEOUT.
        Err(error) if is_connect_timeout(&error) || is_stale_connect_error(&error) => {
            SocketLiveness::Stale
        }
        // Conservatively treat other connect failures as occupied so bind
        // does not steal a socket we could not diagnose.
        Err(_) => SocketLiveness::Live,
    }
}

fn is_connect_timeout(error: &io::Error) -> bool {
    // A full listen queue comes back as `WouldBlock` at once. A connect that
    // never finishes comes back as `TimedOut`. Neither is a running server.
    matches!(
        error.kind(),
        io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
    )
}

/// Connect without waiting longer than `IO_TIMEOUT`. A blocking connect on a
/// full accept backlog would hang the caller past that.
fn connect_control(path: &Path) -> io::Result<UnixStream> {
    crate::local_socket::connect_timeout(path, IO_TIMEOUT)
}

/// Whether a connected control socket answers the versioned handshake within
/// `IO_TIMEOUT`. A peer that never replies — a crashed server whose accept queue
/// is still draining, or a same-uid socket that does not speak this protocol —
/// does not prove liveness. The instance lock can separately identify a live,
/// unresponsive daemon. The client socket is blocking, so `set_read_timeout` bounds the
/// wait via `SO_RCVTIMEO`.
fn control_peer_answers(stream: &UnixStream) -> bool {
    if stream.set_read_timeout(Some(IO_TIMEOUT)).is_err()
        || stream.set_write_timeout(Some(IO_TIMEOUT)).is_err()
    {
        return false;
    }
    let ping = ControlRequest::Ping {
        version: PROTOCOL_VERSION,
        request_id: 0,
    };
    let mut writer = stream;
    if serde_json::to_writer(&mut writer, &ping).is_err()
        || writer.write_all(b"\n").is_err()
        || writer.flush().is_err()
    {
        return false;
    }
    let mut line = String::new();
    match BufReader::new(stream).read_line(&mut line) {
        // Any well-formed response line proves a control peer is serving.
        Ok(n) if n > 0 => serde_json::from_str::<ControlResponse>(&line).is_ok(),
        // EOF (0) or timeout/error: no answering peer.
        _ => false,
    }
}

fn validate_socket_instance(instance: &str) -> io::Result<()> {
    if instance.is_empty()
        || instance.len() > 48
        || !instance
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || byte == b'-' || byte == b'_')
    {
        return Err(io::Error::new(
            io::ErrorKind::InvalidInput,
            "socket instance must be 1..=48 ASCII letters, digits, '-' or '_'",
        ));
    }
    Ok(())
}

#[cfg(unix)]
fn xdg_runtime_dir_for_uid(uid: u32) -> Option<PathBuf> {
    let runtime = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from)?;
    if !runtime.is_absolute() {
        return None;
    }
    let metadata = fs::metadata(&runtime).ok()?;
    if metadata.is_dir() && metadata.uid() == uid && metadata.permissions().mode() & 0o077 == 0 {
        Some(runtime)
    } else {
        None
    }
}

fn socket_filename(instance: &str) -> String {
    if instance == "default" {
        "pmux.sock".into()
    } else {
        format!("pmux-{instance}.sock")
    }
}

/// Resolve the Prismattyc socket path under `$XDG_RUNTIME_DIR/prismattyc/`,
/// with a UID-qualified `/tmp/prismattyc-<uid>/` fallback.
/// `instance` cannot contain path separators.
#[cfg(unix)]
pub fn default_socket_path(instance: &str) -> io::Result<PathBuf> {
    validate_socket_instance(instance)?;
    let uid = rustix::process::geteuid().as_raw();
    if let Some(runtime) = xdg_runtime_dir_for_uid(uid) {
        return Ok(runtime.join("prismattyc").join(socket_filename(instance)));
    }
    Ok(PathBuf::from(format!("/tmp/prismattyc-{uid}")).join(socket_filename(instance)))
}

/// Systemd user runtime dir for `uid`. Desktop mux sockets usually live here.
pub fn systemd_user_runtime_dir(uid: u32) -> PathBuf {
    PathBuf::from(format!("/run/user/{uid}"))
}

/// Live mux sockets under `/run/user/<uid>` that this CLI did not use.
/// SSH often has a different `XDG_RUNTIME_DIR` (or none) and then falls
/// back to `/tmp`. Callers must not switch sockets automatically.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct RuntimeDirMiss {
    pub resolved_socket: PathBuf,
    pub xdg_runtime_dir: Option<PathBuf>,
    pub user_runtime: PathBuf,
    pub live_sockets: Vec<PathBuf>,
}

impl fmt::Display for RuntimeDirMiss {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        match &self.xdg_runtime_dir {
            None => writeln!(
                f,
                "hint: XDG_RUNTIME_DIR is unset; this CLI used {}.",
                self.resolved_socket.display()
            )?,
            Some(dir) => writeln!(
                f,
                "hint: XDG_RUNTIME_DIR is {}; this CLI used {}.",
                dir.display(),
                self.resolved_socket.display()
            )?,
        }
        let sockets = self
            .live_sockets
            .iter()
            .map(|path| path.display().to_string())
            .collect::<Vec<_>>()
            .join(", ");
        writeln!(f, "A live mux socket is at {sockets}.")?;
        write!(
            f,
            "Point PMUX_SOCKET at that path, or export XDG_RUNTIME_DIR={}.",
            self.user_runtime.display()
        )
    }
}

/// If `XDG_RUNTIME_DIR` is not `user_runtime` and `live_sockets` lists
/// connectable pmux sockets there (other than `resolved_socket`), return a
/// miss. Does not change which socket the CLI uses.
pub fn diagnose_runtime_dir_miss(
    resolved_socket: &Path,
    xdg_runtime_dir: Option<&Path>,
    user_runtime: &Path,
    live_sockets: &[PathBuf],
) -> Option<RuntimeDirMiss> {
    let xdg_misses = match xdg_runtime_dir {
        None => true,
        Some(dir) => dir != user_runtime,
    };
    if !xdg_misses {
        return None;
    }
    let mut live_sockets: Vec<PathBuf> = live_sockets
        .iter()
        .filter(|path| path.as_path() != resolved_socket)
        .cloned()
        .collect();
    if live_sockets.is_empty() {
        return None;
    }
    live_sockets.sort();
    Some(RuntimeDirMiss {
        resolved_socket: resolved_socket.to_path_buf(),
        xdg_runtime_dir: xdg_runtime_dir.map(Path::to_path_buf),
        user_runtime: user_runtime.to_path_buf(),
        live_sockets,
    })
}

fn is_pmux_socket_name(name: &str) -> bool {
    name.ends_with(".sock") && (name == "pmux.sock" || name.starts_with("pmux-"))
}

fn collect_live_pmux_sockets(dir: &Path, live: &mut Vec<PathBuf>) {
    let Ok(entries) = fs::read_dir(dir) else {
        return;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(name) = path.file_name().and_then(|n| n.to_str()) else {
            continue;
        };
        if !is_pmux_socket_name(name) {
            continue;
        }
        if probe_socket_liveness(&path) == SocketLiveness::Live {
            live.push(path);
        }
    }
}

/// Live pmux sockets under `dir` and `dir/prismattyc/` that answer the
/// control handshake.
pub fn live_pmux_sockets_in(dir: &Path) -> Vec<PathBuf> {
    let mut live = Vec::new();
    collect_live_pmux_sockets(dir, &mut live);
    collect_live_pmux_sockets(&dir.join("prismattyc"), &mut live);
    live.sort();
    live
}

/// Diagnose a live `/run/user/<uid>` mux that this process is not using.
#[cfg(unix)]
pub fn diagnose_runtime_dir_miss_from_env(resolved_socket: &Path) -> Option<RuntimeDirMiss> {
    let uid = rustix::process::geteuid().as_raw();
    let user_runtime = systemd_user_runtime_dir(uid);
    let xdg = std::env::var_os("XDG_RUNTIME_DIR").map(PathBuf::from);
    diagnose_runtime_dir_miss(
        resolved_socket,
        xdg.as_deref(),
        &user_runtime,
        &live_pmux_sockets_in(&user_runtime),
    )
}

/// Process-exit signal: the connection handler raises this after flushing
/// `ShutdownAccepted`. The control plane never exits the process itself.
struct ShutdownGate {
    flag: Mutex<bool>,
    cvar: Condvar,
}

/// Ends a running server's [`ControlServer::wait_shutdown`]; see
/// [`ControlServer::shutdown_trigger`].
#[derive(Clone)]
pub struct ShutdownTrigger(Arc<ShutdownGate>);

impl ShutdownTrigger {
    pub fn request(&self) {
        self.0.request();
    }
}

impl ShutdownGate {
    fn request(&self) {
        let mut requested = self
            .flag
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        *requested = true;
        self.cvar.notify_all();
    }

    fn wait(&self) {
        let mut requested = self
            .flag
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        while !*requested {
            requested = self
                .cvar
                .wait(requested)
                .unwrap_or_else(|poisoned| poisoned.into_inner());
        }
    }
}

/// Threaded local socket server. Each connection is isolated; the shared
/// control-plane mutex is released before any potentially blocking write.
pub struct ControlServer {
    path: PathBuf,
    /// A duplicate of the listening socket, for a live update to keep.
    #[cfg(unix)]
    listener_keep: Option<std::os::fd::OwnedFd>,
    /// Set by a live update: the next server takes over the socket path.
    keep_socket: bool,
    stop: Arc<AtomicBool>,
    shutdown: Arc<ShutdownGate>,
    accept_thread: Option<thread::JoinHandle<()>>,
    maintenance_thread: Option<thread::JoinHandle<()>>,
    attention_thread: Option<thread::JoinHandle<()>>,
    plane: Arc<Mutex<ControlPlane>>,
    plugins: Arc<crate::plugins::Service>,
    /// Wakes a blocked `accept` when the server stops.
    #[cfg(unix)]
    accept_wake: Option<UnixStream>,
}

impl ControlServer {
    pub fn bind(path: impl AsRef<Path>, plane: ControlPlane) -> io::Result<Self> {
        let path = path.as_ref().to_path_buf();
        #[cfg(windows)]
        crate::platform::require_private_directory(
            path.parent().unwrap_or_else(|| Path::new(".")),
        )?;
        prepare_socket_path(&path)?;
        let listener = UnixListener::bind(&path)?;
        if let Err(error) = crate::platform::set_mode(&path, 0o600) {
            let _ = fs::remove_file(&path);
            return Err(error);
        }
        Self::serve(path, listener, plane)
    }

    /// Serve on a listener the previous server kept across a live update. The
    /// socket path and its mode are already in place.
    #[cfg(unix)]
    pub fn bind_inherited(
        path: PathBuf,
        listener: std::os::unix::net::UnixListener,
        plane: ControlPlane,
    ) -> io::Result<Self> {
        Self::serve(path, listener, plane)
    }

    fn serve(path: PathBuf, listener: UnixListener, plane: ControlPlane) -> io::Result<Self> {
        let has_live_runtime = plane.is_live();
        #[cfg(unix)]
        let listener_keep = match listener.try_clone() {
            Ok(keep) => Some(std::os::fd::OwnedFd::from(keep)),
            Err(error) => {
                let _ = fs::remove_file(&path);
                return Err(error);
            }
        };
        if let Err(error) = listener.set_nonblocking(true) {
            let _ = fs::remove_file(&path);
            return Err(error);
        }
        let stop = Arc::new(AtomicBool::new(false));
        let shutdown = Arc::new(ShutdownGate {
            flag: Mutex::new(false),
            cvar: Condvar::new(),
        });
        let plane = Arc::new(Mutex::new(plane));
        let plugins = Arc::new(crate::plugins::Service::new(path.clone(), &plane));
        let thread_plugins = plugins.clone();
        let attention_thread =
            crate::attention::spawn_reconciler(Arc::clone(&plane), Arc::clone(&stop));
        let thread_stop = Arc::clone(&stop);
        let thread_plane = Arc::clone(&plane);
        let thread_shutdown = Arc::clone(&shutdown);
        let clients = Arc::new(AtomicUsize::new(0));
        let accept_socket = path.clone();
        #[cfg(unix)]
        let (accept_wake_read, accept_wake_write) = match UnixStream::pair() {
            Ok(pair) => pair,
            Err(error) => {
                let _ = fs::remove_file(&path);
                return Err(error);
            }
        };
        let accept_thread = match thread::Builder::new()
            .name("prism-control-accept".into())
            .spawn(move || {
                accept_loop(
                    listener,
                    &thread_stop,
                    #[cfg(unix)]
                    accept_wake_read,
                    |stream| {
                        spawn_client(
                            stream,
                            &thread_plane,
                            &thread_stop,
                            &thread_shutdown,
                            &clients,
                            &thread_plugins,
                            &accept_socket,
                        )
                    },
                )
            }) {
            Ok(thread) => thread,
            Err(error) => {
                let _ = fs::remove_file(&path);
                return Err(error);
            }
        };
        let maintenance_thread = if has_live_runtime {
            let maintenance_stop = Arc::clone(&stop);
            let maintenance_plane = Arc::clone(&plane);
            let theme_socket = path.clone();
            match thread::Builder::new()
                .name("prism-server-runtime".into())
                .spawn(move || {
                    // Idle, mail, and pane-log persistence are periodic. Output
                    // delivery waits on the reader instead of this interval.
                    const PERIODIC: Duration = Duration::from_millis(100);
                    let watch = {
                        let guard = maintenance_plane
                            .lock()
                            .unwrap_or_else(|poisoned| poisoned.into_inner());
                        guard.pane_log_watch()
                    };
                    let mut last_periodic = Instant::now();
                    let mut next_theme_poll = last_periodic;
                    while !maintenance_stop.load(Ordering::Acquire) {
                        let waited = last_periodic.elapsed();
                        let timeout = if waited >= PERIODIC {
                            Duration::ZERO
                        } else {
                            PERIODIC.saturating_sub(waited)
                        };
                        let _ = watch.wait_output(timeout);
                        if maintenance_stop.load(Ordering::Acquire) {
                            break;
                        }
                        let now = Instant::now();
                        // Read the host palette outside the lock used by PTY drains.
                        let mut palette = (now >= next_theme_poll).then(|| {
                            next_theme_poll = now + Duration::from_secs(1);
                            crate::host_theme::read(&theme_socket)
                                .map(crate::host_theme::ThemeColors::color_query_palette)
                                .unwrap_or_default()
                        });
                        let mut more = true;
                        while more && !maintenance_stop.load(Ordering::Acquire) {
                            let ring = {
                                let mut guard = maintenance_plane
                                    .lock()
                                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                                if let Some((live, palette)) =
                                    guard.live.as_mut().zip(palette.take())
                                {
                                    live.set_color_query_palette(palette);
                                }
                                more = guard.drain_live();
                                if last_periodic.elapsed() >= PERIODIC {
                                    guard.maybe_persist_pane_logs();
                                    guard.retry_mail_nudges();
                                    guard.check_pane_idle();
                                    last_periodic = Instant::now();
                                }
                                guard.pane_log_watch()
                            };
                            ring.ring_pending();
                        }
                    }
                }) {
                Ok(thread) => Some(thread),
                Err(error) => {
                    stop.store(true, Ordering::Release);
                    let _ = accept_thread.join();
                    let _ = fs::remove_file(&path);
                    return Err(error);
                }
            }
        } else {
            None
        };
        Ok(Self {
            path,
            #[cfg(unix)]
            listener_keep,
            keep_socket: false,
            stop,
            shutdown,
            accept_thread: Some(accept_thread),
            maintenance_thread,
            attention_thread,
            plane,
            plugins,
            #[cfg(unix)]
            accept_wake: Some(accept_wake_write),
        })
    }

    pub fn path(&self) -> &Path {
        &self.path
    }

    pub fn plane(&self) -> Arc<Mutex<ControlPlane>> {
        Arc::clone(&self.plane)
    }

    /// Enable the default plug-ins that have no saved state, in the
    /// background. Never fails; see `plugins::Service::seed_defaults`.
    pub fn seed_default_plugins(&self) {
        self.plugins.seed_defaults();
    }

    /// Block until a flushed `ShutdownAccepted` has requested process exit.
    pub fn wait_shutdown(&self) {
        self.shutdown.wait();
    }

    /// A handle that ends [`ControlServer::wait_shutdown`] from another
    /// thread, as an accepted shutdown request does: for a signal or the
    /// system's shutdown or logout notice.
    pub fn shutdown_trigger(&self) -> ShutdownTrigger {
        ShutdownTrigger(Arc::clone(&self.shutdown))
    }

    /// Whether the shutdown that ended [`ControlServer::wait_shutdown`] was an
    /// accepted live update.
    pub fn handoff_pending(&self) -> bool {
        #[cfg(any(unix, windows))]
        {
            self.plane
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .pending_handoff
                .is_some()
        }
        #[cfg(not(any(unix, windows)))]
        {
            false
        }
    }

    /// After a shutdown: when it was an accepted live update, stop serving
    /// without removing the socket, and return the panes given up and the
    /// listening socket for the next server. `None` for a plain shutdown.
    #[cfg(unix)]
    pub fn finish_for_handoff(
        mut self,
    ) -> Option<(crate::handoff::PreparedHandoff, std::os::fd::OwnedFd)> {
        let handoff = self
            .plane
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take_handoff()?;
        let listener = self.listener_keep.take()?;
        self.keep_socket = true;
        drop(self);
        Some((handoff, listener))
    }

    /// End this server after an accepted Windows live update and return the
    /// panes for the next server, which binds the socket itself once this
    /// process exits. `None` for a plain shutdown.
    #[cfg(windows)]
    pub fn finish_for_handoff(self) -> Option<crate::handoff::PreparedHandoff> {
        let handoff = self
            .plane
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take_handoff()?;
        drop(self);
        Some(handoff)
    }
}

impl Drop for ControlServer {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Release);
        // Wake mail waiters before joining threads. The guard must be
        // dropped before ring: a waiter holds the watch lock while it
        // takes the plane lock.
        let mail = self
            .plane
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .mail_watch();
        mail.ring();
        self.plugins.stop();
        let watch = self
            .plane
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .pane_log_watch();
        watch.notify_output();
        watch.ring();
        #[cfg(unix)]
        if let Some(wake) = self.accept_wake.take() {
            let _ = (&wake).write_all(&[1]);
        }
        #[cfg(windows)]
        {
            let _ = crate::local_socket::connect_timeout(&self.path, Duration::from_millis(250));
        }
        if let Some(thread) = self.accept_thread.take() {
            let _ = thread.join();
        }
        if let Some(thread) = self.maintenance_thread.take() {
            let _ = thread.join();
        }
        if let Some(thread) = self.attention_thread.take() {
            let _ = thread.join();
        }
        let mut plane = self
            .plane
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        plane.flush_pane_logs();
        // A connection thread can still hold the plane after this drop, and
        // the process exit that follows skips its destructors. A program
        // that ignores the hangup would then outlive the daemon, and on
        // Windows so would a pane's console host, so end the panes here.
        plane.close_live_panes();
        drop(plane);
        if !self.keep_socket {
            remove_owned_socket(&self.path);
        }
    }
}

fn prepare_socket_path(path: &Path) -> io::Result<()> {
    match probe_socket_liveness(path) {
        SocketLiveness::Missing => Ok(()),
        SocketLiveness::Live => Err(io::Error::new(
            io::ErrorKind::AddrInUse,
            "control socket is already accepting connections",
        )),
        SocketLiveness::Foreign => Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "refusing to replace a non-socket or foreign-owned path",
        )),
        SocketLiveness::Stale => fs::remove_file(path),
    }
}

fn remove_owned_socket(path: &Path) {
    if let Ok(metadata) = fs::symlink_metadata(path) {
        if owned_socket(path, &metadata) {
            let _ = fs::remove_file(path);
        }
    }
}

fn accept_loop(
    listener: UnixListener,
    stop: &AtomicBool,
    #[cfg(unix)] wake: UnixStream,
    accept: impl Fn(UnixStream),
) {
    #[cfg(unix)]
    {
        use rustix::event::{PollFd, PollFlags};
        use rustix::io::Errno;
        let _ = listener.set_nonblocking(true);
        while !stop.load(Ordering::Acquire) {
            let mut fds = [
                PollFd::new(&listener, PollFlags::IN),
                PollFd::new(&wake, PollFlags::IN),
            ];
            match rustix::event::poll(&mut fds, None) {
                Ok(_) => {}
                Err(Errno::INTR) => continue,
                Err(_) => break,
            }
            if stop.load(Ordering::Acquire)
                || fds[1].revents().intersects(PollFlags::IN | PollFlags::HUP)
            {
                break;
            }
            loop {
                match listener.accept() {
                    Ok((stream, _)) => accept(stream),
                    Err(error) if error.kind() == io::ErrorKind::WouldBlock => break,
                    Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => return,
                }
            }
        }
    }
    #[cfg(not(unix))]
    {
        let _ = listener.set_nonblocking(false);
        while !stop.load(Ordering::Acquire) {
            match listener.accept() {
                Ok((stream, _)) => {
                    if stop.load(Ordering::Acquire) {
                        break;
                    }
                    accept(stream);
                }
                Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
                Err(_) => break,
            }
        }
    }
}

fn spawn_client(
    stream: UnixStream,
    plane: &Arc<Mutex<ControlPlane>>,
    stop: &Arc<AtomicBool>,
    shutdown: &Arc<ShutdownGate>,
    clients: &Arc<AtomicUsize>,
    plugins: &Arc<crate::plugins::Service>,
    socket: &Path,
) {
    let limit = control_client_limit();
    if clients.fetch_add(1, Ordering::AcqRel) >= limit {
        clients.fetch_sub(1, Ordering::AcqRel);
        refuse_over_limit(stream, limit);
        return;
    }
    let client_plane = Arc::clone(plane);
    let client_stop = Arc::clone(stop);
    let client_shutdown = Arc::clone(shutdown);
    let client_count = Arc::clone(clients);
    let client_plugins = plugins.clone();
    let socket = socket.to_owned();
    if thread::Builder::new()
        .name("prism-control-client".into())
        .spawn(move || {
            let _guard = ClientCountGuard(client_count);
            crate::fd_budget::note(&socket);
            let _ = handle_client(
                stream,
                client_plane,
                client_stop,
                client_shutdown,
                client_plugins,
            );
            crate::fd_budget::note(&socket);
        })
        .is_err()
    {
        clients.fetch_sub(1, Ordering::AcqRel);
    }
}

/// Bounds the refusal write so a stuck peer cannot hold the accept loop.
const REFUSAL_WRITE_TIMEOUT: Duration = Duration::from_millis(100);

/// Control connections served at once. `PMUX_MAX_CONTROL_CLIENTS` overrides
/// [`MAX_CLIENTS`] (1 to 4096), read once per process.
fn control_client_limit() -> usize {
    static LIMIT: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
    *LIMIT.get_or_init(|| {
        parse_client_limit(std::env::var("PMUX_MAX_CONTROL_CLIENTS").ok().as_deref())
    })
}

fn parse_client_limit(raw: Option<&str>) -> usize {
    raw.and_then(|value| value.trim().parse::<usize>().ok())
        .filter(|limit| (1..=4096).contains(limit))
        .unwrap_or(MAX_CLIENTS)
}

/// Close a connection over the client limit with a reason. A silent close
/// looks like end of file to the client, which then reports that the daemon
/// exited although it is still running. Request ID 0 marks a
/// connection-level error, as for an oversized frame.
fn refuse_over_limit(mut stream: UnixStream, limit: usize) {
    let response = ControlResponse::error(
        0,
        ControlError::new(
            ControlErrorCode::Backpressure,
            format!(
                "pmuxd is serving its limit of {limit} control connections; close idle clients such as mail watchers or extra windows, then retry"
            ),
        ),
    );
    let Ok(mut bytes) = serde_json::to_vec(&response) else {
        return;
    };
    bytes.push(b'\n');
    let _ = stream.set_nonblocking(false);
    let _ = stream.set_write_timeout(Some(REFUSAL_WRITE_TIMEOUT));
    let _ = stream.write_all(&bytes);
}

struct ClientCountGuard(Arc<AtomicUsize>);

impl Drop for ClientCountGuard {
    fn drop(&mut self) {
        self.0.fetch_sub(1, Ordering::AcqRel);
    }
}

struct ClientConnState {
    plugin_connection: Option<String>,
    last_request_id: u64,
    snapshot_established: bool,
    /// Last client registered on this connection (disconnect clears leases).
    connection_client: Option<u64>,
    frame: Vec<u8>,
}

/// Configure a freshly accepted client stream for bounded blocking I/O.
///
/// The accept loop runs the listener non-blocking (so it can poll `stop`), and
/// on macOS/BSD an accepted socket INHERITS the listener's `O_NONBLOCK`. A
/// non-blocking socket ignores `SO_RCVTIMEO`, so `set_read_timeout` alone does
/// not bound a read — `recvfrom` returns `EAGAIN` instantly. The quiet-client
/// `continue` in `handle_client_loop` then busy-spins at 100% CPU per attached
/// client. Clearing non-blocking mode restores blocking reads that
/// honor the timeout: an idle client costs ~0 CPU and shutdown is still
/// observed once per `IO_TIMEOUT`.
fn configure_accepted_stream(stream: &UnixStream) -> io::Result<()> {
    stream.set_nonblocking(false)?;
    stream.set_read_timeout(Some(IO_TIMEOUT))?;
    stream.set_write_timeout(Some(IO_TIMEOUT))?;
    Ok(())
}

fn handle_client(
    stream: UnixStream,
    plane: Arc<Mutex<ControlPlane>>,
    stop: Arc<AtomicBool>,
    shutdown: Arc<ShutdownGate>,
    plugins: Arc<crate::plugins::Service>,
) -> io::Result<()> {
    verify_same_user(&stream)?;
    configure_accepted_stream(&stream)?;
    let mut writer = stream.try_clone()?;
    let mut reader = BufReader::new(stream);
    let mut state = ClientConnState {
        plugin_connection: None,
        last_request_id: 0,
        snapshot_established: false,
        connection_client: None,
        frame: Vec::new(),
    };
    let result = handle_client_loop(
        &mut reader,
        &mut writer,
        &plane,
        &stop,
        &shutdown,
        &mut state,
        &plugins,
    );
    if let Some(connection) = &state.plugin_connection {
        plugins.close(connection);
    }
    if let Some(client_raw) = state.connection_client {
        if let Ok(mut guard) = plane.lock() {
            let _ = guard.disconnect_registered(client_raw, "eof");
        }
    }
    result
}

/// Upper bound on a `MailWait` requested timeout. A watcher that
/// wants longer re-arms; the cap keeps a forgotten watcher from pinning
/// a connection thread forever.
const MAX_MAIL_WAIT: Duration = Duration::from_secs(3600);

/// How `MailWait` finished. `PeerGone` means the client socket is already
/// closed, so there is nobody to answer.
enum MailWaitFinish {
    Reply(Box<ControlResponse>),
    PeerGone,
}

fn finish_reply(response: ControlResponse) -> MailWaitFinish {
    MailWaitFinish::Reply(Box::new(response))
}

fn daemon_exited_reply(request_id: u64) -> ControlResponse {
    ControlResponse::error(
        request_id,
        ControlError::new(
            ControlErrorCode::Internal,
            crate::mail_liveness::daemon_exit_report(crate::mail_liveness::ConnectedRole::Client),
        ),
    )
}

/// Serve `MailWait` on the client thread. The wait parks on the
/// shared [`crate::mailbox::MailboxWatch`] while NOT holding the plane
/// lock; the predicate re-locks the plane briefly per check.
///
/// A quiet timeout replies `MailDepth` (`open == 0`). Mail arriving
/// replies `MailDepth` with `open > 0`. Daemon shutdown ends the wait
/// immediately with [`daemon_exit_report`](crate::mail_liveness::daemon_exit_report)
/// instead of holding the client until the timeout. A closed client
/// socket ends the wait without a reply.
fn handle_mail_wait(
    plane: &Arc<Mutex<ControlPlane>>,
    request: &ControlRequest,
    request_id: u64,
    stop: &AtomicBool,
    peer_closed: &dyn Fn() -> bool,
) -> MailWaitFinish {
    let ControlRequest::MailWait {
        client_id,
        timeout_ms,
        ..
    } = request
    else {
        return finish_reply(ControlResponse::error(
            request_id,
            ControlError::new(
                ControlErrorCode::Internal,
                "handle_mail_wait: wrong variant",
            ),
        ));
    };
    let (agent, watch) = {
        let guard = plane
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.mail_wait_prepare(*client_id) {
            Ok(prepared) => prepared,
            Err(error) => return finish_reply(ControlResponse::error(request_id, error)),
        }
    };
    let timeout = Duration::from_millis(u64::from(*timeout_ms)).min(MAX_MAIL_WAIT);
    let deadline = Instant::now() + timeout;
    let arrived = loop {
        if stop.load(Ordering::Acquire) {
            return finish_reply(daemon_exited_reply(request_id));
        }
        if peer_closed() {
            return MailWaitFinish::PeerGone;
        }
        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            break false;
        }
        // Bound the park so a missed ring still notices shutdown.
        let slice = remaining.min(Duration::from_millis(50));
        match watch.wait_until(slice, || -> Result<Option<bool>, ControlError> {
            if stop.load(Ordering::Acquire) {
                return Ok(Some(false));
            }
            let guard = plane
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let (open, _) = guard.mail_depth_for(&agent)?;
            Ok((open > 0).then_some(true))
        }) {
            Ok(Some(false)) => return finish_reply(daemon_exited_reply(request_id)),
            Ok(Some(true)) => break true,
            Ok(None) => {}
            Err(error) => {
                return finish_reply(ControlResponse::error(request_id, error));
            }
        }
    };
    let _ = arrived;
    let guard = plane
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    match guard.mail_depth_for(&agent) {
        Ok((open, held)) => finish_reply(ControlResponse::ok(
            request_id,
            ControlResponseData::MailDepth { open, held },
        )),
        Err(error) => finish_reply(ControlResponse::error(request_id, error)),
    }
}

const MAX_PANE_LOG_BATCH: usize = 256;

/// Serve `SubscribePane` on the client thread. Writes one or more NDJSON
/// frames for the same request_id, then returns. Idle `timeout_ms` ends
/// the stream (`done: true`). Zero timeout is catch-up only.
#[cfg(unix)]
fn control_peer_closed(stream: &UnixStream) -> bool {
    let mut fds = [rustix::event::PollFd::new(
        stream,
        rustix::event::PollFlags::IN
            | rustix::event::PollFlags::OUT
            | rustix::event::PollFlags::HUP,
    )];
    let zero = rustix::event::Timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    if let Ok(n) = rustix::event::poll(&mut fds, Some(&zero)) {
        if n > 0 {
            let ready = fds[0].revents();
            if ready.intersects(
                rustix::event::PollFlags::HUP
                    | rustix::event::PollFlags::ERR
                    | rustix::event::PollFlags::NVAL,
            ) {
                return true;
            }
        }
    }
    let mut buf = [0u8; 1];
    match rustix::net::recv(
        stream,
        &mut buf,
        rustix::net::RecvFlags::PEEK | rustix::net::RecvFlags::DONTWAIT,
    ) {
        Ok((0, _)) => true,
        Err(rustix::io::Errno::AGAIN) => false,
        Err(
            rustix::io::Errno::CONNRESET | rustix::io::Errno::PIPE | rustix::io::Errno::NOTCONN,
        ) => true,
        Ok(_) => false,
        Err(_) => true,
    }
}

fn handle_subscribe_pane(
    plane: &Arc<Mutex<ControlPlane>>,
    request: &ControlRequest,
    request_id: u64,
    stop: &Arc<AtomicBool>,
    writer: &mut UnixStream,
) -> io::Result<()> {
    let ControlRequest::SubscribePane {
        client_id,
        pane_id,
        from_seq,
        timeout_ms,
        ..
    } = request
    else {
        return write_response(
            writer,
            &ControlResponse::error(
                request_id,
                ControlError::new(
                    ControlErrorCode::Internal,
                    "handle_subscribe_pane: wrong variant",
                ),
            ),
            stop,
        );
    };
    let timeout = Duration::from_millis(u64::from(*timeout_ms)).min(MAX_MAIL_WAIT);
    let (watch, mut through_seq, first) = {
        let guard = plane
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match guard.subscribe_frame(*client_id, *pane_id, *from_seq, timeout.is_zero(), false) {
            Ok((watch, through, frame)) => (watch, through, frame),
            Err(error) => {
                return write_response(writer, &ControlResponse::error(request_id, error), stop);
            }
        }
    };
    let skip_empty = timeout > Duration::ZERO
        && matches!(
            &first,
            ControlResponseData::PaneSubscribe {
                events,
                gap: false,
                ..
            } if events.is_empty()
        );
    if !skip_empty {
        write_response(writer, &ControlResponse::ok(request_id, first), stop)?;
    }
    if timeout.is_zero() {
        return Ok(());
    }
    loop {
        if stop.load(Ordering::Acquire) || control_peer_closed(writer) {
            return Ok(());
        }
        let pane_id = *pane_id;
        let client_id = *client_id;
        let deadline = Instant::now() + timeout;
        let woke = loop {
            if stop.load(Ordering::Acquire) || control_peer_closed(writer) {
                return Ok(());
            }
            let remaining = deadline.saturating_duration_since(Instant::now());
            if remaining.is_zero() {
                break Ok(None);
            }
            let slice = remaining.min(Duration::from_millis(50));
            match watch.wait_until(slice, || -> Result<Option<()>, ControlError> {
                let guard = plane
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.subscribe_has_work(client_id, pane_id, through_seq)
            }) {
                Ok(Some(())) => break Ok(Some(())),
                Ok(None) => {}
                Err(error) => break Err(error),
            }
        };
        match woke {
            Ok(Some(())) => {}
            Ok(None) => {
                let done = ControlResponse::ok(
                    request_id,
                    ControlResponseData::PaneSubscribe {
                        pane_id,
                        gap: false,
                        snapshot: None,
                        events: Vec::new(),
                        through_seq,
                        done: true,
                    },
                );
                return write_response(writer, &done, stop);
            }
            Err(error) => {
                return write_response(writer, &ControlResponse::error(request_id, error), stop);
            }
        }
        let next = {
            let guard = plane
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            guard.subscribe_frame(client_id, pane_id, through_seq, false, true)
        };
        match next {
            Ok((_, through, frame)) => {
                through_seq = through;
                let done = matches!(
                    &frame,
                    ControlResponseData::PaneSubscribe { done: true, .. }
                );
                write_response(writer, &ControlResponse::ok(request_id, frame), stop)?;
                if done {
                    return Ok(());
                }
            }
            Err(error) => {
                return write_response(writer, &ControlResponse::error(request_id, error), stop);
            }
        }
    }
}

fn handle_read_pane_state(
    plane: &Arc<Mutex<ControlPlane>>,
    request: &ControlRequest,
    request_id: u64,
    stop: &Arc<AtomicBool>,
    writer: &mut UnixStream,
) -> io::Result<()> {
    let ControlRequest::ReadPaneState {
        client_id, pane_id, ..
    } = request
    else {
        return write_response(
            writer,
            &ControlResponse::error(
                request_id,
                ControlError::new(
                    ControlErrorCode::Internal,
                    "handle_read_pane_state: wrong variant",
                ),
            ),
            stop,
        );
    };
    if stop.load(Ordering::Acquire) {
        return Ok(());
    }
    let snapshot = {
        let guard = plane
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        guard.pane_state_snapshot(*client_id, *pane_id)
    };
    let (through_seq, state) = match snapshot {
        Ok(snapshot) => snapshot,
        Err(error) => {
            return write_response(writer, &ControlResponse::error(request_id, error), stop);
        }
    };
    let state = serde_json::to_vec(&state)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if state.len() > MAX_PANE_STATE_BYTES {
        return write_response(
            writer,
            &ControlResponse::error(
                request_id,
                ControlError::new(
                    ControlErrorCode::FrameTooLarge,
                    format!("pane state exceeds {MAX_PANE_STATE_BYTES} bytes"),
                ),
            ),
            stop,
        );
    }
    let total_bytes = u64::try_from(state.len()).map_err(|error| {
        io::Error::new(
            io::ErrorKind::InvalidData,
            format!("pane state size: {error}"),
        )
    })?;
    for (index, data) in state.chunks(PANE_STATE_CHUNK_BYTES).enumerate() {
        if stop.load(Ordering::Acquire) {
            return Ok(());
        }
        let offset = index.saturating_mul(PANE_STATE_CHUNK_BYTES);
        let response = ControlResponse::ok(
            request_id,
            ControlResponseData::PaneStateChunk {
                pane_id: *pane_id,
                through_seq,
                offset: u64::try_from(offset).unwrap_or(u64::MAX),
                total_bytes,
                data: data.to_vec(),
                done: offset.saturating_add(data.len()) == state.len(),
            },
        );
        write_response(writer, &response, stop)?;
    }
    Ok(())
}

fn handle_client_loop(
    reader: &mut BufReader<UnixStream>,
    writer: &mut UnixStream,
    plane: &Arc<Mutex<ControlPlane>>,
    stop: &Arc<AtomicBool>,
    shutdown: &Arc<ShutdownGate>,
    state: &mut ClientConnState,
    plugins: &crate::plugins::Service,
) -> io::Result<()> {
    while !stop.load(Ordering::Acquire) {
        match read_frame(reader, &mut state.frame) {
            Ok(false) => return Ok(()),
            Ok(true) => {}
            Err(error) if error.kind() == io::ErrorKind::InvalidData => {
                let response = ControlResponse::error(
                    0,
                    ControlError::new(ControlErrorCode::FrameTooLarge, error.to_string()),
                );
                let _ = write_response(writer, &response, stop);
                return Ok(());
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) =>
            {
                // A quiet attached GUI is still attached. The timeout bounds a
                // single read and lets server shutdown be observed; it is not
                // an inactivity lease and must not clear controller identity.
                // EINTR (a signal landed on this thread mid-read) is not a
                // client error either: retry, do not drop the client.
                continue;
            }
            Err(error) => return Err(error),
        }
        let request = match serde_json::from_slice::<ControlRequest>(&state.frame) {
            Ok(request) => request,
            Err(error) => {
                write_response(
                    writer,
                    &ControlResponse::error(
                        0,
                        ControlError::new(ControlErrorCode::InvalidJson, error.to_string()),
                    ),
                    stop,
                )?;
                continue;
            }
        };
        let (version, request_id) = request.header();
        let is_snapshot = matches!(request, ControlRequest::Snapshot { .. });
        let is_events = matches!(request, ControlRequest::Events { .. });
        let is_register = matches!(request, ControlRequest::RegisterClient { .. });
        let is_mail_wait = matches!(request, ControlRequest::MailWait { .. });
        let is_subscribe = matches!(request, ControlRequest::SubscribePane { .. });
        let is_pane_state = matches!(request, ControlRequest::ReadPaneState { .. });
        let is_pane_stream = matches!(request, ControlRequest::OpenPaneStream { .. });
        let claimed_client = request.claimed_client_id();
        let response = if request_id != 0 && request_id <= state.last_request_id {
            ControlResponse::error(
                request_id,
                ControlError::new(
                    ControlErrorCode::StaleRequestId,
                    format!(
                        "request_id {request_id} is not newer than {} on this connection",
                        state.last_request_id
                    ),
                ),
            )
        } else if request_id != 0
            && version == PROTOCOL_VERSION
            && is_register
            && state.connection_client.is_some()
        {
            state.last_request_id = request_id;
            ControlResponse::error(
                request_id,
                ControlError::new(
                    ControlErrorCode::InvalidRequest,
                    "this connection already has a registered client identity",
                ),
            )
        } else if request_id != 0
            && version == PROTOCOL_VERSION
            && claimed_client.is_some()
            && claimed_client != state.connection_client
        {
            state.last_request_id = request_id;
            ControlResponse::error(
                request_id,
                stale_id(
                    "client for this connection",
                    claimed_client.unwrap_or_default(),
                ),
            )
        } else if request_id != 0
            && version == PROTOCOL_VERSION
            && is_events
            && !state.snapshot_established
        {
            if request_id != 0 {
                state.last_request_id = request_id;
            }
            let guard = plane
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            ControlResponse::error(request_id, guard.snapshot_required_error())
        } else if let ControlRequest::Plugin {
            operation,
            plugin_api,
            ..
        } = request
        {
            state.last_request_id = request_id.max(state.last_request_id);
            if request_id == 0 || version != PROTOCOL_VERSION {
                ControlResponse::error(
                    request_id,
                    ControlError::new(
                        ControlErrorCode::InvalidRequest,
                        "invalid plug-in request header",
                    ),
                )
            } else if plugin_api != pmux_plugin_api::API_VERSION {
                ControlResponse::error(
                    request_id,
                    ControlError::new(
                        ControlErrorCode::IncompatibleVersion,
                        "frontend and daemon have incompatible plug-in APIs; update Prismattyc",
                    ),
                )
            } else {
                let reply = (|| -> anyhow::Result<crate::plugins::Reply> {
                    if state.plugin_connection.is_none() {
                        state.plugin_connection = Some(crate::plugins::connection_id()?);
                    }
                    plugins.handle(state.plugin_connection.as_deref().unwrap(), operation)
                })();
                match reply {
                    Ok(reply) => {
                        ControlResponse::ok(request_id, ControlResponseData::Plugin { reply })
                    }
                    Err(error) => ControlResponse::error(
                        request_id,
                        ControlError::new(
                            ControlErrorCode::InvalidRequest,
                            crate::plugins::error_message(&error.to_string()),
                        ),
                    ),
                }
            }
        } else if version == PROTOCOL_VERSION
            && request_id != 0
            && matches!(
                &request,
                ControlRequest::SubscribeEvents { .. }
                    | ControlRequest::InspectPane { .. }
                    | ControlRequest::ListPanes { .. }
            )
        {
            state.last_request_id = request_id;
            event_stream::serve(plane, request, writer, stop, state.connection_client)?;
            continue;
        } else if is_mail_wait {
            if request_id != 0 {
                state.last_request_id = request_id;
            }
            // Park on the mail watch WITHOUT holding the plane lock; the
            // predicate re-locks briefly per check. Shutdown and a closed
            // client both end the park instead of waiting out the timeout.
            match handle_mail_wait(plane, &request, request_id, stop, &|| {
                control_peer_closed(writer)
            }) {
                MailWaitFinish::PeerGone => return Ok(()),
                MailWaitFinish::Reply(response) => {
                    // Shutdown sets `stop` before this write. The exit
                    // report still has to reach the client; the socket
                    // close that follows is what a killed daemon looks like.
                    let allow_write = Arc::new(AtomicBool::new(false));
                    let stop_for_write =
                        if crate::mail_liveness::is_daemon_exit_report(match &response.body {
                            ControlResponseBody::Error { error } => error.message.as_str(),
                            _ => "",
                        }) {
                            &allow_write
                        } else {
                            stop
                        };
                    write_response(writer, &response, stop_for_write)?;
                    continue;
                }
            }
        } else if is_subscribe {
            if request_id == 0 {
                ControlResponse::error(
                    request_id,
                    ControlError::new(
                        ControlErrorCode::InvalidRequest,
                        "request_id must be non-zero",
                    ),
                )
            } else if version != PROTOCOL_VERSION {
                state.last_request_id = request_id;
                ControlResponse::error(
                    request_id,
                    ControlError::new(
                        ControlErrorCode::IncompatibleVersion,
                        format!("protocol {version} is incompatible with {PROTOCOL_VERSION}"),
                    ),
                )
            } else {
                state.last_request_id = request_id;
                if stop.load(Ordering::Acquire) {
                    return Ok(());
                }
                handle_subscribe_pane(plane, &request, request_id, stop, writer)?;
                continue;
            }
        } else if is_pane_stream {
            if request_id == 0 {
                ControlResponse::error(
                    request_id,
                    ControlError::new(
                        ControlErrorCode::InvalidRequest,
                        "request_id must be non-zero",
                    ),
                )
            } else if version != PROTOCOL_VERSION {
                state.last_request_id = request_id;
                ControlResponse::error(
                    request_id,
                    ControlError::new(
                        ControlErrorCode::IncompatibleVersion,
                        format!("protocol {version} is incompatible with {PROTOCOL_VERSION}"),
                    ),
                )
            } else {
                state.last_request_id = request_id;
                match pane_stream::open(plane, &request, state.connection_client) {
                    Ok(opened) => {
                        state.connection_client = Some(opened.client_id);
                        let response = ControlResponse::ok(request_id, opened.reply());
                        write_response(writer, &response, stop)?;
                        // The connection now carries only binary frames, and
                        // ends with the stream.
                        return pane_stream::serve(plane, reader, writer, stop, &opened);
                    }
                    Err(error) => ControlResponse::error(request_id, error),
                }
            }
        } else if is_pane_state {
            if request_id == 0 {
                ControlResponse::error(
                    request_id,
                    ControlError::new(
                        ControlErrorCode::InvalidRequest,
                        "request_id must be non-zero",
                    ),
                )
            } else if version != PROTOCOL_VERSION {
                state.last_request_id = request_id;
                ControlResponse::error(
                    request_id,
                    ControlError::new(
                        ControlErrorCode::IncompatibleVersion,
                        format!("protocol {version} is incompatible with {PROTOCOL_VERSION}"),
                    ),
                )
            } else {
                state.last_request_id = request_id;
                handle_read_pane_state(plane, &request, request_id, stop, writer)?;
                continue;
            }
        } else {
            if request_id != 0 {
                state.last_request_id = request_id;
            }
            if stop.load(Ordering::Acquire) {
                return Ok(());
            }
            let response = {
                let mut guard = plane
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                guard.handle_for_connection(request, state.connection_client)
            };
            // Wake watchers only after the plane lock drops: a waiter
            // holds the watch lock while its predicate takes the plane
            // lock, so ringing under the plane lock would deadlock.
            if matches!(
                &response.body,
                ControlResponseBody::Ok {
                    response: ControlResponseData::MailSent { .. }
                        | ControlResponseData::MailBroadcasted { .. }
                        | ControlResponseData::MailReleased { .. }
                }
            ) {
                let watch = plane
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner())
                    .mail_watch();
                watch.ring();
            }
            response
        };
        {
            let watch = plane
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .pane_log_watch();
            watch.ring_pending();
        }
        if is_snapshot
            && matches!(
                &response.body,
                ControlResponseBody::Ok {
                    response: ControlResponseData::Snapshot { .. }
                }
            )
        {
            state.snapshot_established = true;
        }
        if is_register {
            if let ControlResponseBody::Ok {
                response: ControlResponseData::ClientRegistered { client_id },
            } = &response.body
            {
                state.connection_client = Some(*client_id);
            }
        }
        if matches!(
            &response.body,
            ControlResponseBody::Error {
                error: ControlError {
                    resnapshot_required: true,
                    ..
                }
            }
        ) {
            state.snapshot_established = false;
        }
        let accepted_shutdown = matches!(
            &response.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::ShutdownAccepted
            }
        );
        let written = write_response(writer, &response, stop);
        if after_reply(written, accepted_shutdown, shutdown)? {
            return Ok(());
        }
    }
    Ok(())
}

#[cfg(target_os = "linux")]
fn verify_same_user(stream: &UnixStream) -> io::Result<()> {
    let credentials = rustix::net::sockopt::socket_peercred(stream)?;
    if credentials.uid != rustix::process::geteuid() {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "control connection peer uid does not match server uid",
        ));
    }
    Ok(())
}

#[cfg(target_os = "macos")]
fn verify_same_user(stream: &UnixStream) -> io::Result<()> {
    use std::os::fd::AsRawFd;
    let mut uid = 0;
    let mut gid = 0;
    // The descriptor is live and both outputs point to initialized uid_t/gid_t values.
    if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } != 0 {
        return Err(io::Error::last_os_error());
    }
    if uid != unsafe { libc::geteuid() } {
        return Err(io::Error::new(
            io::ErrorKind::PermissionDenied,
            "control connection peer uid does not match server uid",
        ));
    }
    Ok(())
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
fn verify_same_user(_stream: &UnixStream) -> io::Result<()> {
    // Access is gated by the socket and runtime directory permissions.
    // Windows requires an inheritable user-only parent DACL before binding.
    Ok(())
}

fn read_frame(reader: &mut BufReader<UnixStream>, frame: &mut Vec<u8>) -> io::Result<bool> {
    frame.clear();
    loop {
        let available = match reader.fill_buf() {
            Ok(available) => available,
            // Read timeout mid-frame: the request is still arriving in
            // fragments (macOS delivers small unbuffered writes piecewise, so
            // the bounded read can fire between fragments). Keep waiting rather
            // than returning — the caller's `continue` would call us again and
            // `frame.clear()` would discard the bytes already consumed here,
            // corrupting the framing. Only surface the timeout when nothing is
            // buffered yet, so server shutdown can still be observed between
            // frames. EINTR mid-frame is the same hole: the caller
            // retries on `Interrupted` too, so it must not see it while bytes
            // sit in `frame`.
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::WouldBlock
                        | io::ErrorKind::TimedOut
                        | io::ErrorKind::Interrupted
                ) && !frame.is_empty() =>
            {
                continue;
            }
            Err(error) => return Err(error),
        };
        if available.is_empty() {
            return Ok(!frame.is_empty());
        }
        let newline = available.iter().position(|byte| *byte == b'\n');
        let take = newline.map_or(available.len(), |index| index + 1);
        if frame.len().saturating_add(take) > MAX_REQUEST_BYTES {
            return Err(io::Error::new(
                io::ErrorKind::InvalidData,
                format!("control request exceeds {MAX_REQUEST_BYTES} bytes"),
            ));
        }
        frame.extend_from_slice(&available[..take]);
        reader.consume(take);
        if newline.is_some() {
            while matches!(frame.last(), Some(b'\n' | b'\r')) {
                frame.pop();
            }
            return Ok(true);
        }
    }
}

/// What a connection does once a reply has been written (or failed). Returns
/// true when the connection ends because the server is stopping. An accepted
/// shutdown (or live update) has already committed the plane, so the process
/// must go on even when the caller is gone and the reply could not be written.
fn after_reply(
    written: io::Result<()>,
    accepted_shutdown: bool,
    shutdown: &ShutdownGate,
) -> io::Result<bool> {
    if accepted_shutdown {
        shutdown.request();
        written.map(|()| true)
    } else {
        written.map(|()| false)
    }
}

fn write_response(
    writer: &mut UnixStream,
    response: &ControlResponse,
    stop: &Arc<AtomicBool>,
) -> io::Result<()> {
    let mut bytes = serde_json::to_vec(response)
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    if bytes.len() > MAX_RESPONSE_BYTES {
        bytes = serde_json::to_vec(&ControlResponse::error(
            response.request_id,
            ControlError::new(
                ControlErrorCode::Internal,
                "control response exceeds bounded wire size",
            ),
        ))
        .map_err(|error| io::Error::new(io::ErrorKind::InvalidData, error))?;
    }
    bytes.push(b'\n');
    write_all_timeout_aware(writer, &bytes, stop)
}

/// Give up on a response whose client makes no progress for this long.
///
/// The bounded write timeout drops a stalled write after `IO_TIMEOUT`, but a
/// client that is merely *slow* (draining a large frame between paints) keeps
/// making progress and must not be dropped mid-frame. We only evict a client
/// that buffers zero bytes for a continuous window this wide — long enough that
/// a live client always advances within it, short enough that a dead or wedged
/// client cannot pin a server thread indefinitely.
const RESPONSE_STALL_LIMIT: Duration = Duration::from_secs(3);

/// Write a full response frame across transient write timeouts.
///
/// The client socket has a bounded write timeout (`IO_TIMEOUT`) so server
/// shutdown stays observable. A response larger than the socket send buffer
/// (8 KiB on macOS) needs several `write` calls; if the client drains slowly,
/// an intermediate call returns `WouldBlock`/`TimedOut` after a *partial*
/// write. A bare `write_all` surfaces that as an error and the caller drops
/// the connection mid-frame — the client then reads a truncated line, fails to
/// parse it, and its next request hits a closed socket (EPIPE). Instead we keep
/// writing the remaining bytes while the client keeps accepting them, so a
/// live-but-slow client always receives the whole frame.
///
/// A client that stops draining entirely is still evicted: if no byte is
/// buffered for `RESPONSE_STALL_LIMIT`, or the server begins shutting down, the
/// write returns an error and the caller drops the connection — preserving the
/// backpressure guarantee that one wedged client cannot pin its handler thread.
fn write_all_timeout_aware(
    writer: &mut UnixStream,
    bytes: &[u8],
    stop: &Arc<AtomicBool>,
) -> io::Result<()> {
    let mut written = 0;
    let mut last_progress = Instant::now();
    while written < bytes.len() {
        if stop.load(Ordering::Acquire) {
            return Err(io::Error::other(
                "server shutting down before the response was fully written",
            ));
        }
        match writer.write(&bytes[written..]) {
            Ok(0) => {
                return Err(io::Error::new(
                    io::ErrorKind::WriteZero,
                    "failed to write the whole response",
                ));
            }
            Ok(count) => {
                written += count;
                last_progress = Instant::now();
            }
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut | io::ErrorKind::WouldBlock
                ) =>
            {
                // A slow client did not drain within the write timeout. The
                // frame is still valid and partially buffered; keep going until
                // the client stalls for good.
                if last_progress.elapsed() >= RESPONSE_STALL_LIMIT {
                    return Err(io::Error::new(
                        io::ErrorKind::TimedOut,
                        "client stopped draining the response",
                    ));
                }
                continue;
            }
            Err(error) if error.kind() == io::ErrorKind::Interrupted => continue,
            Err(error) => return Err(error),
        }
    }
    Ok(())
}

#[cfg(unix)]
fn owned_socket(_path: &Path, metadata: &fs::Metadata) -> bool {
    metadata.file_type().is_socket() && metadata.uid() == rustix::process::geteuid().as_raw()
}
#[cfg(windows)]
fn owned_socket(path: &Path, _metadata: &fs::Metadata) -> bool {
    crate::platform::owned_socket(path)
}
#[cfg(windows)]
pub fn default_socket_path(instance: &str) -> io::Result<PathBuf> {
    validate_socket_instance(instance)?;
    Ok(crate::platform::user_directory()?.join(socket_filename(instance)))
}
#[cfg(windows)]
pub fn diagnose_runtime_dir_miss_from_env(_resolved_socket: &Path) -> Option<RuntimeDirMiss> {
    // This diagnostic is exclusively for systemd user runtime directories.
    None
}
#[cfg(windows)]
fn control_peer_closed(stream: &UnixStream) -> bool {
    use std::os::windows::io::AsRawSocket;
    use windows_sys::Win32::Networking::WinSock::*;
    unsafe {
        let mut fd = WSAPOLLFD {
            fd: stream.as_raw_socket() as usize,
            events: POLLRDNORM,
            revents: 0,
        };
        let ready = WSAPoll(&mut fd, 1, 0);
        if ready == SOCKET_ERROR {
            return true;
        }
        if ready == 0 {
            return false;
        }
        if fd.revents & (POLLHUP | POLLERR | POLLNVAL) != 0 {
            return true;
        }
        let mut byte = 0u8;
        let result = recv(fd.fd, &mut byte, 1, MSG_PEEK);
        result == 0 || (result == SOCKET_ERROR && WSAGetLastError() != WSAEWOULDBLOCK)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn activity_health_requires_positive_shell_or_agent_evidence() {
        use crate::procinfo::TerminalForeground as Foreground;
        use prismattyc_core::activity::ActivitySessionState as State;

        let now = 1_000_000;
        assert_eq!(
            activity_session_state(false, Foreground::Unknown, None, now),
            State::Stopped
        );
        assert_eq!(
            activity_session_state(true, Foreground::Shell, None, now),
            State::Idle
        );
        assert_eq!(
            activity_session_state(true, Foreground::Agent, None, now),
            State::Waiting
        );
        assert_eq!(
            activity_session_state(
                true,
                Foreground::Agent,
                Some(now - ACTIVITY_STUCK_AFTER_MS),
                now
            ),
            State::Stuck
        );
        assert_eq!(
            activity_session_state(true, Foreground::Agent, Some(now - 10), now),
            State::Working
        );
        assert_eq!(
            activity_session_state(
                true,
                Foreground::Unknown,
                Some(now - ACTIVITY_STUCK_AFTER_MS),
                now
            ),
            State::Waiting
        );
    }

    /// A `sleep` that runs under any argv[0], for fake-agent symlinks such as
    /// `claude` or `muse-bin-*`. Ubuntu 26.04 makes `/bin/sleep` a uutils
    /// multicall binary that refuses to run when argv[0] names another
    /// utility, so prefer the GNU build that it ships alongside.
    #[cfg(unix)]
    fn fake_agent_sleep() -> &'static str {
        const GNU_SLEEP: &str = "/usr/bin/gnusleep";
        if std::path::Path::new(GNU_SLEEP).is_file() {
            GNU_SLEEP
        } else {
            "/bin/sleep"
        }
    }
    use prismattyc_core::test_time_budget;
    use std::io::{Read, Write};
    use std::sync::atomic::AtomicU64;
    use std::time::Instant;

    static NEXT_SOCKET: AtomicU64 = AtomicU64::new(1);

    #[cfg(target_os = "macos")]
    #[test]
    fn peer_verification_accepts_same_user_and_rejects_unconnected_socket() {
        let (peer, _other) = UnixStream::pair().unwrap();
        verify_same_user(&peer).unwrap();
        let socket = rustix::net::socket(
            rustix::net::AddressFamily::UNIX,
            rustix::net::SocketType::STREAM,
            None,
        )
        .unwrap();
        let unconnected = UnixStream::from(socket);
        assert!(verify_same_user(&unconnected).is_err());
    }

    #[test]
    fn classify_control_request_id_splits_stale_awaited_ahead() {
        assert_eq!(
            classify_control_request_id(225525, 225527),
            ControlIdMatch::Stale
        );
        assert_eq!(
            classify_control_request_id(225527, 225527),
            ControlIdMatch::Awaited
        );
        assert_eq!(
            classify_control_request_id(225528, 225527),
            ControlIdMatch::Ahead
        );
    }

    #[test]
    fn next_stale_skip_increments_until_the_bound() {
        assert_eq!(next_stale_skip(0), Some(1));
        assert_eq!(next_stale_skip(31), Some(32));
        assert_eq!(next_stale_skip(32), None);
        assert_eq!(next_stale_skip(u32::MAX), None);
    }

    #[test]
    fn resize_without_cell_pixels_still_deserializes() {
        let raw =
            r#"{"type":"resize","version":1,"request_id":1,"window_id":1,"cols":80,"rows":24}"#;
        let req: ControlRequest = serde_json::from_str(raw).expect("old resize JSON");
        match req {
            ControlRequest::Resize {
                cols,
                rows,
                cell_width_px,
                cell_height_px,
                host,
                ..
            } => {
                assert_eq!((cols, rows), (80, 24));
                assert_eq!((cell_width_px, cell_height_px), (None, None));
                assert!(!host);
            }
            other => panic!("expected resize, got {other:?}"),
        }
    }

    #[test]
    fn pane_content_omits_cursor_shape_on_old_snapshots() {
        let raw = r#"{
            "pane_id":1,"revision":1,"cols":8,"rows":1,
            "cursor_row":0,"cursor_col":0,"cursor_visible":true,
            "alt_active":false,"child_alive":true,"lines":["abcd"]
        }"#;
        let content: PaneContent = serde_json::from_str(raw).expect("legacy PaneContent");
        assert_eq!(content.cursor_shape, None);
        let encoded = serde_json::to_string(&content).unwrap();
        assert!(
            !encoded.contains("cursor_shape"),
            "None must stay omitted: {encoded}"
        );
        let with_bar = PaneContent {
            cursor_shape: Some(CursorShapeWire::Bar),
            ..content
        };
        let encoded = serde_json::to_string(&with_bar).unwrap();
        assert!(encoded.contains("\"bar\""), "{encoded}");
    }

    fn fixture(capacity: usize) -> (ControlPlane, u64, u64) {
        let domain = Domain::bootstrap("test").unwrap();
        let session = domain.sessions().next().unwrap();
        let window = session.windows[0];
        let pane = domain.window(window).unwrap().layout.panes()[0];
        let plane = ControlPlane::new(
            domain,
            [WindowBounds {
                window_id: window.get(),
                cols: 80,
                rows: 24,
            }],
            Some(capacity),
        )
        .unwrap();
        (plane, window.get(), pane.get())
    }

    #[test]
    fn event_stream_recovers_after_eviction_and_bounds_replay() {
        let (mut plane, _, pane) = fixture(150);
        for _ in 0..170 {
            plane.emit(Event::PaneAttentionCleared { pane_id: pane });
        }
        let mut cursor = 1;
        let filter = EventFilter::default();
        let lag = plane.stream_batch(&mut cursor, &filter, None);
        assert_eq!(lag.len(), 1);
        assert_eq!(lag[0]["kind"], "lagged");
        assert_eq!(lag[0]["resnapshot_required"], true);
        assert_eq!(lag[0]["oldest_available"], 21);
        assert_eq!(lag[0]["missed_from"], 2);
        assert_eq!(cursor, 170);

        plane.emit(Event::PaneAttention {
            pane_id: pane,
            message: "private marker".into(),
        });
        let next = plane.stream_batch(&mut cursor, &filter, None);
        assert_eq!(next.len(), 1);
        assert_eq!(next[0]["sequence"], 171);
        assert_eq!(next[0]["kind"], "pane_attention");
        assert!(!next[0].to_string().contains("private marker"));
        cursor = 21;
        assert_eq!(plane.stream_batch(&mut cursor, &filter, None).len(), 128);
        assert_eq!(cursor, 149);
        assert_eq!(plane.stream_batch(&mut cursor, &filter, None).len(), 22);
    }

    #[test]
    fn event_stream_restarts_activity_accounting_when_space_changes() {
        let (mut plane, _, pane) = fixture(32);
        let session = plane.domain.sessions().next().unwrap().id;
        let first = "a".repeat(32);
        let second = "b".repeat(32);
        plane
            .domain
            .transfer_space_sessions(&[session], None, Some(&first))
            .unwrap();
        plane.emit_output_activity(pane, 10, true, 1);
        plane
            .domain
            .transfer_space_sessions(&[session], Some(&first), Some(&second))
            .unwrap();
        plane.emit_output_activity(pane, 11, true, 1);
        plane.emit_output_activity(pane, 12, true, 1);
        let filter = EventFilter::default();
        let frames = plane.stream_batch(&mut 0, &filter, Some(&second));
        assert_eq!(frames.len(), 1);
        assert_eq!(frames[0]["revision"], 12);
        assert!(plane.stream_batch(&mut 0, &filter, Some(&first)).is_empty());
        let frames = plane.stream_batch(&mut 0, &filter, None);
        assert_eq!(
            frames
                .iter()
                .map(|f| f["revision"].as_u64().unwrap())
                .collect::<Vec<_>>(),
            [10, 12]
        );

        plane.destroy_session(session.get()).unwrap();
        let filter = EventFilter {
            kinds: ["session_destroyed".to_owned()].into(),
            ..Default::default()
        };
        assert_eq!(plane.stream_batch(&mut 0, &filter, Some(&second)).len(), 1);
        assert!(plane.stream_batch(&mut 0, &filter, Some(&first)).is_empty());
    }

    fn socket_path() -> PathBuf {
        let serial = NEXT_SOCKET.fetch_add(1, Ordering::Relaxed);
        let mut nonce = [0_u8; 8];
        getrandom::fill(&mut nonce).expect("test socket nonce");
        let nonce = u64::from_ne_bytes(nonce);
        #[cfg(unix)]
        {
            PathBuf::from(format!(
                "/tmp/prism-control-test-{}-{serial}-{nonce:016x}.sock",
                std::process::id()
            ))
        }
        // Windows binds only under a parent with the private user DACL. Keep
        // the names short: an AF_UNIX path holds at most 108 bytes.
        #[cfg(windows)]
        {
            let dir = std::env::temp_dir().join(format!("pct-{}", std::process::id()));
            fs::create_dir_all(&dir).unwrap();
            crate::platform::secure_directory(&dir).unwrap();
            dir.join(format!("{serial}-{nonce:016x}.sock"))
        }
    }

    /// the accept loop runs the listener non-blocking, and macOS
    /// accepted sockets inherit `O_NONBLOCK`, which overrides `SO_RCVTIMEO`.
    /// Without clearing it, an idle client's bounded read returns instantly and
    /// `handle_client_loop` busy-spins at 100% CPU per attached client.
    /// `configure_accepted_stream` must restore blocking reads so an idle read
    /// blocks for ~`IO_TIMEOUT` instead of returning at once.
    #[test]
    fn accepted_stream_blocks_for_read_timeout_not_spin() {
        let path = socket_path();
        let _ = fs::remove_file(&path);
        let listener = UnixListener::bind(&path).unwrap();
        // Mirror the server: the accept loop polls a non-blocking listener.
        listener.set_nonblocking(true).unwrap();

        // Client connects and stays idle (sends nothing).
        let client = UnixStream::connect(&path).unwrap();

        // Accept (poll until the pending connection lands).
        let accepted = loop {
            match listener.accept() {
                Ok((stream, _)) => break stream,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    thread::sleep(Duration::from_millis(5));
                }
                Err(error) => panic!("accept failed: {error}"),
            }
        };

        configure_accepted_stream(&accepted).unwrap();

        // A blocking read on the idle socket must wait ~IO_TIMEOUT then time
        // out. With the inherited O_NONBLOCK bug it returns WouldBlock at once
        // (the 100% CPU spin), so the elapsed time collapses toward zero.
        let mut probe = accepted;
        let mut buf = [0_u8; 64];
        let started = Instant::now();
        // A signal (SIGCHLD from a sibling test, a profiler tick) can land on
        // this thread mid-read and surface as EINTR; that is neither the spin
        // nor the timeout under test, so read again. Cap the retries
        // so a signal storm fails the test instead of hanging it.
        let mut interrupted = 0;
        let result = loop {
            match probe.read(&mut buf) {
                Err(error) if error.kind() == io::ErrorKind::Interrupted && interrupted < 64 => {
                    interrupted += 1;
                    continue;
                }
                other => break other,
            }
        };
        let elapsed = started.elapsed();

        assert!(
            matches!(&result, Err(error)
                if matches!(error.kind(), io::ErrorKind::WouldBlock | io::ErrorKind::TimedOut)),
            "idle read should time out, got {result:?}"
        );
        assert!(
            elapsed >= IO_TIMEOUT / 2,
            "idle read returned in {elapsed:?}; expected a blocking wait near \
             {IO_TIMEOUT:?} (O_NONBLOCK not cleared -> 100% CPU spin)"
        );

        drop(client);
        let _ = fs::remove_file(&path);
    }

    fn request(stream: &mut UnixStream, request: &ControlRequest) -> ControlResponse {
        serde_json::to_writer(&mut *stream, request).unwrap();
        stream.write_all(b"\n").unwrap();
        stream.flush().unwrap();
        let mut reader = BufReader::new(stream.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).unwrap();
        serde_json::from_str(&line).unwrap()
    }

    fn error_code(response: &ControlResponse) -> ControlErrorCode {
        match &response.body {
            ControlResponseBody::Error { error } => error.code,
            ControlResponseBody::Ok { .. } => panic!("expected error response"),
        }
    }

    fn mutation_sequence(response: &ControlResponse) -> u64 {
        match &response.body {
            ControlResponseBody::Ok {
                response: ControlResponseData::Mutation { ack },
            } => ack.sequence,
            other => panic!("expected mutation response, got {other:?}"),
        }
    }

    fn registered_client(response: ControlResponse) -> u64 {
        match response.body {
            ControlResponseBody::Ok {
                response: ControlResponseData::ClientRegistered { client_id },
            } => client_id,
            other => panic!("expected registered client, got {other:?}"),
        }
    }

    /// Register a client and bind an agent identity (test helper).
    fn mail_hello(plane: &mut ControlPlane, request_id: u64, agent: &str) -> u64 {
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id,
        }));
        let seated = plane.handle(ControlRequest::MailHello {
            version: PROTOCOL_VERSION,
            request_id: request_id + 1000,
            client_id: client,
            agent: agent.into(),
        });
        assert!(
            matches!(
                seated.body,
                ControlResponseBody::Ok {
                    response: ControlResponseData::MailSeated { .. }
                }
            ),
            "expected MailSeated, got {seated:?}"
        );
        client
    }

    /// Absolute socket path stamped into a guest. A split leaves a 40-column
    /// pane, so the path has to stay short enough for `SOCK=` to fit on one row.
    /// Windows uses a drive-root path. Unix uses `/tmp` rather than the system
    /// temp directory, which is long enough on macOS to wrap.
    fn reported_guest_socket(name: &str) -> PathBuf {
        #[cfg(unix)]
        {
            PathBuf::from(format!("/tmp/{name}"))
        }
        #[cfg(windows)]
        {
            PathBuf::from(format!(r"C:\{name}"))
        }
    }

    /// Login shell for tests that only need a live pane, not a scripted guest.
    /// Windows has no `/bin/sh`; `cmd /d /k` stays up the way a login shell does.
    fn spawn() -> SpawnSpec {
        #[cfg(unix)]
        {
            SpawnSpec {
                program: "/bin/sh".into(),
                argv: vec!["-l".into()],
                cwd: Some(PathBuf::from("/tmp")),
                env: BTreeMap::from([("TERM".into(), "prism".into())]),
            }
        }
        #[cfg(windows)]
        {
            SpawnSpec {
                program: windows_system("cmd.exe"),
                argv: vec!["/d".into(), "/k".into()],
                cwd: Some(std::env::temp_dir()),
                env: BTreeMap::from([("TERM".into(), "prism".into())]),
            }
        }
    }

    #[cfg(windows)]
    fn windows_system(name: &str) -> String {
        let root = std::env::var("SystemRoot").unwrap_or_else(|_| r"C:\Windows".to_string());
        PathBuf::from(root)
            .join("System32")
            .join(name)
            .display()
            .to_string()
    }

    /// UTF-16LE base64 for `powershell -EncodedCommand`. Avoids a temp `.ps1`.
    #[cfg(windows)]
    fn encode_utf16_base64(script: &str) -> String {
        let wide: Vec<u8> = script.encode_utf16().flat_map(u16::to_le_bytes).collect();
        const TABLE: &[u8; 64] =
            b"ABCDEFGHIJKLMNOPQRSTUVWXYZabcdefghijklmnopqrstuvwxyz0123456789+/";
        let mut encoded = String::new();
        let mut index = 0;
        while index + 3 <= wide.len() {
            let chunk = ((wide[index] as u32) << 16)
                | ((wide[index + 1] as u32) << 8)
                | (wide[index + 2] as u32);
            encoded.push(TABLE[((chunk >> 18) & 63) as usize] as char);
            encoded.push(TABLE[((chunk >> 12) & 63) as usize] as char);
            encoded.push(TABLE[((chunk >> 6) & 63) as usize] as char);
            encoded.push(TABLE[(chunk & 63) as usize] as char);
            index += 3;
        }
        let rest = wide.len() - index;
        if rest == 1 {
            let chunk = (wide[index] as u32) << 16;
            encoded.push(TABLE[((chunk >> 18) & 63) as usize] as char);
            encoded.push(TABLE[((chunk >> 12) & 63) as usize] as char);
            encoded.push('=');
            encoded.push('=');
        } else if rest == 2 {
            let chunk = ((wide[index] as u32) << 16) | ((wide[index + 1] as u32) << 8);
            encoded.push(TABLE[((chunk >> 18) & 63) as usize] as char);
            encoded.push(TABLE[((chunk >> 12) & 63) as usize] as char);
            encoded.push(TABLE[((chunk >> 6) & 63) as usize] as char);
            encoded.push('=');
        }
        encoded
    }

    /// Run a guest script. Unix keeps `/bin/sh -c`. Windows translates the
    /// known scripts into PowerShell. The encoded command is longer than
    /// `cmd /c` accepts (8191 characters), so PowerShell is the ConPTY child.
    /// The foreground walk treats `powershell` as a shell and follows its
    /// single child.
    fn sh_c(script: &str) -> SpawnSpec {
        #[cfg(unix)]
        {
            SpawnSpec {
                program: "/bin/sh".into(),
                argv: vec!["-c".into(), script.into()],
                cwd: Some(PathBuf::from("/tmp")),
                env: BTreeMap::new(),
            }
        }
        #[cfg(windows)]
        {
            windows_powershell(&translate_guest_script(script))
        }
    }

    #[cfg(windows)]
    const WINDOWS_GUEST_PREAMBLE: &str = r#"$ErrorActionPreference = 'Stop'
$ProgressPreference = 'SilentlyContinue'
Add-Type -TypeDefinition @'
using System;
using System.Runtime.InteropServices;
public static class PrismRawConsole {
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern IntPtr GetStdHandle(int nStdHandle);
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool GetConsoleMode(IntPtr handle, out uint mode);
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool SetConsoleMode(IntPtr handle, uint mode);
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool ReadFile(IntPtr handle, byte[] buffer, uint count, out uint read, IntPtr overlapped);
    [DllImport("kernel32.dll", SetLastError = true)]
    public static extern bool WriteFile(IntPtr handle, byte[] buffer, uint count, out uint written, IntPtr overlapped);

    static void WriteBytes(IntPtr output, byte[] buffer, uint count) {
        uint written;
        WriteFile(output, buffer, count, out written, IntPtr.Zero);
    }

    public static void EchoForever() {
        IntPtr input = GetStdHandle(-10);
        IntPtr output = GetStdHandle(-11);
        byte[] buffer = new byte[1];
        uint read;
        while (ReadFile(input, buffer, 1, out read, IntPtr.Zero) && read > 0) {
            WriteBytes(output, buffer, read);
        }
    }

    public static void StartEcho() {
        var thread = new System.Threading.Thread(EchoForever);
        thread.IsBackground = true;
        thread.Start();
    }

    public static void EchoCount(int count, bool woke) {
        IntPtr input = GetStdHandle(-10);
        IntPtr output = GetStdHandle(-11);
        byte[] buffer = new byte[1];
        uint read;
        int got = 0;
        while (got < count) {
            if (!ReadFile(input, buffer, 1, out read, IntPtr.Zero) || read == 0) return;
            WriteBytes(output, buffer, read);
            got += (int)read;
        }
        if (woke) {
            WriteBytes(output, System.Text.Encoding.ASCII.GetBytes("WOKE\n"), 5);
        }
        while (ReadFile(input, buffer, 1, out read, IntPtr.Zero) && read > 0) {
            WriteBytes(output, buffer, read);
        }
    }

    public static void StartTick() {
        var thread = new System.Threading.Thread(() => {
            System.Threading.Thread.Sleep(80);
            WriteBytes(GetStdHandle(-11), System.Text.Encoding.ASCII.GetBytes("TICK\n"), 5);
        });
        thread.IsBackground = true;
        thread.Start();
    }
}
'@
function Set-GuestInput([string]$Kind) {
    $handle = [PrismRawConsole]::GetStdHandle(-10)
    $mode = [uint32]0
    if (-not [PrismRawConsole]::GetConsoleMode($handle, [ref]$mode)) { return }
    if ($Kind -eq 'raw') {
        # ENABLE_VIRTUAL_TERMINAL_INPUT. The kitty fixture must read the
        # pane-write bytes, not a cooked translation of them.
        $mode = 0x200
    } elseif ($Kind -eq 'noecho') {
        # Clear ENABLE_LINE_INPUT (2) and ENABLE_ECHO_INPUT (4).
        $mode = $mode -band (-bnot 2) -band (-bnot 4)
    } else {
        # Drop line buffering but keep echo. A Unix pty echoes into the
        # screen, and mail inject treats that change as the guest accepting
        # the write.
        $mode = $mode -band (-bnot 2)
    }
    [void][PrismRawConsole]::SetConsoleMode($handle, $mode)
}
Set-GuestInput 'line'
function Write-Text([string]$Text) {
    [Console]::Out.Write($Text)
    [Console]::Out.Flush()
}
function Read-Exact([int]$Count) {
    $stdin = [Console]::OpenStandardInput()
    $buffer = New-Object byte[] $Count
    $got = 0
    while ($got -lt $Count) {
        $read = $stdin.Read($buffer, $got, $Count - $got)
        if ($read -le 0) { break }
        $got += $read
    }
    if ($got -le 0) { return New-Object byte[] 0 }
    return ,$buffer[0..($got - 1)]
}
"#;

    #[cfg(windows)]
    fn windows_powershell(body: &str) -> SpawnSpec {
        SpawnSpec {
            program: windows_system(r"WindowsPowerShell\v1.0\powershell.exe"),
            argv: vec![
                "-NoProfile".into(),
                "-EncodedCommand".into(),
                encode_utf16_base64(body),
            ],
            cwd: Some(std::env::temp_dir()),
            env: BTreeMap::new(),
        }
    }

    #[cfg(windows)]
    fn ps_with_preamble(tail: &str) -> String {
        let mut body = String::from(WINDOWS_GUEST_PREAMBLE);
        body.push_str(tail);
        body
    }

    #[cfg(windows)]
    fn translate_guest_script(script: &str) -> String {
        const READY_SLEEP: &str = "printf 'READY\\n'; exec sleep 999";
        const READY_STTY_SLEEP: &str = "printf 'READY\\n'; stty -echo 2>/dev/null; exec sleep 999";
        const READY_CAT: &str = "printf 'READY\\n'; exec cat";
        const READY_TICK: &str = "printf 'READY\\n'; stty -echo 2>/dev/null; (sleep 0.1; printf 'TICK\\n') & exec sleep 999";
        const DISCARD_PREFIX: &str = "printf 'READY\\n'; dd bs=1 count=";
        const DISCARD_SLEEP: &str = " of=/dev/null 2>/dev/null; exec sleep 999";
        const DISCARD_WOKE: &str = " of=/dev/null 2>/dev/null; printf 'WOKE\\n'; exec sleep 999";
        const HEX_PREFIX: &str =
            "stty raw -echo 2>/dev/null; printf '\\033[=3;1u\\nREADY\\n'; dd bs=1 count=";
        const HEX_SUFFIX: &str = " 2>/dev/null | od -An -tx1; printf 'WOKE\\n'; exec sleep 999";

        if script == "exec sleep 999" {
            return ps_with_preamble("[PrismRawConsole]::StartEcho()\nStart-Sleep -Seconds 999\n");
        }
        if script == READY_SLEEP {
            return ps_with_preamble(
                "[PrismRawConsole]::StartEcho()\nWrite-Text \"READY`n\"\nStart-Sleep -Seconds 999\n",
            );
        }
        if script == READY_STTY_SLEEP {
            return ps_with_preamble(
                "Set-GuestInput 'noecho'\nWrite-Text \"READY`n\"\nStart-Sleep -Seconds 999\n",
            );
        }
        if script == READY_CAT {
            return ps_with_preamble(
                "Write-Text \"READY`n\"\n\
                 $stdin = [Console]::OpenStandardInput()\n\
                 $stdout = [Console]::OpenStandardOutput()\n\
                 $buf = New-Object byte[] 256\n\
                 while ($true) {\n\
                   $n = $stdin.Read($buf, 0, 256)\n\
                   if ($n -le 0) { break }\n\
                   $stdout.Write($buf, 0, $n)\n\
                   $stdout.Flush()\n\
                 }\n",
            );
        }
        if script == READY_TICK {
            // Echo is off, matching `stty -echo`. TICK is the output that
            // moves the pane revision inside the inject epoch window. A
            // thread keeps that print in this console; it is not a second
            // foreground process group.
            return ps_with_preamble(
                "Set-GuestInput 'noecho'\n\
                 Write-Text \"READY`n\"\n\
                 [PrismRawConsole]::StartTick()\n\
                 Start-Sleep -Seconds 999\n",
            );
        }
        if let Some(count) = exact_count(script, DISCARD_PREFIX, DISCARD_SLEEP) {
            return ps_with_preamble(&format!(
                "Write-Text \"READY`n\"\n[PrismRawConsole]::EchoCount({count}, $false)\n"
            ));
        }
        if let Some(count) = exact_count(script, DISCARD_PREFIX, DISCARD_WOKE) {
            return ps_with_preamble(&format!(
                "Write-Text \"READY`n\"\n[void](Read-Exact {count})\nWrite-Text \"WOKE`n\"\nStart-Sleep -Seconds 999\n"
            ));
        }
        if let Some(count) = exact_count(script, HEX_PREFIX, HEX_SUFFIX) {
            return ps_with_preamble(&format!(
                "Set-GuestInput 'raw'\n\
                 Write-Text ([char]27 + \"[=3;1u`nREADY`n\")\n\
                 $bytes = Read-Exact {count}\n\
                 $hex = ($bytes | ForEach-Object {{ $_.ToString('x2') }}) -join ' '\n\
                 Write-Text ($hex + \"`nWOKE`n\")\n\
                 Start-Sleep -Seconds 999\n"
            ));
        }
        panic!("no Windows translation for live guest script: {script}");
    }

    #[cfg(windows)]
    fn exact_count(script: &str, prefix: &str, suffix: &str) -> Option<usize> {
        let count = script.strip_prefix(prefix)?.strip_suffix(suffix)?;
        if count.is_empty() || !count.bytes().all(|byte| byte.is_ascii_digit()) {
            return None;
        }
        count.parse().ok()
    }

    #[cfg(windows)]
    fn ps_echo_loop(label: &str) -> String {
        // ConPTY can deliver Enter as CR. Accept both terminal line endings,
        // and avoid emitting another echo for the LF in a CRLF pair.
        ps_with_preamble(&format!(
            "Write-Text \"{label}`n\"\n\
             $stdin = [Console]::OpenStandardInput()\n\
             $one = New-Object byte[] 1\n\
             $line = New-Object System.Collections.Generic.List[byte]\n\
             while ($true) {{\n\
               $n = $stdin.Read($one, 0, 1)\n\
               if ($n -le 0) {{ break }}\n\
               if (($one[0] -eq 10) -or ($one[0] -eq 13)) {{\n\
                 if ($line.Count -eq 0) {{ continue }}\n\
                 $text = [System.Text.Encoding]::UTF8.GetString($line.ToArray())\n\
                 Write-Text (\"ECHO:\" + $text + \"`n\")\n\
                 $line.Clear()\n\
               }} else {{\n\
                 [void]$line.Add($one[0])\n\
               }}\n\
             }}\n"
        ))
    }

    #[cfg(windows)]
    fn ps_numbered_scroll() -> String {
        ps_with_preamble(
            "for ($i = 1; $i -le 80; $i++) {\n\
               Write-Text (\"L{0:D3}`n\" -f $i)\n\
             }\n\
             $stdin = [Console]::OpenStandardInput()\n\
             $stdout = [Console]::OpenStandardOutput()\n\
             $buf = New-Object byte[] 256\n\
             while ($true) {\n\
               $n = $stdin.Read($buf, 0, 256)\n\
               if ($n -le 0) { break }\n\
               $stdout.Write($buf, 0, $n)\n\
               $stdout.Flush()\n\
             }\n",
        )
    }

    fn published_fd_used(path: &Path) -> u64 {
        let text = fs::read_to_string(path)
            .unwrap_or_else(|error| panic!("{error} reading {}", path.display()));
        text.split_whitespace()
            .next()
            .unwrap_or_else(|| panic!("empty open-file count {text:?}"))
            .parse()
            .unwrap_or_else(|error| panic!("{error} in {text:?}"))
    }

    #[test]
    fn fd_budget_client_refreshes_the_count_without_a_new_pane() {
        let (plane, _, _) = fixture(8);
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let budget = crate::fd_budget::budget_path(server.path());
        let ping = ControlRequest::Ping {
            version: PROTOCOL_VERSION,
            request_id: 1,
        };
        let pong = |stream: &mut UnixStream| {
            assert!(matches!(
                request(stream, &ping).body,
                ControlResponseBody::Ok {
                    response: ControlResponseData::Pong
                }
            ));
        };

        let mut first = UnixStream::connect(server.path()).unwrap();
        pong(&mut first);
        assert!(published_fd_used(&budget) > 0);

        // The count covers the whole process, and other tests in this binary
        // open and close files at the same time, so two samples cannot be
        // compared. A stale marker can: nothing but this server writes this
        // file, and the next client must replace the marker before its pong.
        fs::write(&budget, "0 0\n").unwrap();
        let mut second = UnixStream::connect(server.path()).unwrap();
        pong(&mut second);
        let refreshed = published_fd_used(&budget);
        // Both ends of both connections were open when it was sampled.
        assert!(
            refreshed >= 4,
            "the second client left the count at {refreshed}"
        );
        drop(second);
        drop(first);
        drop(server);
    }

    #[test]
    fn socket_is_private_and_protocol_errors_are_structured() {
        let (plane, _, _) = fixture(8);
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = fs::metadata(server.path()).unwrap().permissions().mode() & 0o777;
            assert_eq!(mode, 0o600);
        }
        #[cfg(windows)]
        assert!(
            crate::platform::private_to_user(server.path()),
            "the socket must be owned by the user with a protected user-only DACL"
        );

        let mut stream = UnixStream::connect(server.path()).unwrap();
        let incompatible = request(
            &mut stream,
            &ControlRequest::Ping {
                version: 99,
                request_id: 1,
            },
        );
        assert_eq!(
            error_code(&incompatible),
            ControlErrorCode::IncompatibleVersion
        );
        // Hello is answered across generations, and its envelope carries the
        // server's own generation, so a client of another one learns which
        // side to update.
        let hello = request(
            &mut stream,
            &ControlRequest::Hello {
                version: 99,
                request_id: 7,
            },
        );
        assert_eq!(hello.version, PROTOCOL_VERSION);
        let ControlResponseBody::Ok {
            response:
                ControlResponseData::Hello {
                    generation,
                    package_version,
                    features,
                },
        } = &hello.body
        else {
            panic!("hello is answered whatever the client's generation: {hello:?}");
        };
        assert_eq!(*generation, PROTOCOL_VERSION);
        assert_eq!(package_version, env!("CARGO_PKG_VERSION"));
        assert!(features
            .iter()
            .any(|name| name == crate::compat::PANE_DIRECTORY));
        assert!(
            features
                .iter()
                .any(|name| name == crate::compat::PANE_STREAM),
            "page clients learn the pane stream from hello"
        );
        let stale = request(
            &mut stream,
            &ControlRequest::Ping {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        );
        assert_eq!(error_code(&stale), ControlErrorCode::StaleRequestId);

        let mut zero_stream = UnixStream::connect(server.path()).unwrap();
        let zero = request(
            &mut zero_stream,
            &ControlRequest::Events {
                version: PROTOCOL_VERSION,
                request_id: 0,
                after_sequence: 0,
                limit: None,
            },
        );
        assert_eq!(error_code(&zero), ControlErrorCode::InvalidRequest);
        drop(server);
        assert!(!path.exists());
    }

    #[test]
    fn a_connection_over_the_client_limit_is_told_why_it_is_closed() {
        let (server_end, client_end) = UnixStream::pair().unwrap();
        refuse_over_limit(server_end, 3);
        let mut line = String::new();
        BufReader::new(client_end).read_line(&mut line).unwrap();
        let response: ControlResponse = serde_json::from_str(&line).unwrap();
        assert_eq!(response.request_id, 0);
        let ControlResponseBody::Error { error } = response.body else {
            panic!("an over-limit connection must get an error, got {line}");
        };
        assert_eq!(error.code, ControlErrorCode::Backpressure);
        assert!(
            error.message.contains("limit of 3 control connections"),
            "{}",
            error.message
        );
        assert!(!crate::mail_liveness::is_daemon_exit_report(&error.message));
    }

    #[test]
    fn the_client_limit_override_accepts_only_a_sane_count() {
        assert_eq!(parse_client_limit(None), MAX_CLIENTS);
        assert_eq!(parse_client_limit(Some("2")), 2);
        assert_eq!(parse_client_limit(Some(" 300 ")), 300);
        for bad in ["0", "4097", "many", ""] {
            assert_eq!(parse_client_limit(Some(bad)), MAX_CLIENTS, "{bad:?}");
        }
    }

    #[test]
    fn raw_json_client_can_take_snapshot_without_rust_types() {
        let (plane, _, pane) = fixture(8);
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let mut stream = UnixStream::connect(server.path()).unwrap();
        stream
            .write_all(b"{\"type\":\"snapshot\",\"version\":1,\"request_id\":41}\n")
            .unwrap();
        let mut line = String::new();
        BufReader::new(stream).read_line(&mut line).unwrap();
        let value: serde_json::Value = serde_json::from_str(&line).unwrap();
        assert_eq!(value["version"], 1);
        assert_eq!(value["request_id"], 41);
        assert_eq!(value["status"], "ok");
        assert_eq!(value["response"]["kind"], "snapshot");
        assert_eq!(
            value["response"]["snapshot"]["sessions"][0]["windows"][0]["panes"][0]["id"],
            pane
        );
    }

    #[test]
    fn bind_refuses_live_socket_and_preserves_non_socket_path() {
        let path = socket_path();
        fs::write(&path, b"sentinel").unwrap();
        let (plane, _, _) = fixture(8);
        let error = ControlServer::bind(&path, plane).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::PermissionDenied);
        assert_eq!(fs::read(&path).unwrap(), b"sentinel");
        fs::remove_file(&path).unwrap();

        let (plane, _, _) = fixture(8);
        let server = ControlServer::bind(&path, plane).unwrap();
        let (second_plane, _, _) = fixture(8);
        let error = ControlServer::bind(&path, second_plane).err().unwrap();
        assert_eq!(error.kind(), io::ErrorKind::AddrInUse);
        assert!(UnixStream::connect(server.path()).is_ok());
        assert_eq!(probe_socket_liveness(&path), SocketLiveness::Live);
    }

    #[test]
    fn phase2a_bind_replaces_stale_same_uid_socket_leftover() {
        let path = socket_path();
        let listener = UnixListener::bind(&path).unwrap();
        drop(listener);
        assert!(path.exists());
        assert_eq!(probe_socket_liveness(&path), SocketLiveness::Stale);

        let (plane, _, _) = fixture(8);
        let server = ControlServer::bind(&path, plane).unwrap();
        assert_eq!(probe_socket_liveness(server.path()), SocketLiveness::Live);
        let mut stream = UnixStream::connect(server.path()).unwrap();
        let pong = request(
            &mut stream,
            &ControlRequest::Ping {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        );
        assert!(matches!(
            pong.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::Pong
            }
        ));
    }

    #[test]
    fn connectable_socket_without_control_peer_is_stale() {
        // A same-uid socket we can connect to but that never answers the control
        // handshake is not Live. macOS leaves a crashed server's socket briefly
        // connectable while its accept queue drains, so a bare connect succeeds
        // against a dead peer. Classifying that Live makes `bind` refuse to
        // reclaim the socket and restart fails with AddrInUse.
        let path = socket_path();
        // A listener with no accept loop: connections land in the backlog and
        // are never answered — the deterministic form of the macOS drain race.
        let listener = UnixListener::bind(&path).unwrap();
        assert!(
            UnixStream::connect(&path).is_ok(),
            "socket must be connectable"
        );
        assert_eq!(probe_socket_liveness(&path), SocketLiveness::Stale);
        drop(listener);
    }

    #[cfg(unix)]
    #[test]
    fn a_full_accept_backlog_is_not_running_and_does_not_wait_forever() {
        use rustix::io::ioctl_fionbio;
        use rustix::net::{connect, listen, socket, AddressFamily, SocketAddrUnix, SocketType};

        let path = socket_path();
        let listener = UnixListener::bind(&path).unwrap();
        listen(&listener, 1).unwrap();
        let addr = SocketAddrUnix::new(&path).unwrap();
        let mut held = Vec::new();
        let mut filled = false;
        for _ in 0..64 {
            let sock = socket(AddressFamily::UNIX, SocketType::STREAM, None).unwrap();
            ioctl_fionbio(&sock, true).unwrap();
            match connect(&sock, &addr) {
                Ok(()) | Err(rustix::io::Errno::INPROGRESS) => held.push(sock),
                Err(rustix::io::Errno::INTR) => {}
                Err(_) => {
                    filled = true;
                    break;
                }
            }
        }
        assert!(
            filled,
            "listen queue still accepted {} connections",
            held.len()
        );
        let started = std::time::Instant::now();
        let liveness = probe_socket_liveness(&path);
        assert!(
            started.elapsed() < std::time::Duration::from_secs(2),
            "probe waited {:?}",
            started.elapsed()
        );
        assert_ne!(liveness, SocketLiveness::Live);
        drop(held);
        drop(listener);
    }

    #[test]
    fn probe_classifies_missing_and_foreign_paths() {
        let missing = socket_path();
        assert_eq!(probe_socket_liveness(&missing), SocketLiveness::Missing);
        let foreign = socket_path();
        fs::write(&foreign, b"not-a-socket").unwrap();
        assert_eq!(probe_socket_liveness(&foreign), SocketLiveness::Foreign);
        fs::remove_file(&foreign).unwrap();
    }

    #[test]
    fn runtime_dir_miss_requires_xdg_disagreement_and_other_live_socket() {
        let user_runtime = PathBuf::from("/run/user/1000");
        let resolved = PathBuf::from("/tmp/prismattyc-1000/pmux.sock");
        let live = vec![PathBuf::from("/run/user/1000/pmux-work.sock")];

        assert!(diagnose_runtime_dir_miss(
            &resolved,
            Some(user_runtime.as_path()),
            &user_runtime,
            &live,
        )
        .is_none());

        assert!(diagnose_runtime_dir_miss(&resolved, None, &user_runtime, &[]).is_none());

        let only_resolved = vec![resolved.clone()];
        assert!(
            diagnose_runtime_dir_miss(&resolved, None, &user_runtime, &only_resolved).is_none()
        );

        let miss = diagnose_runtime_dir_miss(&resolved, None, &user_runtime, &live)
            .expect("unset XDG plus a live user-runtime socket");
        assert_eq!(miss.resolved_socket, resolved);
        assert_eq!(miss.xdg_runtime_dir, None);
        assert_eq!(miss.user_runtime, user_runtime);
        assert_eq!(miss.live_sockets, live);

        let ssh_xdg = PathBuf::from("/run/user/1000/ssh-xyz");
        let miss =
            diagnose_runtime_dir_miss(&resolved, Some(ssh_xdg.as_path()), &user_runtime, &live)
                .expect("SSH XDG plus a live user-runtime socket");
        let text = miss.to_string();
        assert!(text.contains("/tmp/prismattyc-1000/pmux.sock"), "{text}");
        assert!(text.contains("/run/user/1000/pmux-work.sock"), "{text}");
        assert!(text.contains("PMUX_SOCKET"), "{text}");
        assert!(text.contains("XDG_RUNTIME_DIR=/run/user/1000"), "{text}");
        assert!(text.contains("/run/user/1000/ssh-xyz"), "{text}");
    }

    #[test]
    fn live_pmux_sockets_in_skips_non_matching_names_and_missing_dirs() {
        let temporary = std::env::temp_dir();
        let missing = temporary.join(format!("pmux-rtdiag-missing-{}-nope", std::process::id()));
        assert!(live_pmux_sockets_in(&missing).is_empty());

        let dir = temporary.join(format!("pmux-rtdiag-{}-{:016x}", std::process::id(), {
            let mut nonce = [0_u8; 8];
            getrandom::fill(&mut nonce).expect("dir nonce");
            u64::from_ne_bytes(nonce)
        }));
        fs::create_dir(&dir).unwrap();
        crate::platform::secure_directory(&dir).unwrap();
        fs::write(dir.join("other.sock"), b"x").unwrap();
        fs::write(dir.join("pmux-work.txt"), b"x").unwrap();
        fs::write(dir.join("pmux-dead.sock"), b"not-a-socket").unwrap();
        assert!(
            live_pmux_sockets_in(&dir).is_empty(),
            "regular files and non-pmux names must not count as live"
        );

        let (plane, _, _) = fixture(8);
        let live_path = dir.join("pmux-work.sock");
        let server = ControlServer::bind(&live_path, plane).unwrap();
        assert_eq!(live_pmux_sockets_in(&dir), vec![live_path.clone()]);
        drop(server);
        let _ = fs::remove_dir_all(&dir);
    }

    fn session_ids(response: &ControlResponse) -> (u64, u64, u64) {
        match &response.body {
            ControlResponseBody::Ok {
                response:
                    ControlResponseData::Session {
                        session_id,
                        window_id,
                        pane_id,
                        ..
                    },
            } => (*session_id, *window_id, *pane_id),
            other => panic!("expected session response, got {other:?}"),
        }
    }

    #[test]
    fn phase2a_create_and_switch_session_are_ordered_events() {
        let (mut plane, _window, first_pane) = fixture(8);
        let register = plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        });
        let client = registered_client(register);
        let created = plane.handle(ControlRequest::CreateSession {
            version: PROTOCOL_VERSION,
            request_id: 2,
            name: "work".into(),
            spawn: spawn(),
            cols: Some(80),
            rows: Some(24),
            agent_id: None,
            derive_agent_id: false,
            headless: false,
        });
        let (work_session, work_window, work_pane) = session_ids(&created);
        assert_ne!(work_pane, first_pane);
        let snapshot = plane.snapshot().unwrap();
        assert_eq!(snapshot.sessions.len(), 2);
        assert_eq!(snapshot.sessions[1].name, "work");
        assert_eq!(snapshot.sessions[1].id, work_session);
        assert_eq!(snapshot.sessions[1].windows[0].id, work_window);

        let switched = plane.handle(ControlRequest::SwitchSession {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: client,
            session_id: work_session,
        });
        assert_eq!(session_ids(&switched).0, work_session);

        let returned = plane.handle(ControlRequest::SwitchSession {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: client,
            session_id: snapshot.sessions[0].id,
        });
        assert_eq!(session_ids(&returned).2, first_pane);

        let dup = plane.handle(ControlRequest::CreateSession {
            version: PROTOCOL_VERSION,
            request_id: 5,
            name: "work".into(),
            spawn: spawn(),
            cols: None,
            rows: None,
            agent_id: None,
            derive_agent_id: false,
            headless: false,
        });
        assert_eq!(error_code(&dup), ControlErrorCode::InvalidRequest);
        let empty = plane.handle(ControlRequest::CreateSession {
            version: PROTOCOL_VERSION,
            request_id: 6,
            name: "   ".into(),
            spawn: spawn(),
            cols: None,
            rows: None,
            agent_id: None,
            derive_agent_id: false,
            headless: false,
        });
        assert_eq!(error_code(&empty), ControlErrorCode::InvalidRequest);
        let stale = plane.handle(ControlRequest::SwitchSession {
            version: PROTOCOL_VERSION,
            request_id: 7,
            client_id: client,
            session_id: 99,
        });
        assert_eq!(error_code(&stale), ControlErrorCode::StaleId);

        let events = plane.events_after(0, None).unwrap();
        let kinds: Vec<_> = events
            .events
            .iter()
            .map(|envelope| match &envelope.event {
                Event::SessionCreated { name, .. } => format!("created:{name}"),
                Event::SessionSwitched { session_id, .. } => format!("switched:{session_id}"),
                other => format!("{other:?}"),
            })
            .collect();
        assert_eq!(
            kinds,
            vec![
                "created:work".into(),
                format!("switched:{work_session}"),
                format!("switched:{}", snapshot.sessions[0].id),
            ]
        );
    }

    #[test]
    fn destroy_session_removes_topology_and_rejects_stale() {
        let (mut plane, _, first_pane) = fixture(8);
        let bootstrap = plane.snapshot().unwrap().sessions[0].id;
        let created = plane.handle(ControlRequest::CreateSession {
            version: PROTOCOL_VERSION,
            request_id: 1,
            name: "work".into(),
            spawn: spawn(),
            cols: None,
            rows: None,
            agent_id: None,
            derive_agent_id: false,
            headless: false,
        });
        let work = session_ids(&created).0;
        let work_pane = session_ids(&created).2;
        assert_eq!(plane.snapshot().unwrap().sessions.len(), 2);
        assert_ne!(work_pane, first_pane);

        let encoded = serde_json::to_string(&ControlRequest::DestroySession {
            version: PROTOCOL_VERSION,
            request_id: 2,
            session_id: work,
        })
        .unwrap();
        assert!(encoded.contains("\"type\":\"destroy_session\""));
        let decoded: ControlRequest = serde_json::from_str(&encoded).unwrap();
        let destroyed = plane.handle(decoded);
        assert!(matches!(
            destroyed.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::Mutation { .. }
            }
        ));
        let remaining = plane.snapshot().unwrap();
        assert_eq!(remaining.sessions.len(), 1);
        assert_eq!(remaining.sessions[0].id, bootstrap);
        assert_eq!(remaining.sessions[0].windows[0].panes[0].id, first_pane);

        let stale = plane.handle(ControlRequest::DestroySession {
            version: PROTOCOL_VERSION,
            request_id: 3,
            session_id: work,
        });
        assert_eq!(error_code(&stale), ControlErrorCode::StaleId);

        let kinds: Vec<_> = plane
            .events_after(0, None)
            .unwrap()
            .events
            .iter()
            .filter_map(|envelope| match &envelope.event {
                Event::SessionCreated { name, .. } => Some(format!("created:{name}")),
                Event::SessionDestroyed { name, .. } => Some(format!("destroyed:{name}")),
                _ => None,
            })
            .collect();
        assert_eq!(
            kinds,
            vec!["created:work".to_string(), "destroyed:work".to_string()]
        );
    }

    #[test]
    fn plugin_cleanup_refuses_live_children_and_only_removes_agent_sessions() {
        use pmux_plugin_api::host::pmux::activity::manage::Removal;

        let (mut stopped, _, _) = fixture(8);
        let ordinary = stopped.snapshot().unwrap().sessions[0].id;
        assert!(stopped
            .plugin_remove_stopped_session(ordinary)
            .unwrap_err()
            .contains("agent sessions"));
        let ordinary_id = session_id(ordinary).unwrap();
        stopped
            .domain
            .name_session(ordinary_id, "stopped-agent", "stopped-agent")
            .unwrap();
        assert_eq!(
            stopped.plugin_remove_stopped_session(ordinary).unwrap(),
            Removal::Removed
        );
        assert!(stopped.domain.session(ordinary_id).is_none());

        let mut domain = Domain::bootstrap("live-agent").unwrap();
        let session = domain.sessions().next().unwrap();
        let session_raw = session.id.get();
        let window = session.windows[0];
        let pane = domain.window(window).unwrap().layout.panes()[0];
        domain
            .name_session(session.id, "live-agent", "live-agent")
            .unwrap();
        let mut live = ControlPlane::new_live(
            domain,
            [WindowBounds {
                window_id: window.get(),
                cols: 80,
                rows: 24,
            }],
            Some(8),
            [(pane.get(), spawn())],
            None,
        )
        .unwrap();
        assert_eq!(
            live.plugin_remove_stopped_session(session_raw).unwrap(),
            Removal::Live
        );
        assert!(live
            .domain
            .session(session_id(session_raw).unwrap())
            .is_some());
        assert!(live.live.as_ref().unwrap().child_pid(pane.get()).is_some());
    }

    #[test]
    fn create_session_agent_id_is_unique_and_snapshotted() {
        let prior = std::env::var_os("PMUX_SESSION_AGENTS");
        let path = std::env::temp_dir().join(format!(
            "pmux-agents-{}-{}.json",
            std::process::id(),
            std::time::SystemTime::now()
                .duration_since(std::time::UNIX_EPOCH)
                .unwrap()
                .subsec_nanos()
        ));
        std::env::set_var("PMUX_SESSION_AGENTS", &path);
        let (mut plane, _, _) = fixture(8);
        let created = plane.handle(ControlRequest::CreateSession {
            version: PROTOCOL_VERSION,
            request_id: 1,
            name: "work".into(),
            spawn: spawn(),
            cols: None,
            rows: None,
            agent_id: Some("operator-a".into()),
            derive_agent_id: false,
            headless: false,
        });
        assert!(matches!(created.body, ControlResponseBody::Ok { .. }));
        assert_eq!(
            plane.snapshot().unwrap().sessions[1].agent_id.as_deref(),
            Some("operator-a")
        );
        assert_eq!(
            plane
                .domain
                .session_by_agent("operator-a")
                .map(|id| id.get()),
            Some(plane.snapshot().unwrap().sessions[1].id)
        );
        let dup = plane.handle(ControlRequest::CreateSession {
            version: PROTOCOL_VERSION,
            request_id: 2,
            name: "other".into(),
            spawn: spawn(),
            cols: None,
            rows: None,
            agent_id: Some("operator-a".into()),
            derive_agent_id: false,
            headless: false,
        });
        assert_eq!(error_code(&dup), ControlErrorCode::InvalidRequest);
        for (request_id, name, expected_agent) in [
            (3, "Graphite-Main", "graphite-main"),
            (4, "Graphite Main", "graphite-main-2"),
        ] {
            let response = plane.handle(ControlRequest::CreateSession {
                version: PROTOCOL_VERSION,
                request_id,
                name: name.into(),
                spawn: spawn(),
                cols: None,
                rows: None,
                agent_id: None,
                derive_agent_id: true,
                headless: false,
            });
            assert!(matches!(response.body, ControlResponseBody::Ok { .. }));
            let session = plane
                .snapshot()
                .unwrap()
                .sessions
                .into_iter()
                .find(|session| session.name == name)
                .unwrap();
            assert_eq!(session.agent_id.as_deref(), Some(expected_agent));
        }
        let invalid_explicit = plane.handle(ControlRequest::CreateSession {
            version: PROTOCOL_VERSION,
            request_id: 5,
            name: "explicit-check".into(),
            spawn: spawn(),
            cols: None,
            rows: None,
            agent_id: Some("Upper-Agent".into()),
            derive_agent_id: false,
            headless: false,
        });
        assert_eq!(
            error_code(&invalid_explicit),
            ControlErrorCode::InvalidRequest
        );
        match prior {
            Some(value) => std::env::set_var("PMUX_SESSION_AGENTS", value),
            None => std::env::remove_var("PMUX_SESSION_AGENTS"),
        }
        let _ = std::fs::remove_file(path);
    }

    #[test]
    fn create_session_headless_has_no_windows() {
        let (mut plane, _, _) = fixture(8);
        let created = plane.handle(ControlRequest::CreateSession {
            version: PROTOCOL_VERSION,
            request_id: 1,
            name: "worker-bot".into(),
            spawn: spawn(),
            cols: None,
            rows: None,
            agent_id: Some("worker-bot".into()),
            derive_agent_id: false,
            headless: true,
        });
        let ControlResponseBody::Ok {
            response:
                ControlResponseData::Session {
                    session_id,
                    window_id,
                    pane_id,
                    ..
                },
        } = created.body
        else {
            panic!("expected session {created:?}");
        };
        assert_eq!((window_id, pane_id), (0, 0));
        let session = plane
            .snapshot()
            .unwrap()
            .sessions
            .into_iter()
            .find(|s| s.id == session_id)
            .unwrap();
        assert!(session.windows.is_empty());
        assert_eq!(session.agent_id.as_deref(), Some("worker-bot"));
        assert_eq!(
            plane
                .domain
                .session_by_agent("worker-bot")
                .map(|id| id.get()),
            Some(session_id)
        );
    }

    #[test]
    fn headless_agent_queues_mail_without_doorbell() {
        let (mut plane, _, _) = fixture(8);
        let created = plane.handle(ControlRequest::CreateSession {
            version: PROTOCOL_VERSION,
            request_id: 1,
            name: "worker-bot".into(),
            spawn: spawn(),
            cols: None,
            rows: None,
            agent_id: Some("worker-bot".into()),
            derive_agent_id: false,
            headless: true,
        });
        assert!(matches!(created.body, ControlResponseBody::Ok { .. }));
        let cursor = mail_hello(&mut plane, 2, "operator-b");
        let sent = plane.handle(ControlRequest::MailSend {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: cursor,
            to: "worker-bot".into(),
            summary: "queued".into(),
            body: "hello".into(),
        });
        assert!(matches!(
            sent.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::MailSent { depth: 1, .. }
            }
        ));
        assert!(
            plane.mail_attention.is_empty(),
            "headless session has no pane; doorbell must not arm attention"
        );
        let worker = mail_hello(&mut plane, 4, "worker-bot");
        let claimed = plane.handle(ControlRequest::MailClaim {
            version: PROTOCOL_VERSION,
            request_id: 5,
            client_id: worker,
        });
        let ControlResponseBody::Ok {
            response: ControlResponseData::MailLetters { letters },
        } = claimed.body
        else {
            panic!("expected letters {claimed:?}");
        };
        assert_eq!(letters.len(), 1);
        assert_eq!(letters[0].summary, "queued");
        assert_eq!(letters[0].body, "hello");
        assert_eq!(letters[0].to, "worker-bot");
    }

    #[test]
    fn mail_lifecycle_send_claim_commit() {
        let (mut plane, _, _) = fixture(8);
        let peer = mail_hello(&mut plane, 1, "operator-a");
        let cursor = mail_hello(&mut plane, 2, "operator-b");

        let sent = plane.handle(ControlRequest::MailSend {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: cursor,
            to: "operator-a".into(),
            summary: "hello".into(),
            body: "world".into(),
        });
        let ControlResponseBody::Ok {
            response: ControlResponseData::MailSent { id, depth },
        } = sent.body
        else {
            panic!("expected MailSent: {sent:?}");
        };
        assert_eq!(depth, 1);

        let inbox = plane.handle(ControlRequest::MailInbox {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: peer,
        });
        assert!(matches!(
            inbox.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::MailDepth { open: 1, held: 0 }
            }
        ));

        let claimed = plane.handle(ControlRequest::MailClaim {
            version: PROTOCOL_VERSION,
            request_id: 5,
            client_id: peer,
        });
        let ControlResponseBody::Ok {
            response: ControlResponseData::MailLetters { letters },
        } = claimed.body
        else {
            panic!("expected MailLetters: {claimed:?}");
        };
        assert_eq!(letters.len(), 1);
        assert_eq!(letters[0].id, id);
        assert_eq!(
            letters[0].from, "operator-b",
            "from is the connection identity"
        );
        assert_eq!(letters[0].to, "operator-a");
        assert_eq!(letters[0].summary, "hello");

        let committed = plane.handle(ControlRequest::MailCommit {
            version: PROTOCOL_VERSION,
            request_id: 6,
            client_id: peer,
            ids: vec![id],
        });
        assert!(matches!(
            committed.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::MailCommitted { committed: 1 }
            }
        ));
        let inbox = plane.handle(ControlRequest::MailInbox {
            version: PROTOCOL_VERSION,
            request_id: 7,
            client_id: peer,
        });
        assert!(matches!(
            inbox.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::MailDepth { open: 0, held: 0 }
            }
        ));
    }

    #[test]
    fn mail_requires_identity_and_unknown_recipients_queue() {
        let (mut plane, _, _) = fixture(8);
        let anon = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let refused = plane.handle(ControlRequest::MailSend {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: anon,
            to: "operator-a".into(),
            summary: "s".into(),
            body: "b".into(),
        });
        assert_eq!(error_code(&refused), ControlErrorCode::InvalidRequest);

        let cursor = mail_hello(&mut plane, 3, "operator-b");
        // No live session is bound to future-agent: the letter still queues.
        let sent = plane.handle(ControlRequest::MailSend {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: cursor,
            to: "future-agent".into(),
            summary: "queued".into(),
            body: String::new(),
        });
        assert!(matches!(
            sent.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::MailSent { depth: 1, .. }
            }
        ));
        // ...and is claimable once that agent says hello.
        let future = mail_hello(&mut plane, 5, "future-agent");
        let claimed = plane.handle(ControlRequest::MailClaim {
            version: PROTOCOL_VERSION,
            request_id: 6,
            client_id: future,
        });
        assert!(matches!(
            &claimed.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::MailLetters { letters }
            } if letters.len() == 1 && letters[0].summary == "queued"
        ));
    }

    #[test]
    fn mail_alias_binds_resolves_and_refuses_conflicts() {
        let (mut plane, _, _) = fixture(8);
        let peer = mail_hello(&mut plane, 1, "operator-a");
        let cursor = mail_hello(&mut plane, 2, "operator-b");

        let aliased = plane.handle(ControlRequest::MailAlias {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: peer,
            name: "pm".into(),
        });
        assert!(matches!(
            aliased.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::MailAliased { .. }
            }
        ));

        let sent = plane.handle(ControlRequest::MailSend {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: cursor,
            to: "pm".into(),
            summary: "via-alias".into(),
            body: String::new(),
        });
        assert!(matches!(
            sent.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::MailSent { depth: 1, .. }
            }
        ));

        // Taken alias refused for another agent.
        let taken = plane.handle(ControlRequest::MailAlias {
            version: PROTOCOL_VERSION,
            request_id: 5,
            client_id: cursor,
            name: "pm".into(),
        });
        assert!(matches!(
            taken.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::MailRefused { .. }
            }
        ));

        // A live session's bound agent id cannot become an alias.
        let created = plane.handle(ControlRequest::CreateSession {
            version: PROTOCOL_VERSION,
            request_id: 6,
            name: "work".into(),
            spawn: spawn(),
            cols: None,
            rows: None,
            agent_id: Some("bound-agent".into()),
            derive_agent_id: false,
            headless: false,
        });
        assert!(matches!(created.body, ControlResponseBody::Ok { .. }));
        let refused = plane.handle(ControlRequest::MailAlias {
            version: PROTOCOL_VERSION,
            request_id: 7,
            client_id: cursor,
            name: "bound-agent".into(),
        });
        assert!(matches!(
            refused.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::MailRefused { .. }
            }
        ));
    }

    #[test]
    fn mail_who_lists_agent_bound_sessions_only() {
        let (mut plane, _, _) = fixture(8);
        let peer = mail_hello(&mut plane, 1, "operator-a");
        plane.handle(ControlRequest::MailAlias {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: peer,
            name: "pm".into(),
        });
        let created = plane.handle(ControlRequest::CreateSession {
            version: PROTOCOL_VERSION,
            request_id: 3,
            name: "work".into(),
            spawn: spawn(),
            cols: None,
            rows: None,
            agent_id: Some("operator-a".into()),
            derive_agent_id: false,
            headless: false,
        });
        assert!(matches!(created.body, ControlResponseBody::Ok { .. }));

        let who = plane.handle(ControlRequest::MailWho {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: peer,
        });
        let ControlResponseBody::Ok {
            response: ControlResponseData::MailPeers { peers },
        } = who.body
        else {
            panic!("expected MailPeers: {who:?}");
        };
        assert_eq!(
            peers.len(),
            1,
            "the agent-less default session is not listed"
        );
        assert_eq!(peers[0].agent_id, "operator-a");
        assert_eq!(peers[0].session, "work");
        assert!(!peers[0].pane_live, "no live runtime in this fixture");
        assert_eq!(peers[0].aliases, vec!["pm"]);
    }

    #[test]
    fn mail_broadcast_reaches_live_agents_except_caller() {
        let (mut plane, _, _) = fixture(8);
        let cursor = mail_hello(&mut plane, 1, "operator-b");
        let peer = mail_hello(&mut plane, 2, "operator-a");
        for (name, agent) in [("work", "operator-b"), ("other", "operator-a")] {
            let created = plane.handle(ControlRequest::CreateSession {
                version: PROTOCOL_VERSION,
                request_id: 3,
                name: name.into(),
                spawn: spawn(),
                cols: None,
                rows: None,
                agent_id: Some(agent.into()),
                derive_agent_id: false,
                headless: false,
            });
            assert!(matches!(created.body, ControlResponseBody::Ok { .. }));
        }
        let broadcast = plane.handle(ControlRequest::MailBroadcast {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: cursor,
            summary: "standup in 5".into(),
            body: String::new(),
        });
        assert!(matches!(
            &broadcast.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::MailBroadcasted {
                    delivered: 1,
                    recipients,
                }
            } if recipients == &vec!["operator-a".to_string()]
        ));
        let inbox = plane.handle(ControlRequest::MailInbox {
            version: PROTOCOL_VERSION,
            request_id: 5,
            client_id: peer,
        });
        assert!(matches!(
            inbox.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::MailDepth { open: 1, held: 0 }
            }
        ));
    }

    fn mail_wait_reply(
        plane: &Arc<Mutex<ControlPlane>>,
        request: &ControlRequest,
        request_id: u64,
        stop: &AtomicBool,
        peer_closed: &dyn Fn() -> bool,
    ) -> ControlResponse {
        match handle_mail_wait(plane, request, request_id, stop, peer_closed) {
            MailWaitFinish::Reply(response) => *response,
            MailWaitFinish::PeerGone => panic!("mail wait ended because the client was gone"),
        }
    }

    #[test]
    fn mail_wait_wakes_on_send_and_times_out_clean() {
        use std::sync::mpsc;
        let (plane, _, _) = fixture(8);
        let plane = Arc::new(Mutex::new(plane));
        let peer = mail_hello(&mut plane.lock().unwrap(), 1, "operator-a");
        let cursor = mail_hello(&mut plane.lock().unwrap(), 2, "operator-b");

        // Timeout path: no mail, short wait. Quiet must not look like an exit.
        let running = AtomicBool::new(false);
        let response = mail_wait_reply(
            &plane,
            &ControlRequest::MailWait {
                version: PROTOCOL_VERSION,
                request_id: 3,
                client_id: peer,
                timeout_ms: 50,
            },
            3,
            &running,
            &|| false,
        );
        assert!(matches!(
            response.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::MailDepth { open: 0, held: 0 }
            }
        ));
        let rendered = format!("{response:?}");
        assert!(!rendered.contains("exited"), "{rendered}");

        // Arrival path: a sender on "another connection" stores and rings.
        let (done_tx, done_rx) = mpsc::channel();
        let waiter_plane = Arc::clone(&plane);
        let waiter = std::thread::spawn(move || {
            let running = AtomicBool::new(false);
            let response = mail_wait_reply(
                &waiter_plane,
                &ControlRequest::MailWait {
                    version: PROTOCOL_VERSION,
                    request_id: 4,
                    client_id: peer,
                    timeout_ms: 30_000,
                },
                4,
                &running,
                &|| false,
            );
            done_tx.send(response).unwrap();
        });
        std::thread::sleep(Duration::from_millis(50));
        {
            let mut guard = plane.lock().unwrap();
            let sent = guard.handle(ControlRequest::MailSend {
                version: PROTOCOL_VERSION,
                request_id: 5,
                client_id: cursor,
                to: "operator-a".into(),
                summary: "wake".into(),
                body: String::new(),
            });
            assert!(matches!(sent.body, ControlResponseBody::Ok { .. }));
        }
        // The client loop rings after the plane lock drops; mirror that.
        // Temporaries in a chained `lock().mail_watch().ring()` live through
        // `ring()`, which inverts waiter order (watch then plane) and deadlocks.
        let watch = plane.lock().unwrap().mail_watch();
        watch.ring();
        let response = done_rx
            .recv_timeout(Duration::from_secs(5))
            .expect("waiter must wake");
        waiter.join().unwrap();
        assert!(matches!(
            response.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::MailDepth { open: 1, .. }
            }
        ));
    }

    #[test]
    fn mail_wait_already_stopping_is_an_exit_not_a_quiet_timeout() {
        let (plane, _, _) = fixture(8);
        let plane = Arc::new(Mutex::new(plane));
        let peer = mail_hello(&mut plane.lock().unwrap(), 1, "operator-a");
        let stop = AtomicBool::new(true);
        let started = Instant::now();
        let response = mail_wait_reply(
            &plane,
            &ControlRequest::MailWait {
                version: PROTOCOL_VERSION,
                request_id: 3,
                client_id: peer,
                timeout_ms: 30_000,
            },
            3,
            &stop,
            &|| false,
        );
        let elapsed = started.elapsed();
        let ControlResponseBody::Error { error } = response.body else {
            panic!("daemon shutdown must not look like quiet mail: {response:?}");
        };
        assert!(
            crate::mail_liveness::is_daemon_exit_report(&error.message),
            "{}",
            error.message
        );
        assert!(
            elapsed < Duration::from_millis(500),
            "shutdown must not wait out the mail timeout ({elapsed:?})"
        );
    }

    #[test]
    fn mail_wait_wakes_when_the_daemon_stops_mid_wait() {
        use std::sync::{mpsc, Barrier};
        let (plane, _, _) = fixture(8);
        let plane = Arc::new(Mutex::new(plane));
        let peer = mail_hello(&mut plane.lock().unwrap(), 1, "operator-a");
        let barrier = Arc::new(Barrier::new(2));
        let hook_barrier = Arc::clone(&barrier);
        let hooked = Arc::new(AtomicBool::new(false));
        let hook_once = Arc::clone(&hooked);
        plane
            .lock()
            .unwrap()
            .mail_watch()
            .set_post_check_hook(Some(std::sync::Arc::new(move || {
                if !hook_once.swap(true, Ordering::AcqRel) {
                    hook_barrier.wait();
                }
            })));
        let stop = Arc::new(AtomicBool::new(false));
        let (done_tx, done_rx) = mpsc::channel();
        let waiter_plane = Arc::clone(&plane);
        let waiter_stop = Arc::clone(&stop);
        let waiter = std::thread::spawn(move || {
            let response = mail_wait_reply(
                &waiter_plane,
                &ControlRequest::MailWait {
                    version: PROTOCOL_VERSION,
                    request_id: 3,
                    client_id: peer,
                    timeout_ms: 2_000,
                },
                3,
                &waiter_stop,
                &|| false,
            );
            done_tx.send(response).unwrap();
        });
        barrier.wait();
        stop.store(true, Ordering::Release);
        plane.lock().unwrap().mail_watch().ring();
        let response = done_rx
            .recv_timeout(Duration::from_secs(2))
            .expect("stopping the daemon must wake a parked mail wait");
        waiter.join().unwrap();
        plane.lock().unwrap().mail_watch().set_post_check_hook(None);
        let ControlResponseBody::Error { error } = response.body else {
            panic!("a daemon that stops mid-wait must not report quiet mail: {response:?}");
        };
        assert!(
            crate::mail_liveness::is_daemon_exit_report(&error.message),
            "{}",
            error.message
        );
    }

    #[test]
    fn mail_wait_returns_when_the_client_is_already_gone() {
        let (plane, _, _) = fixture(8);
        let plane = Arc::new(Mutex::new(plane));
        let peer = mail_hello(&mut plane.lock().unwrap(), 1, "operator-a");
        let stop = AtomicBool::new(false);
        let started = Instant::now();
        let finish = handle_mail_wait(
            &plane,
            &ControlRequest::MailWait {
                version: PROTOCOL_VERSION,
                request_id: 3,
                client_id: peer,
                timeout_ms: 30_000,
            },
            3,
            &stop,
            &|| true,
        );
        assert!(
            matches!(finish, MailWaitFinish::PeerGone),
            "a closed client must not stay parked"
        );
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "a closed client must not wait out the mail timeout"
        );
    }

    #[test]
    fn mail_wait_under_plane_lock_is_a_guard_rail_error() {
        let (mut plane, _, _) = fixture(8);
        let peer = mail_hello(&mut plane, 1, "operator-a");
        let response = plane.handle(ControlRequest::MailWait {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: peer,
            timeout_ms: 10,
        });
        assert_eq!(error_code(&response), ControlErrorCode::Internal);
    }

    #[test]
    fn subscribe_pane_under_plane_lock_is_a_guard_rail_error() {
        let (mut plane, _, pane) = live_fixture("sub");
        let client = register_live_client(&mut plane);
        let response = plane.handle(ControlRequest::SubscribePane {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: client,
            pane_id: pane,
            from_seq: 0,
            timeout_ms: 0,
        });
        assert_eq!(error_code(&response), ControlErrorCode::Internal);
    }

    #[test]
    fn subscribe_pane_catch_up_includes_status_and_marks_done() {
        let (mut plane, _, pane) = live_fixture("sub");
        let client = register_live_client(&mut plane);
        let _ = plane.handle(ControlRequest::SetPaneStatus {
            version: PROTOCOL_VERSION,
            request_id: 2,
            pane_id: pane,
            text: Some("busy".into()),
        });
        let (_, through, frame) = plane
            .subscribe_frame(client, pane, 0, true, false)
            .expect("catch-up");
        let ControlResponseData::PaneSubscribe {
            gap,
            events,
            done,
            through_seq,
            ..
        } = frame
        else {
            panic!("expected PaneSubscribe: {frame:?}");
        };
        assert!(!gap);
        assert!(done);
        assert_eq!(through_seq, through);
        assert!(events.iter().any(|frame| {
            matches!(
                &frame.event,
                crate::pane_log::PaneEvent::Status { text } if text.as_deref() == Some("busy")
            )
        }));
    }

    #[cfg(unix)]
    fn subscribe_output_bytes(events: &[crate::pane_log::PaneLogFrame]) -> Vec<u8> {
        events
            .iter()
            .filter_map(|frame| match &frame.event {
                crate::pane_log::PaneEvent::Output { bytes } => Some(bytes.as_slice()),
                _ => None,
            })
            .flatten()
            .copied()
            .collect()
    }

    #[cfg(unix)]
    #[test]
    fn subscribe_pane_from_seq_receives_exactly_later_output_bytes() {
        let (mut plane, _, pane) = live_fixture("subout");
        let client = register_live_client(&mut plane);
        wait_live_echo(&mut plane, pane, "subout");
        let lease = plane.handle(ControlRequest::AcquireLease {
            version: PROTOCOL_VERSION,
            request_id: 20,
            client_id: client,
            pane_id: pane,
        });
        assert!(matches!(lease.body, ControlResponseBody::Ok { .. }));
        let (_, through, before_frame) = plane
            .subscribe_frame(client, pane, 0, true, false)
            .expect("catch-up before write");
        let before = match &before_frame {
            ControlResponseData::PaneSubscribe { events, .. } => subscribe_output_bytes(events),
            other => panic!("expected PaneSubscribe: {other:?}"),
        };
        let wrote = plane.handle(ControlRequest::WritePane {
            version: PROTOCOL_VERSION,
            request_id: 21,
            client_id: client,
            pane_id: pane,
            data: "pt116-marker\n".into(),
        });
        assert!(matches!(
            wrote.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::WriteQueued { .. }
            }
        ));
        wait_live_echo(&mut plane, pane, "ECHO:pt116-marker");
        let (_, _, after_all_frame) = plane
            .subscribe_frame(client, pane, 0, true, false)
            .expect("full log after write");
        let after_all = match &after_all_frame {
            ControlResponseData::PaneSubscribe { events, .. } => subscribe_output_bytes(events),
            other => panic!("expected PaneSubscribe: {other:?}"),
        };
        let (_, _, later_frame) = plane
            .subscribe_frame(client, pane, through, true, false)
            .expect("catch-up from seq N");
        let later = match &later_frame {
            ControlResponseData::PaneSubscribe { events, .. } => subscribe_output_bytes(events),
            other => panic!("expected PaneSubscribe: {other:?}"),
        };
        assert!(
            after_all.starts_with(&before),
            "log must keep earlier bytes: before={} after={}",
            before.len(),
            after_all.len()
        );
        assert_eq!(
            later,
            after_all[before.len()..],
            "subscriber from seq {through} must receive exactly the Output bytes appended after N"
        );
        assert!(
            later
                .windows(b"ECHO:pt116-marker".len())
                .any(|w| w == b"ECHO:pt116-marker"),
            "later bytes must include the post-N write: {later:?}"
        );
        assert!(!later.is_empty(), "post-N Output must not be empty");
    }

    #[cfg(unix)]
    #[test]
    fn subscribe_pane_reconnect_from_seq_receives_output_exactly_once() {
        let (mut plane, _, pane) = live_fixture("subre");
        let client = register_live_client(&mut plane);
        wait_live_echo(&mut plane, pane, "subre");
        let lease = plane.handle(ControlRequest::AcquireLease {
            version: PROTOCOL_VERSION,
            request_id: 20,
            client_id: client,
            pane_id: pane,
        });
        assert!(matches!(lease.body, ControlResponseBody::Ok { .. }));
        let (_, through, _) = plane
            .subscribe_frame(client, pane, 0, true, false)
            .expect("seed");
        let wrote = plane.handle(ControlRequest::WritePane {
            version: PROTOCOL_VERSION,
            request_id: 21,
            client_id: client,
            pane_id: pane,
            data: "pt113-once\n".into(),
        });
        assert!(matches!(wrote.body, ControlResponseBody::Ok { .. }));
        wait_live_echo(&mut plane, pane, "ECHO:pt113-once");
        let (_, _, first) = plane
            .subscribe_frame(client, pane, through, true, false)
            .expect("after disconnect window");
        let once = match &first {
            ControlResponseData::PaneSubscribe { events, .. } => subscribe_output_bytes(events),
            other => panic!("expected PaneSubscribe: {other:?}"),
        };
        let marker = b"ECHO:pt113-once";
        let hits = once.windows(marker.len()).filter(|w| *w == marker).count();
        assert_eq!(
            hits, 1,
            "catch-up after disconnect must deliver the write once: {once:?}"
        );
        let (_, _, again) = plane
            .subscribe_frame(client, pane, through, true, false)
            .expect("second catch-up");
        let again_bytes = match &again {
            ControlResponseData::PaneSubscribe { events, .. } => subscribe_output_bytes(events),
            other => panic!("expected PaneSubscribe: {other:?}"),
        };
        assert_eq!(
            again_bytes, once,
            "replay from the same seq must be identical"
        );
    }

    #[test]
    fn subscribe_pane_waits_for_status_then_idles_done() {
        use std::io::BufRead;
        let (mut plane, _, pane) = live_fixture("subw");
        let client = register_live_client(&mut plane);
        let (_, through, _) = plane
            .subscribe_frame(client, pane, 0, true, false)
            .expect("seed catch-up");
        let plane = Arc::new(Mutex::new(plane));
        let (reader, mut writer) = UnixStream::pair().unwrap();
        reader
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        writer
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let req = ControlRequest::SubscribePane {
            version: PROTOCOL_VERSION,
            request_id: 9,
            client_id: client,
            pane_id: pane,
            from_seq: through,
            timeout_ms: 2_000,
        };
        let waiter_plane = Arc::clone(&plane);
        let waiter_stop = Arc::clone(&stop);
        let waiter = std::thread::spawn(move || {
            handle_subscribe_pane(&waiter_plane, &req, 9, &waiter_stop, &mut writer)
        });
        std::thread::sleep(Duration::from_millis(50));
        {
            let mut guard = plane.lock().unwrap();
            let set = guard.handle(ControlRequest::SetPaneStatus {
                version: PROTOCOL_VERSION,
                request_id: 10,
                pane_id: pane,
                text: Some("go".into()),
            });
            assert!(matches!(set.body, ControlResponseBody::Ok { .. }));
        }
        // Drop the plane guard before ringing: waiters hold the watch lock
        // then take the plane (PaneLogWatch). A chained
        // `lock().pane_log_watch().ring_pending()` keeps the guard live.
        let watch = plane.lock().unwrap().pane_log_watch();
        watch.ring_pending();
        let mut buf = String::new();
        let mut r = BufReader::new(reader);
        r.read_line(&mut buf).expect("first frame");
        let first: ControlResponse = serde_json::from_str(buf.trim()).unwrap();
        let ControlResponseBody::Ok {
            response: ControlResponseData::PaneSubscribe { events, done, .. },
        } = first.body
        else {
            panic!("first frame: {first:?}");
        };
        assert!(!done);
        assert!(events.iter().any(|frame| {
            matches!(
                &frame.event,
                crate::pane_log::PaneEvent::Status { text } if text.as_deref() == Some("go")
            )
        }));
        buf.clear();
        r.read_line(&mut buf).expect("done frame");
        let last: ControlResponse = serde_json::from_str(buf.trim()).unwrap();
        assert!(matches!(
            last.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::PaneSubscribe { done: true, .. }
            }
        ));
        waiter.join().unwrap().unwrap();
    }

    #[test]
    fn subscribe_pane_stop_cancels_wait() {
        let (mut plane, _, pane) = live_fixture("substop");
        let client = register_live_client(&mut plane);
        let (_, through, _) = plane
            .subscribe_frame(client, pane, 0, true, false)
            .expect("seed catch-up");
        let plane = Arc::new(Mutex::new(plane));
        let (reader, mut writer) = UnixStream::pair().unwrap();
        reader
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let stop = Arc::new(AtomicBool::new(false));
        let req = ControlRequest::SubscribePane {
            version: PROTOCOL_VERSION,
            request_id: 9,
            client_id: client,
            pane_id: pane,
            from_seq: through,
            timeout_ms: 30_000,
        };
        let waiter_plane = Arc::clone(&plane);
        let waiter_stop = Arc::clone(&stop);
        let started = Instant::now();
        let waiter = std::thread::spawn(move || {
            handle_subscribe_pane(&waiter_plane, &req, 9, &waiter_stop, &mut writer)
        });
        std::thread::sleep(Duration::from_millis(50));
        stop.store(true, Ordering::Release);
        // Drop the plane guard before ringing. Chaining
        // `lock().pane_log_watch().ring()` inverts waiter order and deadlocks.
        let watch = plane.lock().unwrap().pane_log_watch();
        watch.ring();
        waiter.join().unwrap().unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "stop must cancel SubscribePane wait"
        );
        drop(reader);
    }

    #[test]
    fn subscribe_pane_socket_rejects_zero_request_id_and_wrong_version() {
        let (plane, _, pane) = live_fixture("subbad");
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let mut stream = UnixStream::connect(server.path()).unwrap();
        let client = registered_client(request(
            &mut stream,
            &ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        ));
        let zero = request(
            &mut stream,
            &ControlRequest::SubscribePane {
                version: PROTOCOL_VERSION,
                request_id: 0,
                client_id: client,
                pane_id: pane,
                from_seq: 0,
                timeout_ms: 0,
            },
        );
        assert_eq!(error_code(&zero), ControlErrorCode::InvalidRequest);
        let wrong = request(
            &mut stream,
            &ControlRequest::SubscribePane {
                version: PROTOCOL_VERSION + 1,
                request_id: 2,
                client_id: client,
                pane_id: pane,
                from_seq: 0,
                timeout_ms: 0,
            },
        );
        assert_eq!(error_code(&wrong), ControlErrorCode::IncompatibleVersion);
        let reuse = request(
            &mut stream,
            &ControlRequest::SubscribePane {
                version: PROTOCOL_VERSION,
                request_id: 2,
                client_id: client,
                pane_id: pane,
                from_seq: 0,
                timeout_ms: 0,
            },
        );
        assert_eq!(error_code(&reuse), ControlErrorCode::StaleRequestId);
        let next = request(
            &mut stream,
            &ControlRequest::SubscribePane {
                version: PROTOCOL_VERSION,
                request_id: 3,
                client_id: client,
                pane_id: pane,
                from_seq: 0,
                timeout_ms: 0,
            },
        );
        assert!(matches!(next.body, ControlResponseBody::Ok { .. }));
        drop(server);
    }

    #[test]
    fn subscribe_pane_socket_disconnect_releases_lease() {
        use std::io::BufRead;
        let (plane, _, pane) = live_fixture("subdisc");
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let mut holder = UnixStream::connect(server.path()).unwrap();
        let holder_id = registered_client(request(
            &mut holder,
            &ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        ));
        let acquired = request(
            &mut holder,
            &ControlRequest::AcquireLease {
                version: PROTOCOL_VERSION,
                request_id: 2,
                client_id: holder_id,
                pane_id: pane,
            },
        );
        assert!(matches!(acquired.body, ControlResponseBody::Ok { .. }));
        serde_json::to_writer(
            &mut holder,
            &ControlRequest::SubscribePane {
                version: PROTOCOL_VERSION,
                request_id: 3,
                client_id: holder_id,
                pane_id: pane,
                from_seq: 0,
                timeout_ms: 30_000,
            },
        )
        .unwrap();
        holder.write_all(b"\n").unwrap();
        holder.flush().unwrap();
        holder
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut line = String::new();
        BufReader::new(holder.try_clone().unwrap())
            .read_line(&mut line)
            .expect("catch-up frame");
        let _ = holder.shutdown(std::net::Shutdown::Both);
        drop(holder);

        let mut other = UnixStream::connect(server.path()).unwrap();
        let other_id = registered_client(request(
            &mut other,
            &ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        ));
        let started = Instant::now();
        let mut leased = false;
        let mut req_id = 2u64;
        while started.elapsed() < Duration::from_secs(3) {
            let response = request(
                &mut other,
                &ControlRequest::AcquireLease {
                    version: PROTOCOL_VERSION,
                    request_id: req_id,
                    client_id: other_id,
                    pane_id: pane,
                },
            );
            req_id += 1;
            if matches!(response.body, ControlResponseBody::Ok { .. }) {
                leased = true;
                break;
            }
            std::thread::sleep(Duration::from_millis(50));
        }
        assert!(
            leased,
            "disconnect must unblock SubscribePane and drop the lease"
        );
        drop(server);
    }

    #[test]
    fn subscribe_pane_socket_pane_close_sends_done() {
        use std::io::BufRead;
        let (plane, window, pane) = live_fixture("subclose");
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let mut control = UnixStream::connect(server.path()).unwrap();
        let _controller = registered_client(request(
            &mut control,
            &ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        ));
        let _ = request(
            &mut control,
            &ControlRequest::Snapshot {
                version: PROTOCOL_VERSION,
                request_id: 2,
            },
        );
        let split = request(
            &mut control,
            &ControlRequest::Split {
                version: PROTOCOL_VERSION,
                request_id: 3,
                window_id: window,
                target_pane_id: pane,
                axis: AxisWire::Horizontal,
                ratio: 0.5,
                spawn: live_shell_spawn("subclose2"),
                client_id: None,
            },
        );
        assert!(matches!(split.body, ControlResponseBody::Ok { .. }));
        let snapshot = request(
            &mut control,
            &ControlRequest::Snapshot {
                version: PROTOCOL_VERSION,
                request_id: 4,
            },
        );
        let new_pane = match snapshot.body {
            ControlResponseBody::Ok {
                response: ControlResponseData::Snapshot { snapshot },
            } => {
                snapshot.sessions[0].windows[0]
                    .panes
                    .iter()
                    .find(|candidate| candidate.id != pane)
                    .unwrap()
                    .id
            }
            other => panic!("expected snapshot, got {other:?}"),
        };

        let mut waiter = UnixStream::connect(server.path()).unwrap();
        let waiter_id = registered_client(request(
            &mut waiter,
            &ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        ));
        serde_json::to_writer(
            &mut waiter,
            &ControlRequest::SubscribePane {
                version: PROTOCOL_VERSION,
                request_id: 2,
                client_id: waiter_id,
                pane_id: new_pane,
                from_seq: 0,
                timeout_ms: 5_000,
            },
        )
        .unwrap();
        waiter.write_all(b"\n").unwrap();
        waiter.flush().unwrap();
        waiter
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let mut reader = BufReader::new(waiter.try_clone().unwrap());
        let mut line = String::new();
        reader.read_line(&mut line).expect("catch-up");
        let first: ControlResponse = serde_json::from_str(line.trim()).unwrap();
        assert!(matches!(
            first.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::PaneSubscribe { done: false, .. }
            }
        ));

        let closed = request(
            &mut control,
            &ControlRequest::Close {
                version: PROTOCOL_VERSION,
                request_id: 5,
                window_id: window,
                pane_id: new_pane,
                prior_focus_id: pane,
                client_id: None,
            },
        );
        assert!(matches!(closed.body, ControlResponseBody::Ok { .. }));

        line.clear();
        reader.read_line(&mut line).expect("terminal frame");
        let last: ControlResponse = serde_json::from_str(line.trim()).unwrap();
        match last.body {
            ControlResponseBody::Ok {
                response: ControlResponseData::PaneSubscribe { done, events, .. },
            } => {
                assert!(done);
                assert!(events.is_empty());
            }
            other => panic!("expected done PaneSubscribe, got {other:?}"),
        }
        drop(server);
    }

    #[test]
    fn subscribe_pane_socket_gap_snapshot_is_terminal() {
        let (mut plane, _, pane) = live_fixture("subgap");
        plane.shrink_pane_log_for_test(pane, 48);
        let client = register_live_client(&mut plane);
        for i in 0..12 {
            let set = plane.handle(ControlRequest::SetPaneStatus {
                version: PROTOCOL_VERSION,
                request_id: 10 + i,
                pane_id: pane,
                text: Some(format!("status-{i}-xxxxxxxx")),
            });
            assert!(matches!(set.body, ControlResponseBody::Ok { .. }));
        }
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let mut stream = UnixStream::connect(server.path()).unwrap();
        let socket_client = registered_client(request(
            &mut stream,
            &ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        ));
        let response = request(
            &mut stream,
            &ControlRequest::SubscribePane {
                version: PROTOCOL_VERSION,
                request_id: 2,
                client_id: socket_client,
                pane_id: pane,
                from_seq: 0,
                timeout_ms: 0,
            },
        );
        match response.body {
            ControlResponseBody::Ok {
                response:
                    ControlResponseData::PaneSubscribe {
                        gap,
                        done,
                        snapshot,
                        events,
                        ..
                    },
            } => {
                assert!(gap, "from_seq 0 after wrap must be a gap");
                assert!(done);
                assert!(snapshot.is_some());
                assert!(events.is_empty());
            }
            other => panic!("expected gap PaneSubscribe, got {other:?}"),
        }
        drop(server);
        let _ = client;
    }

    #[test]
    fn mail_wait_served_over_socket_wakes_on_send() {
        let (plane, _, _) = fixture(8);
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let mut waiter_stream = UnixStream::connect(server.path()).unwrap();
        let mut sender_stream = UnixStream::connect(server.path()).unwrap();

        let peer = registered_client(request(
            &mut waiter_stream,
            &ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        ));
        let cursor = registered_client(request(
            &mut sender_stream,
            &ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        ));
        for (stream, client, agent) in [
            (&mut waiter_stream, peer, "operator-a"),
            (&mut sender_stream, cursor, "operator-b"),
        ] {
            let seated = request(
                stream,
                &ControlRequest::MailHello {
                    version: PROTOCOL_VERSION,
                    request_id: 2,
                    client_id: client,
                    agent: agent.into(),
                },
            );
            assert!(matches!(
                seated.body,
                ControlResponseBody::Ok {
                    response: ControlResponseData::MailSeated { .. }
                }
            ));
        }

        let waiter = std::thread::spawn(move || {
            request(
                &mut waiter_stream,
                &ControlRequest::MailWait {
                    version: PROTOCOL_VERSION,
                    request_id: 3,
                    client_id: peer,
                    timeout_ms: 30_000,
                },
            )
        });
        std::thread::sleep(Duration::from_millis(100));
        let sent = request(
            &mut sender_stream,
            &ControlRequest::MailSend {
                version: PROTOCOL_VERSION,
                request_id: 3,
                client_id: cursor,
                to: "operator-a".into(),
                summary: "over the socket".into(),
                body: String::new(),
            },
        );
        assert!(matches!(sent.body, ControlResponseBody::Ok { .. }));
        let started = Instant::now();
        let response = waiter.join().unwrap();
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "socket wait must wake on send, not run to timeout"
        );
        assert!(matches!(
            response.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::MailDepth { open: 1, .. }
            }
        ));
        drop(server);
    }

    #[test]
    fn disconnect_drops_agent_binding() {
        let (mut plane, _, _) = fixture(8);
        let peer = mail_hello(&mut plane, 1, "operator-a");
        let cursor = mail_hello(&mut plane, 2, "operator-b");
        let _ = plane.handle(ControlRequest::DisconnectClient {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: peer,
        });
        let refused = plane.handle(ControlRequest::MailInbox {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: peer,
        });
        assert_eq!(error_code(&refused), ControlErrorCode::StaleId);
        // A fresh connection can still claim operator-a's held mail (recovery).
        let _ = plane.handle(ControlRequest::MailSend {
            version: PROTOCOL_VERSION,
            request_id: 5,
            client_id: cursor,
            to: "operator-a".into(),
            summary: "durable".into(),
            body: String::new(),
        });
        let peer2 = mail_hello(&mut plane, 6, "operator-a");
        let claimed = plane.handle(ControlRequest::MailClaim {
            version: PROTOCOL_VERSION,
            request_id: 7,
            client_id: peer2,
        });
        assert!(matches!(
            &claimed.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::MailLetters { letters }
            } if letters.len() == 1 && letters[0].summary == "durable"
        ));
    }

    #[test]
    fn doorbell_arms_mail_attention_on_send() {
        let (mut plane, _, _) = fixture(8);
        let cursor = mail_hello(&mut plane, 1, "operator-b");
        let _peer = mail_hello(&mut plane, 2, "operator-a");
        let created = plane.handle(ControlRequest::CreateSession {
            version: PROTOCOL_VERSION,
            request_id: 3,
            name: "work".into(),
            spawn: spawn(),
            cols: None,
            rows: None,
            agent_id: Some("operator-a".into()),
            derive_agent_id: false,
            headless: false,
        });
        let (_, _, peer_pane) = session_ids(&created);

        let sent = plane.handle(ControlRequest::MailSend {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: cursor,
            to: "operator-a".into(),
            summary: "ring".into(),
            body: String::new(),
        });
        assert!(matches!(sent.body, ControlResponseBody::Ok { .. }));

        let attention = plane
            .mail_attention
            .get(&peer_pane)
            .expect("doorbell must arm attention on the recipient pane");
        assert_eq!(attention.cell, MAIL_ATTENTION_CELL);
        assert_eq!(attention.depth, 1);
        assert_eq!(attention.queue_rev, 1);
        assert!(matches!(
            mail_events(&plane, 0).last(),
            Some(Event::MailAttentionChanged {
                pane_id,
                depth: 1,
                ..
            }) if *pane_id == peer_pane
        ));
    }

    #[test]
    fn doorbell_skips_unknown_agents_mail_queues() {
        let (mut plane, _, _) = fixture(8);
        let cursor = mail_hello(&mut plane, 1, "operator-b");
        let sent = plane.handle(ControlRequest::MailSend {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: cursor,
            to: "offline-agent".into(),
            summary: "queued".into(),
            body: String::new(),
        });
        assert!(matches!(
            sent.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::MailSent { depth: 1, .. }
            }
        ));
        assert!(
            plane.mail_attention.is_empty(),
            "no session, no doorbell — the letter queues silently"
        );
    }

    #[test]
    fn doorbell_attention_follows_claim_release_depth() {
        let (mut plane, _, _) = fixture(8);
        let cursor = mail_hello(&mut plane, 1, "operator-b");
        let peer = mail_hello(&mut plane, 2, "operator-a");
        let created = plane.handle(ControlRequest::CreateSession {
            version: PROTOCOL_VERSION,
            request_id: 3,
            name: "work".into(),
            spawn: spawn(),
            cols: None,
            rows: None,
            agent_id: Some("operator-a".into()),
            derive_agent_id: false,
            headless: false,
        });
        let (_, _, peer_pane) = session_ids(&created);

        let sent = plane.handle(ControlRequest::MailSend {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: cursor,
            to: "operator-a".into(),
            summary: "ring".into(),
            body: String::new(),
        });
        let ControlResponseBody::Ok {
            response: ControlResponseData::MailSent { id, .. },
        } = sent.body
        else {
            panic!("expected MailSent: {sent:?}");
        };
        assert_eq!(plane.mail_attention[&peer_pane].depth, 1);

        // Claim reads everything open: the indicator clears.
        let _ = plane.handle(ControlRequest::MailClaim {
            version: PROTOCOL_VERSION,
            request_id: 5,
            client_id: peer,
        });
        assert!(
            !plane.mail_attention.contains_key(&peer_pane),
            "claim with nothing left open must clear the indicator"
        );

        // Release re-queues: the indicator re-lights without injecting.
        let _ = plane.handle(ControlRequest::MailRelease {
            version: PROTOCOL_VERSION,
            request_id: 6,
            client_id: peer,
            ids: vec![id],
        });
        let attention = plane
            .mail_attention
            .get(&peer_pane)
            .expect("release must re-arm the indicator");
        assert_eq!(attention.depth, 1);
        assert_eq!(attention.wake, None, "refresh never re-arms the wake");
        assert_eq!(
            attention.queue_rev, 3,
            "rev moves monotonically per refresh"
        );
    }

    #[test]
    fn doorbell_broadcast_rings_each_live_recipient() {
        let (mut plane, _, _) = fixture(8);
        let cursor = mail_hello(&mut plane, 1, "operator-b");
        let _peer = mail_hello(&mut plane, 2, "operator-a");
        for (name, agent) in [("work", "operator-b"), ("other", "operator-a")] {
            let created = plane.handle(ControlRequest::CreateSession {
                version: PROTOCOL_VERSION,
                request_id: 3,
                name: name.into(),
                spawn: spawn(),
                cols: None,
                rows: None,
                agent_id: Some(agent.into()),
                derive_agent_id: false,
                headless: false,
            });
            assert!(matches!(created.body, ControlResponseBody::Ok { .. }));
        }
        let broadcast = plane.handle(ControlRequest::MailBroadcast {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: cursor,
            summary: "standup".into(),
            body: String::new(),
        });
        assert!(matches!(broadcast.body, ControlResponseBody::Ok { .. }));
        // Only operator-a's pane lights: the caller's own agent is excluded.
        assert_eq!(plane.mail_attention.len(), 1);
        let attention = plane.mail_attention.values().next().unwrap();
        assert_eq!(attention.cell, MAIL_ATTENTION_CELL);
        assert_eq!(attention.depth, 1);
    }

    #[test]
    fn doorbell_injects_pmux_token_into_live_pane() {
        // 10 bytes = "PMUX_MAIL\r" — the child consumes exactly the
        // doorbell payload, then prints WOKE.
        let (mut plane, pane) = live_inject_fixture(
            "printf 'READY\\n'; dd bs=1 count=10 of=/dev/null 2>/dev/null; printf 'WOKE\\n'; exec sleep 999",
        );
        let session = plane.snapshot().unwrap().sessions[0].id;
        let session = session_id(session).unwrap();
        plane
            .domain
            .set_agent_id(session, Some("operator-a".into()))
            .unwrap();
        let cursor = mail_hello(&mut plane, 1, "operator-b");
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        quiet_unattended(&mut plane, pane);

        let sent = plane.handle(ControlRequest::MailSend {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: cursor,
            to: "operator-a".into(),
            summary: "ring".into(),
            body: String::new(),
        });
        assert!(matches!(sent.body, ControlResponseBody::Ok { .. }));
        let attention = plane
            .mail_attention
            .get(&pane)
            .expect("doorbell must arm attention");
        assert_eq!(attention.cell, MAIL_ATTENTION_CELL);
        assert_eq!(
            plane.mail_inject_writes(pane),
            1,
            "in-process doorbell must inject without any external caller"
        );

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut saw_woke = false;
        while Instant::now() < deadline {
            plane.drain_for_test();
            if plane
                .live
                .as_ref()
                .and_then(|live| live.content(pane))
                .is_some_and(|content| content.lines.join("\n").contains("WOKE"))
            {
                saw_woke = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(
            saw_woke,
            "child should consume the PMUX_MAIL doorbell payload"
        );
    }

    #[test]
    fn doorbell_inject_completes_under_10ms() {
        // (1b.3): in-process send → PMUX_MAIL write is
        // synchronous inside MailSend. The external watcher path worst
        // case was ~15s (death-watch). After the quiet stamp,
        // this call must finish in under 10ms. Busy-defer is a
        // different case (dogfood); this is the happy path.
        let (mut plane, pane) = live_inject_fixture(
            "printf 'READY\\n'; dd bs=1 count=10 of=/dev/null 2>/dev/null; exec sleep 999",
        );
        let session = plane.snapshot().unwrap().sessions[0].id;
        let session = session_id(session).unwrap();
        plane
            .domain
            .set_agent_id(session, Some("operator-a".into()))
            .unwrap();
        let cursor = mail_hello(&mut plane, 1, "operator-b");
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        quiet_unattended(&mut plane, pane);

        // Warm the store + inject path so the timed send is not the
        // first SQLite write or PTY setup.
        let warmup = plane.handle(ControlRequest::MailSend {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: cursor,
            to: "operator-a".into(),
            summary: "warmup".into(),
            body: String::new(),
        });
        assert!(matches!(warmup.body, ControlResponseBody::Ok { .. }));
        assert_eq!(plane.mail_inject_writes(pane), 1);
        quiet_unattended(&mut plane, pane);

        let started = Instant::now();
        let sent = plane.handle(ControlRequest::MailSend {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: cursor,
            to: "operator-a".into(),
            summary: "latency".into(),
            body: String::new(),
        });
        let elapsed = started.elapsed();
        assert!(matches!(sent.body, ControlResponseBody::Ok { .. }));
        assert_eq!(
            plane.mail_inject_writes(pane),
            2,
            "in-process path must inject during MailSend"
        );
        // Debug builds plus SQLite plus a PTY write miss 10ms on a
        // loaded host. The product bar is <10ms vs ~15s external
        // death-watch; 50ms still proves the in-process path.
        let budget = test_time_budget(Duration::from_millis(if cfg!(debug_assertions) {
            50
        } else {
            10
        }));
        assert!(
            elapsed < budget,
            "send → inject must be <{budget:?}, was {elapsed:?} (external doorbell worst case ~15s)"
        );
    }

    #[test]
    fn create_session_rearms_mail_queued_while_session_gone() {
        let (mut plane, _) = live_inject_fixture("exec sleep 999");
        let sender = mail_hello(&mut plane, 1, "operator-b");
        let created = plane.handle(ControlRequest::CreateSession {
            version: PROTOCOL_VERSION,
            request_id: 2,
            name: "seat".into(),
            spawn: sh_c("exec sleep 999"),
            cols: None,
            rows: None,
            agent_id: Some("operator-a".into()),
            derive_agent_id: false,
            headless: false,
        });
        let (session, _, gone_pane) = session_ids(&created);
        let destroyed = plane.handle(ControlRequest::DestroySession {
            version: PROTOCOL_VERSION,
            request_id: 3,
            session_id: session,
        });
        assert!(matches!(destroyed.body, ControlResponseBody::Ok { .. }));

        let sent = plane.handle(ControlRequest::MailSend {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: sender,
            to: "operator-a".into(),
            summary: "queued while gone".into(),
            body: "rearm after recreate".into(),
        });
        assert!(matches!(
            sent.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::MailSent { depth: 1, .. }
            }
        ));
        assert!(
            !plane.mail_attention.contains_key(&gone_pane),
            "destroyed pane must not keep attention"
        );

        let recreated = plane.handle(ControlRequest::CreateSession {
            version: PROTOCOL_VERSION,
            request_id: 5,
            name: "seat".into(),
            spawn: sh_c(
                "printf 'READY\\n'; dd bs=1 count=10 of=/dev/null 2>/dev/null; printf 'WOKE\\n'; exec sleep 999",
            ),
            cols: None,
            rows: None,
            agent_id: Some("operator-a".into()),
            derive_agent_id: false,
            headless: false,
        });
        let (_, _, pane) = session_ids(&recreated);
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        quiet_unattended(&mut plane, pane);
        plane.retry_mail_nudges();

        let attention = plane
            .mail_attention
            .get(&pane)
            .expect("recreate must re-arm attention for queued mail");
        assert_eq!(attention.cell, MAIL_ATTENTION_CELL);
        assert_eq!(attention.depth, 1);
        assert!(
            plane.mail_inject_writes(pane) >= 1,
            "recreate must inject PMUX_MAIL for mail queued while gone"
        );

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut saw_woke = false;
        while Instant::now() < deadline {
            plane.drain_for_test();
            if plane
                .live
                .as_ref()
                .and_then(|live| live.content(pane))
                .is_some_and(|content| content.lines.join("\n").contains("WOKE"))
            {
                saw_woke = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(saw_woke, "recreated child must consume PMUX_MAIL");
    }

    #[test]
    fn shutdown_server_round_trip_rejects_unregistered_client() {
        let (mut plane, _, _) = fixture(8);
        let wire = ControlRequest::ShutdownServer {
            version: PROTOCOL_VERSION,
            request_id: 7,
            client_id: 3,
        };
        let encoded = serde_json::to_string(&wire).unwrap();
        assert!(encoded.contains("\"type\":\"shutdown_server\""));
        let decoded: ControlRequest = serde_json::from_str(&encoded).unwrap();
        assert_eq!(decoded, wire);

        let rejected = plane.handle(ControlRequest::ShutdownServer {
            version: PROTOCOL_VERSION,
            request_id: 1,
            client_id: 3,
        });
        assert_eq!(error_code(&rejected), ControlErrorCode::StaleId);

        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 2,
        }));

        let registered = plane.sequence();
        let accepted = plane.handle(ControlRequest::ShutdownServer {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: client,
        });
        assert!(matches!(
            accepted.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::ShutdownAccepted
            }
        ));
        assert_eq!(
            plane.sequence(),
            registered,
            "shutdown must not emit an event"
        );
    }

    #[test]
    fn idle_shutdown_fences_session_creation_and_rejects_live_sessions() {
        let (mut plane, _, _) = fixture(8);
        let client_id = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let request = ControlRequest::ShutdownIdle {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id,
        };
        assert_eq!(
            error_code(&plane.handle(request.clone())),
            ControlErrorCode::InvalidRequest
        );
        let session_id = plane.domain.sessions().next().unwrap().id.get();
        plane.destroy_session(session_id).unwrap();
        assert!(matches!(
            plane.handle(request).body,
            ControlResponseBody::Ok {
                response: ControlResponseData::ShutdownAccepted
            }
        ));
        // Every later control operation is fenced while the reply is flushed.
        assert_eq!(
            error_code(&plane.handle(ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 3,
            })),
            ControlErrorCode::InvalidRequest
        );
        assert!(plane.domain.sessions().next().is_none());
    }

    #[test]
    fn covered_shutdown_stops_only_the_saved_sessions_and_panes() {
        let (mut plane, _, _) = fixture(8);
        let client_id = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let (sessions, panes) = plane.live_session_and_pane_ids();
        assert!(!sessions.is_empty() && !panes.is_empty());
        let covering = |request_id, session_ids: &BTreeSet<u64>, pane_ids: &BTreeSet<u64>| {
            ControlRequest::ShutdownCovered {
                version: PROTOCOL_VERSION,
                request_id,
                client_id,
                session_ids: session_ids.iter().copied().collect(),
                pane_ids: pane_ids.iter().copied().collect(),
            }
        };
        // A session another client made after the save is not covered.
        let session_id = plane.domain.sessions().next().unwrap().id.get();
        let mut more_sessions = sessions.clone();
        more_sessions.insert(session_id + 1000);
        let mut fewer_sessions = sessions.clone();
        fewer_sessions.remove(&session_id);
        let mut fewer_panes = panes.clone();
        fewer_panes.pop_last();
        for (request_id, saved_sessions, saved_panes) in [
            (2, &fewer_sessions, &panes),
            (3, &more_sessions, &panes),
            (4, &sessions, &fewer_panes),
        ] {
            assert_eq!(
                error_code(&plane.handle(covering(request_id, saved_sessions, saved_panes))),
                ControlErrorCode::InvalidRequest,
                "saved {saved_sessions:?} / {saved_panes:?} against live {sessions:?} / {panes:?}"
            );
        }
        // A refused stop changes nothing: the server keeps taking requests.
        assert!(matches!(
            plane.handle(covering(5, &sessions, &panes)).body,
            ControlResponseBody::Ok {
                response: ControlResponseData::ShutdownAccepted
            }
        ));
        // Accepted: every later control operation is fenced.
        assert_eq!(
            error_code(&plane.handle(ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 6,
            })),
            ControlErrorCode::InvalidRequest
        );
    }

    #[test]
    fn phase2b_shutdown_server_is_accepted_then_server_exits_cleanly() {
        let (plane, _, _) = fixture(8);
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let mut stream = UnixStream::connect(server.path()).unwrap();
        let client = registered_client(request(
            &mut stream,
            &ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        ));
        let started = Instant::now();
        let accepted = request(
            &mut stream,
            &ControlRequest::ShutdownServer {
                version: PROTOCOL_VERSION,
                request_id: 2,
                client_id: client,
            },
        );
        assert!(
            matches!(
                accepted.body,
                ControlResponseBody::Ok {
                    response: ControlResponseData::ShutdownAccepted
                }
            ),
            "ShutdownAccepted must be flushed before teardown: {accepted:?}"
        );
        server.wait_shutdown();
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "shutdown signal must be observable after the response is written"
        );
        drop(server);
        assert!(!path.exists(), "server Drop must remove the owned socket");
    }

    /// An accepted shutdown (or live update) has already committed the plane,
    /// so the server must stop even when the caller is gone and the
    /// acknowledgement cannot be written.
    #[test]
    fn an_accepted_shutdown_proceeds_when_the_acknowledgement_cannot_be_written() {
        let gate = ShutdownGate {
            flag: Mutex::new(false),
            cvar: Condvar::new(),
        };
        let broken = || Err(io::Error::from(io::ErrorKind::BrokenPipe));
        assert!(after_reply(broken(), true, &gate).is_err());
        assert!(
            *gate.flag.lock().unwrap(),
            "the server was not told to stop"
        );

        let quiet = ShutdownGate {
            flag: Mutex::new(false),
            cvar: Condvar::new(),
        };
        assert!(after_reply(broken(), false, &quiet).is_err());
        assert!(
            !*quiet.flag.lock().unwrap(),
            "an ordinary reply stopped the server"
        );
        assert!(!after_reply(Ok(()), false, &quiet).unwrap());
        assert!(after_reply(Ok(()), true, &quiet).unwrap());
    }

    #[test]
    fn snapshot_mutations_and_events_are_ordered() {
        let (plane, window, first) = fixture(8);
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let mut stream = UnixStream::connect(server.path()).unwrap();

        let snapshot = request(
            &mut stream,
            &ControlRequest::Snapshot {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        );
        match snapshot.body {
            ControlResponseBody::Ok {
                response: ControlResponseData::Snapshot { snapshot },
            } => {
                assert_eq!(snapshot.sequence, 0);
                assert_eq!(snapshot.sessions[0].windows[0].panes[0].id, first);
                assert_eq!(snapshot.sessions[0].windows[0].panes[0].geometry.cols, 80);
            }
            other => panic!("unexpected snapshot response: {other:?}"),
        }

        let split = request(
            &mut stream,
            &ControlRequest::Split {
                version: PROTOCOL_VERSION,
                request_id: 2,
                window_id: window,
                target_pane_id: first,
                axis: AxisWire::Horizontal,
                ratio: 0.25,
                spawn: spawn(),
                client_id: None,
            },
        );
        assert_eq!(mutation_sequence(&split), 1);
        let resize = request(
            &mut stream,
            &ControlRequest::Resize {
                version: PROTOCOL_VERSION,
                request_id: 3,
                window_id: window,
                cols: 100,
                rows: 30,
                cell_width_px: None,
                cell_height_px: None,
                fit: false,
                host: false,
                client_id: None,
            },
        );
        assert_eq!(mutation_sequence(&resize), 2);
        let focus = request(
            &mut stream,
            &ControlRequest::SuggestFocus {
                version: PROTOCOL_VERSION,
                request_id: 4,
                window_id: window,
                pane_id: first,
                reason: None,
            },
        );
        assert_eq!(mutation_sequence(&focus), 3);
        let events = request(
            &mut stream,
            &ControlRequest::Events {
                version: PROTOCOL_VERSION,
                request_id: 5,
                after_sequence: 0,
                limit: None,
            },
        );
        match events.body {
            ControlResponseBody::Ok {
                response: ControlResponseData::Events { batch },
            } => {
                assert_eq!(batch.current_sequence, 3);
                assert_eq!(batch.through_sequence, 3);
                assert!(!batch.has_more);
                assert_eq!(
                    batch
                        .events
                        .iter()
                        .map(|event| event.sequence)
                        .collect::<Vec<_>>(),
                    vec![1, 2, 3]
                );
                let Event::PaneSplit { geometry, .. } = &batch.events[0].event else {
                    panic!("first event was not split")
                };
                assert_eq!(geometry[0].cols, 20);
                assert_eq!(geometry[1].cols, 60);
                let Event::GeometryChanged { geometry, .. } = &batch.events[1].event else {
                    panic!("second event was not resize")
                };
                assert_eq!(geometry[0].cols, 25);
                assert_eq!(geometry[1].cols, 75);
            }
            other => panic!("unexpected events response: {other:?}"),
        }
    }

    #[test]
    fn replay_gap_and_ahead_sequence_require_resnapshot() {
        let (mut plane, window, pane) = fixture(2);
        for request in [
            ControlRequest::SuggestFocus {
                version: PROTOCOL_VERSION,
                request_id: 1,
                window_id: window,
                pane_id: pane,
                reason: None,
            },
            ControlRequest::Resize {
                version: PROTOCOL_VERSION,
                request_id: 2,
                window_id: window,
                cols: 81,
                rows: 24,
                cell_width_px: None,
                cell_height_px: None,
                fit: false,
                host: false,
                client_id: None,
            },
            ControlRequest::Resize {
                version: PROTOCOL_VERSION,
                request_id: 3,
                window_id: window,
                cols: 82,
                rows: 24,
                cell_width_px: None,
                cell_height_px: None,
                fit: false,
                host: false,
                client_id: None,
            },
        ] {
            assert!(matches!(
                plane.handle(request).body,
                ControlResponseBody::Ok { .. }
            ));
        }
        let gap = plane.handle(ControlRequest::Events {
            version: PROTOCOL_VERSION,
            request_id: 4,
            after_sequence: 0,
            limit: None,
        });
        match gap.body {
            ControlResponseBody::Error { error } => {
                assert_eq!(error.code, ControlErrorCode::EventGap);
                assert!(error.resnapshot_required);
                assert_eq!(error.oldest_available_sequence, Some(2));
                assert_eq!(error.current_sequence, Some(3));
            }
            other => panic!("expected event gap, got {other:?}"),
        }
        let ahead = plane.handle(ControlRequest::Events {
            version: PROTOCOL_VERSION,
            request_id: 5,
            after_sequence: 4,
            limit: None,
        });
        assert_eq!(error_code(&ahead), ControlErrorCode::StaleSequence);
    }

    #[test]
    fn bounded_event_batch_exposes_resume_cursor() {
        let (mut plane, window, pane) = fixture(8);
        for (request_id, cols) in [(1, 81), (2, 82), (3, 83)] {
            let response = plane.handle(ControlRequest::Resize {
                version: PROTOCOL_VERSION,
                request_id,
                window_id: window,
                cols,
                rows: 24,
                cell_width_px: None,
                cell_height_px: None,
                fit: false,
                host: false,
                client_id: None,
            });
            assert!(matches!(response.body, ControlResponseBody::Ok { .. }));
        }
        let first = plane.handle(ControlRequest::Events {
            version: PROTOCOL_VERSION,
            request_id: 4,
            after_sequence: 0,
            limit: Some(2),
        });
        let ControlResponseBody::Ok {
            response: ControlResponseData::Events { batch },
        } = first.body
        else {
            panic!("expected event batch")
        };
        assert_eq!(batch.events.len(), 2);
        assert_eq!(batch.through_sequence, 2);
        assert_eq!(batch.current_sequence, 3);
        assert!(batch.has_more);

        let second = plane.handle(ControlRequest::Events {
            version: PROTOCOL_VERSION,
            request_id: 5,
            after_sequence: batch.through_sequence,
            limit: Some(2),
        });
        let ControlResponseBody::Ok {
            response: ControlResponseData::Events { batch },
        } = second.body
        else {
            panic!("expected resumed event batch")
        };
        assert_eq!(batch.events.len(), 1);
        assert_eq!(batch.through_sequence, 3);
        assert!(!batch.has_more);
        assert_eq!(
            pane,
            plane.snapshot().unwrap().sessions[0].windows[0].panes[0].id
        );
    }

    #[test]
    fn phase2a_close_removes_spawn_metadata_and_unknown_ids_are_stale() {
        let (mut plane, window, first) = fixture(8);
        let split = plane.handle(ControlRequest::Split {
            version: PROTOCOL_VERSION,
            request_id: 1,
            window_id: window,
            target_pane_id: first,
            axis: AxisWire::Horizontal,
            ratio: 0.5,
            spawn: spawn(),
            client_id: None,
        });
        let sequence = mutation_sequence(&split);
        assert_eq!(sequence, 1);
        let snapshot = plane.snapshot().unwrap();
        let panes = &snapshot.sessions[0].windows[0].panes;
        let second = panes.iter().find(|pane| pane.id != first).unwrap().id;
        assert!(panes
            .iter()
            .find(|pane| pane.id == second)
            .unwrap()
            .spawn
            .is_some());

        let close = plane.handle(ControlRequest::Close {
            version: PROTOCOL_VERSION,
            request_id: 2,
            window_id: window,
            pane_id: second,
            prior_focus_id: second,
            client_id: None,
        });
        assert_eq!(mutation_sequence(&close), 2);
        assert_eq!(
            plane.snapshot().unwrap().sessions[0].windows[0].panes.len(),
            1
        );
        let stale = plane.handle(ControlRequest::SuggestFocus {
            version: PROTOCOL_VERSION,
            request_id: 3,
            window_id: window,
            pane_id: second,
            reason: None,
        });
        assert_eq!(error_code(&stale), ControlErrorCode::StaleId);
    }

    #[test]
    fn close_rejects_stale_prior_focus_without_mutation() {
        let (mut plane, window, first) = fixture(8);
        let split = plane.handle(ControlRequest::Split {
            version: PROTOCOL_VERSION,
            request_id: 1,
            window_id: window,
            target_pane_id: first,
            axis: AxisWire::Horizontal,
            ratio: 0.5,
            spawn: spawn(),
            client_id: None,
        });
        assert_eq!(mutation_sequence(&split), 1);
        let second = plane.snapshot().unwrap().sessions[0].windows[0].panes[1].id;
        let response = plane.handle(ControlRequest::Close {
            version: PROTOCOL_VERSION,
            request_id: 2,
            window_id: window,
            pane_id: second,
            prior_focus_id: u64::MAX,
            client_id: None,
        });
        assert_eq!(error_code(&response), ControlErrorCode::StaleId);
        assert_eq!(plane.sequence(), 1);
        assert_eq!(
            plane.snapshot().unwrap().sessions[0].windows[0].panes.len(),
            2
        );
    }

    #[test]
    fn failed_geometry_mutations_are_atomic_and_unsequenced() {
        let (mut plane, window, _pane) = fixture(8);
        let too_small = plane.handle(ControlRequest::Resize {
            version: PROTOCOL_VERSION,
            request_id: 1,
            window_id: window,
            cols: 1,
            rows: 24,
            cell_width_px: None,
            cell_height_px: None,
            fit: false,
            host: false,
            client_id: None,
        });
        assert_eq!(error_code(&too_small), ControlErrorCode::TooSmall);
    }

    fn resize_ok(
        plane: &mut ControlPlane,
        request_id: u64,
        window: u64,
        size: (u32, u32),
        client_id: u64,
        flags: (bool, bool),
    ) {
        assert!(matches!(
            plane
                .handle(ControlRequest::Resize {
                    version: PROTOCOL_VERSION,
                    request_id,
                    window_id: window,
                    cols: size.0,
                    rows: size.1,
                    cell_width_px: None,
                    cell_height_px: None,
                    fit: flags.0,
                    host: flags.1,
                    client_id: Some(client_id),
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
    }

    #[test]
    fn latest_remote_shrinks_then_disconnect_restores_host() {
        let (mut plane, window, _pane) = fixture(8);
        let host = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let remote = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 2,
        }));
        resize_ok(&mut plane, 3, window, (80, 24), host, (false, true));
        resize_ok(&mut plane, 4, window, (40, 20), remote, (false, false));
        assert_eq!(
            (plane.bounds[&window].cols, plane.bounds[&window].rows),
            (40, 20)
        );
        assert!(matches!(
            plane
                .handle(ControlRequest::DisconnectClient {
                    version: PROTOCOL_VERSION,
                    request_id: 5,
                    client_id: remote,
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        assert_eq!(
            (plane.bounds[&window].cols, plane.bounds[&window].rows),
            (80, 24),
            "TTY detach must restore the last host geometry"
        );
    }

    #[test]
    fn host_policy_ignores_remote_unless_fit() {
        let (mut plane, window, _pane) = fixture(8);
        plane.set_remote_size(RemoteSizePolicy::Host);
        let host = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let remote = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 2,
        }));
        resize_ok(&mut plane, 3, window, (80, 24), host, (false, true));
        resize_ok(&mut plane, 4, window, (40, 20), remote, (false, false));
        assert_eq!(
            (plane.bounds[&window].cols, plane.bounds[&window].rows),
            (80, 24)
        );
        resize_ok(&mut plane, 5, window, (40, 20), remote, (true, false));
        assert_eq!(
            (plane.bounds[&window].cols, plane.bounds[&window].rows),
            (40, 20)
        );
    }

    #[test]
    fn host_geometry_pass_reclaims_size_after_remote() {
        let (mut plane, window, _pane) = fixture(8);
        let host = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let remote = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 2,
        }));
        resize_ok(&mut plane, 3, window, (80, 24), host, (false, true));
        resize_ok(&mut plane, 4, window, (40, 20), remote, (false, false));
        resize_ok(&mut plane, 5, window, (80, 24), host, (false, true));
        assert_eq!(
            (plane.bounds[&window].cols, plane.bounds[&window].rows),
            (80, 24)
        );
    }

    #[test]
    fn fit_resize_applies_this_terminal_even_when_smaller() {
        let (mut plane, window, _pane) = fixture(8);
        let large = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let small = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 2,
        }));
        assert!(matches!(
            plane
                .handle(ControlRequest::Resize {
                    version: PROTOCOL_VERSION,
                    request_id: 3,
                    window_id: window,
                    cols: 80,
                    rows: 24,
                    cell_width_px: None,
                    cell_height_px: None,
                    fit: false,
                    host: false,
                    client_id: Some(large),
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        assert!(matches!(
            plane
                .handle(ControlRequest::Resize {
                    version: PROTOCOL_VERSION,
                    request_id: 4,
                    window_id: window,
                    cols: 40,
                    rows: 20,
                    cell_width_px: None,
                    cell_height_px: None,
                    fit: true,
                    host: false,
                    client_id: Some(small),
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        let bounds = plane.bounds[&window];
        assert_eq!((bounds.cols, bounds.rows), (40, 20));
    }

    #[test]
    fn disconnect_of_unmarked_clients_restores_seeded_host_bounds() {
        let (mut plane, window, _pane) = fixture(8);
        let large = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let small = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 2,
        }));
        resize_ok(&mut plane, 3, window, (90, 30), large, (false, false));
        resize_ok(&mut plane, 4, window, (40, 20), small, (false, false));
        assert_eq!(
            (plane.bounds[&window].cols, plane.bounds[&window].rows),
            (40, 20)
        );
        assert!(matches!(
            plane
                .handle(ControlRequest::DisconnectClient {
                    version: PROTOCOL_VERSION,
                    request_id: 5,
                    client_id: small,
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        assert_eq!(
            (plane.bounds[&window].cols, plane.bounds[&window].rows),
            (80, 24),
            "disconnect restores the seeded host geometry, not the leftover remote"
        );
    }

    #[test]
    fn same_size_resize_does_not_advance_sequence() {
        let (mut plane, window, _pane) = fixture(8);
        let host = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let remote = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 2,
        }));
        resize_ok(&mut plane, 3, window, (80, 24), host, (false, true));
        let seq = plane.sequence;
        resize_ok(&mut plane, 4, window, (80, 24), host, (false, true));
        assert_eq!(
            plane.sequence, seq,
            "same-size host report must not emit GeometryChanged"
        );
        resize_ok(&mut plane, 5, window, (40, 20), remote, (false, false));
        let seq = plane.sequence;
        resize_ok(&mut plane, 6, window, (40, 20), remote, (false, false));
        assert_eq!(
            plane.sequence, seq,
            "same-size remote report must not emit GeometryChanged"
        );
        assert_eq!(
            (plane.bounds[&window].cols, plane.bounds[&window].rows),
            (40, 20)
        );
    }

    #[test]
    fn host_echo_of_applied_keeps_host_chosen() {
        let (mut plane, window, _pane) = fixture(8);
        let host = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let remote = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 2,
        }));
        resize_ok(&mut plane, 3, window, (80, 24), host, (false, true));
        resize_ok(&mut plane, 4, window, (40, 20), remote, (false, false));
        let seq = plane.sequence;
        resize_ok(&mut plane, 5, window, (40, 20), host, (false, true));
        assert_eq!(
            (plane.bounds[&window].cols, plane.bounds[&window].rows),
            (40, 20),
            "echo of the remote-applied size must not change bounds"
        );
        assert_eq!(
            plane.sequence,
            seq + 1,
            "echo transfers SizeOwner to the host without GeometryChanged"
        );
        let owner = snapshot_size_owner(&mut plane, 6).expect("owner after echo");
        assert_eq!(owner.client_id, host);
        assert_eq!(owner.kind, SizeOwnerKind::Host);
        let host_chosen = plane.host_viewport(window).expect("host-chosen");
        assert_eq!(
            (host_chosen.cols, host_chosen.rows),
            (80, 24),
            "host-chosen stays the desktop size; echo must not overwrite it"
        );
        assert!(matches!(
            plane
                .handle(ControlRequest::DisconnectClient {
                    version: PROTOCOL_VERSION,
                    request_id: 7,
                    client_id: remote,
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        assert_eq!(
            (plane.bounds[&window].cols, plane.bounds[&window].rows),
            (80, 24)
        );
    }

    fn snapshot_size_owner(plane: &mut ControlPlane, request_id: u64) -> Option<SizeOwner> {
        match plane
            .handle(ControlRequest::Snapshot {
                version: PROTOCOL_VERSION,
                request_id,
            })
            .body
        {
            ControlResponseBody::Ok {
                response: ControlResponseData::Snapshot { snapshot },
            } => snapshot.sessions[0].windows[0].panes[0].size_owner,
            other => panic!("expected snapshot, got {other:?}"),
        }
    }

    #[test]
    fn size_owner_round_trips_on_remote_attach_and_detach() {
        let (mut plane, window, _pane) = fixture(8);
        let host = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let remote = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 2,
        }));
        resize_ok(&mut plane, 3, window, (80, 24), host, (false, true));
        let owner = snapshot_size_owner(&mut plane, 4).expect("host owner");
        assert_eq!(owner.client_id, host);
        assert_eq!(owner.kind, SizeOwnerKind::Host);
        resize_ok(&mut plane, 5, window, (40, 20), remote, (false, false));
        let owner = snapshot_size_owner(&mut plane, 6).expect("remote owner");
        assert_eq!(owner.client_id, remote);
        assert_eq!(owner.kind, SizeOwnerKind::Remote);
        assert!(matches!(
            plane
                .handle(ControlRequest::DisconnectClient {
                    version: PROTOCOL_VERSION,
                    request_id: 7,
                    client_id: remote,
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        let owner = snapshot_size_owner(&mut plane, 8).expect("host owns after detach");
        assert_eq!(owner.client_id, host);
        assert_eq!(owner.kind, SizeOwnerKind::Host);
        assert_eq!(
            crate::remote_size::remote_size_chip(Some(owner), Some(host), (80, 24)),
            None,
            "chip gone after detach"
        );
    }

    #[test]
    fn failed_geometry_mutations_continue_after_too_small() {
        let (mut plane, window, pane) = fixture(8);
        let bad_ratio = plane.handle(ControlRequest::Split {
            version: PROTOCOL_VERSION,
            request_id: 2,
            window_id: window,
            target_pane_id: pane,
            axis: AxisWire::Horizontal,
            ratio: 1.0,
            spawn: spawn(),
            client_id: None,
        });
        assert_eq!(error_code(&bad_ratio), ControlErrorCode::InvalidRequest);
        let last_pane = plane.handle(ControlRequest::Close {
            version: PROTOCOL_VERSION,
            request_id: 3,
            window_id: window,
            pane_id: pane,
            prior_focus_id: pane,
            client_id: None,
        });
        assert_eq!(error_code(&last_pane), ControlErrorCode::LastPane);
        let snapshot = plane.snapshot().unwrap();
        assert_eq!(snapshot.sequence, 0);
        assert_eq!(snapshot.sessions[0].windows[0].bounds.cols, 80);
        assert_eq!(snapshot.sessions[0].windows[0].panes.len(), 1);
    }

    #[test]
    fn structured_spawn_rejects_shellish_ambiguity_before_mutation() {
        let (mut plane, window, pane) = fixture(8);
        let response = plane.handle(ControlRequest::Split {
            version: PROTOCOL_VERSION,
            request_id: 1,
            window_id: window,
            target_pane_id: pane,
            axis: AxisWire::Horizontal,
            ratio: 0.5,
            spawn: SpawnSpec {
                program: String::new(),
                argv: vec!["echo bad".into()],
                cwd: Some(PathBuf::from("relative")),
                env: BTreeMap::new(),
            },
            client_id: None,
        });
        assert_eq!(error_code(&response), ControlErrorCode::InvalidRequest);
        assert_eq!(plane.sequence(), 0);
        assert_eq!(
            plane.snapshot().unwrap().sessions[0].windows[0].panes.len(),
            1
        );

        let oversized = plane.handle(ControlRequest::Split {
            version: PROTOCOL_VERSION,
            request_id: 2,
            window_id: window,
            target_pane_id: pane,
            axis: AxisWire::Horizontal,
            ratio: 0.5,
            spawn: SpawnSpec {
                program: "/bin/sh".into(),
                argv: vec!["x".repeat(MAX_SPAWN_BYTES)],
                cwd: None,
                env: BTreeMap::new(),
            },
            client_id: None,
        });
        assert_eq!(error_code(&oversized), ControlErrorCode::InvalidRequest);
        assert_eq!(plane.sequence(), 0);
    }

    #[test]
    fn slow_partial_client_does_not_starve_an_independent_client() {
        let (plane, _, _) = fixture(8);
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let mut slow = UnixStream::connect(server.path()).unwrap();
        slow.write_all(b"{\"type\":\"snapshot\"").unwrap();

        let start = Instant::now();
        let mut fast = UnixStream::connect(server.path()).unwrap();
        let response = request(
            &mut fast,
            &ControlRequest::Ping {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        );
        assert!(matches!(
            response.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::Pong
            }
        ));
        assert!(start.elapsed() < test_time_budget(IO_TIMEOUT));
    }

    #[test]
    fn large_response_survives_a_slow_client_across_write_timeouts() {
        // A response larger than the socket send buffer (8 KiB on macOS) needs
        // several `write` calls. With the production write timeout, a client
        // that drains slowly makes an intermediate call return WouldBlock after
        // a partial write. The frame must still complete intact, not be dropped
        // mid-write (which truncated the client's read and caused EPIPE).
        let (mut writer, mut reader) = UnixStream::pair().unwrap();
        writer.set_write_timeout(Some(IO_TIMEOUT)).unwrap();
        let payload: Vec<u8> = (0..256 * 1024).map(|i| (i % 251) as u8).collect();
        let stop = Arc::new(AtomicBool::new(false));

        let expected = payload.clone();
        let consumer = thread::spawn(move || {
            // Stall long enough to force several write timeouts before draining.
            thread::sleep(IO_TIMEOUT * 3);
            let mut received = Vec::with_capacity(expected.len());
            let mut buf = [0u8; 4096];
            while received.len() < expected.len() {
                match reader.read(&mut buf) {
                    Ok(0) => break,
                    Ok(n) => received.extend_from_slice(&buf[..n]),
                    Err(ref e) if e.kind() == io::ErrorKind::Interrupted => continue,
                    Err(_) => break,
                }
            }
            received
        });

        write_all_timeout_aware(&mut writer, &payload, &stop).unwrap();
        drop(writer);
        let received = consumer.join().unwrap();
        assert_eq!(received, payload);
    }

    #[cfg(unix)]
    #[test]
    fn large_response_write_aborts_on_shutdown() {
        // A client that never drains must not pin a server thread forever; the
        // stop flag ends the write loop.
        let (mut writer, _reader) = UnixStream::pair().unwrap();
        writer.set_write_timeout(Some(IO_TIMEOUT)).unwrap();
        let payload = vec![0u8; 4 * 1024 * 1024];
        let stop = Arc::new(AtomicBool::new(false));
        let flag = Arc::clone(&stop);
        let raiser = thread::spawn(move || {
            thread::sleep(IO_TIMEOUT * 2);
            flag.store(true, Ordering::Release);
        });
        let result = write_all_timeout_aware(&mut writer, &payload, &stop);
        raiser.join().unwrap();
        assert!(result.is_err());
    }

    #[test]
    fn reconnect_must_resnapshot_before_event_replay() {
        let (plane, _, _) = fixture(8);
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let mut stream = UnixStream::connect(server.path()).unwrap();
        let response = request(
            &mut stream,
            &ControlRequest::Events {
                version: 99,
                request_id: 1,
                after_sequence: 0,
                limit: None,
            },
        );
        assert_eq!(error_code(&response), ControlErrorCode::IncompatibleVersion);
        let response = request(
            &mut stream,
            &ControlRequest::Events {
                version: PROTOCOL_VERSION,
                request_id: 2,
                after_sequence: 0,
                limit: None,
            },
        );
        assert_eq!(error_code(&response), ControlErrorCode::SnapshotRequired);
        let ControlResponseBody::Error { error } = &response.body else {
            unreachable!()
        };
        assert!(error.resnapshot_required);
        assert_eq!(error.current_sequence, Some(0));
        let snapshot = request(
            &mut stream,
            &ControlRequest::Snapshot {
                version: PROTOCOL_VERSION,
                request_id: 3,
            },
        );
        assert!(matches!(
            snapshot.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::Snapshot { .. }
            }
        ));
        let events = request(
            &mut stream,
            &ControlRequest::Events {
                version: PROTOCOL_VERSION,
                request_id: 4,
                after_sequence: 0,
                limit: None,
            },
        );
        assert!(matches!(
            events.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::Events { .. }
            }
        ));
    }

    #[test]
    fn phase2a_wire_event_gap_revokes_snapshot_until_resync() {
        let (plane, window, _) = fixture(1);
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let mut stream = UnixStream::connect(server.path()).unwrap();
        let snapshot = request(
            &mut stream,
            &ControlRequest::Snapshot {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        );
        assert!(matches!(snapshot.body, ControlResponseBody::Ok { .. }));
        for (request_id, cols) in [(2, 81), (3, 82)] {
            let mutation = request(
                &mut stream,
                &ControlRequest::Resize {
                    version: PROTOCOL_VERSION,
                    request_id,
                    window_id: window,
                    cols,
                    rows: 24,
                    cell_width_px: None,
                    cell_height_px: None,
                    fit: false,
                    host: false,
                    client_id: None,
                },
            );
            assert!(matches!(mutation.body, ControlResponseBody::Ok { .. }));
        }
        let gap = request(
            &mut stream,
            &ControlRequest::Events {
                version: PROTOCOL_VERSION,
                request_id: 4,
                after_sequence: 0,
                limit: None,
            },
        );
        assert_eq!(error_code(&gap), ControlErrorCode::EventGap);
        let requires_snapshot = request(
            &mut stream,
            &ControlRequest::Events {
                version: PROTOCOL_VERSION,
                request_id: 5,
                after_sequence: 1,
                limit: None,
            },
        );
        assert_eq!(
            error_code(&requires_snapshot),
            ControlErrorCode::SnapshotRequired
        );
    }

    fn shrink_receive_buffer(stream: &UnixStream, bytes: usize) {
        #[cfg(unix)]
        rustix::net::sockopt::set_socket_recv_buffer_size(stream, bytes).unwrap();
        #[cfg(windows)]
        unsafe {
            use std::os::windows::io::AsRawSocket;
            use windows_sys::Win32::Networking::WinSock::*;
            let size = bytes as i32;
            let result = setsockopt(
                stream.as_raw_socket() as usize,
                SOL_SOCKET,
                SO_RCVBUF,
                (&size as *const i32).cast(),
                std::mem::size_of::<i32>() as i32,
            );
            assert_eq!(result, 0, "SO_RCVBUF failed: {}", WSAGetLastError());
        }
    }

    #[test]
    fn phase2a_slow_observer_response_backpressure_does_not_block_fast_client() {
        let (plane, _, _) = fixture(8);
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let mut slow = UnixStream::connect(server.path()).unwrap();
        shrink_receive_buffer(&slow, 1024);
        let mut pipelined = Vec::new();
        for request_id in 1..=2048 {
            serde_json::to_writer(
                &mut pipelined,
                &ControlRequest::Snapshot {
                    version: PROTOCOL_VERSION,
                    request_id,
                },
            )
            .unwrap();
            pipelined.push(b'\n');
        }
        // Saturate the slow observer from its own thread. On macOS the small
        // socket send buffer cannot hold all 2048 requests, so `write_all`
        // blocks; meanwhile the server's bounded write timeout can close the
        // throttled connection and surface EPIPE here. That is fine — the test
        // only needs the slow observer's server-side handler backed up while a
        // fast client is served on its own thread. Keep `slow` alive in the
        // thread so the connection is not dropped before the fast ping.
        let slow_writer = thread::spawn(move || {
            let _ = slow.write_all(&pipelined);
            slow
        });
        thread::sleep(Duration::from_millis(25));

        let start = Instant::now();
        let mut fast = UnixStream::connect(server.path()).unwrap();
        let response = request(
            &mut fast,
            &ControlRequest::Ping {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        );
        assert!(matches!(
            response.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::Pong
            }
        ));
        assert!(start.elapsed() < test_time_budget(IO_TIMEOUT));
        let _ = slow_writer.join();
    }

    #[test]
    fn phase2a_unregistered_and_disconnected_client_ids_are_stale() {
        let (mut plane, _, pane) = fixture(16);
        let unregistered = plane.handle(ControlRequest::AcquireLease {
            version: PROTOCOL_VERSION,
            request_id: 1,
            client_id: 77,
            pane_id: pane,
        });
        assert_eq!(error_code(&unregistered), ControlErrorCode::StaleId);
        assert_eq!(plane.sequence(), 0);

        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 2,
        }));
        assert!(matches!(
            plane
                .handle(ControlRequest::AcquireLease {
                    version: PROTOCOL_VERSION,
                    request_id: 3,
                    client_id: client,
                    pane_id: pane,
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        assert!(matches!(
            plane
                .handle(ControlRequest::DisconnectClient {
                    version: PROTOCOL_VERSION,
                    request_id: 4,
                    client_id: client,
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        let stale_write = plane.handle(ControlRequest::WritePane {
            version: PROTOCOL_VERSION,
            request_id: 5,
            client_id: client,
            pane_id: pane,
            data: "must not revive".into(),
        });
        assert_eq!(error_code(&stale_write), ControlErrorCode::StaleId);
    }

    #[test]
    fn phase2a_socket_client_identity_cannot_be_re_registered_or_spoofed() {
        let (plane, _, pane) = fixture(16);
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let mut first = UnixStream::connect(server.path()).unwrap();
        let mut second = UnixStream::connect(server.path()).unwrap();
        let first_id = registered_client(request(
            &mut first,
            &ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        ));
        let second_id = registered_client(request(
            &mut second,
            &ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        ));
        assert_ne!(first_id, second_id);

        let duplicate = request(
            &mut first,
            &ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 2,
            },
        );
        assert_eq!(error_code(&duplicate), ControlErrorCode::InvalidRequest);
        let acquired = request(
            &mut first,
            &ControlRequest::AcquireLease {
                version: PROTOCOL_VERSION,
                request_id: 3,
                client_id: first_id,
                pane_id: pane,
            },
        );
        assert!(matches!(acquired.body, ControlResponseBody::Ok { .. }));

        let spoof = request(
            &mut second,
            &ControlRequest::WritePane {
                version: PROTOCOL_VERSION,
                request_id: 2,
                client_id: first_id,
                pane_id: pane,
                data: "spoof".into(),
            },
        );
        assert_eq!(error_code(&spoof), ControlErrorCode::StaleId);
        let observer = request(
            &mut second,
            &ControlRequest::WritePane {
                version: PROTOCOL_VERSION,
                request_id: 3,
                client_id: second_id,
                pane_id: pane,
                data: "observer".into(),
            },
        );
        assert_eq!(error_code(&observer), ControlErrorCode::NotController);
    }

    #[test]
    fn lease_exclusivity_takeover_and_observer_write_rejection() {
        let (mut plane, _window, pane) = fixture(16);
        let c1 = match plane
            .handle(ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            })
            .body
        {
            ControlResponseBody::Ok {
                response: ControlResponseData::ClientRegistered { client_id },
            } => client_id,
            other => panic!("register c1: {other:?}"),
        };
        let c2 = match plane
            .handle(ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 2,
            })
            .body
        {
            ControlResponseBody::Ok {
                response: ControlResponseData::ClientRegistered { client_id },
            } => client_id,
            other => panic!("register c2: {other:?}"),
        };

        let registered = plane.sequence();
        let acquire = plane.handle(ControlRequest::AcquireLease {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: c1,
            pane_id: pane,
        });
        assert!(matches!(
            acquire.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::Lease {
                    controller_id: Some(id),
                    ..
                }
            } if id == c1
        ));

        let held = plane.handle(ControlRequest::AcquireLease {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: c2,
            pane_id: pane,
        });
        assert_eq!(error_code(&held), ControlErrorCode::LeaseHeld);

        let observer_write = plane.handle(ControlRequest::WritePane {
            version: PROTOCOL_VERSION,
            request_id: 5,
            client_id: c2,
            pane_id: pane,
            data: "secret".into(),
        });
        assert_eq!(error_code(&observer_write), ControlErrorCode::NotController);
        match &observer_write.body {
            ControlResponseBody::Error { error } => assert_eq!(error.holder, Some(c1)),
            other => panic!("expected NotController holder, got {other:?}"),
        }

        let controller_write = plane.handle(ControlRequest::WritePane {
            version: PROTOCOL_VERSION,
            request_id: 6,
            client_id: c1,
            pane_id: pane,
            data: "ok".into(),
        });
        assert_eq!(
            error_code(&controller_write),
            ControlErrorCode::InputRouteUnavailable
        );
        assert_eq!(plane.sequence(), registered + 1);

        let takeover = plane.handle(ControlRequest::TakeoverLease {
            version: PROTOCOL_VERSION,
            request_id: 7,
            client_id: c2,
            pane_id: pane,
        });
        assert!(matches!(
            takeover.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::Lease {
                    controller_id: Some(id),
                    previous_controller_id: Some(prev),
                    ..
                }
            } if id == c2 && prev == c1
        ));

        let snap = plane.snapshot().unwrap();
        assert_eq!(snap.sessions[0].windows[0].panes[0].controller_id, Some(c2));

        let release = plane.handle(ControlRequest::ReleaseLease {
            version: PROTOCOL_VERSION,
            request_id: 8,
            client_id: c2,
            pane_id: pane,
        });
        assert!(matches!(
            release.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::Lease {
                    controller_id: None,
                    ..
                }
            }
        ));
    }

    #[test]
    fn write_pane_lease_free_when_no_controller() {
        let (mut plane, _window, pane) = fixture(16);
        let client = match plane
            .handle(ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            })
            .body
        {
            ControlResponseBody::Ok {
                response: ControlResponseData::ClientRegistered { client_id },
            } => client_id,
            other => panic!("register: {other:?}"),
        };
        let write = plane.handle(ControlRequest::WritePane {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: client,
            pane_id: pane,
            data: "ok-free".into(),
        });
        assert_eq!(
            error_code(&write),
            ControlErrorCode::InputRouteUnavailable,
            "lease-free write must pass controller check: {write:?}"
        );
    }

    #[test]
    fn disconnect_client_clears_all_held_leases() {
        let (mut plane, window, pane) = fixture(16);
        let c1 = match plane
            .handle(ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            })
            .body
        {
            ControlResponseBody::Ok {
                response: ControlResponseData::ClientRegistered { client_id },
            } => client_id,
            other => panic!("{other:?}"),
        };
        let acq = plane.handle(ControlRequest::AcquireLease {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: c1,
            pane_id: pane,
        });
        assert!(matches!(acq.body, ControlResponseBody::Ok { .. }));
        let split = plane.handle(ControlRequest::Split {
            version: PROTOCOL_VERSION,
            request_id: 3,
            window_id: window,
            target_pane_id: pane,
            axis: AxisWire::Horizontal,
            ratio: 0.5,
            spawn: spawn(),
            client_id: Some(c1),
        });
        let new_pane = match plane.snapshot().unwrap().sessions[0].windows[0]
            .panes
            .iter()
            .map(|p| p.id)
            .filter(|id| *id != pane)
            .collect::<Vec<_>>()
            .as_slice()
        {
            [id] => *id,
            other => panic!("expected one new pane after split, got {other:?} (split={split:?})"),
        };
        let acq2 = plane.handle(ControlRequest::AcquireLease {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: c1,
            pane_id: new_pane,
        });
        assert!(matches!(acq2.body, ControlResponseBody::Ok { .. }));
        let disc = plane.handle(ControlRequest::DisconnectClient {
            version: PROTOCOL_VERSION,
            request_id: 5,
            client_id: c1,
        });
        match disc.body {
            ControlResponseBody::Ok {
                response: ControlResponseData::LeasesReleased { pane_ids, .. },
            } => {
                assert!(pane_ids.contains(&pane));
                assert!(pane_ids.contains(&new_pane));
            }
            other => panic!("{other:?}"),
        }
        let snap = plane.snapshot().unwrap();
        for p in &snap.sessions[0].windows[0].panes {
            assert_eq!(p.controller_id, None);
        }
    }

    #[test]
    fn oversized_frame_is_rejected_without_unbounded_read() {
        let (plane, _, _) = fixture(8);
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let mut stream = UnixStream::connect(server.path()).unwrap();
        stream
            .set_read_timeout(Some(test_time_budget(Duration::from_secs(2))))
            .unwrap();
        // Crossing the byte cap must trigger a response without a delimiter.
        // A later newline write races the server's rejection and close.
        stream
            .write_all(&vec![b'x'; MAX_REQUEST_BYTES + 1])
            .unwrap();
        let mut response = String::new();
        BufReader::new(stream).read_line(&mut response).unwrap();
        let response: ControlResponse = serde_json::from_str(response.trim()).unwrap();
        assert_eq!(error_code(&response), ControlErrorCode::FrameTooLarge);
    }

    fn live_shell_spawn(label: &str) -> SpawnSpec {
        assert!(
            !label.is_empty()
                && label
                    .chars()
                    .all(|character| character.is_ascii_alphanumeric()
                        || character == '-'
                        || character == '_')
        );
        #[cfg(unix)]
        {
            sh_c(&format!(
                "printf '{label}\\n'; while IFS= read -r line; do printf 'ECHO:%s\\n' \"$line\"; done"
            ))
        }
        #[cfg(windows)]
        {
            windows_powershell(&ps_echo_loop(label))
        }
    }

    fn live_fixture(label: &str) -> (ControlPlane, u64, u64) {
        let domain = Domain::bootstrap("live").unwrap();
        let session = domain.sessions().next().unwrap();
        let window = session.windows[0];
        let pane = domain.window(window).unwrap().layout.panes()[0];
        let mut plane = ControlPlane::new_live(
            domain,
            [WindowBounds {
                window_id: window.get(),
                cols: 80,
                rows: 24,
            }],
            Some(32),
            [(pane.get(), live_shell_spawn(label))],
            None,
        )
        .unwrap();
        // The fixture child is a shell; inject tests model an agent pane.
        plane.set_inject_agent_override(Some(crate::InjectAgent::Claude));
        (plane, window.get(), pane.get())
    }

    #[cfg(unix)]
    #[test]
    fn program_status_is_read_only_in_snapshot_and_pane_inspection() {
        let domain = Domain::bootstrap("program-status").unwrap();
        let session = domain.sessions().next().unwrap();
        let window = session.windows[0];
        let pane = domain.window(window).unwrap().layout.panes()[0];
        let mut plane = ControlPlane::new_live(
            domain,
            [WindowBounds {
                window_id: window.get(),
                cols: 80,
                rows: 24,
            }],
            Some(8),
            [(
                pane.get(),
                sh_c("printf '\\033]7501;state=blocked:kind=auth:progress=25:title=d2FpdA\\007'; printf 'PROGRAM_STATUS_READY\\n'; sleep 5"),
            )],
            None,
        )
        .unwrap();
        wait_live_echo(&mut plane, pane.get(), "PROGRAM_STATUS_READY");
        plane.drain_for_test();
        let report = plane.snapshot().unwrap().sessions[0].windows[0].panes[0]
            .program_status
            .clone()
            .expect("OSC report reached the pane status view");
        assert_eq!(report.state, "blocked");
        assert_eq!(report.kind.as_deref(), Some("auth"));
        assert_eq!(report.progress, Some(25));
        let updates = plane.stream_batch(
            &mut 0,
            &EventFilter {
                pane_id: Some(pane.get()),
                ..EventFilter::default()
            },
            None,
        );
        assert!(updates
            .iter()
            .any(|event| event["kind"] == "program_status_changed"));

        let mut stale = report.clone();
        stale.state = "working".into();
        plane.program_status_cache.insert(pane.get(), stale.clone());
        plane
            .program_status_last_update
            .insert(pane.get(), Instant::now());
        plane.sync_program_status_cache(HashSet::from([pane.get()]));
        assert_eq!(plane.program_status_cache.get(&pane.get()), Some(&stale));
        assert!(plane.program_status_deferred.contains(&pane.get()));
        plane
            .program_status_last_update
            .insert(pane.get(), Instant::now() - Duration::from_secs(1));
        plane.drain_for_test();
        assert_eq!(plane.program_status_cache.get(&pane.get()), Some(&report));

        let inspection = plane.inspection_rows(Some(pane.get()), None, None).unwrap();
        assert_eq!(inspection[0].program_status.as_ref(), Some(&report));
        let mut event_cursor = plane.sequence();
        plane.set_program_status_display(false);
        assert!(plane.snapshot().unwrap().sessions[0].windows[0].panes[0]
            .program_status
            .is_none());
        assert!(
            plane.inspection_rows(Some(pane.get()), None, None).unwrap()[0]
                .program_status
                .is_none()
        );
        let disabled_updates = plane.stream_batch(
            &mut event_cursor,
            &EventFilter {
                pane_id: Some(pane.get()),
                ..EventFilter::default()
            },
            None,
        );
        assert!(disabled_updates
            .iter()
            .any(|event| event["kind"] == "program_status_changed"));

        event_cursor = plane.sequence();
        plane.set_program_status_display(true);
        plane.drain_for_test();
        assert_eq!(
            plane.snapshot().unwrap().sessions[0].windows[0].panes[0]
                .program_status
                .as_ref(),
            Some(&report)
        );
        let enabled_updates = plane.stream_batch(
            &mut event_cursor,
            &EventFilter {
                pane_id: Some(pane.get()),
                ..EventFilter::default()
            },
            None,
        );
        assert!(enabled_updates
            .iter()
            .any(|event| event["kind"] == "program_status_changed"));
    }

    #[test]
    fn burst_input_is_echoed_in_order_and_shutdown_wakes() {
        let (plane, _, pane) = live_fixture("burst");
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let mut stream = UnixStream::connect(server.path()).unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(5)))
            .unwrap();
        let client = registered_client(request(
            &mut stream,
            &ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        ));
        let lease = request(
            &mut stream,
            &ControlRequest::AcquireLease {
                version: PROTOCOL_VERSION,
                request_id: 2,
                client_id: client,
                pane_id: pane,
            },
        );
        assert!(matches!(lease.body, ControlResponseBody::Ok { .. }));
        let lines = ["alpha", "beta", "gamma", "delta"];
        for (index, line) in lines.iter().enumerate() {
            let wrote = request(
                &mut stream,
                &ControlRequest::WritePane {
                    version: PROTOCOL_VERSION,
                    request_id: 3 + index as u64,
                    client_id: client,
                    pane_id: pane,
                    data: format!("{line}\n"),
                },
            );
            assert!(
                matches!(wrote.body, ControlResponseBody::Ok { .. }),
                "write {line}: {:?}",
                wrote.body
            );
        }
        let deadline = Instant::now() + Duration::from_secs(5);
        let mut text = String::new();
        let mut read_id = 20u64;
        while Instant::now() < deadline {
            read_id += 1;
            let response = request(
                &mut stream,
                &ControlRequest::ReadPane {
                    version: PROTOCOL_VERSION,
                    request_id: read_id,
                    client_id: client,
                    pane_id: pane,
                },
            );
            if let ControlResponseBody::Ok {
                response: ControlResponseData::PaneContent { content },
            } = response.body
            {
                text = content.lines.join("\n");
                if lines
                    .iter()
                    .all(|line| text.contains(&format!("ECHO:{line}")))
                {
                    break;
                }
            }
        }
        let mut cursor = 0;
        for line in lines {
            let needle = format!("ECHO:{line}");
            let found = text[cursor..].find(&needle).unwrap_or_else(|| {
                panic!("missing {needle} in order, screen:\n{text}");
            });
            cursor += found + needle.len();
        }
        let started = Instant::now();
        drop(stream);
        drop(server);
        assert!(
            started.elapsed() < Duration::from_secs(2),
            "shutdown must wake the accept and runtime threads"
        );
    }

    /// Pseudoconsole hosts this process started for a console `cols` wide.
    /// The width is part of each headless host's command line.
    #[cfg(windows)]
    fn pseudoconsole_hosts(cols: u16) -> Vec<u32> {
        use sysinfo::{ProcessRefreshKind, ProcessesToUpdate, System, UpdateKind};
        let me = sysinfo::Pid::from_u32(std::process::id());
        let mut system = System::new();
        system.refresh_processes_specifics(
            ProcessesToUpdate::All,
            true,
            ProcessRefreshKind::nothing().with_cmd(UpdateKind::Always),
        );
        let width = format!("--width {cols} ");
        system
            .processes()
            .values()
            .filter(|process| process.parent() == Some(me))
            .filter(|process| {
                let line = process
                    .cmd()
                    .iter()
                    .map(|part| part.to_string_lossy())
                    .collect::<Vec<_>>()
                    .join(" ");
                line.contains("--headless") && line.contains(&width)
            })
            .map(|process| process.pid().as_u32())
            .collect()
    }

    /// The daemon exits right after its server drops, while a connection
    /// thread can still hold the plane, so the plane's destructors never run.
    /// The pane's console host must exit anyway, or it outlives the daemon and
    /// keeps its working directory in use.
    #[cfg(windows)]
    #[test]
    fn server_drop_closes_console_hosts_while_the_plane_is_still_held() {
        use windows_sys::Win32::Foundation::{CloseHandle, WAIT_OBJECT_0};
        use windows_sys::Win32::System::Threading::{
            OpenProcess, WaitForSingleObject, PROCESS_SYNCHRONIZE,
        };
        // An unusual width tells this pane's console host apart from those
        // of other tests.
        const COLS: u16 = 101;
        let domain = Domain::bootstrap("live").unwrap();
        let session = domain.sessions().next().unwrap();
        let window = session.windows[0];
        let pane = domain.window(window).unwrap().layout.panes()[0];
        let plane = ControlPlane::new_live(
            domain,
            [WindowBounds {
                window_id: window.get(),
                cols: COLS.into(),
                rows: 24,
            }],
            Some(32),
            [(pane.get(), live_shell_spawn("console-host"))],
            None,
        )
        .unwrap();
        let hosts = pseudoconsole_hosts(COLS);
        assert_eq!(hosts.len(), 1, "one console host for the pane: {hosts:?}");
        let host = hosts[0];
        // SAFETY: a plain open of a process id for waiting; checked below.
        let handle = unsafe { OpenProcess(PROCESS_SYNCHRONIZE, 0, host) };
        assert!(!handle.is_null(), "open console host {host}");
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        // Stands in for the connection thread that still holds the plane.
        let held = server.plane();
        // Nothing has read the pane yet, so its console host is still waiting
        // for an answer to its cursor position request. Stopping must not
        // wait on that host forever.
        let (stopped_tx, stopped) = std::sync::mpsc::channel();
        thread::spawn(move || {
            drop(server);
            let _ = stopped_tx.send(());
        });
        assert!(
            stopped.recv_timeout(Duration::from_secs(30)).is_ok(),
            "the server did not finish stopping"
        );
        // SAFETY: `handle` is the open process handle from above.
        let waited = unsafe { WaitForSingleObject(handle, 30_000) };
        // SAFETY: closed once, after the wait.
        unsafe { CloseHandle(handle) };
        assert_eq!(
            waited, WAIT_OBJECT_0,
            "console host {host} still runs after the server stopped"
        );
        drop(held);
    }

    fn pane_content(response: ControlResponse) -> PaneContent {
        match response.body {
            ControlResponseBody::Ok {
                response: ControlResponseData::PaneContent { content },
            } => content,
            other => panic!("expected pane content, got {other:?}"),
        }
    }

    fn wait_for_pane_text(
        stream: &mut UnixStream,
        request_id: &mut u64,
        client_id: u64,
        pane_id: u64,
        needle: &str,
    ) -> PaneContent {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut last = None;
        while Instant::now() < deadline {
            let content = pane_content(request(
                stream,
                &ControlRequest::ReadPane {
                    version: PROTOCOL_VERSION,
                    request_id: *request_id,
                    client_id,
                    pane_id,
                },
            ));
            *request_id += 1;
            if content.lines.join("\n").contains(needle) {
                return content;
            }
            last = Some(content);
            thread::sleep(Duration::from_millis(10));
        }
        panic!("pane {pane_id} never contained {needle:?}; last content: {last:?}");
    }

    fn env_report_spawn() -> SpawnSpec {
        #[cfg(unix)]
        {
            sh_c(
                "printf 'PANE=%s\\nSOCK=%s\\n' \"$PRISMATTYC_PANE_ID\" \"$PMUX_SOCKET\"; if env | grep -q '^PRISMATTYC_SESSION_ID='; then printf 'HAS_SESSION=1\\n'; else printf 'HAS_SESSION=0\\n'; fi; exec sleep 30",
            )
        }
        #[cfg(windows)]
        {
            // cmd prints the env lines in a few milliseconds. PowerShell under
            // a full default-thread run was still blank when the wait ended.
            SpawnSpec {
                program: windows_system("cmd.exe"),
                argv: vec![
                    "/d".into(),
                    "/c".into(),
                    "echo PANE=%PRISMATTYC_PANE_ID%& echo SOCK=%PMUX_SOCKET%& if defined PRISMATTYC_SESSION_ID (echo HAS_SESSION=1) else (echo HAS_SESSION=0)& ping -n 31 127.0.0.1 >nul".into(),
                ],
                cwd: Some(std::env::temp_dir()),
                env: BTreeMap::new(),
            }
        }
    }

    fn register_live_client(plane: &mut ControlPlane) -> u64 {
        match plane
            .handle(ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            })
            .body
        {
            ControlResponseBody::Ok {
                response: ControlResponseData::ClientRegistered { client_id },
            } => client_id,
            other => panic!("register: {other:?}"),
        }
    }

    fn wait_live_text(plane: &mut ControlPlane, client: u64, pane: u64, needle: &str) -> String {
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut request_id = 100;
        while Instant::now() < deadline {
            plane.drain_for_test();
            let content = pane_content(plane.handle(ControlRequest::ReadPane {
                version: PROTOCOL_VERSION,
                request_id,
                client_id: client,
                pane_id: pane,
            }));
            request_id += 1;
            let text = content.lines.join("\n");
            if text.contains(needle) {
                return text;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("pane {pane} never contained {needle:?}");
    }

    #[test]
    fn new_live_rejects_relative_mux_socket() {
        let domain = Domain::bootstrap("rel").unwrap();
        let session = domain.sessions().next().unwrap();
        let window = session.windows[0];
        let pane = domain.window(window).unwrap().layout.panes()[0];
        let err = match ControlPlane::new_live(
            domain,
            [WindowBounds {
                window_id: window.get(),
                cols: 80,
                rows: 24,
            }],
            Some(32),
            [(pane.get(), env_report_spawn())],
            Some(PathBuf::from("relative.sock")),
        ) {
            Err(error) => error,
            Ok(_) => panic!("relative socket must be rejected"),
        };
        assert_eq!(err.code, ControlErrorCode::InvalidRequest);
    }

    #[cfg(unix)]
    #[test]
    fn a_failed_pane_spawn_leaves_the_server_up_and_shows_the_error() {
        let (mut plane, pane) = live_inject_fixture("printf 'READY\\n'; exec sleep 999");
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        let window = plane.snapshot().unwrap().sessions[0].windows[0].id;
        let split = plane.handle(ControlRequest::Split {
            version: PROTOCOL_VERSION,
            request_id: 2,
            window_id: window,
            target_pane_id: pane,
            axis: AxisWire::Horizontal,
            ratio: 0.5,
            spawn: SpawnSpec {
                program: "/no/such/prismattyc-pane".into(),
                argv: Vec::new(),
                cwd: Some(PathBuf::from("/tmp")),
                env: BTreeMap::new(),
            },
            client_id: None,
        });
        assert!(
            matches!(split.body, ControlResponseBody::Ok { .. }),
            "a spawn error must not fail the server: {split:?}"
        );
        let failed = plane.snapshot().unwrap().sessions[0].windows[0]
            .panes
            .iter()
            .find(|candidate| candidate.id != pane)
            .unwrap()
            .id;
        let text = pane_content(plane.handle(ControlRequest::ReadPane {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: client,
            pane_id: failed,
        }));
        let shown = text.lines.join("\n");
        assert!(
            shown.contains("This pane did not start"),
            "the pane should show the spawn error, got {shown:?}"
        );
        assert!(
            shown.contains("still running"),
            "the pane should say the server kept running, got {shown:?}"
        );
        assert!(!text.child_alive);
        let kept = pane_content(plane.handle(ControlRequest::ReadPane {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: client,
            pane_id: pane,
        }));
        assert!(
            kept.lines.join("\n").contains("READY"),
            "the other pane keeps running"
        );
    }

    #[cfg(unix)]
    #[test]
    fn restoring_a_session_keeps_the_server_up_when_one_pane_cannot_spawn() {
        let mut domain = Domain::bootstrap("restore-partial").unwrap();
        let session = domain.sessions().next().unwrap().id;
        let window = domain.session(session).unwrap().windows[0];
        let first = domain.window(window).unwrap().layout.panes()[0];
        let second = domain
            .split_pane(window, first, crate::layout::Axis::Vertical, 0.5, None)
            .unwrap();
        let mut plane = ControlPlane::new_live(
            domain,
            [WindowBounds {
                window_id: window.get(),
                cols: 80,
                rows: 24,
            }],
            Some(32),
            [
                (first.get(), sh_c("printf 'READY\\n'; exec sleep 999")),
                (
                    second.get(),
                    SpawnSpec {
                        program: "/no/such/prismattyc-restore".into(),
                        argv: Vec::new(),
                        cwd: Some(PathBuf::from("/tmp")),
                        env: BTreeMap::new(),
                    },
                ),
            ],
            None,
        )
        .expect("a pane that cannot spawn must not abort startup");
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let failed = pane_content(plane.handle(ControlRequest::ReadPane {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: client,
            pane_id: second.get(),
        }));
        let shown = failed.lines.join("\n");
        assert!(
            shown.contains("This pane did not start"),
            "the failed pane should show the error, got {shown:?}"
        );
        assert!(!failed.child_alive);
        let ready = wait_live_text(&mut plane, client, first.get(), "READY");
        assert!(ready.contains("READY"), "the pane that spawned stays up");
        assert!(
            plane.snapshot().is_ok(),
            "the server must still answer after a partial restore"
        );
    }

    #[cfg(unix)]
    fn open_file_count() -> usize {
        let dir = std::fs::read_dir("/proc/self/fd")
            .or_else(|_| std::fs::read_dir("/dev/fd"))
            .expect("file-descriptor table");
        dir.filter(|entry| entry.is_ok()).count()
    }

    #[cfg(unix)]
    #[test]
    fn opening_and_closing_many_panes_does_not_grow_the_file_descriptor_table() {
        // The workspace suite runs this beside other tests in one process, so
        // a process-wide count there includes their files. Measure in a
        // process that runs only this test.
        if std::env::var_os("PRISMATTYC_FD_ISOLATED").is_none() {
            let name = std::thread::current()
                .name()
                .expect("the test thread is named")
                .to_string();
            let mut command = prismattyc_process::capture_command(std::env::current_exe().unwrap());
            command
                .args(["--exact", &name, "--test-threads=1"])
                .env("PRISMATTYC_FD_ISOLATED", "1");
            let output = prismattyc_process::spawn(&mut command)
                .and_then(|child| child.wait_with_output())
                .expect("re-run the descriptor test alone");
            let stdout = String::from_utf8_lossy(&output.stdout);
            let stderr = String::from_utf8_lossy(&output.stderr);
            assert!(
                output.status.success() && stdout.contains("1 passed"),
                "isolated descriptor test failed\n{stdout}{stderr}"
            );
            return;
        }
        let _limit = crate::rlimit::nofile_test_lock();
        let (mut plane, pane) = live_inject_fixture("exec sleep 999");
        let window = plane.snapshot().unwrap().sessions[0].windows[0].id;
        let mut request_id = 10u64;
        let open_close = |plane: &mut ControlPlane, request_id: &mut u64, command: &str| {
            let split = plane.handle(ControlRequest::Split {
                version: PROTOCOL_VERSION,
                request_id: *request_id,
                window_id: window,
                target_pane_id: pane,
                axis: AxisWire::Horizontal,
                ratio: 0.5,
                spawn: sh_c(command),
                client_id: None,
            });
            *request_id += 1;
            assert!(
                matches!(split.body, ControlResponseBody::Ok { .. }),
                "split failed: {split:?}"
            );
            let opened = plane.snapshot().unwrap().sessions[0].windows[0]
                .panes
                .iter()
                .find(|candidate| candidate.id != pane)
                .expect("new pane")
                .id;
            (opened, *request_id)
        };
        let close_pane = |plane: &mut ControlPlane, request_id: &mut u64, opened: u64| {
            let close = plane.handle(ControlRequest::Close {
                version: PROTOCOL_VERSION,
                request_id: *request_id,
                window_id: window,
                pane_id: opened,
                prior_focus_id: pane,
                client_id: None,
            });
            *request_id += 1;
            assert!(
                matches!(close.body, ControlResponseBody::Ok { .. }),
                "close failed: {close:?}"
            );
        };
        let (warm, _) = open_close(&mut plane, &mut request_id, "exec sleep 999");
        close_pane(&mut plane, &mut request_id, warm);
        let before = open_file_count();
        for _ in 0..24 {
            let (opened, _) = open_close(&mut plane, &mut request_id, "exec sleep 999");
            close_pane(&mut plane, &mut request_id, opened);
        }
        let after = open_file_count();
        assert!(
            after <= before + 2,
            "open files grew from {before} to {after} after opening and closing 24 panes"
        );

        // The child has already been reaped. Closing the pane must still
        // join its reader and writer instead of leaving their master dup open.
        let baseline = open_file_count();
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id,
        }));
        request_id += 1;
        let (opened, _) = open_close(&mut plane, &mut request_id, "exec sleep 999");
        let content = pane_content(plane.handle(ControlRequest::ReadPane {
            version: PROTOCOL_VERSION,
            request_id,
            client_id: client,
            pane_id: opened,
        }));
        request_id += 1;
        let child = content.child_pid.expect("spawned child");
        assert_eq!(unsafe { libc::kill(child as i32, libc::SIGKILL) }, 0);
        let deadline = Instant::now() + Duration::from_secs(2);
        while Instant::now() < deadline {
            plane.drain_for_test();
            let now = pane_content(plane.handle(ControlRequest::ReadPane {
                version: PROTOCOL_VERSION,
                request_id,
                client_id: client,
                pane_id: opened,
            }));
            if !now.child_alive {
                break;
            }
            std::thread::yield_now();
        }
        let reaped = pane_content(plane.handle(ControlRequest::ReadPane {
            version: PROTOCOL_VERSION,
            request_id,
            client_id: client,
            pane_id: opened,
        }));
        request_id += 1;
        assert!(
            !reaped.child_alive,
            "the child must be reaped before the pane is closed"
        );
        close_pane(&mut plane, &mut request_id, opened);
        let after_reaped = open_file_count();
        assert!(
            after_reaped <= baseline + 2,
            "closing a pane whose child had exited left files open: {baseline} then {after_reaped}"
        );
        drop(plane);
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_restored_record_is_handed_once_to_its_own_pane_and_dropped_on_failure() {
        let domain = Domain::bootstrap("resume").unwrap();
        let session = domain.sessions().next().unwrap();
        let window = session.windows[0];
        let pane_id = domain.window(window).unwrap().layout.panes()[0].get();
        let mut plane = ControlPlane::new_live(
            domain,
            [WindowBounds {
                window_id: window.get(),
                cols: 80,
                rows: 24,
            }],
            Some(32),
            [(pane_id, env_report_spawn())],
            None,
        )
        .unwrap();
        let record: crate::program_resume::ResumeRecord =
            serde_json::from_value(serde_json::json!({
                "argv": ["nvim", "-S", "$(touch /tmp/x); a b"],
                "cwd": "/tmp",
                "reported_at": 1,
                "uid": crate::program_resume::server_uid().unwrap(),
            }))
            .unwrap();
        crate::program_resume::TEST_PMUX
            .with(|path| *path.borrow_mut() = Some(PathBuf::from("/opt/pmux it/pmux")));
        let command = plane
            .restore_resume(
                pane_id,
                record.clone(),
                Some(PathBuf::from("/opt/bin/nvim")),
                None,
            )
            .expect("a handoff command");
        let controller = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 3,
        }));
        let other = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 4,
        }));
        plane
            .domain
            .acquire_controller(
                super::pane_id(pane_id).unwrap(),
                client_id(controller).unwrap(),
            )
            .unwrap();
        for client in [None, Some(other), Some(controller)] {
            let response = plane.handle_for_connection(
                ControlRequest::Snapshot {
                    version: PROTOCOL_VERSION,
                    request_id: 5,
                },
                client,
            );
            let ControlResponseBody::Ok {
                response: ControlResponseData::Snapshot { snapshot },
            } = response.body
            else {
                panic!("snapshot")
            };
            let json = serde_json::to_value(&snapshot).unwrap();
            let wire = &json["sessions"][0]["windows"][0]["panes"][0];
            if client == Some(controller) {
                assert_eq!(wire["resume"]["argv"][0], "nvim");
                assert_eq!(wire["resume"]["uid"], record.uid);
            } else {
                assert!(wire.get("resume").is_none());
            }
            let decoded: Snapshot = serde_json::from_value(json).unwrap();
            assert_eq!(
                decoded.sessions[0].windows[0].panes[0].resume.is_some(),
                client == Some(controller)
            );
        }
        let id = command
            .strip_prefix("'/opt/pmux it/pmux' resume-run ")
            .expect(&command)
            .to_string();
        assert!(
            !command.contains("nvim"),
            "the record never becomes shell text"
        );
        assert!(
            plane
                .live
                .as_ref()
                .unwrap()
                .resume_record(pane_id)
                .unwrap()
                .attempted
        );
        let start = |plane: &mut ControlPlane, pid: u32| {
            plane.handle(ControlRequest::ResumeStart {
                version: PROTOCOL_VERSION,
                request_id: 9,
                handoff: id.clone(),
                pid,
            })
        };
        // pmuxd's own test process is not inside the pane.
        assert!(matches!(
            start(&mut plane, std::process::id()).body,
            ControlResponseBody::Error { .. }
        ));
        let child = plane.live.as_ref().unwrap().child_pid(pane_id).unwrap();
        match start(&mut plane, child).body {
            ControlResponseBody::Ok {
                response: ControlResponseData::ResumeCommand { argv, cwd, program },
            } => {
                assert_eq!(argv, record.argv);
                assert_eq!(cwd.as_deref(), Some(Path::new("/tmp")));
                assert_eq!(program.as_deref(), Some(Path::new("/opt/bin/nvim")));
            }
            other => panic!("{other:?}"),
        }
        assert!(
            matches!(
                start(&mut plane, child).body,
                ControlResponseBody::Error { .. }
            ),
            "a handoff is used once"
        );
        let owner = plane
            .live
            .as_ref()
            .unwrap()
            .resume_record(pane_id)
            .unwrap()
            .owner;
        assert_eq!(owner.map(|owner| owner.pid), Some(child));
        let failed = plane.handle(ControlRequest::ResumeFailed {
            version: PROTOCOL_VERSION,
            request_id: 10,
            handoff: id.clone(),
        });
        assert!(matches!(failed.body, ControlResponseBody::Ok { .. }));
        assert!(plane
            .live
            .as_ref()
            .unwrap()
            .resume_record(pane_id)
            .is_none());
        // Not resumed: the record stays for the next restart, with no handoff,
        // and says why.
        assert_eq!(
            plane.restore_resume(pane_id, record, None, Some("not trusted here")),
            None
        );
        let kept = plane.live.as_ref().unwrap().resume_record(pane_id).unwrap();
        assert_eq!(kept.not_resumed.as_deref(), Some("not trusted here"));
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn a_record_reported_as_another_user_is_discarded_on_restore() {
        let domain = Domain::bootstrap("resume-uid").unwrap();
        let session = domain.sessions().next().unwrap();
        let window = session.windows[0];
        let pane_id = domain.window(window).unwrap().layout.panes()[0].get();
        let mut plane = ControlPlane::new_live(
            domain,
            [WindowBounds {
                window_id: window.get(),
                cols: 80,
                rows: 24,
            }],
            Some(32),
            [(pane_id, env_report_spawn())],
            None,
        )
        .unwrap();
        let mine = crate::program_resume::server_uid().unwrap();
        let record = |uid: u32| -> crate::program_resume::ResumeRecord {
            serde_json::from_value(serde_json::json!({
                "argv": ["nvim", "notes.md"],
                "cwd": "/tmp",
                "reported_at": 1,
                "uid": uid,
            }))
            .unwrap()
        };
        assert_eq!(
            plane.restore_resume(pane_id, record(mine.wrapping_add(1)), None, None),
            None
        );
        assert!(
            plane
                .live
                .as_ref()
                .unwrap()
                .resume_record(pane_id)
                .is_none(),
            "another user's record is not kept"
        );
        // The same record from this user is kept, so the test sees the difference.
        assert_eq!(
            plane.restore_resume(pane_id, record(mine), None, None),
            None
        );
        assert!(plane
            .live
            .as_ref()
            .unwrap()
            .resume_record(pane_id)
            .is_some());
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    #[test]
    fn an_accepted_or_cleared_record_changes_the_captured_workspace() {
        use std::os::unix::fs::PermissionsExt;
        let domain = Domain::bootstrap("resume-save").unwrap();
        let session = domain.sessions().next().unwrap();
        let window = session.windows[0];
        let pane_id = domain.window(window).unwrap().layout.panes()[0].get();
        let mut plane = ControlPlane::new_live(
            domain,
            [WindowBounds {
                window_id: window.get(),
                cols: 80,
                rows: 24,
            }],
            Some(32),
            [(pane_id, env_report_spawn())],
            None,
        )
        .unwrap();
        let dir = std::env::temp_dir().join(format!("resume-save-{}", std::process::id()));
        let socket = dir.join("run").join("pmux.sock");
        let saved_argv = |plane: &ControlPlane| {
            let saved = plane.saved_workspace().unwrap();
            saved.write(&socket).unwrap();
            let text = std::fs::read_to_string(crate::workspace::path(&socket)).unwrap();
            let json: serde_json::Value = serde_json::from_str(&text).unwrap();
            json["sessions"][0]["windows"][0]["panes"][0]["resume_record"]["argv"].clone()
        };
        assert!(saved_argv(&plane).is_null());
        let record: crate::program_resume::ResumeRecord =
            serde_json::from_value(serde_json::json!({
                "argv": ["nvim", "notes.md"],
                "cwd": "/tmp",
                "reported_at": 1,
                "uid": crate::program_resume::server_uid().unwrap(),
            }))
            .unwrap();
        plane.restore_resume(pane_id, record, None, None);
        assert_eq!(saved_argv(&plane), serde_json::json!(["nvim", "notes.md"]));
        let mode = std::fs::metadata(crate::workspace::path(&socket))
            .unwrap()
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600, "the saved record stays private");
        plane.live.as_mut().unwrap().resume_failed(pane_id);
        assert!(saved_argv(&plane).is_null(), "a cleared record is not kept");
        std::fs::remove_dir_all(&dir).ok();
    }

    #[test]
    fn live_spawn_and_split_stamp_prism_guest_env() {
        let domain = Domain::bootstrap("guest").unwrap();
        let session = domain.sessions().next().unwrap();
        let window = session.windows[0];
        let pane = domain.window(window).unwrap().layout.panes()[0];
        let pane_id = pane.get();
        // An 80-column pane wraps a long temp path, so the SOCK= line would
        // no longer contain the path as one string. Keep this absolute and short.
        let socket = reported_guest_socket("prism-pm122-guest.sock");
        let mut plane = ControlPlane::new_live(
            domain,
            [WindowBounds {
                window_id: window.get(),
                cols: 80,
                rows: 24,
            }],
            Some(32),
            [(pane_id, env_report_spawn())],
            Some(socket.clone()),
        )
        .unwrap();
        let client = register_live_client(&mut plane);
        // Wait for the last printf. Returning on PANE= races the HAS_SESSION line
        // under act (slower drain than a host cargo test).
        let text = wait_live_text(&mut plane, client, pane_id, "HAS_SESSION=0");
        assert!(text.contains(&format!("PANE={pane_id}")), "{text:?}");
        assert!(
            text.contains(&format!("SOCK={}", socket.display())),
            "{text:?}"
        );

        let split = plane.handle(ControlRequest::Split {
            version: PROTOCOL_VERSION,
            request_id: 2,
            window_id: window.get(),
            target_pane_id: pane_id,
            axis: AxisWire::Horizontal,
            ratio: 0.5,
            spawn: env_report_spawn(),
            client_id: None,
        });
        assert!(
            matches!(split.body, ControlResponseBody::Ok { .. }),
            "{split:?}"
        );
        let new_pane = plane.snapshot().unwrap().sessions[0].windows[0]
            .panes
            .iter()
            .find(|candidate| candidate.id != pane_id)
            .unwrap()
            .id;
        assert_ne!(new_pane, pane_id);
        let split_text = wait_live_text(&mut plane, client, new_pane, "HAS_SESSION=0");
        assert!(
            split_text.contains(&format!("PANE={new_pane}")),
            "{split_text:?}"
        );
        assert!(
            split_text.contains(&format!("SOCK={}", socket.display())),
            "{split_text:?}"
        );
        assert!(
            !split_text.contains(&format!("PANE={pane_id}\n")),
            "split child must not keep the parent pane id: {split_text:?}"
        );
    }

    #[test]
    fn stale_checkpoint_capture_is_discarded_before_submission() {
        let (mut plane, window, pane) = live_fixture("STALE");
        let client = register_live_client(&mut plane);
        wait_live_text(&mut plane, client, pane, "STALE");
        let split = plane.handle(ControlRequest::Split {
            version: PROTOCOL_VERSION,
            request_id: 2,
            window_id: window,
            target_pane_id: pane,
            axis: AxisWire::Horizontal,
            ratio: 0.5,
            spawn: spawn(),
            client_id: None,
        });
        assert!(
            matches!(split.body, ControlResponseBody::Ok { .. }),
            "{split:?}"
        );

        let path = socket_path().with_extension("json");
        plane.set_pane_log_path(path.clone()).unwrap();
        plane.maybe_persist_pane_logs();
        assert!(plane.pane_log_capture.is_some());

        let session_id = plane.snapshot().unwrap().sessions[0].id;
        let renamed = plane.handle(ControlRequest::NameSession {
            version: PROTOCOL_VERSION,
            request_id: 3,
            session_id,
            name: "renamed".into(),
            agent_id: None,
        });
        assert!(
            matches!(renamed.body, ControlResponseBody::Ok { .. }),
            "{renamed:?}"
        );
        plane.maybe_persist_pane_logs();
        assert!(plane.pane_log_capture.is_none());
        assert!(!path.exists());

        plane.last_pane_log_persist = Some(Instant::now() - PERSIST_CADENCE);
        plane.maybe_persist_pane_logs();
        plane.maybe_persist_pane_logs();
        let deadline = Instant::now() + Duration::from_secs(2);
        while plane.pane_log_pending_mark.is_some() {
            plane.maybe_persist_pane_logs();
            assert!(
                Instant::now() < deadline,
                "replacement checkpoint did not complete"
            );
            thread::sleep(Duration::from_millis(5));
        }

        let persisted = read_persist(&path).unwrap();
        assert!(persisted.panes.iter().all(|pane| pane.session == "renamed"));
        assert!(persisted.panes.iter().any(|pane| {
            pane.tail.iter().any(|frame| {
                matches!(&frame.event, PaneEvent::Output { bytes } if bytes.windows(5).any(|window| window == b"STALE"))
            })
        }));
        drop(plane);
        let _ = fs::remove_file(path);
    }

    #[test]
    fn move_pane_across_sessions_keeps_pane_and_socket_env() {
        let domain = Domain::bootstrap("guest-move").unwrap();
        let session = domain.sessions().next().unwrap();
        let src_session = session.id.get();
        let window = session.windows[0];
        let pane = domain.window(window).unwrap().layout.panes()[0];
        let pane_id = pane.get();
        let socket = reported_guest_socket("prism-pm122-move.sock");
        let mut plane = ControlPlane::new_live(
            domain,
            [WindowBounds {
                window_id: window.get(),
                cols: 80,
                rows: 24,
            }],
            Some(32),
            [(pane_id, env_report_spawn())],
            Some(socket.clone()),
        )
        .unwrap();
        let client = register_live_client(&mut plane);
        let before = wait_live_text(&mut plane, client, pane_id, "HAS_SESSION=0");
        assert!(before.contains(&format!("PANE={pane_id}")), "{before:?}");
        assert!(
            before.contains(&format!("SOCK={}", socket.display())),
            "{before:?}"
        );
        let pid = pane_content(plane.handle(ControlRequest::ReadPane {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: client,
            pane_id,
        }))
        .child_pid
        .expect("live pane has a child pid");

        let created = plane.handle(ControlRequest::CreateSession {
            version: PROTOCOL_VERSION,
            request_id: 4,
            name: "other".into(),
            spawn: live_shell_spawn("DST"),
            cols: Some(80),
            rows: Some(24),
            agent_id: None,
            derive_agent_id: false,
            headless: false,
        });
        let (dst_session, dst_window, dst_pane) = session_ids(&created);
        assert_ne!(dst_session, src_session);

        let moved = plane.handle(ControlRequest::MovePane {
            version: PROTOCOL_VERSION,
            request_id: 5,
            from_window_id: window.get(),
            to_window_id: dst_window,
            pane_id,
            target_pane_id: dst_pane,
            axis: AxisWire::Horizontal,
            ratio: 0.5,
            client_id: None,
        });
        assert!(
            matches!(moved.body, ControlResponseBody::Ok { .. }),
            "{moved:?}"
        );

        let after = pane_content(plane.handle(ControlRequest::ReadPane {
            version: PROTOCOL_VERSION,
            request_id: 6,
            client_id: client,
            pane_id,
        }));
        assert!(after.child_alive, "{after:?}");
        assert_eq!(after.child_pid, Some(pid));
        let after_text = after.lines.join("\n");
        assert!(
            after_text.contains(&format!("PANE={pane_id}")),
            "{after_text:?}"
        );
        assert!(
            after_text.contains(&format!("SOCK={}", socket.display())),
            "{after_text:?}"
        );
        assert!(after_text.contains("HAS_SESSION=0"), "{after_text:?}");

        let snapshot = plane.snapshot().unwrap();
        let dest = snapshot
            .sessions
            .iter()
            .find(|session| session.id == dst_session)
            .unwrap();
        assert!(dest
            .windows
            .iter()
            .any(|window| window.panes.iter().any(|candidate| candidate.id == pane_id)));
    }

    #[cfg(unix)]
    #[test]
    fn phase2b_live_server_client_disconnect_preserves_pty_and_emulator() {
        let (plane, _, pane) = live_fixture("READY");
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();

        let mut first = UnixStream::connect(server.path()).unwrap();
        let first_client = registered_client(request(
            &mut first,
            &ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        ));
        assert!(matches!(
            request(
                &mut first,
                &ControlRequest::Snapshot {
                    version: PROTOCOL_VERSION,
                    request_id: 2,
                },
            )
            .body,
            ControlResponseBody::Ok { .. }
        ));
        assert!(matches!(
            request(
                &mut first,
                &ControlRequest::AcquireLease {
                    version: PROTOCOL_VERSION,
                    request_id: 3,
                    client_id: first_client,
                    pane_id: pane,
                },
            )
            .body,
            ControlResponseBody::Ok { .. }
        ));
        let queued = request(
            &mut first,
            &ControlRequest::WritePane {
                version: PROTOCOL_VERSION,
                request_id: 4,
                client_id: first_client,
                pane_id: pane,
                data: "alpha\n".into(),
            },
        );
        assert!(matches!(
            queued.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::WriteQueued { nbytes: 6, .. }
            }
        ));
        let mut request_id = 5;
        let before_detach = wait_for_pane_text(
            &mut first,
            &mut request_id,
            first_client,
            pane,
            "ECHO:alpha",
        );
        assert!(before_detach.child_alive);
        drop(first);
        thread::sleep(Duration::from_millis(30));

        let mut second = UnixStream::connect(server.path()).unwrap();
        let second_client = registered_client(request(
            &mut second,
            &ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        ));
        assert_ne!(first_client, second_client);
        let snapshot = request(
            &mut second,
            &ControlRequest::Snapshot {
                version: PROTOCOL_VERSION,
                request_id: 2,
            },
        );
        let controller = match snapshot.body {
            ControlResponseBody::Ok {
                response: ControlResponseData::Snapshot { snapshot },
            } => snapshot.sessions[0].windows[0].panes[0].controller_id,
            other => panic!("expected snapshot, got {other:?}"),
        };
        assert_eq!(
            controller, None,
            "disconnect must clear, not transfer, lease"
        );
        let after_detach = pane_content(request(
            &mut second,
            &ControlRequest::ReadPane {
                version: PROTOCOL_VERSION,
                request_id: 3,
                client_id: second_client,
                pane_id: pane,
            },
        ));
        assert!(after_detach.child_alive);
        assert!(after_detach.lines.join("\n").contains("ECHO:alpha"));
        assert!(after_detach.revision >= before_detach.revision);
    }

    #[test]
    fn phase2b_live_server_topology_mutations_keep_runtime_in_lockstep() {
        let (plane, window, pane) = live_fixture("FIRST");
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let mut stream = UnixStream::connect(server.path()).unwrap();
        let client = registered_client(request(
            &mut stream,
            &ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        ));
        let _ = request(
            &mut stream,
            &ControlRequest::Snapshot {
                version: PROTOCOL_VERSION,
                request_id: 2,
            },
        );
        let _ = request(
            &mut stream,
            &ControlRequest::AcquireLease {
                version: PROTOCOL_VERSION,
                request_id: 3,
                client_id: client,
                pane_id: pane,
            },
        );
        let split = request(
            &mut stream,
            &ControlRequest::Split {
                version: PROTOCOL_VERSION,
                request_id: 4,
                window_id: window,
                target_pane_id: pane,
                axis: AxisWire::Horizontal,
                ratio: 0.5,
                spawn: live_shell_spawn("SECOND"),
                client_id: Some(client),
            },
        );
        assert!(matches!(split.body, ControlResponseBody::Ok { .. }));
        let snapshot = request(
            &mut stream,
            &ControlRequest::Snapshot {
                version: PROTOCOL_VERSION,
                request_id: 5,
            },
        );
        let new_pane = match snapshot.body {
            ControlResponseBody::Ok {
                response: ControlResponseData::Snapshot { snapshot },
            } => {
                snapshot.sessions[0].windows[0]
                    .panes
                    .iter()
                    .find(|candidate| candidate.id != pane)
                    .unwrap()
                    .id
            }
            other => panic!("expected snapshot, got {other:?}"),
        };
        let mut request_id = 6;
        let content = wait_for_pane_text(&mut stream, &mut request_id, client, new_pane, "SECOND");
        assert_eq!((content.cols, content.rows), (40, 24));

        let resize = request(
            &mut stream,
            &ControlRequest::Resize {
                version: PROTOCOL_VERSION,
                request_id,
                window_id: window,
                cols: 100,
                rows: 30,
                cell_width_px: None,
                cell_height_px: None,
                fit: false,
                host: false,
                client_id: None,
            },
        );
        request_id += 1;
        assert!(matches!(resize.body, ControlResponseBody::Ok { .. }));
        let resized = pane_content(request(
            &mut stream,
            &ControlRequest::ReadPane {
                version: PROTOCOL_VERSION,
                request_id,
                client_id: client,
                pane_id: new_pane,
            },
        ));
        request_id += 1;
        assert_eq!((resized.cols, resized.rows), (50, 30));

        let close = request(
            &mut stream,
            &ControlRequest::Close {
                version: PROTOCOL_VERSION,
                request_id,
                window_id: window,
                pane_id: new_pane,
                prior_focus_id: pane,
                client_id: None,
            },
        );
        request_id += 1;
        assert!(matches!(close.body, ControlResponseBody::Ok { .. }));
        let stale = request(
            &mut stream,
            &ControlRequest::ReadPane {
                version: PROTOCOL_VERSION,
                request_id,
                client_id: client,
                pane_id: new_pane,
            },
        );
        assert_eq!(error_code(&stale), ControlErrorCode::StaleId);
    }

    #[test]
    fn phase2b_idle_attach_survives_bounded_read_timeouts() {
        let (plane, _, pane) = live_fixture("IDLE");
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let mut stream = UnixStream::connect(server.path()).unwrap();
        let client = registered_client(request(
            &mut stream,
            &ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        ));
        thread::sleep(IO_TIMEOUT + Duration::from_millis(100));
        let acquire = request(
            &mut stream,
            &ControlRequest::AcquireLease {
                version: PROTOCOL_VERSION,
                request_id: 2,
                client_id: client,
                pane_id: pane,
            },
        );
        assert!(matches!(acquire.body, ControlResponseBody::Ok { .. }));
    }

    fn event_batch(response: ControlResponse) -> EventBatch {
        match response.body {
            ControlResponseBody::Ok {
                response: ControlResponseData::Events { batch },
            } => batch,
            other => panic!("expected events, got {other:?}"),
        }
    }

    fn wait_for_output_activity(
        stream: &mut UnixStream,
        request_id: &mut u64,
        pane_id: u64,
    ) -> (u64, u64, bool) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            let batch = event_batch(request(
                stream,
                &ControlRequest::Events {
                    version: PROTOCOL_VERSION,
                    request_id: *request_id,
                    after_sequence: 0,
                    limit: None,
                },
            ));
            *request_id += 1;
            let hits: Vec<_> = batch
                .events
                .iter()
                .filter_map(|envelope| match envelope.event {
                    Event::OutputActivity {
                        pane_id: id,
                        revision,
                        child_alive,
                    } if id == pane_id => Some((envelope.sequence, revision, child_alive)),
                    _ => None,
                })
                .collect();
            if let Some(&hit) = hits.last() {
                assert_eq!(hits.len(), 1, "activity must coalesce per pane: {hits:?}");
                return hit;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("pane {pane_id} never published OutputActivity");
    }

    #[test]
    fn phase2b_output_activity_is_emitted_and_coalesced() {
        let (plane, window, pane) = live_fixture("ACT");
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let mut stream = UnixStream::connect(server.path()).unwrap();
        let client = registered_client(request(
            &mut stream,
            &ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        ));
        assert!(matches!(
            request(
                &mut stream,
                &ControlRequest::Snapshot {
                    version: PROTOCOL_VERSION,
                    request_id: 2,
                },
            )
            .body,
            ControlResponseBody::Ok { .. }
        ));
        assert!(matches!(
            request(
                &mut stream,
                &ControlRequest::AcquireLease {
                    version: PROTOCOL_VERSION,
                    request_id: 3,
                    client_id: client,
                    pane_id: pane,
                },
            )
            .body,
            ControlResponseBody::Ok { .. }
        ));
        let mut request_id = 4;
        let _ = wait_for_pane_text(&mut stream, &mut request_id, client, pane, "ACT");
        assert!(matches!(
            request(
                &mut stream,
                &ControlRequest::WritePane {
                    version: PROTOCOL_VERSION,
                    request_id,
                    client_id: client,
                    pane_id: pane,
                    data: "one\r".into(),
                },
            )
            .body,
            ControlResponseBody::Ok { .. }
        ));
        request_id += 1;
        let _ = wait_for_pane_text(&mut stream, &mut request_id, client, pane, "ECHO:one");
        let (seq1, rev1, alive1) = wait_for_output_activity(&mut stream, &mut request_id, pane);
        assert!(alive1);
        assert!(rev1 > 0);

        assert!(matches!(
            request(
                &mut stream,
                &ControlRequest::WritePane {
                    version: PROTOCOL_VERSION,
                    request_id,
                    client_id: client,
                    pane_id: pane,
                    data: "two\r".into(),
                },
            )
            .body,
            ControlResponseBody::Ok { .. }
        ));
        request_id += 1;
        let _ = wait_for_pane_text(&mut stream, &mut request_id, client, pane, "ECHO:two");
        let (seq2, rev2, _) = wait_for_output_activity(&mut stream, &mut request_id, pane);
        assert_eq!(seq2, seq1, "second burst must update the same ring entry");
        assert!(rev2 >= rev1);

        assert!(matches!(
            request(
                &mut stream,
                &ControlRequest::Split {
                    version: PROTOCOL_VERSION,
                    request_id,
                    window_id: window,
                    target_pane_id: pane,
                    axis: AxisWire::Horizontal,
                    ratio: 0.5,
                    spawn: live_shell_spawn("SECOND"),
                    client_id: Some(client),
                },
            )
            .body,
            ControlResponseBody::Ok { .. }
        ));
        request_id += 1;
        let snapshot = request(
            &mut stream,
            &ControlRequest::Snapshot {
                version: PROTOCOL_VERSION,
                request_id,
            },
        );
        request_id += 1;
        let new_pane = match snapshot.body {
            ControlResponseBody::Ok {
                response: ControlResponseData::Snapshot { snapshot },
            } => {
                snapshot.sessions[0].windows[0]
                    .panes
                    .iter()
                    .find(|candidate| candidate.id != pane)
                    .unwrap()
                    .id
            }
            other => panic!("expected snapshot, got {other:?}"),
        };
        let _ = wait_for_pane_text(&mut stream, &mut request_id, client, new_pane, "SECOND");
        let (seq_new, _, alive_new) =
            wait_for_output_activity(&mut stream, &mut request_id, new_pane);
        assert!(alive_new);
        assert!(seq_new > seq1);
    }

    fn window_ids(response: &ControlResponse) -> (u64, u64, u64) {
        match &response.body {
            ControlResponseBody::Ok {
                response:
                    ControlResponseData::Window {
                        session_id,
                        window_id,
                        pane_id,
                        ..
                    },
            } => (*session_id, *window_id, *pane_id),
            other => panic!("expected window response, got {other:?}"),
        }
    }

    #[test]
    fn create_window_raw_json_round_trip_and_stale_ids_are_unsequenced() {
        let (mut plane, _, _) = fixture(8);
        let session = plane.snapshot().unwrap().sessions[0].id;
        let encoded = serde_json::to_string(&ControlRequest::CreateWindow {
            version: PROTOCOL_VERSION,
            request_id: 1,
            session_id: session,
            title: "work".into(),
            spawn: spawn(),
            cols: Some(80),
            rows: Some(24),
        })
        .unwrap();
        assert!(encoded.contains("\"type\":\"create_window\""));
        let decoded: ControlRequest = serde_json::from_str(&encoded).unwrap();
        let created = plane.handle(decoded);
        let (_, window, pane) = window_ids(&created);
        assert_eq!(plane.snapshot().unwrap().sessions[0].windows.len(), 2);
        assert_ne!(
            pane,
            plane.snapshot().unwrap().sessions[0].windows[0].panes[0].id
        );
        assert!(plane.snapshot().unwrap().sessions[0]
            .windows
            .iter()
            .any(|w| w.id == window));

        let stale = plane.handle(ControlRequest::DestroyWindow {
            version: PROTOCOL_VERSION,
            request_id: 2,
            window_id: 99,
        });
        assert_eq!(error_code(&stale), ControlErrorCode::StaleId);
        assert_eq!(plane.sequence(), 1);

        let stale_session = plane.handle(ControlRequest::CreateWindow {
            version: PROTOCOL_VERSION,
            request_id: 3,
            session_id: 99,
            title: "ghost".into(),
            spawn: spawn(),
            cols: None,
            rows: None,
        });
        assert_eq!(error_code(&stale_session), ControlErrorCode::StaleId);
        assert_eq!(plane.sequence(), 1);
    }

    #[test]
    fn rename_window_raw_json_round_trip_and_stale_ids_are_unsequenced() {
        let (mut plane, window, _) = fixture(8);
        let encoded = serde_json::to_string(&ControlRequest::RenameWindow {
            version: PROTOCOL_VERSION,
            request_id: 1,
            window_id: window,
            title: "  work  ".into(),
        })
        .unwrap();
        assert!(encoded.contains("\"type\":\"rename_window\""));
        let decoded: ControlRequest = serde_json::from_str(&encoded).unwrap();
        let renamed = plane.handle(decoded);
        match renamed.body {
            ControlResponseBody::Ok {
                response:
                    ControlResponseData::Window {
                        window_id, title, ..
                    },
            } => {
                assert_eq!(window_id, window);
                assert_eq!(title, "work");
            }
            other => panic!("{other:?}"),
        }
        assert_eq!(
            plane.snapshot().unwrap().sessions[0].windows[0].title,
            "work"
        );
        assert_eq!(plane.sequence(), 1);

        let stale = plane.handle(ControlRequest::RenameWindow {
            version: PROTOCOL_VERSION,
            request_id: 2,
            window_id: 99,
            title: "ghost".into(),
        });
        assert_eq!(error_code(&stale), ControlErrorCode::StaleId);
        assert_eq!(plane.sequence(), 1);

        let empty = plane.handle(ControlRequest::RenameWindow {
            version: PROTOCOL_VERSION,
            request_id: 3,
            window_id: window,
            title: "   ".into(),
        });
        assert_eq!(error_code(&empty), ControlErrorCode::InvalidRequest);
        assert_eq!(plane.sequence(), 1);

        let huge = plane.handle(ControlRequest::RenameWindow {
            version: PROTOCOL_VERSION,
            request_id: 4,
            window_id: window,
            title: "x".repeat(65),
        });
        assert_eq!(error_code(&huge), ControlErrorCode::InvalidRequest);
        assert_eq!(plane.sequence(), 1);
        assert_eq!(
            plane.snapshot().unwrap().sessions[0].windows[0].title,
            "work"
        );
    }

    #[test]
    fn rename_pane_sets_clears_and_rejects_bad_titles() {
        let (mut plane, _, pane) = fixture(8);
        let before = plane.sequence();
        let renamed = plane.handle(ControlRequest::RenamePane {
            version: PROTOCOL_VERSION,
            request_id: 1,
            pane_id: pane,
            title: "  build  ".into(),
        });
        assert!(
            matches!(renamed.body, ControlResponseBody::Ok { .. }),
            "{renamed:?}"
        );
        assert_eq!(
            plane.domain.pane(pane_id(pane).unwrap()).unwrap().title,
            "build"
        );
        assert!(
            plane
                .domain
                .pane(pane_id(pane).unwrap())
                .unwrap()
                .title_pinned,
            "rename pins OSC 0/2"
        );
        assert!(plane.sequence() > before, "rename is sequenced");
        let snapshot = plane.handle(ControlRequest::Snapshot {
            version: PROTOCOL_VERSION,
            request_id: 2,
        });
        let text = serde_json::to_string(&snapshot).unwrap();
        assert!(text.contains("\"title\":\"build\""), "{text}");
        assert!(text.contains("\"title_pinned\":true"), "{text}");

        let cleared = plane.handle(ControlRequest::RenamePane {
            version: PROTOCOL_VERSION,
            request_id: 3,
            pane_id: pane,
            title: String::new(),
        });
        assert!(matches!(cleared.body, ControlResponseBody::Ok { .. }));
        assert_eq!(plane.domain.pane(pane_id(pane).unwrap()).unwrap().title, "");
        assert!(
            !plane
                .domain
                .pane(pane_id(pane).unwrap())
                .unwrap()
                .title_pinned,
            "empty rename unpins"
        );

        let mid = plane.sequence();
        let control = plane.handle(ControlRequest::RenamePane {
            version: PROTOCOL_VERSION,
            request_id: 4,
            pane_id: pane,
            title: "bad\u{7}".into(),
        });
        assert_eq!(error_code(&control), ControlErrorCode::InvalidRequest);
        let long = plane.handle(ControlRequest::RenamePane {
            version: PROTOCOL_VERSION,
            request_id: 5,
            pane_id: pane,
            title: "x".repeat(65),
        });
        assert_eq!(error_code(&long), ControlErrorCode::InvalidRequest);
        let stale = plane.handle(ControlRequest::RenamePane {
            version: PROTOCOL_VERSION,
            request_id: 6,
            pane_id: 999_999,
            title: "ghost".into(),
        });
        assert_eq!(error_code(&stale), ControlErrorCode::StaleId);
        assert_eq!(plane.sequence(), mid, "rejections are unsequenced");
    }

    #[test]
    fn set_pane_label_sets_clears_reports_and_names_the_holder_of_a_taken_label() {
        let (mut plane, _, pane) = fixture(8);
        let first = pane_id(pane).unwrap();
        let window = plane.domain.pane_owner(first).unwrap();
        let second = plane
            .domain
            .split_pane(
                window,
                first,
                crate::layout::Axis::Horizontal,
                0.5,
                Some((80, 24, 2, 1)),
            )
            .unwrap();
        let before = plane.sequence();
        let set = |plane: &mut ControlPlane, id: u64, pane_id: u64, label: Option<&str>| {
            plane.handle(ControlRequest::SetPaneLabel {
                version: PROTOCOL_VERSION,
                request_id: id,
                pane_id,
                label: label.map(str::to_string),
            })
        };
        let ok = set(&mut plane, 1, pane, Some("Build"));
        assert!(matches!(ok.body, ControlResponseBody::Ok { .. }), "{ok:?}");
        assert_eq!(
            plane.domain.pane(first).unwrap().label.as_deref(),
            Some("Build")
        );
        assert!(plane.sequence() > before, "a label change is sequenced");
        let snapshot = plane.handle(ControlRequest::Snapshot {
            version: PROTOCOL_VERSION,
            request_id: 2,
        });
        let text = serde_json::to_string(&snapshot).unwrap();
        assert!(text.contains("\"label\":\"Build\""), "{text}");

        let mid = plane.sequence();
        let taken = set(&mut plane, 3, second.get(), Some("build"));
        assert_eq!(error_code(&taken), ControlErrorCode::InvalidRequest);
        let ControlResponseBody::Error { error } = &taken.body else {
            panic!("{taken:?}");
        };
        assert!(
            error.message.contains(&format!("pane {pane}")),
            "names the holder: {}",
            error.message
        );
        let bad = set(&mut plane, 4, second.get(), Some("12"));
        assert_eq!(error_code(&bad), ControlErrorCode::InvalidRequest);
        let stale = set(&mut plane, 5, 999_999, Some("ghost"));
        assert_eq!(error_code(&stale), ControlErrorCode::StaleId);
        assert_eq!(plane.sequence(), mid, "rejections are unsequenced");
        assert_eq!(plane.domain.pane(second).unwrap().label, None);

        let cleared = set(&mut plane, 6, pane, None);
        assert!(matches!(cleared.body, ControlResponseBody::Ok { .. }));
        assert_eq!(plane.domain.pane(first).unwrap().label, None);
        let reused = set(&mut plane, 7, second.get(), Some("build"));
        assert!(matches!(reused.body, ControlResponseBody::Ok { .. }));
        let snapshot = plane.handle(ControlRequest::Snapshot {
            version: PROTOCOL_VERSION,
            request_id: 8,
        });
        let text = serde_json::to_string(&snapshot).unwrap();
        assert!(!text.contains("\"label\":\"Build\""), "{text}");
        assert!(text.contains("\"label\":\"build\""), "{text}");
    }

    #[test]
    fn set_pane_status_round_trip_and_rejections_are_unsequenced() {
        let (mut plane, _, pane) = fixture(8);
        let encoded = serde_json::to_string(&ControlRequest::SetPaneStatus {
            version: PROTOCOL_VERSION,
            request_id: 1,
            pane_id: pane,
            text: Some("  build ok  ".into()),
        })
        .unwrap();
        assert!(encoded.contains("\"type\":\"set_pane_status\""));
        let decoded: ControlRequest = serde_json::from_str(&encoded).unwrap();
        let set = plane.handle(decoded);
        assert!(matches!(
            set.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::Mutation { .. }
            }
        ));
        assert_eq!(
            plane.snapshot().unwrap().sessions[0].windows[0].panes[0]
                .status
                .as_deref(),
            Some("build ok")
        );
        assert_eq!(plane.sequence(), 1);

        let cleared = plane.handle(ControlRequest::SetPaneStatus {
            version: PROTOCOL_VERSION,
            request_id: 2,
            pane_id: pane,
            text: None,
        });
        assert!(matches!(cleared.body, ControlResponseBody::Ok { .. }));
        assert_eq!(
            plane.snapshot().unwrap().sessions[0].windows[0].panes[0].status,
            None
        );
        assert_eq!(plane.sequence(), 2);

        let _ = plane.handle(ControlRequest::SetPaneStatus {
            version: PROTOCOL_VERSION,
            request_id: 3,
            pane_id: pane,
            text: Some("keep".into()),
        });
        assert_eq!(plane.sequence(), 3);
        assert_eq!(
            plane.snapshot().unwrap().sessions[0].windows[0].panes[0]
                .status
                .as_deref(),
            Some("keep")
        );

        let stale = plane.handle(ControlRequest::SetPaneStatus {
            version: PROTOCOL_VERSION,
            request_id: 4,
            pane_id: 99,
            text: Some("ghost".into()),
        });
        assert_eq!(error_code(&stale), ControlErrorCode::StaleId);
        assert_eq!(plane.sequence(), 3);
        assert_eq!(
            plane.snapshot().unwrap().sessions[0].windows[0].panes[0]
                .status
                .as_deref(),
            Some("keep")
        );

        let huge = plane.handle(ControlRequest::SetPaneStatus {
            version: PROTOCOL_VERSION,
            request_id: 5,
            pane_id: pane,
            text: Some("x".repeat(65)),
        });
        assert_eq!(error_code(&huge), ControlErrorCode::InvalidRequest);
        assert_eq!(plane.sequence(), 3);

        let esc = plane.handle(ControlRequest::SetPaneStatus {
            version: PROTOCOL_VERSION,
            request_id: 6,
            pane_id: pane,
            text: Some("a\u{1b}[31mb".into()),
        });
        assert_eq!(error_code(&esc), ControlErrorCode::InvalidRequest);
        assert_eq!(plane.sequence(), 3);

        let tab = plane.handle(ControlRequest::SetPaneStatus {
            version: PROTOCOL_VERSION,
            request_id: 7,
            pane_id: pane,
            text: Some("a\tb".into()),
        });
        assert_eq!(error_code(&tab), ControlErrorCode::InvalidRequest);
        assert_eq!(plane.sequence(), 3);
        assert_eq!(
            plane.snapshot().unwrap().sessions[0].windows[0].panes[0]
                .status
                .as_deref(),
            Some("keep")
        );

        let empty = plane.handle(ControlRequest::SetPaneStatus {
            version: PROTOCOL_VERSION,
            request_id: 8,
            pane_id: pane,
            text: Some("   ".into()),
        });
        assert!(matches!(empty.body, ControlResponseBody::Ok { .. }));
        assert_eq!(
            plane.snapshot().unwrap().sessions[0].windows[0].panes[0].status,
            None
        );
    }

    #[test]
    fn set_sync_input_round_trip_and_stale_window_is_unsequenced() {
        let (mut plane, window, _) = fixture(8);
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let registered = plane.sequence();
        let encoded = serde_json::to_string(&ControlRequest::SetSyncInput {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: client,
            window_id: window,
            enabled: true,
        })
        .unwrap();
        assert!(encoded.contains("\"type\":\"set_sync_input\""));
        let decoded: ControlRequest = serde_json::from_str(&encoded).unwrap();
        let set = plane.handle(decoded);
        assert!(matches!(
            set.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::Mutation { .. }
            }
        ));
        assert!(plane.snapshot().unwrap().sessions[0].windows[0].sync_input);
        assert_eq!(plane.sequence(), registered + 1);

        let off = plane.handle(ControlRequest::SetSyncInput {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: client,
            window_id: window,
            enabled: false,
        });
        assert!(matches!(off.body, ControlResponseBody::Ok { .. }));
        assert!(!plane.snapshot().unwrap().sessions[0].windows[0].sync_input);
        assert_eq!(plane.sequence(), registered + 2);

        let stale = plane.handle(ControlRequest::SetSyncInput {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: client,
            window_id: 99,
            enabled: true,
        });
        assert_eq!(error_code(&stale), ControlErrorCode::StaleId);
        assert_eq!(plane.sequence(), registered + 2);
    }

    fn wait_live_echo(plane: &mut ControlPlane, pane: u64, needle: &str) {
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            plane.drain_for_test();
            if plane
                .live
                .as_ref()
                .and_then(|live| live.content(pane))
                .is_some_and(|content| content.lines.join("\n").contains(needle))
            {
                return;
            }
            thread::sleep(Duration::from_millis(10));
        }
        panic!("pane {pane} never contained {needle:?}");
    }

    #[cfg(unix)]
    #[test]
    fn write_pane_sync_fans_out_to_siblings_and_off_stays_focused() {
        let (mut plane, window, pane) = live_fixture("A");
        let client = register_live_client(&mut plane);
        wait_live_echo(&mut plane, pane, "A");
        let split = plane.handle(ControlRequest::Split {
            version: PROTOCOL_VERSION,
            request_id: 10,
            window_id: window,
            target_pane_id: pane,
            axis: AxisWire::Vertical,
            ratio: 0.5,
            spawn: live_shell_spawn("B"),
            client_id: None,
        });
        assert!(matches!(split.body, ControlResponseBody::Ok { .. }));
        let sibling = plane.snapshot().unwrap().sessions[0].windows[0]
            .panes
            .iter()
            .map(|p| p.id)
            .find(|id| *id != pane)
            .expect("sibling pane");
        wait_live_echo(&mut plane, sibling, "B");

        let _ = plane.handle(ControlRequest::AcquireLease {
            version: PROTOCOL_VERSION,
            request_id: 11,
            client_id: client,
            pane_id: pane,
        });
        let _ = plane.handle(ControlRequest::SetSyncInput {
            version: PROTOCOL_VERSION,
            request_id: 12,
            client_id: client,
            window_id: window,
            enabled: true,
        });
        let wrote = plane.handle(ControlRequest::WritePane {
            version: PROTOCOL_VERSION,
            request_id: 13,
            client_id: client,
            pane_id: pane,
            data: "hi\n".into(),
        });
        assert!(matches!(
            wrote.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::WriteQueued { .. }
            }
        ));
        wait_live_echo(&mut plane, pane, "ECHO:hi");
        wait_live_echo(&mut plane, sibling, "ECHO:hi");

        let _ = plane.handle(ControlRequest::SetSyncInput {
            version: PROTOCOL_VERSION,
            request_id: 14,
            client_id: client,
            window_id: window,
            enabled: false,
        });
        let wrote = plane.handle(ControlRequest::WritePane {
            version: PROTOCOL_VERSION,
            request_id: 15,
            client_id: client,
            pane_id: pane,
            data: "one\n".into(),
        });
        assert!(matches!(wrote.body, ControlResponseBody::Ok { .. }));
        wait_live_echo(&mut plane, pane, "ECHO:one");
        plane.drain_for_test();
        let sibling_text = plane
            .live
            .as_ref()
            .and_then(|live| live.content(sibling))
            .map(|content| content.lines.join("\n"))
            .unwrap_or_default();
        assert!(
            !sibling_text.contains("ECHO:one"),
            "sync off must not fan out: {sibling_text}"
        );
    }

    #[test]
    fn team_attention_coalesces_and_rejects_stale_ownership_and_revisions() {
        use crate::team_attention::AttentionAction;
        let (mut plane, _window, pane) = live_fixture("A");
        let client = register_live_client(&mut plane);
        let session = plane.domain.sessions().next().unwrap().id;
        let owner = "a".repeat(32);
        plane
            .domain
            .transfer_space_sessions(&[session], None, Some(&owner))
            .unwrap();
        plane
            .raise_attention(client, pane, "Choose a branch".into())
            .unwrap();
        let first = plane.team_attention[&pane].clone();
        let seq = plane.sequence();
        plane
            .raise_attention(client, pane, "Choose a branch".into())
            .unwrap();
        assert_eq!(plane.team_attention[&pane], first);
        assert_eq!(plane.sequence(), seq);
        assert!(plane
            .update_team_attention(
                client,
                pane,
                first.revision,
                "b".repeat(32),
                session.get(),
                AttentionAction::Resolve
            )
            .is_err());
        assert!(plane
            .update_team_attention(
                client,
                pane,
                first.revision,
                owner.clone(),
                session.get(),
                AttentionAction::Snooze { seconds: 0 }
            )
            .is_err());
        plane
            .update_team_attention(
                client,
                pane,
                first.revision,
                owner.clone(),
                session.get(),
                AttentionAction::Snooze { seconds: 10 },
            )
            .unwrap();
        assert!(!plane.team_attention[&pane].needs_input(now_unix_ms()));
        plane
            .raise_attention(client, pane, "Review changes".into())
            .unwrap();
        assert!(plane
            .update_team_attention(
                client,
                pane,
                first.revision,
                owner.clone(),
                session.get(),
                AttentionAction::Resolve
            )
            .is_err());
        let revision = plane.team_attention[&pane].revision;
        plane
            .attention
            .insert(pane, "mail replaced this hint".into());
        plane
            .update_team_attention(
                client,
                pane,
                revision,
                owner,
                session.get(),
                AttentionAction::Resolve,
            )
            .unwrap();
        assert!(plane.team_attention.is_empty());
        assert_eq!(plane.attention[&pane], "mail replaced this hint");
        let (mut restarted, _, other_pane) = live_fixture("A");
        let other_client = register_live_client(&mut restarted);
        restarted
            .raise_attention(other_client, other_pane, "Choose a branch".into())
            .unwrap();
        assert_ne!(
            restarted.team_attention[&other_pane].revision,
            first.revision
        );
        assert!(restarted.team_attention[&other_pane].revision < (1u64 << 53));
    }

    #[test]
    fn write_pane_clears_generic_attention_and_emits_event() {
        let (mut plane, _window, pane) = live_fixture("A");
        let client = register_live_client(&mut plane);
        wait_live_echo(&mut plane, pane, "A");
        let lease = plane.handle(ControlRequest::AcquireLease {
            version: PROTOCOL_VERSION,
            request_id: 10,
            client_id: client,
            pane_id: pane,
        });
        assert!(matches!(lease.body, ControlResponseBody::Ok { .. }));

        let raised = plane.handle(ControlRequest::RaiseAttention {
            version: PROTOCOL_VERSION,
            request_id: 11,
            client_id: client,
            pane_id: pane,
            message: "needs input".into(),
        });
        assert!(matches!(raised.body, ControlResponseBody::Ok { .. }));
        let raised_sequence = plane.sequence();
        assert_eq!(
            plane.attention.get(&pane).map(String::as_str),
            Some("needs input")
        );

        let wrote = plane.handle(ControlRequest::WritePane {
            version: PROTOCOL_VERSION,
            request_id: 12,
            client_id: client,
            pane_id: pane,
            data: "y".into(),
        });
        assert!(matches!(
            wrote.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::WriteQueued { .. }
            }
        ));
        assert!(!plane.attention.contains_key(&pane));
        assert!(!plane.team_attention.contains_key(&pane));
        let events = plane.events_after(raised_sequence, None).unwrap().events;
        assert!(events.iter().any(|envelope| matches!(
            envelope.event,
            Event::PaneAttentionCleared { pane_id } if pane_id == pane
        )));
    }

    #[cfg(unix)]
    #[test]
    fn write_pane_sync_rejects_observer_and_swallows_dead_sibling() {
        let (mut plane, window, pane) = live_fixture("A");
        let controller = register_live_client(&mut plane);
        wait_live_echo(&mut plane, pane, "A");
        let split = plane.handle(ControlRequest::Split {
            version: PROTOCOL_VERSION,
            request_id: 10,
            window_id: window,
            target_pane_id: pane,
            axis: AxisWire::Vertical,
            ratio: 0.5,
            spawn: live_shell_spawn("B"),
            client_id: None,
        });
        assert!(matches!(split.body, ControlResponseBody::Ok { .. }));
        let sibling = plane.snapshot().unwrap().sessions[0].windows[0]
            .panes
            .iter()
            .map(|p| p.id)
            .find(|id| *id != pane)
            .expect("sibling pane");
        wait_live_echo(&mut plane, sibling, "B");
        let _ = plane.handle(ControlRequest::AcquireLease {
            version: PROTOCOL_VERSION,
            request_id: 11,
            client_id: controller,
            pane_id: pane,
        });
        let _ = plane.handle(ControlRequest::SetSyncInput {
            version: PROTOCOL_VERSION,
            request_id: 12,
            client_id: controller,
            window_id: window,
            enabled: true,
        });

        let observer = match plane
            .handle(ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 13,
            })
            .body
        {
            ControlResponseBody::Ok {
                response: ControlResponseData::ClientRegistered { client_id },
            } => client_id,
            other => panic!("register observer: {other:?}"),
        };
        let observer_write = plane.handle(ControlRequest::WritePane {
            version: PROTOCOL_VERSION,
            request_id: 14,
            client_id: observer,
            pane_id: pane,
            data: "secret\n".into(),
        });
        assert_eq!(error_code(&observer_write), ControlErrorCode::NotController);

        if let Some(live) = plane.live.as_mut() {
            live.remove_pane(sibling);
        }
        let wrote = plane.handle(ControlRequest::WritePane {
            version: PROTOCOL_VERSION,
            request_id: 15,
            client_id: controller,
            pane_id: pane,
            data: "still\n".into(),
        });
        assert!(
            matches!(
                wrote.body,
                ControlResponseBody::Ok {
                    response: ControlResponseData::WriteQueued { .. }
                }
            ),
            "dead sibling must not fail the focused write: {wrote:?}"
        );
        wait_live_echo(&mut plane, pane, "ECHO:still");
    }

    #[test]
    fn move_pane_emits_one_event_and_rejects_same_window_unsequenced() {
        let (mut plane, src, first) = fixture(8);
        let session = plane.snapshot().unwrap().sessions[0].id;
        let created = plane.handle(ControlRequest::CreateWindow {
            version: PROTOCOL_VERSION,
            request_id: 1,
            session_id: session,
            title: "dst".into(),
            spawn: spawn(),
            cols: Some(80),
            rows: Some(24),
        });
        let (_, dst, target) = window_ids(&created);
        let split = plane.handle(ControlRequest::Split {
            version: PROTOCOL_VERSION,
            request_id: 2,
            window_id: src,
            target_pane_id: first,
            axis: AxisWire::Horizontal,
            ratio: 0.5,
            spawn: spawn(),
            client_id: None,
        });
        assert_eq!(mutation_sequence(&split), 2);
        let moved = plane.snapshot().unwrap().sessions[0].windows[0].panes[1].id;

        let before = plane.sequence();
        let same = plane.handle(ControlRequest::MovePane {
            version: PROTOCOL_VERSION,
            request_id: 3,
            from_window_id: src,
            to_window_id: src,
            pane_id: moved,
            target_pane_id: first,
            axis: AxisWire::Vertical,
            ratio: 0.5,
            client_id: None,
        });
        assert_eq!(error_code(&same), ControlErrorCode::StaleId);
        assert_eq!(plane.sequence(), before);

        let moved_resp = plane.handle(ControlRequest::MovePane {
            version: PROTOCOL_VERSION,
            request_id: 4,
            from_window_id: src,
            to_window_id: dst,
            pane_id: moved,
            target_pane_id: target,
            axis: AxisWire::Vertical,
            ratio: 0.5,
            client_id: None,
        });
        assert_eq!(mutation_sequence(&moved_resp), before + 1);
        let batch = plane.events_after(before, None).unwrap();
        assert_eq!(batch.events.len(), 1);
        match &batch.events[0].event {
            Event::PaneMoved {
                from_window_id,
                to_window_id,
                pane_id,
                geometry,
                ..
            } => {
                assert_eq!(*from_window_id, src);
                assert_eq!(*to_window_id, dst);
                assert_eq!(*pane_id, moved);
                assert!(geometry.iter().any(|pane| pane.pane_id == moved));
                assert!(geometry.iter().any(|pane| pane.pane_id == target));
            }
            other => panic!("expected single PaneMoved, got {other:?}"),
        }
        assert!(!matches!(
            batch.events[0].event,
            Event::PaneClosed { .. } | Event::PaneSplit { .. }
        ));
    }

    #[test]
    fn switch_window_is_client_local_and_destroy_collapses_session() {
        let (mut plane, first_window, _) = fixture(8);
        let session = plane.snapshot().unwrap().sessions[0].id;
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let created = plane.handle(ControlRequest::CreateWindow {
            version: PROTOCOL_VERSION,
            request_id: 2,
            session_id: session,
            title: "two".into(),
            spawn: spawn(),
            cols: None,
            rows: None,
        });
        let (_, second, pane) = window_ids(&created);
        let switched = plane.handle(ControlRequest::SwitchWindow {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: client,
            window_id: second,
        });
        assert_eq!(window_ids(&switched).1, second);
        assert_eq!(window_ids(&switched).2, pane);
        assert_eq!(plane.snapshot().unwrap().sessions[0].windows.len(), 2);

        let _ = plane.handle(ControlRequest::DestroyWindow {
            version: PROTOCOL_VERSION,
            request_id: 4,
            window_id: first_window,
        });
        assert_eq!(plane.snapshot().unwrap().sessions[0].windows.len(), 1);
        let last = plane.handle(ControlRequest::DestroyWindow {
            version: PROTOCOL_VERSION,
            request_id: 5,
            window_id: second,
        });
        assert!(matches!(
            last.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::Mutation { .. }
            }
        ));
        assert!(plane.snapshot().unwrap().sessions.is_empty());
    }

    #[test]
    fn phase2b_live_runtime_preserves_pty_across_move_pane() {
        let (mut plane, src, pane) = live_fixture("MOVE");
        let session = plane.snapshot().unwrap().sessions[0].id;
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let created = plane.handle(ControlRequest::CreateWindow {
            version: PROTOCOL_VERSION,
            request_id: 2,
            session_id: session,
            title: "dst".into(),
            spawn: live_shell_spawn("DST"),
            cols: Some(80),
            rows: Some(24),
        });
        let (_, dst, target) = window_ids(&created);
        let before = pane_content(plane.handle(ControlRequest::ReadPane {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: client,
            pane_id: pane,
        }));
        assert!(before.child_alive);
        let pid = before.child_pid.expect("live pane has a child pid");

        let moved = plane.handle(ControlRequest::MovePane {
            version: PROTOCOL_VERSION,
            request_id: 4,
            from_window_id: src,
            to_window_id: dst,
            pane_id: pane,
            target_pane_id: target,
            axis: AxisWire::Horizontal,
            ratio: 0.5,
            client_id: None,
        });
        assert!(
            matches!(
                moved.body,
                ControlResponseBody::Ok {
                    response: ControlResponseData::Mutation { .. }
                }
            ),
            "{moved:?}"
        );
        let after = pane_content(plane.handle(ControlRequest::ReadPane {
            version: PROTOCOL_VERSION,
            request_id: 5,
            client_id: client,
            pane_id: pane,
        }));
        assert!(after.child_alive, "{after:?}");
        assert_eq!(after.child_pid, Some(pid));
        let snapshot = plane.snapshot().unwrap();
        let dest = snapshot.sessions[0]
            .windows
            .iter()
            .find(|window| window.id == dst)
            .unwrap();
        assert!(dest.panes.iter().any(|candidate| candidate.id == pane));
        assert!(snapshot.sessions[0].windows.iter().all(|window| {
            window.id != src || window.panes.iter().all(|candidate| candidate.id != pane)
        }));
    }

    #[test]
    fn rle_style_runs_merge_same_style_and_split_on_color() {
        use prismattyc_core::{Color, Screen, Style};
        let red = Style {
            foreground: Color::Ansi(1),
            ..Style::default()
        };
        let mut screen = Screen::new(3, 1, 0);
        screen.put_char('A');
        screen.put_char('B');
        screen.set_style(red);
        screen.put_char('C');
        let cells: Vec<_> = screen.view_row(0).unwrap().collect();
        let runs = rle_style_runs(cells);
        assert_eq!(runs.len(), 2);
        assert_eq!(runs[0].text, "AB");
        assert_eq!(runs[0].fg, ColorWire::Default);
        assert_eq!(runs[1].text, "C");
        assert_eq!(runs[1].fg, ColorWire::Ansi { n: 1 });
    }

    #[cfg(unix)]
    #[test]
    fn read_pane_styled_carries_sgr_and_read_pane_stays_text() {
        let (mut plane, _, pane) = live_fixture("READY");
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        assert!(matches!(
            plane
                .handle(ControlRequest::AcquireLease {
                    version: PROTOCOL_VERSION,
                    request_id: 2,
                    client_id: client,
                    pane_id: pane,
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        let deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_ready = false;
        while Instant::now() < deadline {
            plane.drain_for_test();
            let text = pane_content(plane.handle(ControlRequest::ReadPane {
                version: PROTOCOL_VERSION,
                request_id: 3,
                client_id: client,
                pane_id: pane,
            }));
            if text.lines.join("\n").contains("READY") {
                saw_ready = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(saw_ready, "fixture never printed READY");
        let _ = plane.handle(ControlRequest::WritePane {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: client,
            pane_id: pane,
            data: "\u{1b}[31mRED\u{1b}[0m\n".into(),
        });
        let mut styled = None;
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            plane.drain_for_test();
            let response = plane.handle(ControlRequest::ReadPaneStyled {
                version: PROTOCOL_VERSION,
                request_id: 5,
                client_id: client,
                pane_id: pane,
                view_offset: None,
            });
            if let ControlResponseBody::Ok {
                response: ControlResponseData::PaneStyled { content },
            } = response.body
            {
                if content
                    .runs
                    .iter()
                    .flatten()
                    .any(|run| run.text.contains("RED") && run.fg == ColorWire::Ansi { n: 1 })
                {
                    styled = Some(content);
                    break;
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        let styled = styled.expect("styled projection never saw red RED");
        let text = pane_content(plane.handle(ControlRequest::ReadPane {
            version: PROTOCOL_VERSION,
            request_id: 6,
            client_id: client,
            pane_id: pane,
        }));
        assert!(text.lines.join("\n").contains("RED"));
        let dumped = serde_json::to_string(&text).unwrap();
        assert!(
            !dumped.contains("\"runs\""),
            "ReadPane must stay text-only: {dumped}"
        );
        assert_eq!(styled.content.lines.len(), text.lines.len());
    }

    fn numbered_scroll_spawn() -> SpawnSpec {
        #[cfg(unix)]
        {
            sh_c(
                "i=1; while [ \"$i\" -le 80 ]; do printf 'L%03d\\n' \"$i\"; i=$((i+1)); done; exec cat",
            )
        }
        #[cfg(windows)]
        {
            windows_powershell(&ps_numbered_scroll())
        }
    }

    fn styled_content(response: ControlResponse) -> PaneStyled {
        match response.body {
            ControlResponseBody::Ok {
                response: ControlResponseData::PaneStyled { content },
            } => content,
            other => panic!("expected pane styled, got {other:?}"),
        }
    }

    #[test]
    fn requests_from_an_older_rich_attach_get_a_clear_removed_error() {
        let (mut plane, _, pane) = fixture(16);
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        // The exact shapes an older attach sends, with the pane and focus
        // fields this daemon no longer reads.
        let old = [
            format!(
                r#"{{"type":"rich_focus_toggle","version":{PROTOCOL_VERSION},"request_id":2,"client_id":{client},"pane_id":{pane},"revoke":true}}"#
            ),
            format!(
                r#"{{"type":"rich_input","version":{PROTOCOL_VERSION},"request_id":3,"client_id":{client},"pane_id":{pane},"input":{{"kind":"key","key":"Enter","modifiers":0}}}}"#
            ),
            format!(
                r#"{{"type":"copy_semantic","version":{PROTOCOL_VERSION},"request_id":4,"client_id":{client},"pane_id":{pane},"seq":7}}"#
            ),
        ];
        for json in old {
            let request: ControlRequest = serde_json::from_str(&json)
                .unwrap_or_else(|error| panic!("old request must still parse: {error}: {json}"));
            match plane.handle(request).body {
                ControlResponseBody::Error { error } => {
                    assert_eq!(error.code, ControlErrorCode::InvalidRequest, "{json}");
                    assert!(
                        error.message.contains("rich mode was removed"),
                        "{json}: {}",
                        error.message
                    );
                }
                other => panic!("{json}: expected the removed error, got {other:?}"),
            }
        }
    }

    #[test]
    fn styled_pane_json_stays_readable_across_the_rich_removal() {
        // An older daemon still sends the rich fields. This attach ignores
        // them, so it can read that daemon's panes.
        let old_daemon = r#"{"pane_id":3,"revision":9,"cols":4,"rows":1,"cursor_row":0,"cursor_col":2,"cursor_visible":true,"alt_active":false,"child_alive":true,"lines":["ok"],"runs":[[{"text":"ok"}]],"workspace":["dock"],"view_offset":0,"max_view_scroll":5,"overlays":[{"id":1,"kind":"cell_rect","row":0,"col":0,"rows":1,"cols":4,"text":"STAT"}],"experimental_rich":true,"rich_focus_id":1,"structured_focus":true,"semantic_clipboard":"copied","semantic_clipboard_seq":2,"workspace_inverse":[{"row":0,"col":0,"cols":4}],"workspace_styles":[{"row":0,"col":0,"cols":4}]}"#;
        let styled: PaneStyled = serde_json::from_str(old_daemon).expect("old daemon JSON");
        assert_eq!(styled.content.pane_id, 3);
        assert_eq!(styled.content.lines, ["ok"]);
        assert_eq!(styled.runs, [vec![StyleRun::plain("ok")]]);
        assert_eq!(styled.max_view_scroll, Some(5));

        // An older attach reads this daemon's JSON. Every removed field was
        // `#[serde(default)]` there, so leaving them out is safe; none may
        // reappear under a name that old attach would misread.
        let encoded = serde_json::to_string(&styled).unwrap();
        for removed in [
            "workspace",
            "overlays",
            "experimental_rich",
            "rich_focus_id",
            "structured_focus",
            "semantic_clipboard",
        ] {
            assert!(!encoded.contains(removed), "{removed} in {encoded}");
        }
        assert_eq!(
            serde_json::from_str::<PaneStyled>(&encoded).unwrap(),
            styled
        );
    }

    #[test]
    fn read_pane_styled_view_offset_clamps_and_reports_position() {
        let domain = Domain::bootstrap("scroll").unwrap();
        let session = domain.sessions().next().unwrap();
        let window = session.windows[0];
        let pane = domain.window(window).unwrap().layout.panes()[0];
        let pane_id = pane.get();
        let mut plane = ControlPlane::new_live(
            domain,
            [WindowBounds {
                window_id: window.get(),
                cols: 80,
                rows: 24,
            }],
            Some(32),
            [(pane_id, numbered_scroll_spawn())],
            None,
        )
        .unwrap();
        let client = match plane
            .handle(ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            })
            .body
        {
            ControlResponseBody::Ok {
                response: ControlResponseData::ClientRegistered { client_id },
            } => client_id,
            other => panic!("register: {other:?}"),
        };

        let deadline = Instant::now() + Duration::from_secs(3);
        let mut live = None;
        while Instant::now() < deadline {
            plane.drain_for_test();
            let styled = styled_content(plane.handle(ControlRequest::ReadPaneStyled {
                version: PROTOCOL_VERSION,
                request_id: 2,
                client_id: client,
                pane_id,
                view_offset: None,
            }));
            if styled.content.lines.join("\n").contains("L080") {
                live = Some(styled);
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        let live = live.expect("fixture never printed L080");
        assert_eq!(live.view_offset, Some(0), "absent offset is live tail");
        assert_eq!(
            live.child_mouse_tracking,
            Some(false),
            "reports child mouse tracking"
        );
        assert_eq!(live.child_mouse_sgr, Some(false));
        let max = live.max_view_scroll.expect("reports max_view_scroll");
        assert!(max >= 56, "80 printed lines on 24 rows ⇒ scrollback {max}");
        assert!(
            live.content.lines.join("\n").contains("L080"),
            "live tail shows the newest line: {:?}",
            live.content.lines
        );
        assert!(
            !live.content.lines.join("\n").contains("L001"),
            "live tail must not include the oldest line"
        );

        let mid = styled_content(plane.handle(ControlRequest::ReadPaneStyled {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: client,
            pane_id,
            view_offset: Some(10),
        }));
        assert_eq!(mid.view_offset, Some(10));
        assert_eq!(mid.max_view_scroll, Some(max));
        let mid_text = mid.content.lines.join("\n");
        assert!(
            !mid_text.contains("L080"),
            "offset 10 must leave the live tail: {mid_text:?}"
        );
        assert!(
            mid_text.contains("L070"),
            "offset 10 should still see L070: {mid_text:?}"
        );

        let clamped = styled_content(plane.handle(ControlRequest::ReadPaneStyled {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: client,
            pane_id,
            view_offset: Some(u32::MAX),
        }));
        assert_eq!(clamped.view_offset, Some(max));
        assert_eq!(clamped.max_view_scroll, Some(max));
        let old = clamped.content.lines.join("\n");
        assert!(
            old.contains("L001"),
            "clamped offset should reach the oldest line: {old:?}"
        );
    }

    fn mail_attention(
        response: ControlResponse,
    ) -> (u64, Option<MailAttentionState>, PaneInputLedger) {
        match response.body {
            ControlResponseBody::Ok {
                response:
                    ControlResponseData::MailAttention {
                        pane_id,
                        attention,
                        ledger,
                    },
            } => (pane_id, attention, ledger),
            other => panic!("expected mail attention, got {other:?}"),
        }
    }

    fn mail_events(plane: &ControlPlane, after: u64) -> Vec<Event> {
        plane
            .events_after(after, None)
            .unwrap()
            .events
            .into_iter()
            .map(|envelope| envelope.event)
            .collect()
    }

    #[test]
    fn parse_hive_cell_address_accepts_lossless_and_padded() {
        assert_eq!(parse_hive_cell_address("1b@1").unwrap(), "1b@1");
        assert_eq!(parse_hive_cell_address("  12@1  ").unwrap(), "12@1");
        assert!(parse_hive_cell_address("cell:0000000000000000000000000000001b@1").is_ok());
        assert!(parse_hive_cell_address("cli").is_err());
        assert!(parse_hive_cell_address("review").is_err());
        assert!(parse_hive_cell_address("33").is_err());
        assert!(parse_hive_cell_address("cell:33@1").is_err());
        assert!(parse_hive_cell_address("cell:aa@1").is_err());
    }

    #[test]
    fn mail_attention_set_rejects_empty_cell() {
        let (mut plane, _, pane) = fixture(16);
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let reply = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: client,
            pane_id: pane,
            cell: "  ".into(),
            gen: 1,
            queue_rev: 1,
            depth: 1,
            wake: None,
            bound_pid: None,
        });
        match reply.body {
            ControlResponseBody::Error { error } => {
                assert_eq!(error.code, ControlErrorCode::InvalidRequest);
                assert!(
                    error.message.contains("non-empty label"),
                    "{}",
                    error.message
                );
            }
            other => panic!("expected InvalidRequest, got {other:?}"),
        }
        assert!(plane.lit_mail_cells().is_empty());
    }

    #[test]
    fn hive_drain_clears_letter_and_blocks_stale_set() {
        let (mut plane, _, pane) = fixture(16);
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let _ = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: client,
            pane_id: pane,
            cell: "43@1".into(),
            gen: 1,
            queue_rev: 10,
            depth: 1,
            wake: None,
            bound_pid: Some(99),
        });
        assert_eq!(plane.lit_mail_cells(), vec![(pane, "43@1".into())]);
        assert!(plane.clear_mail_after_hive_drain(pane));
        assert!(plane.lit_mail_cells().is_empty());
        assert!(!plane.clear_mail_after_hive_drain(pane));
        let resurrect = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: client,
            pane_id: pane,
            cell: "43@1".into(),
            gen: 1,
            queue_rev: 10,
            depth: 1,
            wake: None,
            bound_pid: Some(99),
        });
        let (_, attention, _) = mail_attention(resurrect);
        assert!(
            attention.is_none(),
            "stale Set must not relight after hive drain"
        );
        assert!(matches!(
            mail_events(&plane, 1).last(),
            Some(Event::MailAttentionChanged {
                depth: 0,
                queue_rev: Some(11),
                ..
            })
        ));
    }

    fn pane_mail_depths(plane: &ControlPlane, pane: u64) -> Vec<u32> {
        plane
            .live
            .as_ref()
            .and_then(|live| live.pane_log(pane))
            .map(|log| {
                log.events()
                    .into_iter()
                    .filter_map(|event| match event {
                        crate::pane_log::PaneEvent::MailDepth { depth } => Some(*depth),
                        _ => None,
                    })
                    .collect()
            })
            .unwrap_or_default()
    }

    #[test]
    fn clear_mail_attention_logs_mail_depth_zero() {
        let (mut plane, _, pane) = live_fixture("MAIL");
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let _ = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: client,
            pane_id: pane,
            cell: "43@1".into(),
            gen: 1,
            queue_rev: 10,
            depth: 2,
            wake: None,
            bound_pid: None,
        });
        let raised = pane_mail_depths(&plane, pane);
        assert!(
            raised.contains(&2),
            "raise must log MailDepth 2, got {raised:?}"
        );
        let before = plane.sequence();
        let cleared = plane.handle(ControlRequest::MailAttentionClear {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: client,
            pane_id: pane,
            queue_rev: 11,
        });
        assert!(mail_attention(cleared).1.is_none());
        assert!(matches!(
            mail_events(&plane, before.saturating_sub(1)).last(),
            Some(Event::MailAttentionChanged {
                depth: 0,
                queue_rev: Some(11),
                ..
            })
        ));
        let depths = pane_mail_depths(&plane, pane);
        assert_eq!(
            depths.last().copied(),
            Some(0),
            "clear must log MailDepth 0, got {depths:?}"
        );
    }

    #[test]
    fn hive_drain_logs_mail_depth_zero() {
        let (mut plane, _, pane) = live_fixture("MAIL");
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let _ = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: client,
            pane_id: pane,
            cell: "43@1".into(),
            gen: 1,
            queue_rev: 10,
            depth: 1,
            wake: None,
            bound_pid: None,
        });
        assert!(plane.clear_mail_after_hive_drain(pane));
        let depths = pane_mail_depths(&plane, pane);
        assert_eq!(
            depths.last().copied(),
            Some(0),
            "hive drain must log MailDepth 0, got {depths:?}"
        );
        assert!(matches!(
            mail_events(&plane, 1).last(),
            Some(Event::MailAttentionChanged {
                depth: 0,
                queue_rev: Some(11),
                ..
            })
        ));
    }

    #[test]
    fn mail_attention_set_is_idempotent_on_pane_and_queue_rev() {
        let (mut plane, _, pane) = fixture(16);
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let registered = plane.sequence();
        let first = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: client,
            pane_id: pane,
            cell: "33@1".into(),
            gen: 1,
            queue_rev: 7,
            depth: 2,
            wake: Some(MailWake::Armed),
            bound_pid: Some(4242),
        });
        let (pane_id, attention, ledger) = mail_attention(first);
        assert_eq!(pane_id, pane);
        let attention = attention.expect("set");
        assert_eq!(attention.queue_rev, 7);
        assert_eq!(attention.depth, 2);
        assert_eq!(attention.wake, Some(MailWake::Armed));
        assert_eq!(attention.bound_pid, Some(4242));
        assert!(!ledger.focused);
        assert!(!ledger.dirty_input);
        assert_eq!(plane.sequence(), registered + 1);
        assert!(matches!(
            &mail_events(&plane, registered)[0],
            Event::MailAttentionChanged {
                pane_id: id,
                depth: 2,
                queue_rev: Some(7),
                ..
            } if *id == pane
        ));

        let again = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: client,
            pane_id: pane,
            cell: "33@1".into(),
            gen: 1,
            queue_rev: 7,
            depth: 2,
            wake: Some(MailWake::Armed),
            bound_pid: Some(4242),
        });
        assert!(matches!(
            again.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::MailAttention { .. }
            }
        ));
        assert_eq!(
            plane.sequence(),
            registered + 1,
            "identical set must not emit"
        );

        let mismatch = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: client,
            pane_id: pane,
            cell: "33@1".into(),
            gen: 1,
            queue_rev: 7,
            depth: 3,
            wake: Some(MailWake::Rung),
            bound_pid: Some(1),
        });
        let (_, attention, _) = mail_attention(mismatch);
        let attention = attention.expect("same-rev mismatch keeps first write");
        assert_eq!(attention.depth, 2);
        assert_eq!(attention.wake, Some(MailWake::Armed));
        assert_eq!(attention.bound_pid, Some(4242));
        assert_eq!(
            plane.sequence(),
            registered + 1,
            "same-rev payload mismatch must not emit"
        );
    }

    #[test]
    fn mail_attention_depth_zero_and_clear_drop_the_bit() {
        let (mut plane, _, pane) = fixture(16);
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let registered = plane.sequence();
        let _ = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: client,
            pane_id: pane,
            cell: "33@1".into(),
            gen: 1,
            queue_rev: 1,
            depth: 1,
            wake: None,
            bound_pid: None,
        });
        let same_rev_clear = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: client,
            pane_id: pane,
            cell: "33@1".into(),
            gen: 1,
            queue_rev: 1,
            depth: 0,
            wake: None,
            bound_pid: None,
        });
        assert_eq!(
            mail_attention(same_rev_clear)
                .1
                .expect("equal rev clear is no-op")
                .depth,
            1
        );
        assert_eq!(plane.sequence(), registered + 1);

        let cleared = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: client,
            pane_id: pane,
            cell: "33@1".into(),
            gen: 1,
            queue_rev: 2,
            depth: 0,
            wake: None,
            bound_pid: None,
        });
        let (_, attention, _) = mail_attention(cleared);
        assert!(attention.is_none());
        assert_eq!(plane.sequence(), registered + 2);
        let last = mail_events(&plane, registered + 1);
        assert!(matches!(
            last.last(),
            Some(Event::MailAttentionChanged {
                depth: 0,
                cell: None,
                ..
            })
        ));

        let again = plane.handle(ControlRequest::MailAttentionClear {
            version: PROTOCOL_VERSION,
            request_id: 5,
            client_id: client,
            pane_id: pane,
            queue_rev: 2,
        });
        assert!(mail_attention(again).1.is_none());
        assert_eq!(
            plane.sequence(),
            registered + 2,
            "equal-rev clear of empty is silent"
        );
    }

    #[test]
    fn mail_attention_stale_rev_cannot_erase_newer_attention() {
        let (mut plane, _, pane) = fixture(16);
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let registered = plane.sequence();
        let _ = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: client,
            pane_id: pane,
            cell: "33@1".into(),
            gen: 1,
            queue_rev: 8,
            depth: 1,
            wake: Some(MailWake::Armed),
            bound_pid: None,
        });
        let newer = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: client,
            pane_id: pane,
            cell: "33@1".into(),
            gen: 1,
            queue_rev: 9,
            depth: 2,
            wake: Some(MailWake::Armed),
            bound_pid: None,
        });
        assert_eq!(mail_attention(newer).1.expect("rev 9").queue_rev, 9);
        assert_eq!(plane.sequence(), registered + 2);

        let stale_set = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: client,
            pane_id: pane,
            cell: "33@1".into(),
            gen: 1,
            queue_rev: 8,
            depth: 0,
            wake: None,
            bound_pid: None,
        });
        let (_, attention, _) = mail_attention(stale_set);
        assert_eq!(
            attention.expect("stale depth-0 must not clear").queue_rev,
            9
        );
        assert_eq!(plane.sequence(), registered + 2);

        let stale_clear = plane.handle(ControlRequest::MailAttentionClear {
            version: PROTOCOL_VERSION,
            request_id: 5,
            client_id: client,
            pane_id: pane,
            queue_rev: 8,
        });
        assert_eq!(
            mail_attention(stale_clear)
                .1
                .expect("stale clear kept")
                .queue_rev,
            9
        );
        assert_eq!(plane.sequence(), registered + 2);
    }

    #[test]
    fn mail_attention_clear_watermark_blocks_older_set() {
        let (mut plane, _, pane) = fixture(16);
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let registered = plane.sequence();
        let _ = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: client,
            pane_id: pane,
            cell: "33@1".into(),
            gen: 1,
            queue_rev: 50,
            depth: 2,
            wake: None,
            bound_pid: None,
        });
        let cleared = plane.handle(ControlRequest::MailAttentionClear {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: client,
            pane_id: pane,
            queue_rev: 51,
        });
        assert!(mail_attention(cleared).1.is_none());
        assert_eq!(plane.sequence(), registered + 2);

        let resurrect = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: client,
            pane_id: pane,
            cell: "33@1".into(),
            gen: 1,
            queue_rev: 50,
            depth: 7,
            wake: None,
            bound_pid: None,
        });
        assert!(
            mail_attention(resurrect).1.is_none(),
            "older Set after newer Clear must not resurrect"
        );
        assert_eq!(plane.sequence(), registered + 2);

        let same_as_clear = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 5,
            client_id: client,
            pane_id: pane,
            cell: "33@1".into(),
            gen: 1,
            queue_rev: 51,
            depth: 1,
            wake: None,
            bound_pid: None,
        });
        assert!(
            mail_attention(same_as_clear).1.is_none(),
            "Set at the Clear's rev is a no-op"
        );

        let empty_clear = {
            let (mut plane, _, pane) = fixture(8);
            let client = registered_client(plane.handle(ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            }));
            let registered = plane.sequence();
            let _ = plane.handle(ControlRequest::MailAttentionClear {
                version: PROTOCOL_VERSION,
                request_id: 2,
                client_id: client,
                pane_id: pane,
                queue_rev: 51,
            });
            assert_eq!(
                plane.sequence(),
                registered,
                "empty-pane Clear only sets watermark"
            );
            let stale = plane.handle(ControlRequest::MailAttentionSet {
                version: PROTOCOL_VERSION,
                request_id: 3,
                client_id: client,
                pane_id: pane,
                cell: "33@1".into(),
                gen: 1,
                queue_rev: 50,
                depth: 1,
                wake: None,
                bound_pid: None,
            });
            mail_attention(stale).1
        };
        assert!(empty_clear.is_none());
    }

    #[test]
    fn mail_attention_rejects_stale_client_and_pane() {
        let (mut plane, _, pane) = fixture(8);
        let missing_client = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 1,
            client_id: 99,
            pane_id: pane,
            cell: "33@1".into(),
            gen: 1,
            queue_rev: 1,
            depth: 1,
            wake: None,
            bound_pid: None,
        });
        assert_eq!(error_code(&missing_client), ControlErrorCode::StaleId);

        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 2,
        }));

        let registered = plane.sequence();
        let missing_pane = plane.handle(ControlRequest::MailAttentionClear {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: client,
            pane_id: 404,
            queue_rev: 1,
        });
        assert_eq!(error_code(&missing_pane), ControlErrorCode::StaleId);
        assert_eq!(plane.sequence(), registered);
    }

    #[test]
    fn suggest_focus_mail_stays_advisory() {
        let (mut plane, window, pane) = fixture(8);
        let before = plane.snapshot().unwrap();
        let response = plane.handle(ControlRequest::SuggestFocus {
            version: PROTOCOL_VERSION,
            request_id: 1,
            window_id: window,
            pane_id: pane,
            reason: Some("mail".into()),
        });
        assert_eq!(mutation_sequence(&response), 1);
        let after = plane.snapshot().unwrap();
        assert_eq!(after.sessions, before.sessions);
        assert_eq!(after.sequence, 1);
        assert!(matches!(
            &mail_events(&plane, 0)[0],
            Event::FocusSuggested {
                reason: Some(reason),
                ..
            } if reason == "mail"
        ));
    }

    #[test]
    fn report_focus_marks_ledger_focused() {
        let (mut plane, window, pane) = fixture(8);
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let registered = plane.sequence();
        let reported = plane.handle(ControlRequest::ReportFocus {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: client,
            window_id: window,
            pane_id: pane,
        });
        let (_, _, ledger) = mail_attention(reported);
        assert!(ledger.focused);
        assert_eq!(plane.sequence(), registered + 1);
        let again = plane.handle(ControlRequest::ReportFocus {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: client,
            window_id: window,
            pane_id: pane,
        });
        assert!(mail_attention(again).2.focused);
        assert_eq!(
            plane.sequence(),
            registered + 1,
            "same focus report is idempotent"
        );
    }

    #[test]
    fn close_pane_clears_mail_attention() {
        let (mut plane, window, first) = fixture(8);
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let split = plane.handle(ControlRequest::Split {
            version: PROTOCOL_VERSION,
            request_id: 2,
            window_id: window,
            target_pane_id: first,
            axis: AxisWire::Horizontal,
            ratio: 0.5,
            spawn: spawn(),
            client_id: None,
        });
        assert!(matches!(split.body, ControlResponseBody::Ok { .. }));
        let second = plane.snapshot().unwrap().sessions[0].windows[0]
            .panes
            .iter()
            .find(|pane| pane.id != first)
            .unwrap()
            .id;
        let _ = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: client,
            pane_id: second,
            cell: "36@1".into(),
            gen: 1,
            queue_rev: 9,
            depth: 1,
            wake: Some(MailWake::Rung),
            bound_pid: None,
        });
        let before_close = plane.sequence();
        let _ = plane.handle(ControlRequest::Close {
            version: PROTOCOL_VERSION,
            request_id: 4,
            window_id: window,
            pane_id: second,
            prior_focus_id: first,
            client_id: None,
        });
        let events = mail_events(&plane, before_close.saturating_sub(1));
        assert!(events.iter().any(|event| matches!(
            event,
            Event::MailAttentionChanged {
                pane_id,
                depth: 0,
                ..
            } if *pane_id == second
        )));
        assert!(plane.snapshot().unwrap().sessions[0].windows[0]
            .panes
            .iter()
            .all(|pane| pane.mail.is_none()));
    }

    fn mail_inject(response: ControlResponse) -> (MailInjectOutcome, usize) {
        match response.body {
            ControlResponseBody::Ok {
                response:
                    ControlResponseData::MailInject {
                        outcome, nbytes, ..
                    },
            } => (outcome, nbytes),
            other => panic!("expected mail inject, got {other:?}"),
        }
    }

    fn arm_mail(plane: &mut ControlPlane, client: u64, pane: u64, request_id: u64) {
        let _ = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id,
            client_id: client,
            pane_id: pane,
            cell: "33@1".into(),
            gen: 1,
            queue_rev: 1,
            depth: 1,
            wake: Some(MailWake::Armed),
            bound_pid: None,
        });
    }

    fn quiet_unattended(plane: &mut ControlPlane, pane: u64) {
        plane.stamp_last_output_at_ms(
            pane,
            now_unix_ms().saturating_sub(MAIL_INJECT_QUIET_MS + 50),
        );
        plane.clear_output_bytes(pane);
    }

    fn pane_idle_since(plane: &mut ControlPlane, pane: u64, idle_ms: u64) {
        plane.stamp_last_output_at_ms(pane, now_unix_ms().saturating_sub(idle_ms));
    }

    fn pane_idle_events(plane: &ControlPlane, after: u64) -> Vec<(u64, u64)> {
        plane
            .events_after(after, None)
            .unwrap()
            .events
            .iter()
            .filter_map(|envelope| match envelope.event {
                Event::PaneIdle { pane_id, idle_ms } => Some((pane_id, idle_ms)),
                _ => None,
            })
            .collect()
    }

    #[test]
    fn pane_idle_fires_for_quiet_pane() {
        let (mut plane, _, pane) = fixture(8);
        pane_idle_since(&mut plane, pane, PANE_IDLE_TRIGGER_MS + 5_000);
        let after = plane.sequence();
        plane.check_pane_idle();
        let fired = pane_idle_events(&plane, after);
        assert_eq!(fired.len(), 1, "one idle trigger, got {fired:?}");
        assert_eq!(fired[0].0, pane);
        assert!(
            fired[0].1 >= PANE_IDLE_TRIGGER_MS,
            "idle_ms names the quiet duration, got {}",
            fired[0].1
        );
    }

    #[test]
    fn pane_idle_fires_once_per_quiet_episode() {
        let (mut plane, _, pane) = fixture(8);
        pane_idle_since(&mut plane, pane, PANE_IDLE_TRIGGER_MS + 5_000);
        plane.check_pane_idle();
        let after = plane.sequence();
        // Still quiet, no new output: the trigger must not repeat.
        plane.check_pane_idle();
        assert!(
            pane_idle_events(&plane, after).is_empty(),
            "second check fired again without new output"
        );
    }

    #[test]
    fn pane_idle_ignores_fresh_or_missing_output() {
        let (mut plane, _, pane) = fixture(8);
        // Fresh output is not quiet.
        pane_idle_since(&mut plane, pane, PANE_IDLE_TRIGGER_MS - 30_000);
        let after = plane.sequence();
        plane.check_pane_idle();
        assert!(
            pane_idle_events(&plane, after).is_empty(),
            "fired below the quiet threshold"
        );
        // A pane with no output history never went quiet: unrelated panes
        // must not fire either.
        let (mut fresh, _, _) = fixture(8);
        let fresh_after = fresh.sequence();
        fresh.check_pane_idle();
        assert!(
            pane_idle_events(&fresh, fresh_after).is_empty(),
            "fired for a pane with no output history"
        );
    }

    #[test]
    fn pane_idle_live_output_rearms_then_quiet_fires() {
        let (mut plane, _, pane) = live_fixture("IDLELIVE");
        // Real PTY output flows through drain_live into emit_output_activity,
        // so the pane is freshly active: no trigger.
        wait_live_echo(&mut plane, pane, "IDLELIVE");
        plane.drain_for_test();
        let after_output = plane.sequence();
        plane.check_pane_idle();
        assert!(
            pane_idle_events(&plane, after_output).is_empty(),
            "fired right after real PTY output"
        );
        // Backdate to stand in for a sustained quiet spell (the 60 s
        // threshold is not waited out); the trigger must fire once.
        pane_idle_since(&mut plane, pane, PANE_IDLE_TRIGGER_MS + 5_000);
        plane.check_pane_idle();
        let fired = pane_idle_events(&plane, after_output);
        assert_eq!(
            fired.len(),
            1,
            "quiet live pane did not fire, got {fired:?}"
        );
        assert_eq!(fired[0].0, pane);
        assert!(fired[0].1 >= PANE_IDLE_TRIGGER_MS);
    }

    #[test]
    fn pane_output_rearms_idle_trigger() {
        let (mut plane, _, pane) = fixture(8);
        pane_idle_since(&mut plane, pane, PANE_IDLE_TRIGGER_MS + 5_000);
        plane.check_pane_idle();
        let after_first = plane.sequence();
        assert_eq!(pane_idle_events(&plane, 0).len(), 1);
        // New output through the production drain path ends the episode.
        plane.emit_output_activity(pane, 7, true, 128);
        plane.check_pane_idle();
        assert!(
            pane_idle_events(&plane, after_first).is_empty(),
            "fired right after fresh output"
        );
        // Going quiet again fires a second trigger.
        pane_idle_since(&mut plane, pane, PANE_IDLE_TRIGGER_MS + 5_000);
        plane.check_pane_idle();
        let fired = pane_idle_events(&plane, after_first);
        assert_eq!(
            fired.len(),
            1,
            "re-armed episode did not fire, got {fired:?}"
        );
        assert_eq!(fired[0].0, pane);
    }

    fn inject_mail(
        plane: &mut ControlPlane,
        client: u64,
        pane: u64,
        request_id: u64,
    ) -> ControlResponse {
        plane.handle(ControlRequest::InjectMail {
            version: PROTOCOL_VERSION,
            request_id,
            client_id: client,
            pane_id: pane,
            queue_rev: 1,
            remaining_attempts: 3,
        })
    }

    #[test]
    fn inject_mail_payload_is_static_notification_plus_cr() {
        assert_eq!(MAIL_INJECT_PAYLOAD.as_bytes().last(), Some(&b'\r'));
        assert_eq!(MAIL_INJECT_PAYLOAD, format!("{PMUX_MAIL_NOTIFICATION}\r"));
    }

    #[test]
    fn mail_attention_set_ignores_legacy_channel_field() {
        // Retired `channel` (hive/switchboard) must not fail to parse.
        let json = r#"{"type":"mail_attention_set","version":1,"request_id":1,"client_id":7,"pane_id":3,"cell":"mail","gen":1,"queue_rev":1,"depth":1,"channel":"switchboard"}"#;
        let request: ControlRequest = serde_json::from_str(json).unwrap();
        let ControlRequest::MailAttentionSet { cell, wake, .. } = request else {
            panic!("expected MailAttentionSet, got {request:?}");
        };
        assert_eq!(cell, "mail");
        assert_eq!(wake, None);
    }

    #[test]
    fn doorbell_defers_when_foreground_is_not_a_known_agent() {
        let (mut plane, pane) = live_inject_fixture("printf 'READY\\n'; exec sleep 999");
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        let set = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: client,
            pane_id: pane,
            cell: MAIL_ATTENTION_CELL.into(),
            gen: 1,
            queue_rev: 1,
            depth: 1,
            wake: Some(MailWake::Armed),
            bound_pid: None,
        });
        assert!(matches!(set.body, ControlResponseBody::Ok { .. }));
        quiet_unattended(&mut plane, pane);

        // A plain shell in the foreground: nothing is typed, attention stays lit.
        plane.set_inject_agent_override(Some(crate::InjectAgent::Unknown));
        let (outcome, nbytes) = mail_inject(inject_mail(&mut plane, client, pane, 3));
        assert_eq!(outcome, MailInjectOutcome::DeferredNoAgent);
        assert_eq!(nbytes, 0);
        assert!(plane.mail_attention.get(&pane).is_some_and(
            |attention| attention.depth == 1 && attention.wake == Some(MailWake::Armed)
        ));
        assert_eq!(plane.mail_inject_writes(pane), 0, "no write was recorded");

        // The agent CLI starts: the next attempt rings.
        plane.set_inject_agent_override(Some(crate::InjectAgent::Claude));
        quiet_unattended(&mut plane, pane);
        let (outcome, nbytes) = mail_inject(inject_mail(&mut plane, client, pane, 4));
        assert_eq!(outcome, MailInjectOutcome::Wrote);
        assert_eq!(nbytes, PMUX_MAIL_NOTIFICATION.len() + 1);
    }

    // Unix only: the fake agent is a symlink to `/bin/sleep`. The Windows proof
    // is the cfg(windows) test of the same name, which walks cmd, then
    // PowerShell, then `muse-bin-*.exe`.
    #[cfg(unix)]
    #[test]
    fn doorbell_writes_when_foreground_is_muse() {
        // The shipped Muse binary is `muse-bin-<version>`. A symlink with
        // that file name is the foreground; classification must not stay
        // Unknown, or the doorbell defers and the verification nudge never
        // arms.
        let dir = std::env::temp_dir().join(format!("pt183-muse-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let muse = dir.join("muse-bin-1.4.3-R5018.1");
        let _ = std::fs::remove_file(&muse);
        std::os::unix::fs::symlink(fake_agent_sleep(), &muse).unwrap();
        let run = dir.join("run.sh");
        std::fs::write(
            &run,
            format!(
                "printf '\\033[=3;1u\\nREADY\\n'\nA={} sh -c '\"$A\" 999'\nexit 0\n",
                muse.display()
            ),
        )
        .unwrap();
        let script = format!(". {}", run.display());
        let (mut plane, pane) = live_inject_fixture(&script);
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        let set = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: client,
            pane_id: pane,
            cell: MAIL_ATTENTION_CELL.into(),
            gen: 1,
            queue_rev: 1,
            depth: 1,
            wake: Some(MailWake::Armed),
            bound_pid: None,
        });
        assert!(matches!(set.body, ControlResponseBody::Ok { .. }));
        quiet_unattended(&mut plane, pane);

        plane.set_inject_agent_override(None);
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while plane.foreground_agent_for(pane) != crate::InjectAgent::Muse {
            assert!(
                std::time::Instant::now() < deadline,
                "foreground muse never appeared under the pane child"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(plane.guest_keyboard_flags_for(pane), 3);
        let (outcome, nbytes) = mail_inject(inject_mail(&mut plane, client, pane, 3));
        assert_eq!(outcome, MailInjectOutcome::Wrote);
        assert_eq!(nbytes, 28);
        assert_eq!(
            plane
                .mail_inject_last
                .get(&pane)
                .map(|diagnostic| diagnostic.agent.as_str()),
            Some("muse")
        );
        assert!(plane
            .mail_nudges
            .get(&pane)
            .is_some_and(|nudge| nudge.verification));
        let _ = std::fs::remove_dir_all(&dir);
    }

    #[cfg(windows)]
    #[test]
    fn doorbell_writes_when_foreground_is_muse() {
        // Windows has no foreground process group. Classification follows one
        // shell-child chain: PowerShell, then `muse-bin-*.exe`.
        // The renamed ping is silent so its output cannot look like a busy pane.
        let dir = std::env::temp_dir().join(format!("pt183-muse-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        // Removes this run's directory only. It does not kill by image name.
        struct MuseDir(std::path::PathBuf);
        impl Drop for MuseDir {
            fn drop(&mut self) {
                for _ in 0..40 {
                    if std::fs::remove_dir_all(&self.0).is_ok() || !self.0.exists() {
                        return;
                    }
                    std::thread::sleep(Duration::from_millis(25));
                }
            }
        }
        let _dir = MuseDir(dir.clone());
        let muse = dir.join("muse-bin-1.4.3-R5018.1.exe");
        std::fs::copy(windows_system("ping.exe"), &muse).unwrap();
        let muse_literal = muse.display().to_string().replace('\'', "''");
        let pid_path = dir.join("muse.pid");
        let pid_literal = pid_path.display().to_string().replace('\'', "''");
        let body = ps_with_preamble(&format!(
            "[PrismRawConsole]::StartEcho()\n\
             Write-Text ([char]27 + \"[=3;1u`nREADY`n\")\n\
             $proc = New-Object System.Diagnostics.Process\n\
             $proc.StartInfo.FileName = '{muse_literal}'\n\
             $proc.StartInfo.Arguments = '-n 30 127.0.0.1'\n\
             $proc.StartInfo.UseShellExecute = $false\n\
             $proc.StartInfo.RedirectStandardOutput = $true\n\
             $proc.StartInfo.RedirectStandardError = $true\n\
             $proc.StartInfo.CreateNoWindow = $true\n\
             [void]$proc.Start()\n\
             [System.IO.File]::WriteAllText('{pid_literal}', \"$($proc.Id)\", [System.Text.Encoding]::ASCII)\n\
             $proc.WaitForExit()\n"
        ));
        let (mut plane, pane) = live_inject_plane(windows_powershell(&body));
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        let set = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: client,
            pane_id: pane,
            cell: MAIL_ATTENTION_CELL.into(),
            gen: 1,
            queue_rev: 1,
            depth: 1,
            wake: Some(MailWake::Armed),
            bound_pid: None,
        });
        assert!(matches!(set.body, ControlResponseBody::Ok { .. }));
        quiet_unattended(&mut plane, pane);

        plane.set_inject_agent_override(None);
        // Armed only after this run's ping has started. The handle is that
        // process, so drop cannot kill another worktree's copy of the image.
        struct StopMuse(windows_sys::Win32::Foundation::HANDLE);
        impl Drop for StopMuse {
            fn drop(&mut self) {
                unsafe {
                    use windows_sys::Win32::{Foundation::*, System::Threading::*};
                    TerminateProcess(self.0, 1);
                    WaitForSingleObject(self.0, 2000);
                    CloseHandle(self.0);
                }
            }
        }
        fn open_spawned_muse(
            pid_path: &std::path::Path,
            muse_exe: &std::path::Path,
        ) -> Option<StopMuse> {
            use windows_sys::Win32::{Foundation::*, System::Threading::*};
            let text = std::fs::read_to_string(pid_path).ok()?;
            let pid: u32 = text.trim().trim_start_matches('\u{feff}').parse().ok()?;
            unsafe {
                let handle = OpenProcess(
                    PROCESS_QUERY_LIMITED_INFORMATION | PROCESS_TERMINATE,
                    0,
                    pid,
                );
                if handle.is_null() {
                    return None;
                }
                let mut buffer = [0u16; 1024];
                let mut length = buffer.len() as u32;
                if QueryFullProcessImageNameW(handle, 0, buffer.as_mut_ptr(), &mut length) == 0 {
                    CloseHandle(handle);
                    return None;
                }
                let image = String::from_utf16_lossy(&buffer[..length as usize]);
                let image = image.trim_start_matches(r"\\?\");
                // Volume and file index, so an 8.3 TEMP path and the long path
                // still name this run's copy.
                if !same_file(muse_exe, std::path::Path::new(image)) {
                    CloseHandle(handle);
                    return None;
                }
                Some(StopMuse(handle))
            }
        }
        fn same_file(left: &std::path::Path, right: &std::path::Path) -> bool {
            use std::os::windows::io::AsRawHandle;
            use windows_sys::Win32::Storage::FileSystem::{
                GetFileInformationByHandle, BY_HANDLE_FILE_INFORMATION,
            };
            fn identity(path: &std::path::Path) -> Option<(u32, u64)> {
                let file = std::fs::File::open(path).ok()?;
                let mut info: BY_HANDLE_FILE_INFORMATION = unsafe { std::mem::zeroed() };
                if unsafe { GetFileInformationByHandle(file.as_raw_handle(), &mut info) } == 0 {
                    return None;
                }
                let index = ((info.nFileIndexHigh as u64) << 32) | (info.nFileIndexLow as u64);
                Some((info.dwVolumeSerialNumber, index))
            }
            matches!((identity(left), identity(right)), (Some(left), Some(right)) if left == right)
        }
        let mut stop_muse = None;
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        loop {
            if stop_muse.is_none() {
                stop_muse = open_spawned_muse(&pid_path, &muse);
            }
            if stop_muse.is_some() && plane.foreground_agent_for(pane) == crate::InjectAgent::Muse {
                break;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "foreground muse never appeared under the pane child"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        let _stop_muse = stop_muse.expect("spawned muse process handle");
        assert_eq!(plane.guest_keyboard_flags_for(pane), 3);
        let (outcome, nbytes) = mail_inject(inject_mail(&mut plane, client, pane, 3));
        assert_eq!(outcome, MailInjectOutcome::Wrote);
        assert_eq!(nbytes, 28);
        assert_eq!(
            plane
                .mail_inject_last
                .get(&pane)
                .map(|diagnostic| diagnostic.agent.as_str()),
            Some("muse")
        );
        assert!(plane
            .mail_nudges
            .get(&pane)
            .is_some_and(|nudge| nudge.verification));
    }

    #[test]
    fn pane_write_auto_uses_muse_live_kitty_mode() {
        let body = b"\x1b[200~PMUX_MAIL\x1b[201~";
        let kitty_enter = b"\x1b[13;1u";
        let expected_bytes = body.len() + kitty_enter.len();
        let script = format!(
            "stty raw -echo 2>/dev/null; printf '\\033[=3;1u\\nREADY\\n'; dd bs=1 count={expected_bytes} 2>/dev/null | od -An -tx1; printf 'WOKE\\n'; exec sleep 999"
        );
        let (mut plane, pane) = live_inject_fixture(&script);
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        plane.set_inject_agent_override(Some(crate::InjectAgent::Muse));
        assert_eq!(plane.guest_keyboard_flags_for(pane), 3);
        let child_pid = plane.live.as_ref().unwrap().child_pid(pane).unwrap();

        let result = plane
            .intentional_pane_write(
                client,
                pane,
                child_pid,
                "PMUX_MAIL".into(),
                PaneWriteSubmit::Auto,
            )
            .unwrap();
        let ControlResponseData::PaneWriteResult {
            nbytes,
            total_bytes,
            complete,
            ..
        } = result
        else {
            panic!("expected pane-write receipt, got {result:?}");
        };
        assert!(complete);
        assert_eq!(nbytes, expected_bytes);
        assert_eq!(total_bytes, expected_bytes);

        let expected_hex = body
            .iter()
            .copied()
            .chain(kitty_enter.iter().copied())
            .map(|byte| format!("{byte:02x}"))
            .collect::<Vec<_>>()
            .join(" ");
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut observed = None;
        while Instant::now() < deadline {
            plane.drain_for_test();
            if let Some(content) = plane.live.as_ref().and_then(|live| live.content(pane)) {
                let text = content.lines.join("\n");
                if text.contains("WOKE") {
                    observed = Some(text);
                    break;
                }
            }
            thread::sleep(Duration::from_millis(10));
        }
        let observed = observed.expect("the child should consume the complete pane-write");
        let observed_tokens = observed.split_whitespace().collect::<Vec<_>>().join(" ");
        assert!(
            observed_tokens.contains(&expected_hex),
            "received bytes: {observed}"
        );
    }

    // Unix only: the behavior is the terminal's foreground process group,
    // which Windows does not have. docs/platforms/windows.md: background jobs
    // cannot be distinguished from foreground jobs there, so this case is
    // not reachable on Windows.
    #[cfg(unix)]
    #[test]
    fn doorbell_defers_when_the_agent_is_only_a_background_job() {
        // A shell prompt in the foreground and a detached background process
        // named `claude`: the descendant walk calls it an agent, the terminal
        // foreground does not, and the doorbell must not type into the shell.
        let dir = std::env::temp_dir().join(format!("pt94-bg-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let fake = dir.join("claude");
        let _ = std::fs::remove_file(&fake);
        std::os::unix::fs::symlink(fake_agent_sleep(), &fake).unwrap();
        let script = format!(
            "python3 -c 'import os,sys; os.setsid(); os.execv(sys.argv[1], sys.argv[1:])' {} 30 >/dev/null 2>&1 & printf 'READY\\n'; exec sleep 999",
            fake.display()
        );
        let (mut plane, pane) = live_inject_fixture(&script);
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        let set = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: client,
            pane_id: pane,
            cell: MAIL_ATTENTION_CELL.into(),
            gen: 1,
            queue_rev: 1,
            depth: 1,
            wake: Some(MailWake::Armed),
            bound_pid: None,
        });
        assert!(matches!(set.body, ControlResponseBody::Ok { .. }));
        quiet_unattended(&mut plane, pane);

        // Real detection, no override.
        plane.set_inject_agent_override(None);
        let root = plane.live.as_ref().unwrap().child_pid(pane).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while crate::detect_inject_agent(None, Some(root)) != crate::InjectAgent::Claude {
            assert!(
                std::time::Instant::now() < deadline,
                "background claude never appeared under the pane child"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            plane.foreground_agent_for(pane),
            crate::InjectAgent::Unknown
        );
        let (outcome, nbytes) = mail_inject(inject_mail(&mut plane, client, pane, 3));
        assert_eq!(outcome, MailInjectOutcome::DeferredNoAgent);
        assert_eq!(nbytes, 0);
        assert_eq!(plane.mail_inject_writes(pane), 0, "no write was recorded");
        let _ = std::fs::remove_dir_all(&dir);
    }

    // Unix only: it needs a foreground agent beside a background one. Windows
    // has no foreground process group, and a branching process chain stays
    // Unknown there (docs/platforms/windows.md).
    #[cfg(unix)]
    #[test]
    fn doorbell_submit_chord_follows_the_foreground_agent_not_a_background_one() {
        // Foreground `claude` (one chunk) behind a shell, with a detached
        // background `codex` (two chunks) that the descendant walk finds
        // first: the gate and the write must both use the foreground agent.
        let dir = std::env::temp_dir().join(format!("pt94-mixed-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let claude = dir.join("claude");
        let codex = dir.join("codex");
        for link in [&claude, &codex] {
            let _ = std::fs::remove_file(link);
            std::os::unix::fs::symlink(fake_agent_sleep(), link).unwrap();
        }
        // The pane child sources a script file so its own cmdline names no
        // agent and dash cannot exec-optimise the tail. `codex` is a level-1
        // child; `claude` runs at level 2 behind a shell whose cmdline does
        // not name it, so the breadth-first walk always meets `codex` first.
        let run = dir.join("run.sh");
        std::fs::write(
            &run,
            format!(
                "python3 -c 'import os,sys; os.setsid(); os.execv(sys.argv[1], sys.argv[1:])' {} 30 >/dev/null 2>&1 &\nprintf 'READY\\n'\nA={} sh -c '\"$A\" 999'\nexit 0\n",
                codex.display(),
                claude.display()
            ),
        )
        .unwrap();
        let script = format!(". {}", run.display());
        let (mut plane, pane) = live_inject_fixture(&script);
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        let set = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: client,
            pane_id: pane,
            cell: MAIL_ATTENTION_CELL.into(),
            gen: 1,
            queue_rev: 1,
            depth: 1,
            wake: Some(MailWake::Armed),
            bound_pid: None,
        });
        assert!(matches!(set.body, ControlResponseBody::Ok { .. }));
        quiet_unattended(&mut plane, pane);

        plane.set_inject_agent_override(None);
        let root = plane.live.as_ref().unwrap().child_pid(pane).unwrap();
        let deadline = std::time::Instant::now() + Duration::from_secs(5);
        while plane.foreground_agent_for(pane) != crate::InjectAgent::Claude {
            assert!(
                std::time::Instant::now() < deadline,
                "foreground claude never appeared under the pane child"
            );
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(
            crate::detect_inject_agent(None, Some(root)),
            crate::InjectAgent::Codex,
            "the descendant walk must find the background codex first"
        );
        let (outcome, nbytes) = mail_inject(inject_mail(&mut plane, client, pane, 3));
        assert_eq!(outcome, MailInjectOutcome::Wrote);
        assert_eq!(
            nbytes,
            PMUX_MAIL_NOTIFICATION.len() + 1,
            "one chunk: the claude chord, not codex's two"
        );
        let _ = std::fs::remove_dir_all(&dir);
    }
    #[test]
    fn mail_attention_set_injects_pmux_token() {
        // PMUX_MAIL is 9 bytes; the fixture child consumes exactly
        // that many before printing WOKE.
        let (mut plane, pane) = live_inject_fixture(
            "printf 'READY\\n'; dd bs=1 count=9 of=/dev/null 2>/dev/null; printf 'WOKE\\n'; exec sleep 999",
        );
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        let set = plane.handle(ControlRequest::MailAttentionSet {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: client,
            pane_id: pane,
            cell: MAIL_ATTENTION_CELL.into(),
            gen: 1,
            queue_rev: 1,
            depth: 1,
            wake: Some(MailWake::Armed),
            bound_pid: None,
        });
        assert!(
            matches!(set.body, ControlResponseBody::Ok { .. }),
            "set failed: {:?}",
            set.body
        );
        quiet_unattended(&mut plane, pane);
        let (outcome, nbytes) = mail_inject(inject_mail(&mut plane, client, pane, 3));
        assert_eq!(outcome, MailInjectOutcome::Wrote);
        assert_eq!(nbytes, PMUX_MAIL_NOTIFICATION.len() + 1);
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut saw_woke = false;
        while Instant::now() < deadline {
            plane.drain_for_test();
            if plane
                .live
                .as_ref()
                .and_then(|live| live.content(pane))
                .is_some_and(|content| content.lines.join("\n").contains("WOKE"))
            {
                saw_woke = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(saw_woke, "child should consume the exact PMUX_MAIL payload");
    }

    #[test]
    fn inject_mail_spinner_ticks_are_not_busy() {
        let (mut plane, pane) = live_inject_fixture(
            "printf 'READY\\n'; dd bs=1 count=9 of=/dev/null 2>/dev/null; printf 'WOKE\\n'; exec sleep 999",
        );
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        arm_mail(&mut plane, client, pane, 2);
        quiet_unattended(&mut plane, pane);
        for _ in 0..90 {
            plane.record_output_bytes(pane, 32);
        }
        let (outcome, nbytes) = mail_inject(inject_mail(&mut plane, client, pane, 3));
        assert_eq!(outcome, MailInjectOutcome::Wrote);
        assert_eq!(nbytes, MAIL_INJECT_PAYLOAD.len());
    }

    #[test]
    fn inject_mail_large_dump_is_busy() {
        let (mut plane, pane) =
            live_inject_fixture("printf 'READY\\n'; stty -echo 2>/dev/null; exec sleep 999");
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        arm_mail(&mut plane, client, pane, 2);
        quiet_unattended(&mut plane, pane);
        plane.record_output_bytes(pane, MAIL_INJECT_BUSY_BYTES);
        let (outcome, nbytes) = mail_inject(inject_mail(&mut plane, client, pane, 3));
        assert_eq!(outcome, MailInjectOutcome::DeferredBusy);
        assert_eq!(nbytes, 0);
        assert_eq!(plane.mail_inject_writes(pane), 0);
    }

    #[test]
    fn inject_mail_focused_writes_when_quiet() {
        let (mut plane, pane) = live_inject_fixture(
            "printf 'READY\\n'; dd bs=1 count=10 of=/dev/null 2>/dev/null; printf 'WOKE\\n'; exec sleep 999",
        );
        let snapshot = plane.snapshot().unwrap();
        let window = snapshot.sessions[0].windows[0].id;
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        quiet_unattended(&mut plane, pane);
        let focused = plane.handle(ControlRequest::ReportFocus {
            version: PROTOCOL_VERSION,
            request_id: 2,
            client_id: client,
            window_id: window,
            pane_id: pane,
        });
        assert!(matches!(focused.body, ControlResponseBody::Ok { .. }));
        arm_mail(&mut plane, client, pane, 3);
        let (outcome, nbytes) = mail_inject(inject_mail(&mut plane, client, pane, 4));
        assert_eq!(outcome, MailInjectOutcome::Wrote);
        assert_eq!(nbytes, MAIL_INJECT_PAYLOAD.len());
        assert_eq!(plane.mail_inject_writes(pane), 1);
    }

    #[test]
    fn delayed_mail_nudge_retries_after_busy_deferral() {
        let (mut plane, pane) = live_inject_fixture(
            "printf 'READY\\n'; dd bs=1 count=10 of=/dev/null 2>/dev/null; printf 'WOKE\\n'; exec sleep 999",
        );
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        arm_mail(&mut plane, client, pane, 3);
        quiet_unattended(&mut plane, pane);
        plane.record_output_bytes(pane, MAIL_INJECT_BUSY_BYTES);
        let (outcome, nbytes) = mail_inject(inject_mail(&mut plane, client, pane, 4));
        assert_eq!(outcome, MailInjectOutcome::DeferredBusy);
        assert_eq!(nbytes, 0);
        assert_eq!(plane.mail_inject_writes(pane), 0);

        plane.clear_output_bytes(pane);
        quiet_unattended(&mut plane, pane);
        plane.mail_nudges.get_mut(&pane).unwrap().due_at_ms = 0;
        plane.retry_mail_nudges();
        assert_eq!(plane.mail_inject_writes(pane), 1);
        if let Some(nudge) = plane.mail_nudges.get_mut(&pane) {
            nudge.due_at_ms = 0;
        }
        if let Some(record) = plane.mail_inject.get_mut(&pane) {
            record.hide_until_ms = 0;
        }
        plane.retry_mail_nudges();
        assert_eq!(plane.mail_inject_writes(pane), 2);
        assert!(!plane.mail_nudges.contains_key(&pane));

        let deadline = Instant::now() + Duration::from_secs(2);
        let mut saw_woke = false;
        while Instant::now() < deadline {
            plane.drain_for_test();
            if plane
                .live
                .as_ref()
                .and_then(|live| live.content(pane))
                .is_some_and(|content| content.lines.join("\n").contains("WOKE"))
            {
                saw_woke = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(saw_woke, "delayed nudge must reach the quiet pane");
    }

    #[test]
    fn an_unchanged_anomaly_is_logged_once_until_it_repeats() {
        let wrote = next_mail_inject_log(None, 7, MailInjectOutcome::Wrote, 1_000);
        assert!(!wrote.0, "a successful inject is not logged");
        let deferred =
            next_mail_inject_log(Some(wrote.2), 7, MailInjectOutcome::DeferredNoAgent, 1_000);
        assert!(!deferred.0, "a deferral is not logged");
        let first = next_mail_inject_log(Some(deferred.2), 7, MailInjectOutcome::Stuck, 1_000);
        assert!(first.0, "an anomaly is logged");
        assert_eq!(first.1, 0);
        let quiet = next_mail_inject_log(Some(first.2), 7, MailInjectOutcome::Stuck, 1_000 + 1_000);
        assert!(!quiet.0, "the same anomaly is not logged again");
        assert_eq!(quiet.2.suppressed, 1);
        let mut state = quiet.2;
        for _ in 0..(MAIL_INJECT_LOG_REPEAT - 2) {
            let next = next_mail_inject_log(Some(state), 7, MailInjectOutcome::Stuck, 2_000);
            assert!(!next.0);
            state = next.2;
        }
        let summary = next_mail_inject_log(Some(state), 7, MailInjectOutcome::Stuck, 2_000);
        assert!(summary.0, "a run of identical anomalies logs a count");
        assert_eq!(summary.1, MAIL_INJECT_LOG_REPEAT);
        let changed = next_mail_inject_log(
            Some(summary.2),
            7,
            MailInjectOutcome::SkippedExhausted,
            2_000,
        );
        assert!(changed.0, "a different anomaly is logged");
        assert_eq!(changed.1, 0);
        let new_rev = next_mail_inject_log(
            Some(changed.2),
            8,
            MailInjectOutcome::SkippedExhausted,
            2_000,
        );
        assert!(new_rev.0, "a new queue revision is logged");
        let still_quiet = next_mail_inject_log(Some(new_rev.2), 8, MailInjectOutcome::Wrote, 2_000);
        assert!(!still_quiet.0, "a success after an anomaly is not logged");
    }

    #[test]
    fn a_pane_with_no_agent_keeps_deferrals_quiet_across_revisions() {
        let first = next_mail_inject_log(None, 7, MailInjectOutcome::DeferredNoAgent, 1_000);
        assert!(!first.0, "no agent is an ordinary deferral");
        let mut state = first.2;
        // Twice the repeat count, spread over far more than the log window.
        for step in 1..=u64::from(MAIL_INJECT_LOG_REPEAT) * 2 {
            let next = next_mail_inject_log(
                Some(state),
                7,
                MailInjectOutcome::DeferredNoAgent,
                1_000 + step * MAIL_INJECT_LOG_WINDOW_MS,
            );
            assert!(!next.0, "attempt {step} must stay quiet");
            state = next.2;
        }
        let new_rev = next_mail_inject_log(
            Some(state),
            8,
            MailInjectOutcome::DeferredNoAgent,
            10 * MAIL_INJECT_LOG_WINDOW_MS,
        );
        assert!(!new_rev.0, "new mail without an agent stays quiet");
        let agent_back = next_mail_inject_log(
            Some(new_rev.2),
            8,
            MailInjectOutcome::Wrote,
            10 * MAIL_INJECT_LOG_WINDOW_MS,
        );
        assert!(!agent_back.0, "successful delivery stays quiet");
    }

    #[cfg(unix)]
    #[test]
    fn a_pane_with_no_agent_is_not_retried_until_an_agent_appears() {
        let (mut plane, pane) = live_inject_fixture("printf 'READY\\n'; exec sleep 999");
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        plane.set_inject_agent_override(Some(crate::InjectAgent::Unknown));
        arm_mail(&mut plane, client, pane, 2);
        quiet_unattended(&mut plane, pane);
        plane.mail_nudges.get_mut(&pane).unwrap().due_at_ms = 0;
        plane.retry_mail_nudges();
        assert!(
            !plane.mail_nudges.contains_key(&pane),
            "no agent does not schedule another immediate retry"
        );
        assert_eq!(plane.mail_awaiting_agent.get(&pane), Some(&1));
        assert_eq!(plane.mail_inject_writes(pane), 0);
        plane.retry_mail_nudges();
        assert_eq!(
            plane.mail_inject_writes(pane),
            0,
            "a later tick does not retry"
        );

        plane.set_inject_agent_override(Some(crate::InjectAgent::Claude));
        plane.mail_agent_poll_at_ms = 0;
        quiet_unattended(&mut plane, pane);
        plane.retry_mail_nudges();
        assert_eq!(
            plane.mail_inject_writes(pane),
            1,
            "an agent in the foreground resumes the inject"
        );
        assert!(!plane.mail_awaiting_agent.contains_key(&pane));
    }

    #[test]
    fn mail_inbox_peek_cancels_delayed_nudge() {
        let (mut plane, _, _) = fixture(8);
        let sender = mail_hello(&mut plane, 1, "operator-b");
        let recipient = mail_hello(&mut plane, 2, "operator-a");
        let created = plane.handle(ControlRequest::CreateSession {
            version: PROTOCOL_VERSION,
            request_id: 3,
            name: "work".into(),
            spawn: spawn(),
            cols: None,
            rows: None,
            agent_id: Some("operator-a".into()),
            derive_agent_id: false,
            headless: false,
        });
        let (_, _, pane) = session_ids(&created);
        let sent = plane.handle(ControlRequest::MailSend {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: sender,
            to: "operator-a".into(),
            summary: "peek cancels".into(),
            body: String::new(),
        });
        assert!(matches!(sent.body, ControlResponseBody::Ok { .. }));
        assert!(plane.mail_nudges.contains_key(&pane));

        let inbox = plane.handle(ControlRequest::MailInbox {
            version: PROTOCOL_VERSION,
            request_id: 5,
            client_id: recipient,
        });
        assert!(matches!(
            inbox.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::MailDepth { open: 1, held: 0 }
            }
        ));
        assert!(!plane.mail_nudges.contains_key(&pane));
    }

    #[test]
    fn inject_mail_lease_held_does_not_write() {
        let (mut plane, _, pane) = fixture(16);
        // Lease semantics under test; the fixture child is a shell, so model an agent pane.
        plane.set_inject_agent_override(Some(crate::InjectAgent::Claude));
        let holder = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let injector = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 2,
        }));
        assert!(matches!(
            plane
                .handle(ControlRequest::AcquireLease {
                    version: PROTOCOL_VERSION,
                    request_id: 3,
                    client_id: holder,
                    pane_id: pane,
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        arm_mail(&mut plane, injector, pane, 4);
        quiet_unattended(&mut plane, pane);
        let (outcome, nbytes) = mail_inject(inject_mail(&mut plane, injector, pane, 5));
        assert_eq!(outcome, MailInjectOutcome::DeferredLease);
        assert_eq!(nbytes, 0);
        assert_eq!(plane.mail_inject_writes(pane), 0);
    }

    fn wait_spawn_then_quiet(plane: &mut ControlPlane, pane: u64, needle: &str) {
        // Add-Type in the Windows guest can take longer than 3s when a full
        // default-thread run starts many PowerShell processes together.
        let budget_secs = if cfg!(windows) { 15 } else { 3 };
        let deadline = Instant::now() + Duration::from_secs(budget_secs);
        // Phase 1: wait for the spawn marker to appear.
        loop {
            plane.drain_for_test();
            let present = plane
                .live
                .as_ref()
                .and_then(|live| live.content(pane))
                .is_some_and(|content| content.lines.join("\n").contains(needle));
            if present {
                break;
            }
            if Instant::now() >= deadline {
                panic!("spawn never printed {needle:?}");
            }
            thread::sleep(Duration::from_millis(10));
        }
        // Phase 2: wait until the pane stops changing. The child's post-marker
        // setup (e.g. `stty -echo; exec sleep`) can emit output after the
        // marker; under load such a late revision bump can land inside
        // inject_mail's epoch wait and be misread as the child consuming the
        // injected payload (Wrote instead of the expected Stuck). Require the
        // revision to hold steady longer than that epoch window first.
        let quiet_window = Duration::from_millis(MAIL_INJECT_EPOCH_WAIT_MS + 100);
        let mut last_rev = plane.pane_revision(pane);
        let mut stable_since = Instant::now();
        let quiet_deadline = Instant::now() + Duration::from_secs(3);
        while stable_since.elapsed() < quiet_window && Instant::now() < quiet_deadline {
            thread::sleep(Duration::from_millis(MAIL_INJECT_EPOCH_SLICE_MS));
            plane.drain_for_test();
            let rev = plane.pane_revision(pane);
            if rev != last_rev {
                last_rev = rev;
                stable_since = Instant::now();
            }
        }
        assert!(
            stable_since.elapsed() >= quiet_window,
            "spawn did not become quiet"
        );
        quiet_unattended(plane, pane);
    }

    fn live_inject_plane(spec: SpawnSpec) -> (ControlPlane, u64) {
        let domain = Domain::bootstrap("inject").unwrap();
        let session = domain.sessions().next().unwrap();
        let window = session.windows[0];
        let pane = domain.window(window).unwrap().layout.panes()[0];
        let mut plane = ControlPlane::new_live(
            domain,
            [WindowBounds {
                window_id: window.get(),
                cols: 80,
                rows: 24,
            }],
            Some(32),
            [(pane.get(), spec)],
            None,
        )
        .unwrap();
        plane.set_inject_agent_override(Some(crate::InjectAgent::Claude));
        (plane, pane.get())
    }

    fn live_inject_fixture(script: &str) -> (ControlPlane, u64) {
        live_inject_plane(sh_c(script))
    }

    /// A stand-in for the new pmuxd that only answers the live-update probe
    /// as this build does.
    #[cfg(unix)]
    fn probe_only_pmuxd(tag: &str) -> (PathBuf, PathBuf) {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("pmuxd-probe-{tag}-{}", std::process::id()));
        fs::create_dir_all(&dir).unwrap();
        let binary = dir.join("pmuxd");
        let reply = serde_json::to_string(&crate::handoff::ProbeReply::current()).unwrap();
        fs::write(&binary, format!("#!/bin/sh\nprintf '%s' '{reply}'\n")).unwrap();
        fs::set_permissions(&binary, fs::Permissions::from_mode(0o755)).unwrap();
        (dir, binary)
    }

    #[cfg(unix)]
    #[test]
    fn a_record_too_slow_to_prepare_refuses_the_update_and_the_panes_keep_running() {
        let (mut plane, pane) = live_inject_fixture(
            "printf 'BEFORE\\n'; while read -r line; do printf 'got-%s\\n' \"$line\"; done",
        );
        wait_spawn_then_quiet(&mut plane, pane, "BEFORE");
        let child = plane.live.as_ref().unwrap().child_pid(pane);
        let (dir, binary) = probe_only_pmuxd("slow");

        let error = plane
            .prepare_handoff_within(&binary, Duration::ZERO)
            .unwrap_err();
        assert!(
            error.message.contains("took longer than"),
            "{}",
            error.message
        );
        assert!(!plane.handed_over, "a refused update hands nothing over");
        assert!(plane.take_handoff().is_none());

        // The same program still runs in the pane and still answers.
        let live = plane.live.as_ref().unwrap();
        assert_eq!(live.child_pid(pane), child);
        live.write(pane, b"after\r".to_vec()).unwrap();
        wait_spawn_then_quiet(&mut plane, pane, "got-after");
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn a_prepared_update_writes_the_compact_format_for_a_binary_that_reads_it() {
        let (mut plane, pane) = live_inject_fixture("printf 'READY\\n'; exec sleep 999");
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        let (dir, binary) = probe_only_pmuxd("compact");
        plane.prepare_handoff(&binary).unwrap();
        let prepared = plane.take_handoff().unwrap();
        assert_eq!(prepared.format, crate::handoff::HANDOFF_FORMAT);
        let encoded = prepared.encoded[0].get();
        assert!(encoded.contains("\"compact_tail\""), "{encoded}");
        assert!(encoded.contains("\"tail\":[]"), "{encoded}");
        fs::remove_dir_all(dir).unwrap();
    }

    #[cfg(unix)]
    #[test]
    fn dropping_the_server_ends_panes_while_a_connection_still_holds_the_plane() {
        let (mut plane, pane) =
            live_inject_fixture("trap '' HUP; printf 'READY\\n'; exec sleep 999");
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        let child = plane.live.as_ref().unwrap().child_pid(pane).unwrap() as libc::pid_t;
        let server = ControlServer::bind(socket_path(), plane).unwrap();
        // What a connection thread that has not yet seen the stop holds.
        let held = server.plane();
        drop(server);
        // SAFETY: signal 0 only checks that the pid exists.
        let survived = unsafe { libc::kill(child, 0) } == 0;
        if survived {
            // SAFETY: the pane's program is this test's child.
            unsafe { libc::kill(child, libc::SIGKILL) };
        }
        drop(held);
        assert!(!survived, "the pane's program outlived the server");
    }

    #[test]
    fn inject_mail_quiet_unattended_writes_exact_bytes_once() {
        let (mut plane, pane) = live_inject_fixture(
            "printf 'READY\\n'; dd bs=1 count=9 of=/dev/null 2>/dev/null; printf 'WOKE\\n'; exec sleep 999",
        );
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        arm_mail(&mut plane, client, pane, 2);
        quiet_unattended(&mut plane, pane);
        let (outcome, nbytes) = mail_inject(inject_mail(&mut plane, client, pane, 3));
        assert_eq!(outcome, MailInjectOutcome::Wrote);
        assert_eq!(nbytes, MAIL_INJECT_PAYLOAD.len());
        assert_eq!(nbytes, PMUX_MAIL_NOTIFICATION.len() + 1);
        assert_eq!(plane.mail_inject_writes(pane), 1);
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut saw_woke = false;
        while Instant::now() < deadline {
            plane.drain_for_test();
            if plane
                .live
                .as_ref()
                .and_then(|live| live.content(pane))
                .is_some_and(|content| content.lines.join("\n").contains("WOKE"))
            {
                saw_woke = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(saw_woke, "child should consume the exact inject payload");
        quiet_unattended(&mut plane, pane);
        let revision = plane.pane_revision(pane).unwrap();
        let record = plane.mail_inject.get_mut(&pane).unwrap();
        record.hide_revision = revision;
        record.hide_until_ms = now_unix_ms().saturating_add(5_000);
        let (again, n2) = mail_inject(inject_mail(&mut plane, client, pane, 4));
        assert_eq!(again, MailInjectOutcome::DeferredHide);
        assert_eq!(n2, 0);
        assert_eq!(plane.mail_inject_writes(pane), 1);
        plane.mail_inject.get_mut(&pane).unwrap().hide_until_ms = 0;
        let (exhausted, n3) = mail_inject(inject_mail(&mut plane, client, pane, 5));
        assert_eq!(exhausted, MailInjectOutcome::SkippedExhausted);
        assert_eq!(n3, 0);
        assert_eq!(plane.mail_inject_writes(pane), 1);
    }

    #[test]
    fn inject_mail_wrote_gets_one_bounded_verification_retry() {
        let (mut plane, pane) = live_inject_fixture(
            "printf 'READY\\n'; stty -echo 2>/dev/null; (sleep 0.1; printf 'TICK\\n') & exec sleep 999",
        );
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let deadline = Instant::now() + Duration::from_secs(3);
        while Instant::now() < deadline {
            plane.drain_for_test();
            if plane
                .live
                .as_ref()
                .and_then(|live| live.content(pane))
                .is_some_and(|content| content.lines.join("\\n").contains("READY"))
            {
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        arm_mail(&mut plane, client, pane, 2);
        let (outcome, _) = mail_inject(inject_mail(&mut plane, client, pane, 3));
        assert_eq!(outcome, MailInjectOutcome::Wrote);
        assert_eq!(plane.mail_inject_writes(pane), 1);
        assert!(plane
            .mail_nudges
            .get(&pane)
            .is_some_and(|nudge| nudge.verification));
        let tick_deadline = Instant::now() + Duration::from_secs(3);
        let mut saw_tick = false;
        while Instant::now() < tick_deadline {
            plane.drain_for_test();
            if plane
                .live
                .as_ref()
                .and_then(|live| live.content(pane))
                .is_some_and(|content| content.lines.join("\n").contains("TICK"))
            {
                saw_tick = true;
                break;
            }
            thread::sleep(Duration::from_millis(10));
        }
        assert!(saw_tick, "child never printed TICK");

        // Make both gates due explicitly. Do not rely on wall-clock timing.
        plane.mail_nudges.get_mut(&pane).unwrap().due_at_ms = 0;
        plane.mail_inject.get_mut(&pane).unwrap().hide_until_ms = 0;
        plane.retry_mail_nudges();
        assert_eq!(plane.mail_inject_writes(pane), 2);
        assert!(!plane.mail_nudges.contains_key(&pane));

        plane.retry_mail_nudges();
        assert_eq!(plane.mail_inject_writes(pane), 2);
        let snapshot = plane.snapshot().unwrap();
        let diagnostic = snapshot.sessions[0].windows[0].panes[0]
            .mail_inject
            .as_ref()
            .expect("last mail inject diagnostic");
        assert_eq!(diagnostic.outcome, MailInjectOutcome::Stuck);
    }

    #[cfg(unix)]
    #[test]
    fn pending_mail_composer_receives_only_enter() {
        let rule = "─".repeat(80);
        let script = format!(
            "stty raw -echo; printf '\\033[2J\\033[H{rule}\\r\\n› PMUX_MAIL\\r\\n\\r\\n  PMUX_MAIL\\r\\n{rule}\\033[4;12H'; \
             byte=$(dd bs=1 count=1 2>/dev/null | od -An -tu1); printf '\\r\\nRECEIVED=%s' \"$((byte))\"; exec sleep 30"
        );
        let (mut plane, pane) = live_inject_fixture(&script);
        plane.set_inject_agent_override(Some(crate::InjectAgent::Codex));
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "PMUX_MAIL");
        arm_mail(&mut plane, client, pane, 2);
        let (outcome, nbytes) = mail_inject(inject_mail(&mut plane, client, pane, 3));
        assert_eq!((outcome, nbytes), (MailInjectOutcome::Wrote, 1));
        wait_spawn_then_quiet(&mut plane, pane, "RECEIVED=13");
    }

    #[cfg(unix)]
    #[test]
    fn pending_mail_composer_verifies_the_painted_notice_across_arrivals() {
        let rule = "─".repeat(80);
        let script = format!(
            r#"
            stty raw -echo
            draw() {{ printf '\033[2J\033[H%s\r\n{rule}\r\n› %s\r\n{rule}\033[3;%sH' "$1" "$2" "$3"; }}
            draw READY '' 3
            notice=$(dd bs=1 count=9 2>/dev/null)
            draw STAGED "$notice" 12
            byte=$(dd bs=1 count=1 2>/dev/null | od -An -tu1)
            draw "RECEIVED=$((byte))" '' 3
            exec sleep 30
        "#
        );
        let (mut plane, pane) = live_inject_fixture(&script);
        plane.set_inject_agent_override(Some(crate::InjectAgent::Codex));
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        arm_mail(&mut plane, client, pane, 2);
        let (outcome, bytes) = mail_inject(inject_mail(&mut plane, client, pane, 3));
        assert_eq!((outcome, bytes), (MailInjectOutcome::Wrote, 9));
        // A second arrival supersedes the revision while verification is pending.
        plane
            .arm_mail_attention(
                pane,
                MAIL_ATTENTION_CELL.into(),
                0,
                2,
                2,
                Some(MailWake::Armed),
                None,
            )
            .unwrap();
        wait_spawn_then_quiet(&mut plane, pane, "STAGED");
        plane.mail_nudges.get_mut(&pane).unwrap().due_at_ms = 0;
        plane.retry_mail_nudges();
        wait_spawn_then_quiet(&mut plane, pane, "RECEIVED=13");
        plane.mail_nudges.get_mut(&pane).unwrap().due_at_ms = 0;
        plane.retry_mail_nudges();
        assert_eq!(
            plane.mail_inject_last[&pane].outcome,
            MailInjectOutcome::Submitted
        );
        assert!(!plane.mail_nudges.contains_key(&pane));
    }

    #[cfg(unix)]
    #[test]
    fn pending_mail_composer_defers_busy_and_user_text() {
        let rule = "─".repeat(80);
        for (status, draft, footer, expected) in [
            (
                "",
                "PMUX_MAIL",
                "tab to queue message",
                MailInjectOutcome::DeferredBusy,
            ),
            (
                "• Working (2s • esc to interrupt)",
                "PMUX_MAIL",
                "",
                MailInjectOutcome::DeferredBusy,
            ),
            (
                "",
                "PMUX_MAIL\\r\\n  finish this draft",
                "",
                MailInjectOutcome::DeferredDirty,
            ),
            (
                "PMUX_MAIL",
                "unsent text",
                "",
                MailInjectOutcome::DeferredDirty,
            ),
        ] {
            let script = format!("stty raw -echo; printf '\\033[2J\\033[HREADY\\r\\n{status}\\r\\n{rule}\\r\\n› {draft}\\r\\n{rule}\\r\\n{footer}\\033[4;12H'; exec sleep 30");
            let (mut plane, pane) = live_inject_fixture(&script);
            plane.set_inject_agent_override(Some(crate::InjectAgent::Codex));
            let client = registered_client(plane.handle(ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            }));
            wait_spawn_then_quiet(&mut plane, pane, "READY");
            arm_mail(&mut plane, client, pane, 2);
            assert_eq!(
                mail_inject(inject_mail(&mut plane, client, pane, 3)),
                (expected, 0)
            );
        }
    }

    #[test]
    fn inject_mail_silent_draft_is_stuck_without_a_second_write() {
        let (mut plane, pane) =
            live_inject_fixture("printf 'READY\\n'; stty -echo 2>/dev/null; exec sleep 999");
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        arm_mail(&mut plane, client, pane, 2);
        quiet_unattended(&mut plane, pane);
        let (outcome, nbytes) = mail_inject(inject_mail(&mut plane, client, pane, 3));
        assert_eq!(outcome, MailInjectOutcome::Stuck);
        assert_eq!(nbytes, MAIL_INJECT_PAYLOAD.len());
        assert_eq!(plane.mail_inject_writes(pane), 1);
        let (again, n2) = mail_inject(inject_mail(&mut plane, client, pane, 4));
        assert_eq!(again, MailInjectOutcome::SkippedStuck);
        assert_eq!(n2, 0);
        assert_eq!(plane.mail_inject_writes(pane), 1);
    }

    #[test]
    fn write_pane_updates_input_ledger_cr_and_dirty() {
        let (mut plane, _, pane) = live_fixture("LEDGER");
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        assert!(matches!(
            plane
                .handle(ControlRequest::AcquireLease {
                    version: PROTOCOL_VERSION,
                    request_id: 2,
                    client_id: client,
                    pane_id: pane,
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        let dirty = plane.handle(ControlRequest::WritePane {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: client,
            pane_id: pane,
            data: "hello".into(),
        });
        assert!(matches!(
            dirty.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::WriteQueued { .. }
            }
        ));
        let ledger = plane.snapshot().unwrap().sessions[0].windows[0].panes[0]
            .ledger
            .clone();
        assert_eq!(ledger.controller_id, Some(client));
        assert!(ledger.last_controller_write_at_ms.is_some());
        assert!(!ledger.last_write_ended_with_cr);
        assert!(ledger.dirty_input);

        let clean = plane.handle(ControlRequest::WritePane {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: client,
            pane_id: pane,
            data: "line\r".into(),
        });
        assert!(matches!(
            clean.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::WriteQueued { .. }
            }
        ));
        let ledger = plane.snapshot().unwrap().sessions[0].windows[0].panes[0]
            .ledger
            .clone();
        assert!(ledger.last_write_ended_with_cr);
        assert!(!ledger.dirty_input);
    }

    #[test]
    fn release_lease_keeps_dirty_input() {
        let (mut plane, _, pane) = live_fixture("LEDGER");
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        assert!(matches!(
            plane
                .handle(ControlRequest::AcquireLease {
                    version: PROTOCOL_VERSION,
                    request_id: 2,
                    client_id: client,
                    pane_id: pane,
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        let dirty = plane.handle(ControlRequest::WritePane {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: client,
            pane_id: pane,
            data: "half-typed".into(),
        });
        assert!(matches!(
            dirty.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::WriteQueued { .. }
            }
        ));
        assert!(
            plane.snapshot().unwrap().sessions[0].windows[0].panes[0]
                .ledger
                .dirty_input
        );
        assert!(matches!(
            plane
                .handle(ControlRequest::ReleaseLease {
                    version: PROTOCOL_VERSION,
                    request_id: 4,
                    client_id: client,
                    pane_id: pane,
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        let ledger = plane.snapshot().unwrap().sessions[0].windows[0].panes[0]
            .ledger
            .clone();
        assert!(
            ledger.dirty_input,
            "lease release must not clear an unsubmitted line"
        );
        assert!(ledger.last_controller_write_at_ms.is_some());
        assert!(!ledger.last_write_ended_with_cr);
    }

    #[test]
    fn disconnect_client_keeps_dirty_input() {
        let (mut plane, _, pane) = live_fixture("LEDGER");
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        assert!(matches!(
            plane
                .handle(ControlRequest::AcquireLease {
                    version: PROTOCOL_VERSION,
                    request_id: 2,
                    client_id: client,
                    pane_id: pane,
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        let dirty = plane.handle(ControlRequest::WritePane {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: client,
            pane_id: pane,
            data: "half-typed".into(),
        });
        assert!(matches!(
            dirty.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::WriteQueued { .. }
            }
        ));
        assert!(matches!(
            plane
                .handle(ControlRequest::DisconnectClient {
                    version: PROTOCOL_VERSION,
                    request_id: 4,
                    client_id: client,
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        let ledger = plane.snapshot().unwrap().sessions[0].windows[0].panes[0]
            .ledger
            .clone();
        assert!(
            ledger.dirty_input,
            "disconnect must not clear an unsubmitted line"
        );
        assert!(ledger.last_controller_write_at_ms.is_some());
        assert!(!ledger.last_write_ended_with_cr);
    }

    #[test]
    fn inject_mail_after_controller_disconnects_mid_line() {
        let (mut plane, pane) = live_inject_fixture("printf 'READY\\n'; exec cat");
        let typist = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let ringer = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 2,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        assert!(matches!(
            plane
                .handle(ControlRequest::AcquireLease {
                    version: PROTOCOL_VERSION,
                    request_id: 3,
                    client_id: typist,
                    pane_id: pane,
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        let dirty = plane.handle(ControlRequest::WritePane {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: typist,
            pane_id: pane,
            data: "half-typed".into(),
        });
        assert!(matches!(
            dirty.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::WriteQueued { .. }
            }
        ));
        assert!(matches!(
            plane
                .handle(ControlRequest::DisconnectClient {
                    version: PROTOCOL_VERSION,
                    request_id: 5,
                    client_id: typist,
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        arm_mail(&mut plane, ringer, pane, 6);
        quiet_unattended(&mut plane, pane);
        let (outcome, nbytes) = mail_inject(inject_mail(&mut plane, ringer, pane, 7));
        assert_eq!(outcome, MailInjectOutcome::DeferredDirty);
        assert_eq!(nbytes, 0);
    }

    #[test]
    fn inject_mail_defers_while_partial_line_is_open_after_lease_release() {
        let (mut plane, pane) = live_inject_fixture("printf 'READY\\n'; exec cat");
        let typist = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let ringer = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 2,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        assert!(matches!(
            plane
                .handle(ControlRequest::AcquireLease {
                    version: PROTOCOL_VERSION,
                    request_id: 3,
                    client_id: typist,
                    pane_id: pane,
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        let _ = plane.handle(ControlRequest::WritePane {
            version: PROTOCOL_VERSION,
            request_id: 4,
            client_id: typist,
            pane_id: pane,
            data: "hel".into(),
        });
        assert!(matches!(
            plane
                .handle(ControlRequest::ReleaseLease {
                    version: PROTOCOL_VERSION,
                    request_id: 5,
                    client_id: typist,
                    pane_id: pane,
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        arm_mail(&mut plane, ringer, pane, 6);
        quiet_unattended(&mut plane, pane);
        let (outcome, nbytes) = mail_inject(inject_mail(&mut plane, ringer, pane, 7));
        assert_eq!(outcome, MailInjectOutcome::DeferredDirty);
        assert_eq!(nbytes, 0);
    }

    #[test]
    fn inject_mail_after_cr_waits_for_input_idle() {
        let (mut plane, pane) = live_inject_fixture(
            "printf 'READY\\n'; dd bs=1 count=9 of=/dev/null 2>/dev/null; printf 'WOKE\\n'; exec sleep 999",
        );
        let typist = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        assert!(matches!(
            plane
                .handle(ControlRequest::AcquireLease {
                    version: PROTOCOL_VERSION,
                    request_id: 2,
                    client_id: typist,
                    pane_id: pane,
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        let _ = plane.handle(ControlRequest::WritePane {
            version: PROTOCOL_VERSION,
            request_id: 3,
            client_id: typist,
            pane_id: pane,
            data: "hello\r".into(),
        });
        assert!(matches!(
            plane
                .handle(ControlRequest::ReleaseLease {
                    version: PROTOCOL_VERSION,
                    request_id: 4,
                    client_id: typist,
                    pane_id: pane,
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        arm_mail(&mut plane, typist, pane, 5);
        quiet_unattended(&mut plane, pane);
        let (outcome, nbytes) = mail_inject(inject_mail(&mut plane, typist, pane, 6));
        assert_eq!(outcome, MailInjectOutcome::DeferredTyping);
        assert_eq!(nbytes, 0);
        plane.stamp_last_input_at_ms(
            pane,
            now_unix_ms().saturating_sub(MAIL_INJECT_INPUT_IDLE_MS + 50),
        );
        let (outcome, nbytes) = mail_inject(inject_mail(&mut plane, typist, pane, 7));
        assert_eq!(outcome, MailInjectOutcome::Wrote);
        assert_eq!(nbytes, MAIL_INJECT_PAYLOAD.len());
    }

    #[test]
    fn inject_mail_never_fires_while_typing_continues() {
        let (mut plane, pane) =
            live_inject_fixture("printf 'READY\\n'; stty -echo 2>/dev/null; exec sleep 999");
        let typist = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        assert!(matches!(
            plane
                .handle(ControlRequest::AcquireLease {
                    version: PROTOCOL_VERSION,
                    request_id: 2,
                    client_id: typist,
                    pane_id: pane,
                })
                .body,
            ControlResponseBody::Ok { .. }
        ));
        arm_mail(&mut plane, typist, pane, 3);
        for (i, chunk) in ["h", "e", "l"].iter().enumerate() {
            let _ = plane.handle(ControlRequest::WritePane {
                version: PROTOCOL_VERSION,
                request_id: 10 + i as u64,
                client_id: typist,
                pane_id: pane,
                data: (*chunk).into(),
            });
            quiet_unattended(&mut plane, pane);
            let (outcome, nbytes) =
                mail_inject(inject_mail(&mut plane, typist, pane, 20 + i as u64));
            assert_eq!(outcome, MailInjectOutcome::DeferredDirty);
            assert_eq!(nbytes, 0);
        }
    }

    #[test]
    fn inject_mail_spinner_only_after_input_idle_is_wrote() {
        let (mut plane, pane) = live_inject_fixture(
            "printf 'READY\\n'; dd bs=1 count=9 of=/dev/null 2>/dev/null; printf 'WOKE\\n'; exec sleep 999",
        );
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        wait_spawn_then_quiet(&mut plane, pane, "READY");
        arm_mail(&mut plane, client, pane, 2);
        quiet_unattended(&mut plane, pane);
        plane.stamp_last_input_at_ms(
            pane,
            now_unix_ms().saturating_sub(MAIL_INJECT_INPUT_IDLE_MS + 5_000),
        );
        for _ in 0..90 {
            plane.record_output_bytes(pane, 32);
        }
        let (outcome, nbytes) = mail_inject(inject_mail(&mut plane, client, pane, 3));
        assert_eq!(outcome, MailInjectOutcome::Wrote);
        assert_eq!(nbytes, MAIL_INJECT_PAYLOAD.len());
    }

    #[test]
    fn dirty_input_clears_after_idle_with_no_write_and_no_output() {
        let (mut plane, _, pane) = live_fixture("LEDGER");
        plane.stamp_write_ledger(
            pane,
            now_unix_ms().saturating_sub(MAIL_INJECT_DIRTY_IDLE_MS + 50),
            false,
        );
        plane.stamp_last_output_at_ms(
            pane,
            now_unix_ms().saturating_sub(MAIL_INJECT_DIRTY_IDLE_MS + 50),
        );
        let ledger = plane.snapshot().unwrap().sessions[0].windows[0].panes[0]
            .ledger
            .clone();
        assert!(!ledger.dirty_input);
        assert!(!ledger.last_write_ended_with_cr);
    }
    #[test]
    fn pane_write_guards_identity_space_lease_dirty_busy_and_backpressure() {
        let (mut plane, _, pane) = live_fixture("PANE-WRITE-GUARDS");
        let client = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 1,
        }));
        let other = registered_client(plane.handle(ControlRequest::RegisterClient {
            version: PROTOCOL_VERSION,
            request_id: 2,
        }));
        let pid = plane.live.as_ref().unwrap().child_pid(pane).unwrap();
        let attempt = |plane: &mut ControlPlane, client, pid| {
            plane.intentional_pane_write(client, pane, pid, "hello".into(), PaneWriteSubmit::Enter)
        };
        assert_eq!(
            attempt(&mut plane, u64::MAX, pid).unwrap_err().code,
            ControlErrorCode::StaleId
        );
        assert_eq!(
            attempt(&mut plane, client, 0).unwrap_err().code,
            ControlErrorCode::StaleId
        );
        assert_eq!(
            attempt(&mut plane, client, pid + 1).unwrap_err().code,
            ControlErrorCode::StaleId
        );
        plane
            .client_spaces
            .insert(client_id(client).unwrap(), "elsewhere".into());
        assert_eq!(
            attempt(&mut plane, client, pid).unwrap_err().code,
            ControlErrorCode::InputRouteUnavailable
        );
        plane.client_spaces.clear();
        plane
            .domain
            .acquire_controller(pane_id(pane).unwrap(), client_id(other).unwrap())
            .unwrap();
        assert_eq!(
            attempt(&mut plane, client, pid).unwrap_err().code,
            ControlErrorCode::NotController
        );
        plane
            .domain
            .release_controller(pane_id(pane).unwrap(), client_id(other).unwrap())
            .unwrap();
        plane
            .domain
            .acquire_controller(pane_id(pane).unwrap(), client_id(client).unwrap())
            .unwrap();
        plane.write_ledger.insert(pane, (now_unix_ms(), false));
        assert_eq!(
            attempt(&mut plane, client, pid).unwrap_err().code,
            ControlErrorCode::InputDirty
        );
        plane.write_ledger.clear();
        plane.last_input_at_ms.insert(pane, now_unix_ms());
        assert_eq!(
            attempt(&mut plane, client, pid).unwrap_err().code,
            ControlErrorCode::InputBusy
        );
        plane.last_input_at_ms.clear();
        plane.output_bytes.insert(
            pane,
            VecDeque::from([(now_unix_ms(), MAIL_INJECT_BUSY_BYTES)]),
        );
        assert_eq!(
            attempt(&mut plane, client, pid).unwrap_err().code,
            ControlErrorCode::InputBusy
        );
        plane.output_bytes.clear();
        plane
            .live
            .as_mut()
            .unwrap()
            .force_write_backpressure_for_test(pane);
        assert_eq!(
            attempt(&mut plane, client, pid).unwrap_err().code,
            ControlErrorCode::Backpressure
        );
        assert!(
            !plane.write_ledger.contains_key(&pane),
            "a rejected write must not dirty input"
        );
    }

    fn activity_input() -> crate::activity::ActivityInput {
        crate::activity::ActivityInput {
            schema_version: 1,
            seat: crate::mailbox::AgentId::new("worker-a").unwrap(),
            run_id: "run-1".into(),
            event_id: "event-1".into(),
            source: crate::activity::ActivitySource::Notify,
            kind: crate::activity::ActivityKind::TurnFinished,
            detail: None,
            process_ids: Vec::new(),
        }
    }

    #[test]
    fn activity_reads_share_one_process_read_for_the_same_panes() {
        let (plane, _, _) = fixture(8);
        let first = plane.activity_pane_processes(vec![2, 1]);
        let again = plane.activity_pane_processes(vec![1, 2, 2]);
        assert!(
            Arc::ptr_eq(&first, &again),
            "paging and repeated polls reuse one read"
        );
        let other = plane.activity_pane_processes(vec![1]);
        assert!(
            !Arc::ptr_eq(&first, &other),
            "a changed pane set reads again"
        );
        plane
            .activity_processes
            .lock()
            .unwrap()
            .as_mut()
            .unwrap()
            .at -= ACTIVITY_PROCESS_TTL;
        let expired = plane.activity_pane_processes(vec![1]);
        assert!(!Arc::ptr_eq(&other, &expired), "an old read is replaced");
    }

    #[test]
    fn activity_sessions_are_available_without_events_in_native_and_plugin_reads() {
        let (mut plane, _, _) = fixture(8);
        let session = plane.domain.sessions().next().unwrap().id;
        plane
            .domain
            .set_agent_id(session, Some("quiet-seat".into()))
            .unwrap();
        plane.enable_activity().unwrap();
        let topology = plane.sequence();
        let response = plane.handle(ControlRequest::ReadActivity {
            version: PROTOCOL_VERSION,
            request_id: 1,
            cursor: None,
            limit: 1,
        });
        let ControlResponseBody::Ok {
            response: ControlResponseData::Activity { page },
        } = response.body
        else {
            panic!("expected activity page");
        };
        assert!(page.records.is_empty());
        assert_eq!(page.cursor.sequence, 0);
        let seats = page.sessions.unwrap().seats;
        assert_eq!(seats.len(), 1);
        assert_eq!(seats[0].seat.as_str(), "quiet-seat");
        assert_eq!(seats[0].session_id, session.get());
        assert_eq!(
            seats[0].state,
            prismattyc_core::activity::ActivitySessionState::Stopped
        );
        let page = plane.plugin_activity_page(None, 1).unwrap();
        assert_eq!(page.sessions.unwrap().seats, seats);
        assert!(page.records.is_empty());
        assert_eq!(plane.sequence(), topology);
        plane.disable_activity();
        assert_eq!(
            plane.plugin_activity_page(None, 1).unwrap_err(),
            pmux_plugin_api::host::pmux::activity::read::Error::FeedDisabled
        );
    }

    #[test]
    fn stored_mail_records_metadata_only_when_the_feed_is_on() {
        let (mut plane, _, _) = fixture(8);
        let _peer = mail_hello(&mut plane, 1, "operator-a");
        let sender = mail_hello(&mut plane, 2, "operator-b");
        let send = |plane: &mut ControlPlane, request_id: u64| {
            plane.handle(ControlRequest::MailSend {
                version: PROTOCOL_VERSION,
                request_id,
                client_id: sender,
                to: "operator-a".into(),
                summary: "secret-subject".into(),
                body: "secret-body".into(),
            })
        };
        let first = send(&mut plane, 3);
        let ControlResponseBody::Ok {
            response: ControlResponseData::MailSent { id, depth },
        } = first.body
        else {
            panic!("expected MailSent");
        };
        assert_eq!(depth, 1);
        let disabled = plane.handle(ControlRequest::ReadActivity {
            version: PROTOCOL_VERSION,
            request_id: 4,
            cursor: None,
            limit: 8,
        });
        assert_eq!(error_code(&disabled), ControlErrorCode::ActivityDisabled);

        plane.enable_activity().unwrap();
        let second = send(&mut plane, 5);
        let ControlResponseBody::Ok {
            response: ControlResponseData::MailSent { id: stored, .. },
        } = second.body
        else {
            panic!("expected MailSent");
        };
        assert_ne!(stored, id);
        let response = plane.handle(ControlRequest::ReadActivity {
            version: PROTOCOL_VERSION,
            request_id: 6,
            cursor: None,
            limit: 8,
        });
        let ControlResponseBody::Ok {
            response: ControlResponseData::Activity { page },
        } = response.body
        else {
            panic!("expected activity page");
        };
        assert_eq!(page.records.len(), 1);
        assert_eq!(page.records[0].event.event_id, stored);
        assert_eq!(page.records[0].event.seat.as_str(), "operator-a");
        assert_eq!(
            page.records[0].event.kind,
            crate::activity::ActivityKind::MailReceived
        );
        assert_eq!(
            page.records[0]
                .event
                .detail
                .as_ref()
                .unwrap()
                .sender_id
                .as_deref(),
            Some("operator-b")
        );
        let encoded = serde_json::to_string(&page).unwrap();
        assert!(!encoded.contains("secret-subject"), "{encoded}");
        assert!(!encoded.contains("secret-body"), "{encoded}");

        let room = crate::activity::ActivityInput::arrival(
            crate::mailbox::AgentId::new("operator-a").unwrap(),
            crate::activity::ActivityKind::RoomMessage,
            "m-9",
            Some("room-7"),
            Some("operator-b"),
            None,
        )
        .unwrap();
        let published = plane.handle(ControlRequest::PublishActivity {
            version: PROTOCOL_VERSION,
            request_id: 7,
            event: room,
        });
        assert!(matches!(
            published.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::ActivityPublished { .. }
            }
        ));
        let response = plane.handle(ControlRequest::ReadActivity {
            version: PROTOCOL_VERSION,
            request_id: 8,
            cursor: None,
            limit: 8,
        });
        let ControlResponseBody::Ok {
            response: ControlResponseData::Activity { page },
        } = response.body
        else {
            panic!("expected activity page");
        };
        assert_eq!(page.records.len(), 2);
        assert_eq!(
            page.records[1].event.kind,
            crate::activity::ActivityKind::RoomMessage
        );
        assert_eq!(page.records[1].event.run_id, "room-7");
        let encoded = serde_json::to_string(&page.records[1]).unwrap();
        assert!(encoded.contains("m-9"));
        assert!(!encoded.contains("secret-subject"));
        assert!(!encoded.contains("secret-body"));
    }

    #[test]
    fn activity_is_default_off_and_never_changes_topology_sequence() {
        let (mut plane, _, _) = fixture(8);
        let disabled = plane.handle(ControlRequest::PublishActivity {
            version: PROTOCOL_VERSION,
            request_id: 1,
            event: activity_input(),
        });
        assert_eq!(error_code(&disabled), ControlErrorCode::ActivityDisabled);
        assert_eq!(plane.sequence(), 0);
        let disabled = plane.handle(ControlRequest::ReadActivity {
            version: PROTOCOL_VERSION,
            request_id: 2,
            cursor: None,
            limit: 1,
        });
        assert_eq!(error_code(&disabled), ControlErrorCode::ActivityDisabled);
        plane.enable_activity().unwrap();
        let accepted = plane.handle(ControlRequest::PublishActivity {
            version: PROTOCOL_VERSION,
            request_id: 3,
            event: activity_input(),
        });
        let ControlResponseBody::Ok {
            response: ControlResponseData::ActivityPublished { ack },
        } = accepted.body
        else {
            panic!("expected activity ack")
        };
        assert_eq!(ack.cursor.sequence, 1);
        let mut invalid = activity_input();
        invalid.schema_version = 2;
        let rejected = plane.handle(ControlRequest::PublishActivity {
            version: PROTOCOL_VERSION,
            request_id: 4,
            event: invalid,
        });
        assert_eq!(error_code(&rejected), ControlErrorCode::InvalidRequest);
        assert_eq!(plane.sequence(), 0);
        assert!(plane.events_after(0, None).unwrap().events.is_empty());
        plane.enable_activity().unwrap();
        assert_eq!(
            plane
                .activity
                .as_ref()
                .unwrap()
                .read(None, 1)
                .unwrap()
                .epoch,
            ack.cursor.epoch
        );
    }

    #[test]
    fn activity_native_socket_serves_unregistered_headless_publisher_and_reader() {
        use crate::activity::{exchange, ActivityRejected, ActivityReset};
        let (plane, _, _) = fixture(8);
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let rejected = exchange(
            &path,
            ControlRequest::ReadActivity {
                version: PROTOCOL_VERSION,
                request_id: 1,
                cursor: None,
                limit: 1,
            },
        )
        .unwrap_err();
        assert_eq!(
            rejected.downcast_ref::<ActivityRejected>().map(|e| e.code),
            Some(ControlErrorCode::ActivityDisabled)
        );
        server.plane().lock().unwrap().enable_activity().unwrap();
        let reply = exchange(
            &path,
            ControlRequest::PublishActivity {
                version: PROTOCOL_VERSION,
                request_id: 1,
                event: activity_input(),
            },
        )
        .unwrap();
        let ControlResponseData::ActivityPublished { ack } = reply else {
            panic!("expected ack")
        };
        assert_eq!(ack.cursor.sequence, 1);
        let reply = exchange(
            &path,
            ControlRequest::ReadActivity {
                version: PROTOCOL_VERSION,
                request_id: 1,
                cursor: Some(crate::activity::ActivityCursor {
                    epoch: "previous-boot".into(),
                    sequence: 99,
                }),
                limit: 1,
            },
        )
        .unwrap();
        let ControlResponseData::Activity { page } = reply else {
            panic!("expected page")
        };
        assert_eq!(page.reset, Some(ActivityReset::Restarted));
        assert_eq!(page.records[0].event.seat.as_str(), "worker-a");
        assert_eq!(
            page.records[0].event.kind,
            crate::activity::ActivityKind::TurnFinished
        );
        assert_eq!(server.plane().lock().unwrap().sequence(), 0);
    }

    #[test]
    fn the_previous_generations_update_requests_reach_todays_server() {
        use crate::compat::previous::{Connection, Refused};
        // The server here is this build's. Built a generation ahead
        // (`test-next-generation`) it rightly refuses the previous
        // generation's requests; the cross-generation proof covers that.
        if crate::compat::previous::GENERATION != PROTOCOL_VERSION {
            return;
        }
        let (plane, _, _) = fixture(8);
        let expected: Vec<(u64, String)> = plane
            .domain
            .sessions()
            .map(|session| (session.id.get(), session.name.clone()))
            .collect();
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let mut old = Connection::open(server.path(), Duration::from_secs(5)).unwrap();

        let info = old.server_info().unwrap();
        assert_eq!(info.package_version, env!("CARGO_PKG_VERSION"));
        assert_eq!(info.pid, std::process::id());
        let sessions: Vec<(u64, String)> = old
            .sessions()
            .unwrap()
            .into_iter()
            .map(|session| (session.id, session.name))
            .collect();
        assert!(!expected.is_empty());
        assert_eq!(sessions, expected);

        // A refusal comes back as the server worded it.
        let error = old.shutdown_server(999).unwrap_err();
        let refused = error.downcast_ref::<Refused>().expect("a refusal");
        assert_eq!(refused.request, "shutdown_server");
        assert!(!refused.code.is_empty(), "{refused:?}");
        let error = old
            .handoff_upgrade(999, Path::new("/nonexistent/pmuxd"))
            .unwrap_err();
        assert!(error.downcast_ref::<Refused>().is_some(), "{error:#}");

        // The idle stop checks and stops in one step: refused while a
        // session runs, accepted once the sessions are gone.
        let client = old.register_client().unwrap();
        assert!(client > 0);
        let error = old.shutdown_idle(client).unwrap_err();
        assert_eq!(
            error
                .downcast_ref::<Refused>()
                .map(|refused| refused.request),
            Some("shutdown_idle"),
            "{error:#}"
        );
        for (session_id, _) in &expected {
            old.destroy_session(*session_id).unwrap();
        }
        assert!(old.sessions().unwrap().is_empty());
        old.shutdown_idle(client).unwrap();
        drop(server);
    }

    /// The previous protocol generation's saved workspace and live-update
    /// record, written once from a live pane by
    /// `write_the_previous_generations_files`. Replace them only when the
    /// previous generation moves on; never to make a reader change pass.
    #[cfg(unix)]
    fn previous_generation_file(name: &str) -> PathBuf {
        PathBuf::from(env!("CARGO_MANIFEST_DIR"))
            .join("tests/fixtures/previous-generation")
            .join(name)
    }

    #[cfg(unix)]
    #[test]
    #[ignore = "writes the previous generation's files; run only when the generation is bumped"]
    fn write_the_previous_generations_files() {
        let (mut plane, _, _) = live_fixture("previous-generation");
        let workspace = plane.saved_workspace().unwrap();
        let live = plane.live.as_mut().unwrap();
        live.quiesce_for_handoff(crate::handoff::QUIESCE_TIMEOUT)
            .unwrap();
        let (panes, ()) = live.export_handoff(|_| Ok(())).unwrap();
        let record = crate::handoff::HandoffRecord {
            format: crate::handoff::HANDOFF_FORMAT,
            from_version: env!("CARGO_PKG_VERSION").into(),
            listener_fd: 3,
            lock_fd: 4,
            workspace: workspace.clone(),
            panes: panes.iter().map(|(pane, _)| pane.clone()).collect(),
        };
        let dir = previous_generation_file("");
        std::fs::create_dir_all(&dir).unwrap();
        std::fs::write(
            previous_generation_file("workspace.json"),
            serde_json::to_vec_pretty(&workspace).unwrap(),
        )
        .unwrap();
        std::fs::write(
            previous_generation_file(&format!(
                "handoff-format-{}.json",
                crate::handoff::HANDOFF_FORMAT
            )),
            serde_json::to_vec_pretty(&record).unwrap(),
        )
        .unwrap();
        let _ = plane.live.as_mut().unwrap().resume_after_handoff();
    }

    #[cfg(unix)]
    #[test]
    fn this_build_takes_over_from_the_previous_generations_files() {
        let workspace = crate::workspace::load_from(&previous_generation_file("workspace.json"))
            .unwrap()
            .expect("the previous generation's workspace");
        assert!(!workspace.sessions.is_empty());
        assert!(workspace.sessions.iter().any(|session| session
            .windows
            .iter()
            .any(|window| !window.panes.is_empty())));

        // The record's format is one this build lists in its probe, so the
        // previous server hands over, and the record reads.
        let formats = crate::handoff::READABLE_HANDOFF_FORMATS;
        let mut read = 0;
        for format in formats {
            let path = previous_generation_file(&format!("handoff-format-{format}.json"));
            let Ok(bytes) = std::fs::read(&path) else {
                continue;
            };
            let record: crate::handoff::HandoffRecord = serde_json::from_slice(&bytes)
                .unwrap_or_else(|error| panic!("{}: {error}", path.display()));
            crate::handoff::check_format(record.format).unwrap();
            assert!(!record.panes.is_empty(), "a live pane was handed over");
            assert_eq!(record.workspace.sessions.len(), workspace.sessions.len());
            read += 1;
        }
        assert!(
            read > 0,
            "no previous-generation record among formats {formats:?}"
        );
    }

    /// A pane stream's client: the open line, then frames.
    struct StreamClient {
        reader: BufReader<UnixStream>,
        writer: UnixStream,
    }

    impl StreamClient {
        fn open(path: &Path, pane: u64, from_seq: u64) -> (Self, ControlResponse) {
            use std::io::BufRead;
            let mut writer = UnixStream::connect(path).unwrap();
            writer
                .set_read_timeout(Some(Duration::from_secs(10)))
                .unwrap();
            serde_json::to_writer(
                &mut writer,
                &ControlRequest::OpenPaneStream {
                    version: PROTOCOL_VERSION,
                    request_id: 1,
                    pane_id: pane,
                    from_seq,
                    cols: 80,
                    rows: 24,
                },
            )
            .unwrap();
            writer.write_all(b"\n").unwrap();
            let mut reader = BufReader::new(writer.try_clone().unwrap());
            let mut line = String::new();
            reader.read_line(&mut line).unwrap();
            let reply: ControlResponse = serde_json::from_str(&line).unwrap();
            (Self { reader, writer }, reply)
        }

        fn send(&mut self, frame: crate::pane_stream::ClientFrame) {
            let mut bytes = Vec::new();
            frame.encode(&mut bytes).unwrap();
            self.writer.write_all(&bytes).unwrap();
        }

        fn next(&mut self) -> crate::pane_stream::ServerFrame {
            crate::pane_stream::ServerFrame::read(&mut self.reader)
                .unwrap()
                .expect("a frame")
        }

        /// Read frames until one matches, returning everything read.
        fn until(
            &mut self,
            what: &str,
            mut done: impl FnMut(&crate::pane_stream::ServerFrame) -> bool,
        ) -> Vec<crate::pane_stream::ServerFrame> {
            let started = Instant::now();
            let mut seen = Vec::new();
            loop {
                assert!(
                    started.elapsed() < Duration::from_secs(20),
                    "no {what} in {seen:?}"
                );
                let frame = self.next();
                let hit = done(&frame);
                seen.push(frame);
                if hit {
                    return seen;
                }
            }
        }
    }

    fn stream_output(frames: &[crate::pane_stream::ServerFrame]) -> String {
        frames
            .iter()
            .filter_map(|frame| match frame {
                crate::pane_stream::ServerFrame::Output { bytes, .. } => {
                    Some(String::from_utf8_lossy(bytes).into_owned())
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn a_pane_stream_starts_from_a_snapshot_echoes_input_and_releases_the_lease() {
        use crate::pane_stream::{ClientFrame, ServerFrame};
        let (plane, _, pane) = live_fixture("stream");
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let (mut stream, reply) = StreamClient::open(server.path(), pane, 0);
        let ControlResponseBody::Ok {
            response:
                ControlResponseData::PaneStreamOpened {
                    cols,
                    rows,
                    lease,
                    client_id,
                    ..
                },
        } = reply.body
        else {
            panic!("the stream opens: {reply:?}");
        };
        assert_eq!((cols, rows, lease), (80, 24, None));
        // The lease comes first, then the pane's whole state.
        assert_eq!(stream.next(), ServerFrame::Lease { holder: 0 });
        let mut state = Vec::new();
        let through_seq = loop {
            let ServerFrame::Snapshot {
                through_seq,
                total,
                offset,
                data,
            } = stream.next()
            else {
                panic!("a snapshot after the lease");
            };
            assert_eq!(offset, state.len() as u64);
            state.extend_from_slice(&data);
            if state.len() as u64 == total {
                break through_seq;
            }
        };
        let _: prismattyc_emulator::EmulatorStateV1 =
            serde_json::from_slice(&state).expect("the snapshot is emulator state");
        stream.send(ClientFrame::Ack { seq: through_seq });

        // A key takes the lease, and the shell's echo comes back as output
        // with sequence numbers after the snapshot.
        stream.send(ClientFrame::Input {
            bytes: b"pane-stream-42\r".to_vec(),
        });
        let typed = Instant::now();
        let mut output = String::new();
        let seen = stream.until("the echo", |frame| {
            if let ServerFrame::Output { bytes, .. } = frame {
                output.push_str(&String::from_utf8_lossy(bytes));
            }
            output.contains("ECHO:pane-stream-42")
        });
        assert!(
            seen.contains(&ServerFrame::Lease { holder: client_id }),
            "the first key takes the lease: {seen:?}"
        );
        assert!(
            seen.iter().all(|frame| match frame {
                ServerFrame::Output { seq, .. } => *seq > through_seq,
                _ => true,
            }),
            "output continues after the snapshot"
        );
        assert!(stream_output(&seen).contains("ECHO:pane-stream-42"));

        stream.send(ClientFrame::Ping { token: 7 });
        stream.until("the pong", |frame| *frame == ServerFrame::Pong { token: 7 });

        // With no more keys the lease is given back at its idle deadline,
        // not on the reader's next 500 ms tick (which lands at 1000 ms).
        stream.until("the lease released", |frame| {
            *frame == ServerFrame::Lease { holder: 0 }
        });
        let idle = typed.elapsed();
        assert!(
            idle >= Duration::from_millis(700) && idle < Duration::from_millis(950),
            "the lease came back after {idle:?}"
        );

        // The page's size reaches the pane, and comes back as SIZE.
        stream.send(ClientFrame::Resize {
            cols: 100,
            rows: 30,
            cell_px_w: 9,
            cell_px_h: 18,
        });
        let seen = stream.until("the size", |frame| {
            matches!(
                frame,
                ServerFrame::Size {
                    cols: 100,
                    rows: 30,
                    ..
                }
            )
        });
        let ServerFrame::Size { seq, .. } = seen.last().unwrap() else {
            unreachable!()
        };
        assert!(*seq > through_seq, "SIZE carries its event seq");
        drop(stream);
        drop(server);
    }

    #[cfg(unix)]
    #[test]
    fn a_pane_stream_snapshot_carries_only_the_newest_scrollback() {
        use super::pane_stream::SNAPSHOT_SCROLLBACK_ROWS;
        use crate::pane_stream::ServerFrame;
        const LINES: usize = 3 * SNAPSHOT_SCROLLBACK_ROWS;
        let domain = Domain::bootstrap("live").unwrap();
        let session = domain.sessions().next().unwrap();
        let window = session.windows[0];
        let pane = domain.window(window).unwrap().layout.panes()[0];
        let plane = ControlPlane::new_live(
            domain,
            [WindowBounds {
                window_id: window.get(),
                cols: 80,
                rows: 24,
            }],
            Some(32),
            [(
                pane.get(),
                sh_c(&format!("seq -f 'line-%g' 1 {LINES}; exec cat")),
            )],
            None,
        )
        .unwrap();
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let number = |row: &prismattyc_core::RowStateV1| -> Option<usize> {
            row.text.trim_end().strip_prefix("line-")?.parse().ok()
        };

        // One stream waits until the pane printed its last line: as output,
        // or in a fresh snapshot if the log moved past that stream meanwhile.
        let last = format!("line-{LINES}");
        let (mut watcher, _) = StreamClient::open(server.path(), pane.get(), 0);
        let (mut output, mut snapshot) = (String::new(), Vec::new());
        watcher.until(&last, |frame| match frame {
            ServerFrame::Output { bytes, .. } => {
                output.push_str(&String::from_utf8_lossy(bytes));
                output.contains(&last)
            }
            ServerFrame::Snapshot {
                total,
                offset,
                data,
                ..
            } => {
                if *offset == 0 {
                    snapshot.clear();
                }
                snapshot.extend_from_slice(data);
                snapshot.len() as u64 == *total
                    && String::from_utf8_lossy(&snapshot).contains(&last)
            }
            _ => false,
        });

        // A stream opened after that starts from a snapshot holding it all.
        let (mut stream, _) = StreamClient::open(server.path(), pane.get(), 0);
        let mut bytes = Vec::new();
        stream.until("the snapshot", |frame| match frame {
            ServerFrame::Snapshot { total, data, .. } => {
                bytes.extend_from_slice(data);
                bytes.len() as u64 == *total
            }
            _ => false,
        });
        let state: EmulatorStateV1 = serde_json::from_slice(&bytes).unwrap();
        assert!(
            state
                .screen
                .primary
                .rows
                .iter()
                .any(|row| number(row) == Some(LINES)),
            "the snapshot shows {last}"
        );

        // The pane holds all the history (its limit is 10,000 rows); the
        // snapshot carries the newest rows only, in order, right above the
        // screen.
        let first_on_screen = number(&state.screen.primary.rows[0]).expect("a line on top");
        let carried: Vec<usize> = state
            .screen
            .scrollback
            .iter()
            .map(|row| number(row).expect("a numbered line"))
            .collect();
        assert_eq!(carried.len(), SNAPSHOT_SCROLLBACK_ROWS);
        assert_eq!(
            carried,
            (first_on_screen - SNAPSHOT_SCROLLBACK_ROWS..first_on_screen).collect::<Vec<_>>()
        );
        assert!(
            first_on_screen > SNAPSHOT_SCROLLBACK_ROWS + 1,
            "the pane has more history than a snapshot carries"
        );
        // A client rebuilds the pane from it.
        let rebuilt = prismattyc_emulator::Emulator::import_state(state).unwrap();
        assert_eq!(
            rebuilt.screen().scrollback().len(),
            SNAPSHOT_SCROLLBACK_ROWS
        );
    }

    #[test]
    fn a_pane_stream_reports_who_holds_the_lease_and_ends_when_the_shell_exits() {
        use crate::pane_stream::{ClientFrame, ServerFrame};
        let (plane, _, pane) = live_fixture("streamlease");
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let mut other = UnixStream::connect(server.path()).unwrap();
        let other_id = registered_client(request(
            &mut other,
            &ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            },
        ));
        let acquired = request(
            &mut other,
            &ControlRequest::AcquireLease {
                version: PROTOCOL_VERSION,
                request_id: 2,
                client_id: other_id,
                pane_id: pane,
            },
        );
        assert!(matches!(acquired.body, ControlResponseBody::Ok { .. }));

        let (mut stream, reply) = StreamClient::open(server.path(), pane, 0);
        assert!(matches!(
            reply.body,
            ControlResponseBody::Ok {
                response: ControlResponseData::PaneStreamOpened {
                    lease: Some(holder),
                    ..
                },
            } if holder == other_id
        ));
        stream.until("the snapshot's last piece", |frame| {
            matches!(frame, ServerFrame::Snapshot { total, offset, data, .. }
                if offset + data.len() as u64 == *total)
        });
        // Someone else is typing: the keys are not written, and the stream
        // says who holds the lease.
        stream.send(ClientFrame::Input {
            bytes: b"not-written\r".to_vec(),
        });
        let seen = stream.until("the holder", |frame| {
            *frame == ServerFrame::Lease { holder: other_id }
        });
        assert!(!stream_output(&seen).contains("not-written"));

        // The holder lets go; the stream's keys reach the shell, and the
        // shell exiting ends the stream with its status.
        let released = request(
            &mut other,
            &ControlRequest::ReleaseLease {
                version: PROTOCOL_VERSION,
                request_id: 3,
                client_id: other_id,
                pane_id: pane,
            },
        );
        assert!(matches!(released.body, ControlResponseBody::Ok { .. }));
        stream.until("the free lease", |frame| {
            *frame == ServerFrame::Lease { holder: 0 }
        });
        stream.send(ClientFrame::Input {
            bytes: b"now-written\r".to_vec(),
        });
        let mut output = String::new();
        stream.until("the echo", |frame| {
            if let ServerFrame::Output { bytes, .. } = frame {
                output.push_str(&String::from_utf8_lossy(bytes));
            }
            output.contains("ECHO:now-written")
        });
        assert!(
            !output.contains("ECHO:not-written"),
            "held keys were dropped"
        );
        if cfg!(windows) {
            // The Windows fixture is a PowerShell loop with no end-of-input key.
            return;
        }
        // End of input ends the fixture's read loop, and with it the shell.
        stream.send(ClientFrame::Input {
            bytes: b"\x04".to_vec(),
        });
        let seen = stream.until("the exit", |frame| {
            matches!(frame, ServerFrame::Exit { .. })
        });
        assert_eq!(seen.last(), Some(&ServerFrame::Exit { status: 0 }));
        assert!(
            crate::pane_stream::ServerFrame::read(&mut stream.reader)
                .map(|frame| frame.is_none())
                .unwrap_or(true),
            "the stream ends after its exit"
        );
        drop(server);
    }

    #[test]
    fn closing_one_stream_keeps_the_size_the_others_set() {
        use crate::pane_stream::{ClientFrame, ServerFrame};
        let (plane, _, pane) = live_fixture("streamsize");
        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let snapshot_done = |frame: &ServerFrame| {
            matches!(frame, ServerFrame::Snapshot { total, offset, data, .. }
                if offset + data.len() as u64 == *total)
        };
        let open_at = |cols: u16, rows: u16| {
            let mut stream = StreamClient::open(server.path(), pane, 0).0;
            stream.until("the snapshot", snapshot_done);
            stream.send(ClientFrame::Resize {
                cols,
                rows,
                cell_px_w: 9,
                cell_px_h: 18,
            });
            stream
        };
        let mut kept = open_at(120, 36);
        kept.until("its size", |frame| {
            matches!(
                frame,
                ServerFrame::Size {
                    cols: 120,
                    rows: 36,
                    ..
                }
            )
        });
        let leaving = open_at(100, 30);
        kept.until("the newer stream's size", |frame| {
            matches!(
                frame,
                ServerFrame::Size {
                    cols: 100,
                    rows: 30,
                    ..
                }
            )
        });
        // The newer stream leaves: the pane goes back to the size of the
        // stream still showing it, not to its own starting size.
        drop(leaving);
        let seen = kept.until("the remaining stream's size", |frame| {
            matches!(frame, ServerFrame::Size { .. })
        });
        assert!(
            matches!(
                seen.last(),
                Some(ServerFrame::Size {
                    cols: 120,
                    rows: 36,
                    ..
                })
            ),
            "{seen:?}"
        );
        drop(server);
    }

    #[test]
    fn a_first_key_that_cannot_be_written_still_gives_the_lease_back() {
        use crate::pane_stream::{ClientFrame, ServerFrame};
        // The pane's input queue is full and stays full.
        let (mut plane, _, pane) = live_fixture("backpressure");
        plane
            .live
            .as_mut()
            .unwrap()
            .force_write_backpressure_for_test(pane);

        let path = socket_path();
        let server = ControlServer::bind(&path, plane).unwrap();
        let (mut stream, opened) = StreamClient::open(server.path(), pane, 0);
        let ControlResponseBody::Ok {
            response: ControlResponseData::PaneStreamOpened { client_id, .. },
        } = opened.body
        else {
            panic!("{opened:?}")
        };
        stream.until("the snapshot", |frame| {
            matches!(frame, ServerFrame::Snapshot { total, offset, data, .. }
                if offset + data.len() as u64 == *total)
        });
        // The key takes the lease, but its write is refused for backpressure.
        let typed = Instant::now();
        stream.send(ClientFrame::Input {
            bytes: b"k".to_vec(),
        });
        stream.until("the stream's lease", |frame| {
            *frame == ServerFrame::Lease { holder: client_id }
        });
        stream.until("the lease given back", |frame| {
            *frame == ServerFrame::Lease { holder: 0 }
        });
        assert!(
            typed.elapsed() < Duration::from_secs(3),
            "the lease came back after {:?}",
            typed.elapsed()
        );
        drop(server);
    }
}
