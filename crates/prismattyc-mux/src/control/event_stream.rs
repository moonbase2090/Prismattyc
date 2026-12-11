//! Read-only, versioned control events and pane queries.
use super::*;
use crate::live::PaneExit;
use serde_json::{json, Value};

const STREAM_VERSION: u16 = 1;
// A v1 frame contains only fixed keys, scalar IDs and OS signal names.
// At 128 frames even the largest batch fits the 256 KiB wire budget.
const BATCH_LIMIT: usize = 128;
const PEER_CHECK: Duration = Duration::from_millis(50);

#[derive(Debug, Clone, PartialEq, Eq, Default, Serialize, Deserialize)]
pub struct EventFilter {
    #[serde(default)]
    pub kinds: std::collections::BTreeSet<String>,
    pub session_id: Option<u64>,
    pub pane_id: Option<u64>,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct PaneInspection {
    pub schema_version: u16,
    pub session_id: u64,
    pub session_name: String,
    pub window_id: u64,
    pub window_title: String,
    pub pane_id: u64,
    pub title: String,
    pub title_pinned: bool,
    pub status: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub program_status: Option<prismattyc_core::activity::ProgramStatusView>,
    pub controller_id: Option<u64>,
    pub child_alive: bool,
    pub spawn_pid: Option<u32>,
    pub foreground_pid: Option<u32>,
    pub process: Option<String>,
    pub cwd: Option<PathBuf>,
    pub last_exit: Option<PaneExit>,
}

pub(super) fn new_epoch() -> Result<String, ControlError> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes)
        .map_err(|_| ControlError::new(ControlErrorCode::Internal, "cannot create event epoch"))?;
    Ok(bytes.iter().map(|b| format!("{b:02x}")).collect())
}

#[derive(Default)]
pub(super) struct EventWatch {
    sequence: Mutex<u64>,
    wake: Condvar,
}

impl EventWatch {
    pub(super) fn publish(&self, sequence: u64) {
        *self.sequence.lock().unwrap_or_else(|p| p.into_inner()) = sequence;
        self.wake.notify_all();
    }

    fn wait(&self, after: u64, timeout: Duration) {
        let seq = self.sequence.lock().unwrap_or_else(|p| p.into_inner());
        let _guard = self
            .wake
            .wait_timeout_while(seq, timeout, |s| *s <= after)
            .unwrap_or_else(|p| p.into_inner());
    }
}

pub(super) enum HistoryEvent {
    Legacy(Event),
    ChildExited {
        pane_id: u64,
        exit: PaneExit,
    },
    ClientConnected {
        client_id: u64,
    },
    ClientDisconnected {
        client_id: u64,
        reason: &'static str,
    },
}

pub(super) struct EventHistoryEntry {
    pub(super) sequence: u64,
    pub(super) event: HistoryEvent,
    session_id: Option<u64>,
    space_id: Option<String>,
    ts_ms: u64,
}

impl EventHistoryEntry {
    pub(super) fn new(
        sequence: u64,
        event: HistoryEvent,
        domain: &Domain,
        former_space: Option<String>,
    ) -> Self {
        use Event::*;
        use HistoryEvent::Legacy;
        let mut window = None;
        let session_id = match &event {
            Legacy(
                SessionCreated { session_id, .. }
                | SessionNamed { session_id, .. }
                | SessionDestroyed { session_id, .. }
                | SessionSwitched { session_id, .. }
                | WindowCreated { session_id, .. }
                | WindowDestroyed { session_id, .. }
                | WindowSwitched { session_id, .. },
            ) => Some(*session_id),
            Legacy(
                PaneSplit { window_id, .. }
                | PaneClosed { window_id, .. }
                | GeometryChanged { window_id, .. }
                | SizeOwnerChanged { window_id, .. }
                | FocusSuggested { window_id, .. }
                | FocusReported { window_id, .. }
                | WindowRenamed { window_id, .. }
                | SyncInputChanged { window_id, .. },
            ) => {
                window = Some(WindowId::from_raw(*window_id));
                None
            }
            Legacy(PaneMoved { to_window_id, .. }) => {
                window = Some(WindowId::from_raw(*to_window_id));
                None
            }
            HistoryEvent::ChildExited { pane_id, .. }
            | Legacy(
                MailAttentionChanged { pane_id, .. }
                | PaneAttention { pane_id, .. }
                | PaneAttentionCleared { pane_id }
                | PaneIdle { pane_id, .. }
                | LeaseChanged { pane_id, .. }
                | OutputActivity { pane_id, .. }
                | PaneStatusChanged { pane_id, .. }
                | ProgramStatusChanged { pane_id }
                | PaneRenamed { pane_id, .. }
                | PaneLabelChanged { pane_id, .. },
            ) => {
                window = domain.pane_owner(PaneId::from_raw(*pane_id));
                None
            }
            _ => None,
        }
        .or_else(|| {
            window.and_then(|w| {
                domain
                    .sessions()
                    .find(|s| s.windows.contains(&w))
                    .map(|s| s.id.get())
            })
        });
        let mut space_id = session_id
            .and_then(|id| domain.session(SessionId::from_raw(id)))
            .and_then(|s| s.space_id.clone())
            .or(former_space);
        if let Legacy(PaneMoved { from_window_id, .. }) = &event {
            let source = WindowId::from_raw(*from_window_id);
            let source_space = domain
                .sessions()
                .find(|s| s.windows.contains(&source))
                .and_then(|s| s.space_id.as_deref());
            if source_space != space_id.as_deref() {
                space_id = None;
            }
        }
        Self {
            sequence,
            event,
            session_id,
            space_id,
            ts_ms: now_unix_ms(),
        }
    }

