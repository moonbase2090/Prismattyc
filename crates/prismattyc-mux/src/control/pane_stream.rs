// SPDX-License-Identifier: MIT
//! Serving the binary pane stream (`crate::pane_stream`) on a control
//! connection.
//!
//! The connection's own thread sends: it waits on the pane-log watch, takes
//! the events after the last one sent under a brief plane lock, and writes
//! their frames outside it. A scoped reader thread receives input, acks and
//! pings. A client more than [`WINDOW_BYTES`] of output behind gets no more
//! until it acks; if the log moved past it meanwhile it gets a snapshot. The
//! PTY keeps feeding every other client either way.

use std::collections::VecDeque;
use std::io::{BufRead, Read};
use std::sync::atomic::AtomicU64;

use super::*;
use crate::pane_stream::{
    output_frames, snapshot_frames, take_client_frame, ClientFrame, ServerFrame,
};

/// Unacknowledged output a client may hold before pmuxd stops sending it more.
const WINDOW_BYTES: usize = 1024 * 1024;
/// How long a stream keeps the input lease after its last key.
const LEASE_IDLE: Duration = Duration::from_millis(750);
/// The status a stream ends with when its pane disappears without an exit.
const GONE_STATUS: i32 = -1;
/// Scrollback rows a stream snapshot carries, the newest ones. The pane
/// keeps its whole history; a page catching up needs only the recent part.
pub(super) const SNAPSHOT_SCROLLBACK_ROWS: usize = 1_000;

/// A stream that opened: what the reply says and what serving needs.
pub(super) struct Opened {
    pub(super) client_id: u64,
    pane_id: u64,
    seq: u64,
    cols: u16,
    rows: u16,
    lease: Option<u64>,
    /// Start with a snapshot rather than events after `seq`.
    snapshot_first: bool,
}

impl Opened {
    pub(super) fn reply(&self) -> ControlResponseData {
        ControlResponseData::PaneStreamOpened {
            seq: self.seq,
            cols: self.cols,
            rows: self.rows,
            lease: self.lease,
            client_id: self.client_id,
        }
    }
}

/// What a stream sends next.
pub(super) enum Step {
    Idle,
    Events(Vec<PaneLogFrame>),
    Snapshot { through_seq: u64, state: Vec<u8> },
    Gone,
}

/// Drop all but the newest `rows` scrollback rows. Retained alternate-screen
/// rows are the newest ones, so their count shrinks only when fewer rows remain.
fn keep_newest_scrollback(state: &mut EmulatorStateV1, rows: usize) {
    let screen = &mut state.screen;
    let dropped = screen.scrollback.len().saturating_sub(rows);
    screen.scrollback.drain(..dropped);
    screen.alt_history_rows = screen.alt_history_rows.min(screen.scrollback.len() as u64);
}

impl ControlPlane {
    /// The connection's client, registering one when it has none yet.
    fn stream_client(&mut self, existing: Option<u64>) -> Result<u64, ControlError> {
        if let Some(client) = existing {
            self.require_active_client(client)?;
            return Ok(client);
        }
        match self
            .handle(ControlRequest::RegisterClient {
                version: PROTOCOL_VERSION,
                request_id: 1,
            })
            .body
        {
            ControlResponseBody::Ok {
                response: ControlResponseData::ClientRegistered { client_id },
            } => Ok(client_id),
            ControlResponseBody::Error { error } => Err(error),
            ControlResponseBody::Ok { .. } => Err(ControlError::new(
                ControlErrorCode::Internal,
                "registering the stream's client gave an unexpected reply",
            )),
        }
    }

    fn stream_lease(&self, pane_raw: u64) -> Option<u64> {
        let pane = pane_id(pane_raw).ok()?;
        self.domain
            .controller(pane)
            .ok()
            .flatten()
            .map(|client| client.get())
    }

    /// What a stream after event `from_seq` sends next. A log that no longer
    /// has `from_seq`, or `snapshot`, gives the whole emulator state.
    pub(super) fn stream_step(
        &self,
        client_raw: u64,
        pane_raw: u64,
        from_seq: u64,
        snapshot: bool,
    ) -> Result<Step, ControlError> {
        let live = self.live.as_ref().ok_or_else(|| {
            ControlError::new(
                ControlErrorCode::InputRouteUnavailable,
                "server-owned pane content is unavailable",
            )
        })?;
        let gone = pane_id(pane_raw)
            .map(|pane| self.domain.pane(pane).is_none())
            .unwrap_or(true)
            || live.pane_gone(pane_raw);
        if gone {
            return Ok(Step::Gone);
        }
        let snapshot = snapshot
            || match live.subscribe_catch_up(pane_raw, from_seq) {
                Some(CatchUp::Events(events)) if events.is_empty() => return Ok(Step::Idle),
                Some(CatchUp::Events(events)) => {
                    return Ok(Step::Events(
                        events.into_iter().take(MAX_PANE_LOG_BATCH).collect(),
                    ))
                }
                Some(CatchUp::Gap { .. } | CatchUp::Ahead { .. }) => true,
                None => return Ok(Step::Gone),
            };
        debug_assert!(snapshot);
        let (through_seq, mut state) = self.pane_state_snapshot(client_raw, pane_raw)?;
        keep_newest_scrollback(&mut state, SNAPSHOT_SCROLLBACK_ROWS);
        let state = serde_json::to_vec(&state).map_err(|error| {
            ControlError::new(
                ControlErrorCode::Internal,
                format!("pane state could not be encoded: {error}"),
            )
        })?;
        Ok(Step::Snapshot { through_seq, state })
    }