    pub(super) fn legacy(&self) -> Option<EventEnvelope> {
        match &self.event {
            HistoryEvent::Legacy(event) => Some(EventEnvelope {
                sequence: self.sequence,
                event: event.clone(),
            }),
            _ => None,
        }
    }

    pub(super) fn still_owns_pane(&self, domain: &Domain, pane: PaneId) -> bool {
        let Some(window) = domain.pane_owner(pane) else {
            return false;
        };
        self.session_id
            .and_then(|id| domain.session(SessionId::from_raw(id)))
            .is_some_and(|s| s.windows.contains(&window) && s.space_id == self.space_id)
    }

    fn visible_in(&self, space: &str, domain: &Domain) -> bool {
        if let HistoryEvent::Legacy(Event::SpaceOwnershipChanged { from, to, .. }) = &self.event {
            return from.as_deref() == Some(space) || to.as_deref() == Some(space);
        }
        // Both ends of a move appear in the frame. If the source vanished or
        // moved outside this Space, its window ID cannot be disclosed.
        if let HistoryEvent::Legacy(Event::PaneMoved { from_window_id, .. }) = &self.event {
            let source = WindowId::from_raw(*from_window_id);
            if !domain
                .sessions()
                .any(|s| s.windows.contains(&source) && s.space_id.as_deref() == Some(space))
            {
                return false;
            }
        }
        self.space_id.as_deref() == Some(space)
            && self.session_id.is_some_and(|id| {
                domain
                    .session(SessionId::from_raw(id))
                    .is_none_or(|s| s.space_id.as_deref() == Some(space))
            })
    }