    /// Input from a stream's client. Takes the lease when no one holds it;
    /// returns the holder, and writes nothing, when someone else does.
    pub(super) fn stream_input(
        &mut self,
        client_raw: u64,
        pane_raw: u64,
        bytes: Vec<u8>,
    ) -> Result<Option<u64>, ControlError> {
        match self.stream_lease(pane_raw) {
            Some(holder) if holder != client_raw => return Ok(Some(holder)),
            Some(_) => {}
            None => {
                let reply = self.handle(ControlRequest::AcquireLease {
                    version: PROTOCOL_VERSION,
                    request_id: 1,
                    client_id: client_raw,
                    pane_id: pane_raw,
                });
                if let ControlResponseBody::Error { error } = reply.body {
                    if error.code == ControlErrorCode::LeaseHeld {
                        return Ok(self.stream_lease(pane_raw));
                    }
                    return Err(error);
                }
            }
        }
        self.write_pane_bytes(client_raw, pane_raw, bytes)?;
        Ok(None)
    }

    /// The client's size for a stream's pane, applied to the pane's window as
    /// any viewer's size is. It does not force the size: a smaller page does
    /// not shrink a pane another viewer is using. A change comes back to
    /// every stream as SIZE.
    pub(super) fn stream_resize(
        &mut self,
        client_raw: u64,
        pane_raw: u64,
        cols: u16,
        rows: u16,
        cell_px: Option<(u16, u16)>,
    ) {
        if cols == 0 || rows == 0 {
            return;
        }
        let Ok(pane) = pane_id(pane_raw) else {
            return;
        };
        let window = self.domain.sessions().find_map(|session| {
            session.windows.iter().copied().find(|window| {
                self.domain
                    .window(*window)
                    .is_some_and(|window| window.layout.panes().contains(&pane))
            })
        });
        let Some(window) = window else {
            return;
        };
        if let Ok(client) = self.require_active_client(client_raw) {
            self.stream_clients.retain(|stream| *stream != client);
            self.stream_clients.push(client);
        }
        let _ = self.handle(ControlRequest::Resize {
            version: PROTOCOL_VERSION,
            request_id: 1,
            window_id: window.get(),
            cols: u32::from(cols),
            rows: u32::from(rows),
            cell_width_px: cell_px.map(|(width, _)| u32::from(width)),
            cell_height_px: cell_px.map(|(_, height)| u32::from(height)),
            client_id: Some(client_raw),
            fit: false,
            host: false,
        });
    }

    /// Give up the lease a stream took, if it still holds it.
    pub(super) fn stream_release(&mut self, client_raw: u64, pane_raw: u64) {
        if self.stream_lease(pane_raw) == Some(client_raw) {
            let _ = self.handle(ControlRequest::ReleaseLease {
                version: PROTOCOL_VERSION,
                request_id: 1,
                client_id: client_raw,
                pane_id: pane_raw,
            });
        }
    }
}

/// Open a stream for `request` on a connection whose client is `existing`.
pub(super) fn open(
    plane: &Arc<Mutex<ControlPlane>>,
    request: &ControlRequest,
    existing: Option<u64>,
) -> Result<Opened, ControlError> {
    let ControlRequest::OpenPaneStream {
        pane_id: pane_raw,
        from_seq,
        cols: client_cols,
        rows: client_rows,
        ..
    } = *request
    else {
        return Err(ControlError::new(
            ControlErrorCode::Internal,
            "open_pane_stream: wrong variant",
        ));
    };
    let mut plane = plane
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    let pane = pane_id(pane_raw)?;
    if plane.domain.pane(pane).is_none() {
        return Err(stale_id("pane", pane_raw));
    }
    if plane
        .live
        .as_ref()
        .and_then(|live| live.pane_cells(pane_raw))
        .is_none()
    {
        return Err(stale_id("pane", pane_raw));
    }
    let client_id = plane.stream_client(existing)?;
    // The client's size at open counts like its first RESIZE.
    plane.stream_resize(client_id, pane_raw, client_cols, client_rows, None);
    let (cols, rows) = plane
        .live
        .as_ref()
        .and_then(|live| live.pane_cells(pane_raw))
        .ok_or_else(|| stale_id("pane", pane_raw))?;
    let lease = plane.stream_lease(pane_raw);
    Ok(Opened {
        client_id,
        pane_id: pane_raw,
        seq: from_seq,
        cols,
        rows,
        lease,
        snapshot_first: from_seq == 0,
    })
}