    // Export only lifecycle metadata. In particular, spawn specs, terminal
    // bytes, attention messages and user-provided titles never enter this stream.
    fn frame(&self, epoch: &str, filter: &EventFilter) -> Option<Value> {
        use Event::*;
        use HistoryEvent::Legacy;
        if let Some(id) = filter.session_id {
            if self.session_id != Some(id)
                && !matches!(&self.event, Legacy(SpaceOwnershipChanged { session_ids, .. }) if session_ids.contains(&id))
            {
                return None;
            }
        }
        let (kind, mut value) = match &self.event {
            HistoryEvent::ChildExited { pane_id, exit } => (
                "child_exited",
                json!({
                    "pane_id": pane_id,
                    "pid": exit.pid,
                    "exit_code": exit.exit_code,
                    "signal": exit.signal,
                    "exited_at_ms": exit.exited_at_ms
                }),
            ),
            HistoryEvent::ClientConnected { client_id } => {
                ("client_connected", json!({"client_id": client_id}))
            }
            HistoryEvent::ClientDisconnected { client_id, reason } => (
                "client_disconnected",
                json!({"client_id": client_id, "reason": reason}),
            ),
            Legacy(PaneSplit {
                window_id,
                new_pane_id,
                target_pane_id,
                ..
            }) => (
                "pane_split",
                json!({
                    "window_id": window_id,
                    "pane_id": new_pane_id,
                    "new_pane_id": new_pane_id,
                    "target_pane_id": target_pane_id
                }),
            ),
            Legacy(PaneClosed {
                window_id, pane_id, ..
            }) => (
                "pane_closed",
                json!({"window_id": window_id, "pane_id": pane_id}),
            ),
            Legacy(GeometryChanged { window_id, .. }) => {
                ("geometry_changed", json!({"window_id": window_id}))
            }
            Legacy(SizeOwnerChanged { window_id, .. }) => {
                ("size_owner_changed", json!({"window_id": window_id}))
            }
            Legacy(FocusSuggested {
                window_id, pane_id, ..
            }) => (
                "focus_suggested",
                json!({"window_id": window_id, "pane_id": pane_id}),
            ),
            Legacy(FocusReported {
                client_id,
                window_id,
                pane_id,
            }) => (
                "focus_reported",
                json!({"client_id": client_id, "window_id": window_id, "pane_id": pane_id}),
            ),
            Legacy(MailAttentionChanged { pane_id, depth, .. }) => (
                "mail_attention_changed",
                json!({"pane_id": pane_id, "depth": depth}),
            ),
            Legacy(PaneAttention { pane_id, .. }) => {
                ("pane_attention", json!({"pane_id": pane_id}))
            }
            Legacy(PaneAttentionCleared { pane_id }) => {
                ("pane_attention_cleared", json!({"pane_id": pane_id}))
            }
            Legacy(PaneIdle { pane_id, idle_ms }) => {
                ("pane_idle", json!({"pane_id": pane_id, "idle_ms": idle_ms}))
            }
            Legacy(LeaseChanged {
                pane_id,
                controller_id,
                previous_controller_id,
            }) => (
                "lease_changed",
                json!({
                    "pane_id": pane_id,
                    "controller_id": controller_id,
                    "previous_controller_id": previous_controller_id
                }),
            ),
            Legacy(SpaceOwnershipChanged { .. }) => ("space_ownership_changed", json!({})),
            Legacy(SessionCreated {
                window_id, pane_id, ..
            }) => (
                "session_created",
                json!({"window_id": window_id, "pane_id": pane_id}),
            ),
            Legacy(SessionNamed { .. }) => ("session_named", json!({})),
            Legacy(SessionSwitched {
                client_id,
                window_id,
                pane_id,
                ..
            }) => (
                "session_switched",
                json!({"client_id": client_id, "window_id": window_id, "pane_id": pane_id}),
            ),
            Legacy(SessionDestroyed { .. }) => ("session_destroyed", json!({})),
            Legacy(OutputActivity {
                pane_id,
                revision,
                child_alive,
            }) => (
                "output_activity",
                json!({"pane_id": pane_id, "revision": revision, "child_alive": child_alive}),
            ),
            Legacy(WindowCreated {
                window_id, pane_id, ..
            }) => (
                "window_created",
                json!({"window_id": window_id, "pane_id": pane_id}),
            ),
            Legacy(WindowDestroyed { window_id, .. }) => {
                ("window_destroyed", json!({"window_id": window_id}))
            }
            Legacy(WindowSwitched {
                client_id,
                window_id,
                pane_id,
                ..
            }) => (
                "window_switched",
                json!({"client_id": client_id, "window_id": window_id, "pane_id": pane_id}),
            ),
            Legacy(WindowRenamed { window_id, .. }) => {
                ("window_renamed", json!({"window_id": window_id}))
            }
            Legacy(PaneStatusChanged { pane_id, .. }) => {
                ("pane_status_changed", json!({"pane_id": pane_id}))
            }
            Legacy(ProgramStatusChanged { pane_id }) => {
                ("program_status_changed", json!({"pane_id": pane_id}))
            }
            Legacy(PaneRenamed { pane_id, .. }) => ("pane_renamed", json!({"pane_id": pane_id})),
            // The label text is user-provided, so only the pane id is exported.
            Legacy(PaneLabelChanged { pane_id, .. }) => {
                ("pane_label_changed", json!({"pane_id": pane_id}))
            }
            Legacy(SyncInputChanged { window_id, enabled }) => (
                "sync_input_changed",
                json!({"window_id": window_id, "enabled": enabled}),
            ),
            Legacy(PaneMoved {
                from_window_id,
                to_window_id,
                pane_id,
                ..
            }) => (
                "pane_moved",
                json!({"from_window_id": from_window_id, "to_window_id": to_window_id, "pane_id": pane_id}),
            ),
        };
        if !filter.kinds.is_empty() && !filter.kinds.contains(kind) {
            return None;
        }
        if filter.pane_id.is_some()
            && filter.pane_id != value["pane_id"].as_u64()
            && filter.pane_id != value["target_pane_id"].as_u64()
        {
            return None;
        }
        value["kind"] = kind.into();
        value["schema_version"] = STREAM_VERSION.into();
        value["boot_epoch"] = epoch.into();
        value["sequence"] = self.sequence.into();
        value["ts_ms"] = self.ts_ms.into();
        if let Some(id) = self.session_id {
            value["session_id"] = id.into();
        }
        Some(value)
    }
}