/// Serve an open stream until the pane exits, the client goes or pmuxd stops.
pub(super) fn serve(
    plane: &Arc<Mutex<ControlPlane>>,
    reader: &mut BufReader<UnixStream>,
    writer: &mut UnixStream,
    stop: &Arc<AtomicBool>,
    opened: &Opened,
) -> io::Result<()> {
    let output = Mutex::new(writer.try_clone()?);
    let acked = AtomicU64::new(opened.seq);
    let ended = AtomicBool::new(false);
    std::thread::scope(|scope| {
        let input = scope.spawn(|| {
            let result = receive(plane, reader, &output, stop, opened, &acked, &ended);
            ended.store(true, Ordering::Release);
            result
        });
        let result = send(plane, &output, stop, opened, &acked, &ended);
        ended.store(true, Ordering::Release);
        // Wake the reader out of its read.
        let _ = writer.shutdown(std::net::Shutdown::Both);
        let _ = input.join();
        result
    })
}

fn write_frames(
    output: &Mutex<UnixStream>,
    frames: &[ServerFrame],
    stop: &Arc<AtomicBool>,
) -> io::Result<()> {
    let mut bytes = Vec::new();
    for frame in frames {
        frame.encode(&mut bytes)?;
    }
    let mut writer = output
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    write_all_timeout_aware(&mut writer, &bytes, stop)
}

fn exit_status(code: Option<u32>) -> i32 {
    code.and_then(|code| i32::try_from(code).ok())
        .unwrap_or(GONE_STATUS)
}

/// Send the pane's output, size changes, lease and exit.
fn send(
    plane: &Arc<Mutex<ControlPlane>>,
    output: &Mutex<UnixStream>,
    stop: &Arc<AtomicBool>,
    opened: &Opened,
    acked: &AtomicU64,
    ended: &AtomicBool,
) -> io::Result<()> {
    let (client, pane) = (opened.client_id, opened.pane_id);
    let watch = plane
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
        .pane_log_watch();
    let mut through = opened.seq;
    let mut snapshot = opened.snapshot_first;
    let mut lease_sent: Option<Option<u64>> = None;
    // Output sent and not yet acked: (event seq, bytes).
    let mut unacked: VecDeque<(u64, usize)> = VecDeque::new();
    let mut unacked_bytes = 0usize;
    loop {
        if stop.load(Ordering::Acquire) || ended.load(Ordering::Acquire) {
            return Ok(());
        }
        let acked_seq = acked.load(Ordering::Acquire);
        while unacked.front().is_some_and(|(seq, _)| *seq <= acked_seq) {
            let (_, bytes) = unacked.pop_front().expect("front");
            unacked_bytes -= bytes;
        }
        let window_full = unacked_bytes >= WINDOW_BYTES;
        let (step, lease) = {
            let guard = plane
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            let lease = guard.stream_lease(pane);
            let step = if window_full {
                Ok(Step::Idle)
            } else {
                guard.stream_step(client, pane, through, snapshot)
            };
            (step, lease)
        };
        let step = match step {
            Ok(step) => step,
            // The pane stopped being readable: end as if it went.
            Err(_) => Step::Gone,
        };
        let mut frames = Vec::new();
        if lease_sent != Some(lease) {
            frames.push(ServerFrame::Lease {
                holder: lease.unwrap_or(0),
            });
            lease_sent = Some(lease);
        }
        let mut finished = false;
        match step {
            Step::Idle => {}
            Step::Gone => {
                frames.push(ServerFrame::Exit {
                    status: GONE_STATUS,
                });
                finished = true;
            }
            Step::Snapshot { through_seq, state } => {
                frames.extend(snapshot_frames(through_seq, &state));
                through = through_seq;
                snapshot = false;
                unacked.clear();
                unacked_bytes = 0;
            }
            Step::Events(events) => {
                for frame in events {
                    match frame.event {
                        PaneEvent::Output { bytes } => {
                            unacked.push_back((frame.seq, bytes.len()));
                            unacked_bytes += bytes.len();
                            frames.extend(output_frames(frame.seq, &bytes));
                        }
                        PaneEvent::Resize { cols, rows, .. } => frames.push(ServerFrame::Size {
                            seq: frame.seq,
                            cols,
                            rows,
                        }),
                        PaneEvent::Exited { code, .. } => {
                            frames.push(ServerFrame::Exit {
                                status: exit_status(code),
                            });
                            finished = true;
                        }
                        _ => {}
                    }
                    through = frame.seq;
                    if finished {
                        break;
                    }
                }
            }
        }
        if !frames.is_empty() {
            write_frames(output, &frames, stop)?;
        }
        if finished {
            return Ok(());
        }
        if !frames.is_empty() && !window_full {
            // More may be waiting; ask again before sleeping.
            continue;
        }
        let _ = watch.wait_until(
            Duration::from_millis(50),
            || -> Result<Option<()>, ControlError> {
                if stop.load(Ordering::Acquire) || ended.load(Ordering::Acquire) {
                    return Ok(Some(()));
                }
                if window_full {
                    // Only an ack frees the window; the reader stores it.
                    return Ok((acked.load(Ordering::Acquire) != acked_seq).then_some(()));
                }
                let guard = plane
                    .lock()
                    .unwrap_or_else(|poisoned| poisoned.into_inner());
                if guard.stream_lease(pane) != lease {
                    return Ok(Some(()));
                }
                guard.subscribe_has_work(client, pane, through)
            },
        );
    }
}

/// Receive the client's input, resizes, acks and pings.
fn receive(
    plane: &Arc<Mutex<ControlPlane>>,
    reader: &mut BufReader<UnixStream>,
    output: &Mutex<UnixStream>,
    stop: &Arc<AtomicBool>,
    opened: &Opened,
    acked: &AtomicU64,
    ended: &AtomicBool,
) -> io::Result<()> {
    let (client, pane) = (opened.client_id, opened.pane_id);
    // Frames the client sent right behind its open line are already buffered.
    let mut buffer = reader.buffer().to_vec();
    let buffered = buffer.len();
    reader.consume(buffered);
    let mut chunk = vec![0u8; 16 * 1024];
    let mut last_input: Option<Instant> = None;
    loop {
        while let Some(frame) = take_client_frame(&mut buffer)? {
            match frame {
                ClientFrame::Input { bytes } => {
                    let held_by = plane
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .stream_input(client, pane, bytes);
                    match held_by {
                        Ok(None) => last_input = Some(Instant::now()),
                        // Someone else is typing: say who, rather than
                        // dropping the keys silently.
                        Ok(Some(holder)) => {
                            write_frames(output, &[ServerFrame::Lease { holder }], stop)?
                        }
                        // The write failed (a full input queue, say) after the
                        // key took the lease: the idle deadline still starts,
                        // so the lease goes back instead of staying until the
                        // page disconnects.
                        Err(_) => {
                            let holds = plane
                                .lock()
                                .unwrap_or_else(|poisoned| poisoned.into_inner())
                                .stream_lease(pane)
                                == Some(client);
                            if holds {
                                last_input = Some(Instant::now());
                            }
                        }
                    }
                }
                ClientFrame::Resize {
                    cols,
                    rows,
                    cell_px_w,
                    cell_px_h,
                } => {
                    let cell_px =
                        (cell_px_w > 0 && cell_px_h > 0).then_some((cell_px_w, cell_px_h));
                    plane
                        .lock()
                        .unwrap_or_else(|poisoned| poisoned.into_inner())
                        .stream_resize(client, pane, cols, rows, cell_px);
                }
                ClientFrame::Ack { seq } => {
                    acked.fetch_max(seq, Ordering::AcqRel);
                }
                ClientFrame::Ping { token } => {
                    write_frames(output, &[ServerFrame::Pong { token }], stop)?
                }
            }
        }
        if stop.load(Ordering::Acquire) || ended.load(Ordering::Acquire) {
            break;
        }
        if last_input.is_some_and(|at| at.elapsed() >= LEASE_IDLE) {
            plane
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .stream_release(client, pane);
            last_input = None;
        }
        // Wake for the lease's idle deadline itself, not the next read tick.
        let wait = last_input.map_or(IO_TIMEOUT, |at| {
            LEASE_IDLE
                .saturating_sub(at.elapsed())
                .clamp(Duration::from_millis(1), IO_TIMEOUT)
        });
        let _ = reader.get_ref().set_read_timeout(Some(wait));
        match reader.get_mut().read(&mut chunk) {
            Ok(0) => break,
            Ok(n) => buffer.extend_from_slice(&chunk[..n]),
            Err(error)
                if matches!(
                    error.kind(),
                    io::ErrorKind::TimedOut
                        | io::ErrorKind::WouldBlock
                        | io::ErrorKind::Interrupted
                ) => {}
            Err(_) => break,
        }
    }
    if last_input.is_some() {
        plane
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .stream_release(client, pane);
    }
    Ok(())
}