impl ControlPlane {
    pub(super) fn stream_batch(
        &self,
        after: &mut u64,
        filters: &EventFilter,
        space: Option<&str>,
    ) -> Vec<Value> {
        if *after == self.sequence {
            return Vec::new();
        }
        let oldest = self.oldest_available_sequence();
        if *after > self.sequence || after.saturating_add(1) < oldest {
            let missed = after.saturating_add(1);
            *after = self.sequence;
            return vec![json!({
                "kind": "lagged",
                "schema_version": STREAM_VERSION,
                "boot_epoch": self.event_epoch,
                "ts_ms": now_unix_ms(),
                "sequence": self.sequence,
                "missed_from": missed,
                "oldest_available": oldest,
                "current_sequence": self.sequence,
                "resnapshot_required": true
            })];
        }
        let cursor = *after;
        let mut frames = Vec::new();
        for entry in self
            .events
            .iter()
            .filter(|e| e.sequence > cursor)
            .take(BATCH_LIMIT)
        {
            *after = entry.sequence;
            if space.is_some_and(|space| !entry.visible_in(space, &self.domain)) {
                continue;
            }
            if let Some(frame) = entry.frame(&self.event_epoch, filters) {
                frames.push(frame);
            }
        }
        frames
    }

    pub(super) fn inspection_rows(
        &self,
        pane: Option<u64>,
        session: Option<u64>,
        client: Option<u64>,
    ) -> Result<Vec<PaneInspection>, ControlError> {
        let mut rows = Vec::new();
        for s in self
            .domain
            .sessions()
            .filter(|s| session.is_none_or(|i| s.id.get() == i))
        {
            for &wid in &s.windows {
                let w = self
                    .domain
                    .window(wid)
                    .ok_or_else(|| stale_id("window", wid.get()))?;
                for pid in w
                    .layout
                    .panes()
                    .into_iter()
                    .filter(|p| pane.is_none_or(|i| p.get() == i))
                {
                    if let Some(client) = client {
                        if let Err(e) = self.require_client_space(ClientId::from_raw(client), pid) {
                            if pane.is_some() {
                                return Err(e);
                            }
                            continue;
                        }
                    }
                    let p = self
                        .domain
                        .pane(pid)
                        .ok_or_else(|| stale_id("pane", pid.get()))?;
                    let spawn_pid = self.live.as_ref().and_then(|l| l.child_pid(pid.get()));
                    let last_exit = self
                        .live
                        .as_ref()
                        .and_then(|l| l.exit_info(pid.get()))
                        .cloned();
                    rows.push(PaneInspection {
                        schema_version: STREAM_VERSION,
                        session_id: s.id.get(),
                        session_name: s.name.clone(),
                        window_id: wid.get(),
                        window_title: w.title.clone(),
                        pane_id: pid.get(),
                        title: p.title.clone(),
                        title_pinned: p.title_pinned,
                        status: self.pane_status.get(&pid.get()).cloned(),
                        program_status: self.program_status_cache.get(&pid.get()).cloned(),
                        controller_id: p.controller.map(|id| id.get()),
                        child_alive: self.live.as_ref().is_some_and(|l| l.is_alive(pid.get())),
                        spawn_pid: spawn_pid.or_else(|| last_exit.as_ref().and_then(|e| e.pid)),
                        foreground_pid: None,
                        process: None,
                        cwd: None,
                        last_exit,
                    });
                }
            }
        }
        if let Some(id) = pane.filter(|_| rows.is_empty()) {
            return Err(stale_id("pane", id));
        }
        if let Some(id) = session.filter(|&id| !self.domain.sessions().any(|s| s.id.get() == id)) {
            return Err(stale_id("session", id));
        }
        Ok(rows)
    }
}

fn inspect(
    plane: &Mutex<ControlPlane>,
    pane: Option<u64>,
    session: Option<u64>,
    client: Option<u64>,
) -> Result<ControlResponseData, ControlError> {
    let mut rows = plane
        .lock()
        .unwrap_or_else(|p| p.into_inner())
        .inspection_rows(pane, session, client)?;
    let roots: Vec<_> = rows
        .iter()
        .filter(|r| r.child_alive)
        .filter_map(|r| r.spawn_pid)
        .collect();
    let processes = crate::procinfo::PaneProcesses::read(&roots);
    for row in rows.iter_mut().filter(|r| r.child_alive) {
        if let Some(root) = row.spawn_pid {
            row.foreground_pid = processes.get(root).foreground_pid;
            let pid = row.foreground_pid.unwrap_or(root);
            row.cwd = crate::procinfo::cwd_of(pid).or_else(|| crate::procinfo::cwd_of(root));
            row.process = crate::procinfo::process_basename(pid);
        }
    }
    match pane {
        Some(id) => Ok(ControlResponseData::PaneInspection {
            pane: rows.pop().ok_or_else(|| stale_id("pane", id))?,
        }),
        None => Ok(ControlResponseData::PaneList { panes: rows }),
    }
}

pub(super) fn serve(
    plane: &Mutex<ControlPlane>,
    request: ControlRequest,
    writer: &mut UnixStream,
    stop: &Arc<AtomicBool>,
    client: Option<u64>,
) -> io::Result<()> {
    let (_, id) = request.header();
    let reply = match request {
        ControlRequest::InspectPane { pane_id, .. } => inspect(plane, Some(pane_id), None, client),
        ControlRequest::ListPanes { session_id, .. } => inspect(plane, None, session_id, client),
        ControlRequest::SubscribeEvents {
            stream_version,
            after_sequence,
            filters,
            timeout_ms,
            ..
        } => {
            if stream_version == STREAM_VERSION {
                let subscription = Subscription {
                    after_sequence,
                    filters,
                    timeout_ms,
                };
                return stream(plane, id, writer, stop, client, subscription);
            }
            Err(ControlError::new(
                ControlErrorCode::InvalidRequest,
                "supported event stream version: 1",
            ))
        }
        _ => unreachable!(),
    };
    let response = match reply {
        Ok(data) => ControlResponse::ok(id, data),
        Err(e) => ControlResponse::error(id, e),
    };
    write_response(writer, &response, stop)
}

struct Subscription {
    after_sequence: Option<u64>,
    filters: EventFilter,
    timeout_ms: u32,
}

fn stream(
    plane: &Mutex<ControlPlane>,
    id: u64,
    writer: &mut UnixStream,
    stop: &Arc<AtomicBool>,
    client: Option<u64>,
    subscription: Subscription,
) -> io::Result<()> {
    let Subscription {
        after_sequence,
        filters,
        timeout_ms,
    } = subscription;
    let (mut cursor, watch, space) = {
        let p = plane.lock().unwrap_or_else(|p| p.into_inner());
        let space = client
            .and_then(|id| p.client_spaces.get(&ClientId::from_raw(id)))
            .cloned();
        (
            after_sequence.unwrap_or(p.sequence),
            Arc::clone(&p.event_watch),
            space,
        )
    };
    let idle = Duration::from_millis(u64::from(timeout_ms));
    let mut last = Instant::now();
    loop {
        if stop.load(Ordering::Acquire) || control_peer_closed(writer) {
            return Ok(());
        }
        let (frames, caught_up) = {
            let plane = plane.lock().unwrap_or_else(|p| p.into_inner());
            let frames = plane.stream_batch(&mut cursor, &filters, space.as_deref());
            (frames, cursor == plane.sequence)
        };
        let done = caught_up && frames.is_empty() && timeout_ms != 0 && last.elapsed() >= idle;
        if done || !frames.is_empty() {
            write_response(
                writer,
                &ControlResponse::ok(id, ControlResponseData::EventStream { frames, done }),
                stop,
            )?;
            if done {
                return Ok(());
            }
            last = Instant::now();
        }
        let wait = if timeout_ms == 0 {
            PEER_CHECK
        } else {
            PEER_CHECK.min(idle.saturating_sub(last.elapsed()))
        };
        watch.wait(cursor, wait);
    }
}
