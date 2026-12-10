//! What one pmux server hands to the next in a live update.
//!
//! In a live update the server execs the new server binary in its own process.
//! Each pane's PTY master stays open across the exec, so the programs in the
//! panes keep running and stay children of the same process. This record
//! carries what lives only in the old server's memory: each pane's descriptor
//! number and program, its screen and recent output, and its program resume
//! state. It is versioned so a new server can refuse a record it does not
//! understand, and the old server falls back to a normal restart.
//!
//! On Windows a pseudoconsole cannot cross an exec, so each pane's console
//! and program live in a pane holder (`crate::pty_holder`). The old server
//! starts the new one as a separate process with the record in a user-only
//! file, and the record names each pane's holder instead of a descriptor.

#[cfg(any(unix, windows))]
use std::collections::BTreeMap;
#[cfg(any(unix, windows))]
use std::path::PathBuf;

#[cfg(any(unix, windows))]
use prismattyc_emulator::EmulatorStateV1;
use serde::{Deserialize, Serialize};

#[cfg(any(unix, windows))]
use crate::pane_log::PaneLogFrame;
#[cfg(any(unix, windows))]
use crate::program_resume::ResumeRecord;
#[cfg(any(unix, windows))]
use crate::remote_size::SizeOwner;

/// The record format this build writes. Windows records name pane holders
/// instead of descriptors, so they have their own numbers and a probe never
/// mistakes one platform's server for the other's. This format carries pane
/// output as base64 text (see [`CompactTail`]).
#[cfg(not(windows))]
pub const HANDOFF_FORMAT: u32 = 3;
#[cfg(windows)]
pub const HANDOFF_FORMAT: u32 = 4;

/// The format before [`HANDOFF_FORMAT`]: the same record with pane output as
/// JSON arrays of numbers. Still read, and still written for a binary that
/// reads nothing newer, such as the release a rollback goes back to.
#[cfg(not(windows))]
pub const LEGACY_HANDOFF_FORMAT: u32 = 1;
#[cfg(windows)]
pub const LEGACY_HANDOFF_FORMAT: u32 = 2;

/// The record formats this build can take over from. A server of the
/// previous protocol generation hands its sessions over only to a binary
/// that lists its format, so a change to the record keeps the previous
/// format here, with its reader, until that generation is left behind.
pub const READABLE_HANDOFF_FORMATS: &[u32] = &[HANDOFF_FORMAT, LEGACY_HANDOFF_FORMAT];

/// The format to write for a binary that reads `readable`: the newest both
/// sides know, or `None` when it reads neither of this build's formats.
pub(crate) fn record_format(readable: &[u32]) -> Option<u32> {
    [HANDOFF_FORMAT, LEGACY_HANDOFF_FORMAT]
        .into_iter()
        .find(|format| readable.contains(format))
}

/// Output a pane hands over from before its screen snapshot. The snapshot
/// already holds the screen and scrollback; these frames only let a client
/// that was attached catch up without a gap.
pub(crate) const HANDOFF_LOG_WINDOW: usize = 256 * 1024;

/// The longest preparing the record may take. Past it the update is refused
/// while the panes can still go back to the running server.
pub(crate) const ENCODE_LIMIT: std::time::Duration = std::time::Duration::from_secs(10);

/// Refuse a record this build cannot take over.
pub(crate) fn check_format(format: u32) -> std::io::Result<()> {
    if READABLE_HANDOFF_FORMATS.contains(&format) {
        return Ok(());
    }
    Err(std::io::Error::new(
        std::io::ErrorKind::InvalidData,
        format!("live-update record format {format} is not one of {READABLE_HANDOFF_FORMATS:?}"),
    ))
}

/// How a record reaches a pane: its PTY master's descriptor on unix, its
/// pane holder on Windows.
#[cfg(unix)]
pub(crate) type PaneTransport = i32;
#[cfg(windows)]
pub(crate) type PaneTransport = crate::pty_holder::HolderEndpoint;

/// A pane the old server gave up: the record, plus on unix the master it
/// keeps open across the exec.
#[cfg(unix)]
pub(crate) type KeptPane = (PaneHandoff, std::os::fd::OwnedFd);
#[cfg(windows)]
pub(crate) type KeptPane = PaneHandoff;

/// How long a Windows holder keeps its program waiting for the next server.
#[cfg(windows)]
pub(crate) const HANDOFF_GRACE_MS: u32 = 30_000;

/// One pane, as the old server leaves it.
#[cfg(any(unix, windows))]
#[derive(Debug, Clone, PartialEq, Serialize, Deserialize)]
pub(crate) struct PaneHandoff {
    pub pane_id: u64,
    /// The PTY master's descriptor number, kept open across the exec.
    #[cfg(unix)]
    pub fd: i32,
    /// The pane holder that owns the pane's console and program.
    #[cfg(windows)]
    pub holder: crate::pty_holder::HolderEndpoint,
    /// The pane's program. A child of the server process.
    pub pid: Option<u32>,
    /// The program already ended and was reaped: the pane shows its last
    /// screen, and `pid` must never be signalled.
    pub exited: bool,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub last_exit: Option<crate::live::PaneExit>,
    pub cols: u16,
    pub rows: u16,
    pub outer_rows: u16,
    pub cell_px: (u32, u32),
    pub revision: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hive_cell: Option<String>,
    /// The screen at `snapshot_seq`, when the emulator was at a point it can
    /// export (not in the middle of an escape sequence).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub snapshot: Option<EmulatorStateV1>,
    pub snapshot_seq: u64,
    /// The pane's output log. Frames after `snapshot_seq` are replayed onto
    /// the snapshot; all of them stay available to clients that catch up.
    pub tail: Vec<PaneLogFrame>,
    /// From format 3, `tail` travels here with output as base64 text, and
    /// `tail` itself is empty. Reading the record moves it back.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub compact_tail: Option<CompactTail>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub logged_cwd: Option<PathBuf>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub size_owner: Option<SizeOwner>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_token: Option<String>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub resume_record: Option<ResumeRecord>,
    #[serde(default, skip_serializing_if = "BTreeMap::is_empty")]
    pub resume_times: BTreeMap<u32, u64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub(crate) resume_distrust: Option<crate::program_resume::Distrust>,
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub(crate) resume_distrust_noted: bool,
}

#[cfg(any(unix, windows))]
impl PaneHandoff {
    /// Keep the log frames the next server needs: every frame when there is
    /// no snapshot to start from, otherwise those after the snapshot plus
    /// about [`HANDOFF_LOG_WINDOW`] bytes of the newest before it. The newest
    /// frame always stays, so the next server carries on the same numbering.
    pub(crate) fn trim_log(&mut self, window: usize) {
        if self.snapshot.is_none() {
            return;
        }
        let mut kept_bytes = 0usize;
        let mut first_kept = self.tail.len();
        for (index, frame) in self.tail.iter().enumerate().rev() {
            let needed = frame.seq > self.snapshot_seq || index + 1 == self.tail.len();
            kept_bytes = kept_bytes.saturating_add(frame.event.byte_len());
            if !needed && kept_bytes > window {
                break;
            }
            first_kept = index;
        }
        self.tail.drain(..first_kept);
    }

    /// Carry the log as [`CompactTail`] for a record of [`HANDOFF_FORMAT`].
    fn compact(&mut self) {
        self.compact_tail = Some(CompactTail(std::mem::take(&mut self.tail)));
    }

    /// Put a [`CompactTail`] read from a record back into `tail`.
    fn expand(&mut self) {
        if let Some(CompactTail(frames)) = self.compact_tail.take() {
            self.tail = frames;
        }
    }
}

/// A pane's log frames as a record of [`HANDOFF_FORMAT`] carries them:
/// output as base64 text. As JSON numbers each byte took up to four
/// characters, and a full 4 MiB log took over 14 MB.
#[cfg(any(unix, windows))]
#[derive(Debug, Clone, PartialEq, Default)]
pub(crate) struct CompactTail(pub Vec<PaneLogFrame>);

#[cfg(any(unix, windows))]
impl Serialize for CompactTail {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        use serde::ser::{SerializeMap, SerializeSeq};

        struct Frame<'a>(&'a PaneLogFrame);
        impl Serialize for Frame<'_> {
            fn serialize<S: serde::Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
                use base64::Engine as _;
                let mut map = serializer.serialize_map(Some(2))?;
                map.serialize_entry("seq", &self.0.seq)?;
                match &self.0.event {
                    crate::pane_log::PaneEvent::Output { bytes } => map.serialize_entry(
                        "output",
                        &base64::engine::general_purpose::STANDARD.encode(bytes),
                    )?,
                    event => map.serialize_entry("event", event)?,
                }
                map.end()
            }
        }

        let mut seq = serializer.serialize_seq(Some(self.0.len()))?;
        for frame in &self.0 {
            seq.serialize_element(&Frame(frame))?;
        }
        seq.end()
    }
}

#[cfg(any(unix, windows))]
impl<'de> Deserialize<'de> for CompactTail {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        struct Frame(PaneLogFrame);
        impl<'de> Deserialize<'de> for Frame {
            fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
                struct Fields;
                impl<'de> serde::de::Visitor<'de> for Fields {
                    type Value = Frame;

                    fn expecting(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
                        f.write_str("a log frame with seq and output or event")
                    }

                    fn visit_map<A: serde::de::MapAccess<'de>>(
                        self,
                        mut map: A,
                    ) -> Result<Frame, A::Error> {
                        use base64::Engine as _;
                        use serde::de::Error as _;
                        let mut seq = None;
                        let mut event = None;
                        while let Some(key) = map.next_key::<String>()? {
                            match key.as_str() {
                                "seq" => seq = Some(map.next_value()?),
                                "output" => {
                                    let text: String = map.next_value()?;
                                    let bytes = base64::engine::general_purpose::STANDARD
                                        .decode(text)
                                        .map_err(A::Error::custom)?;
                                    event = Some(crate::pane_log::PaneEvent::Output { bytes });
                                }
                                "event" => event = Some(map.next_value()?),
                                _ => {
                                    map.next_value::<serde::de::IgnoredAny>()?;
                                }
                            }
                        }
                        Ok(Frame(PaneLogFrame {
                            seq: seq.ok_or_else(|| A::Error::missing_field("seq"))?,
                            event: event.ok_or_else(|| A::Error::missing_field("output"))?,
                        }))
                    }
                }
                deserializer.deserialize_map(Fields)
            }
        }

        let frames = Vec::<Frame>::deserialize(deserializer)?;
        Ok(Self(frames.into_iter().map(|Frame(frame)| frame).collect()))
    }
}

/// Each pane's part of a record of `format`, encoded while the panes can
/// still go back to the running server. Trims each log to what the next
/// server needs. Fails, and the update is refused, once encoding has taken
/// longer than `limit`.
#[cfg(any(unix, windows))]
pub(crate) fn encode_panes(
    panes: &mut [KeptPane],
    format: u32,
    limit: std::time::Duration,
) -> std::io::Result<Vec<Box<serde_json::value::RawValue>>> {
    let started = std::time::Instant::now();
    let mut encoded = Vec::with_capacity(panes.len());
    for kept in panes.iter_mut() {
        #[cfg(unix)]
        let pane = &mut kept.0;
        #[cfg(windows)]
        let pane = kept;
        pane.trim_log(HANDOFF_LOG_WINDOW);
        if format == HANDOFF_FORMAT {
            pane.compact();
        }
        let text = serde_json::to_string(&*pane).map_err(std::io::Error::other)?;
        // The record now carries the frames; the copy here is not needed.
        pane.tail = Vec::new();
        pane.compact_tail = None;
        encoded
            .push(serde_json::value::RawValue::from_string(text).map_err(std::io::Error::other)?);
        if started.elapsed() > limit {
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                format!(
                    "preparing the panes for the new server took longer than {}s",
                    limit.as_secs()
                ),
            ));
        }
    }
    Ok(encoded)
}

/// A record as written: [`HandoffRecord`] with each pane already encoded by
/// [`encode_panes`].
#[cfg(any(unix, windows))]
#[derive(Serialize)]
struct WireRecord<'a> {
    format: u32,
    from_version: &'a str,
    #[cfg(unix)]
    listener_fd: i32,
    #[cfg(unix)]
    lock_fd: i32,
    workspace: &'a crate::workspace::Workspace,
    panes: &'a [Box<serde_json::value::RawValue>],
}

/// pmuxd prints a [`ProbeReply`] as JSON and exits when started with this
/// before any `--`.
pub const PROBE_ARG: &str = "--handoff-probe";
/// The socket the probe names: under `/dev/null`, so no server can start on it.
pub const PROBE_SOCKET: &str = "/dev/null/pmuxd-probe.sock";
/// pmuxd reads a [`HandoffRecord`] from this descriptor and adopts its panes.
pub const FD_ARG: &str = "--handoff-fd";

/// What a pmuxd binary can take over.
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProbeReply {
    pub package_version: String,
    pub handoff_formats: Vec<u32>,
}

impl ProbeReply {
    pub fn current() -> Self {
        Self {
            package_version: env!("CARGO_PKG_VERSION").to_string(),
            handoff_formats: READABLE_HANDOFF_FORMATS.to_vec(),
        }
    }
}

/// Ask `binary` which records it reads. Fails when it does not answer in time
/// or answers with something else, as an older pmuxd without live updates does.
pub fn probe(binary: &std::path::Path) -> std::io::Result<ProbeReply> {
    use std::io::Read;
    use std::time::{Duration, Instant};

    let mut command = prismattyc_process::capture_command(binary);
    // An older pmuxd takes an unknown flag for the first pane's program and
    // starts a server. Give it a socket it cannot create, so it fails at once
    // and starts nothing.
    command
        .args(["--socket", PROBE_SOCKET])
        .arg(PROBE_ARG)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::piped())
        .stderr(std::process::Stdio::null());
    let mut child = prismattyc_process::spawn(&mut command)?;
    let deadline = Instant::now() + Duration::from_secs(5);
    let status = loop {
        if let Some(status) = child.try_wait()? {
            break status;
        }
        if Instant::now() >= deadline {
            let _ = child.kill();
            let _ = child.wait();
            return Err(std::io::Error::new(
                std::io::ErrorKind::TimedOut,
                "the new pmuxd did not answer the live-update probe",
            ));
        }
        std::thread::sleep(Duration::from_millis(10));
    };
    let mut out = Vec::new();
    if let Some(stdout) = child.stdout.take() {
        stdout.take(64 * 1024).read_to_end(&mut out)?;
    }
    if !status.success() {
        return Err(std::io::Error::other(
            "the new pmuxd does not support live updates",
        ));
    }
    serde_json::from_slice(&out).map_err(|error| {
        std::io::Error::new(
            std::io::ErrorKind::InvalidData,
            format!("unreadable live-update probe answer: {error}"),
        )
    })
}

/// Everything one pmux server hands to the next.
#[cfg(any(unix, windows))]
#[derive(Debug, Clone, Serialize, Deserialize)]
pub(crate) struct HandoffRecord {
    pub format: u32,
    /// The package version of the server that wrote the record.
    pub from_version: String,
    /// The listening control socket, kept open so clients queue in its
    /// backlog instead of finding no server.
    #[cfg(unix)]
    pub listener_fd: i32,
    /// The instance lock. Its flock stays held across the exec.
    #[cfg(unix)]
    pub lock_fd: i32,
    /// Sessions, windows, panes, ids and launch specs.
    pub workspace: crate::workspace::Workspace,
    pub panes: Vec<PaneHandoff>,
}

/// Write `record` to an unlinked private file and return its descriptor,
/// positioned at the start. Nothing is left on disk: the record holds program
/// resume tokens.
#[cfg(unix)]
pub(crate) fn write_record(
    dir: &std::path::Path,
    record: &impl Serialize,
) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::io::{Seek, Write};

    let path = dir.join(format!(".pmuxd-handoff-{}", std::process::id()));
    let mut file = crate::private_fs::open(
        &path,
        std::fs::OpenOptions::new()
            .read(true)
            .write(true)
            .create_new(true),
    );
    if let Err(error) = &file {
        if error.kind() == std::io::ErrorKind::AlreadyExists {
            // A leftover from a failed update of this same process.
            std::fs::remove_file(&path)?;
            file = crate::private_fs::open(
                &path,
                std::fs::OpenOptions::new()
                    .read(true)
                    .write(true)
                    .create_new(true),
            );
        }
    }
    let file = file?;
    std::fs::remove_file(&path)?;
    let mut file = write_buffered(file, record)?;
    file.flush()?;
    file.rewind()?;
    Ok(file.into())
}

/// `record` as JSON into `sink`, buffered: serde_json writes each token on
/// its own, and unbuffered a large record took one system call per token.
#[cfg(any(unix, windows))]
fn write_buffered<W: std::io::Write>(sink: W, record: &impl Serialize) -> std::io::Result<W> {
    let mut writer = std::io::BufWriter::with_capacity(1 << 20, sink);
    serde_json::to_writer(&mut writer, record).map_err(std::io::Error::other)?;
    writer.into_inner().map_err(|error| error.into_error())
}

/// Read and check the record a previous server left on `fd`.
#[cfg(unix)]
pub(crate) fn read_record(fd: std::os::fd::OwnedFd) -> std::io::Result<HandoffRecord> {
    let file = std::fs::File::from(fd);
    let record: HandoffRecord =
        serde_json::from_reader(std::io::BufReader::with_capacity(1 << 20, file))
            .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    checked(record)
}

/// `record` once its format is one this build reads, with its pane logs
/// back in `tail`.
#[cfg(any(unix, windows))]
fn checked(mut record: HandoffRecord) -> std::io::Result<HandoffRecord> {
    check_format(record.format)?;
    for pane in &mut record.panes {
        pane.expand();
    }
    Ok(record)
}

/// Keep `fd` open across the coming exec.
#[cfg(unix)]
pub(crate) fn keep_across_exec(fd: std::os::fd::RawFd) -> std::io::Result<()> {
    // SAFETY: F_GETFD/F_SETFD only read and change this descriptor's flags.
    let flags = unsafe { libc::fcntl(fd, libc::F_GETFD) };
    if flags == -1 || unsafe { libc::fcntl(fd, libc::F_SETFD, flags & !libc::FD_CLOEXEC) } == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(())
}

/// Take ownership of a descriptor the previous server kept across its exec,
/// and make it close-on-exec again.
///
/// # Safety
/// `fd` must be open and owned by nothing else in this process.
#[cfg(unix)]
pub(crate) unsafe fn inherit(fd: std::os::fd::RawFd) -> std::io::Result<std::os::fd::OwnedFd> {
    use std::os::fd::FromRawFd;

    let flags = libc::fcntl(fd, libc::F_GETFD);
    if flags == -1 {
        return Err(std::io::Error::last_os_error());
    }
    let owned = std::os::fd::OwnedFd::from_raw_fd(fd);
    if libc::fcntl(fd, libc::F_SETFD, flags | libc::FD_CLOEXEC) == -1 {
        return Err(std::io::Error::last_os_error());
    }
    Ok(owned)
}

/// How long the old server waits for every pane's reader and writer to stop.
#[cfg(any(unix, windows))]
pub(crate) const QUIESCE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// Panes an accepted live update gave up, waiting for the next server.
#[cfg(any(unix, windows))]
pub struct PreparedHandoff {
    pub(crate) binary: std::path::PathBuf,
    pub(crate) workspace: crate::workspace::Workspace,
    /// The panes given up; their logs are already in `encoded`. On unix
    /// their PTY masters stay open across the exec; a Windows record names
    /// each holder, so nothing more is needed from them there.
    #[cfg_attr(windows, allow(dead_code))]
    pub(crate) panes: Vec<KeptPane>,
    /// The record format the new binary reads.
    pub(crate) format: u32,
    /// Each pane's part of the record, from [`encode_panes`].
    pub(crate) encoded: Vec<Box<serde_json::value::RawValue>>,
}

/// Exec the new pmuxd in this process with every pane, the listening socket
/// and the instance lock kept open. `args` are this server's own arguments;
/// any earlier record argument is replaced.
///
/// When the update is recorded in trial, a standby is started first with
/// the same descriptors (see [`crate::standby`]): if the new server fails,
/// it takes the panes back on this release. Returns only on failure, and by
/// then the panes cannot come back to this server: the caller exits. With a
/// standby the programs keep running and the standby rolls back; without
/// one they get a hangup, and the saved workspace restores them as after a
/// normal restart.
#[cfg(unix)]
pub fn exec(
    prepared: PreparedHandoff,
    listener: std::os::fd::OwnedFd,
    lock: &crate::daemon_lock::DaemonLock,
    socket: &std::path::Path,
    args: impl IntoIterator<Item = std::ffi::OsString>,
) -> std::io::Error {
    use std::os::fd::AsRawFd;

    let args: Vec<std::ffi::OsString> = args.into_iter().collect();
    let result = (|| -> std::io::Result<std::io::Error> {
        // The fallback if the new server cannot start.
        if let Err(error) = prepared.workspace.write(socket) {
            eprintln!("pmuxd: workspace not saved before the live update: {error:#}");
        }
        let record = WireRecord {
            format: prepared.format,
            from_version: env!("CARGO_PKG_VERSION"),
            listener_fd: listener.as_raw_fd(),
            lock_fd: lock.as_raw_fd(),
            workspace: &prepared.workspace,
            panes: &prepared.encoded,
        };
        let dir = socket.parent().unwrap_or(std::path::Path::new("/tmp"));
        let record_fd = write_record(dir, &record)?;
        keep_across_exec(record_fd.as_raw_fd())?;
        keep_across_exec(listener.as_raw_fd())?;
        keep_across_exec(lock.as_raw_fd())?;
        for (_, master) in &prepared.panes {
            keep_across_exec(master.as_raw_fd())?;
        }
        // Started last, so it inherits every descriptor above.
        crate::standby::start(socket, record_fd.as_raw_fd(), &args);
        let binary = if crate::update_fault::in_trial(socket)
            .contains(&crate::update_fault::Fault::ExecFails)
        {
            std::path::PathBuf::from("/nonexistent/pmuxd")
        } else {
            prepared.binary.clone()
        };
        let mut command = std::process::Command::new(&binary);
        command.args(handoff_args(args.iter().cloned(), record_fd.as_raw_fd()));
        Ok(prismattyc_process::exec(&mut command))
    })();
    match result {
        Ok(error) | Err(error) => error,
    }
}

/// The new server's arguments: the record descriptor first, then this
/// server's own arguments. Anything after the first positional argument (the
/// first pane's program, with or without `--`) belongs to that program, so
/// the flag must come before it. An earlier record flag, which this function
/// always put first, is dropped.
#[cfg(unix)]
pub(crate) fn handoff_args(
    args: impl IntoIterator<Item = std::ffi::OsString>,
    record_fd: i32,
) -> Vec<std::ffi::OsString> {
    let mut args = args.into_iter().peekable();
    while args.peek().is_some_and(|arg| arg == FD_ARG) {
        args.next();
        args.next();
    }
    let mut out: Vec<std::ffi::OsString> = vec![FD_ARG.into(), record_fd.to_string().into()];
    out.extend(args);
    out
}

/// What a server started by a live update takes over.
#[cfg(unix)]
pub struct Adopted {
    pub plane: crate::control::ControlPlane,
    pub lock: crate::daemon_lock::DaemonLock,
    /// Bind it with [`crate::control::ControlServer::bind_inherited`].
    pub listener: std::os::unix::net::UnixListener,
    /// Resume commands for panes that had to start again.
    pub resumes: Vec<(u64, String)>,
    /// The version of the server that handed over.
    pub from_version: String,
    /// Panes the record named whose terminal was not kept.
    pub missing: usize,
}

/// Read the record on `fd` and take over its panes, lock and socket.
#[cfg(unix)]
pub fn adopt(fd: i32, socket: &std::path::Path) -> anyhow::Result<Adopted> {
    use anyhow::Context;

    // SAFETY: the previous server passed this descriptor for us alone.
    let record = read_record(unsafe { inherit(fd) }.context("live-update record descriptor")?)
        .context("read the live-update record")?;
    // SAFETY: each descriptor below was kept across the exec for this server.
    let lock = crate::daemon_lock::DaemonLock::inherited(
        unsafe { inherit(record.lock_fd) }.context("instance lock descriptor")?,
        socket,
    )
    .context("record this server as the instance lock's owner")?;
    let listener = std::os::unix::net::UnixListener::from(
        unsafe { inherit(record.listener_fd) }.context("control socket descriptor")?,
    );
    let mut panes = Vec::with_capacity(record.panes.len());
    let mut missing = 0;
    for pane in record.panes {
        match unsafe { inherit(pane.fd) } {
            Ok(master) => panes.push((pane, master)),
            Err(error) => {
                missing += 1;
                eprintln!("pmuxd: pane {} PTY was not kept: {error}", pane.pane_id);
            }
        }
    }
    let workspace = record.workspace;
    let domain = crate::domain::Domain::from_workspace(&workspace)?;
    let bounds = workspace
        .sessions
        .iter()
        .flat_map(|session| session.windows.iter())
        .map(|window| window.bounds);
    let spawns = workspace
        .sessions
        .iter()
        .flat_map(|session| session.windows.iter())
        .flat_map(|window| window.panes.iter())
        .map(|pane| (pane.id, pane.spawn.clone()));
    let (mut plane, respawned) =
        crate::control::ControlPlane::new_adopted(domain, bounds, spawns, socket.to_owned(), panes)
            .map_err(|error| anyhow::anyhow!("{}", error.message))?;
    let policy = crate::load_mux_section(&crate::prism_config_path())
        .ok()
        .and_then(|file| file.space_open_runs_commands)
        .unwrap_or_default();
    let resumes = workspace.resume_commands(&mut plane, policy, |id| respawned.contains(&id));
    Ok(Adopted {
        plane,
        lock,
        listener,
        resumes,
        from_version: record.from_version,
        missing,
    })
}

/// The new Windows server's argument naming the record file.
pub const FILE_ARG: &str = "--handoff-file";

/// Write the record next to the socket, readable only by this user. It holds
/// each holder's token, so the new server deletes it once read.
#[cfg(windows)]
pub(crate) fn write_record_file(
    dir: &std::path::Path,
    record: &impl Serialize,
) -> std::io::Result<PathBuf> {
    let path = dir.join(format!("pmuxd-handoff-{}.json", std::process::id()));
    let bytes = write_buffered(Vec::new(), record)?;
    crate::private_fs::write(&path, &bytes)?;
    Ok(path)
}

/// Read and check the record a previous server left at `path`, then delete it.
#[cfg(windows)]
pub(crate) fn read_record_file(path: &std::path::Path) -> std::io::Result<HandoffRecord> {
    let bytes = std::fs::read(path);
    let _ = std::fs::remove_file(path);
    let record: HandoffRecord = serde_json::from_slice(&bytes?)
        .map_err(|error| std::io::Error::new(std::io::ErrorKind::InvalidData, error))?;
    checked(record)
}

/// The new Windows server's arguments: the record file first, then this
/// server's own arguments, without an earlier record argument.
#[cfg(any(windows, test))]
pub(crate) fn successor_args(
    args: impl IntoIterator<Item = std::ffi::OsString>,
    record: &std::path::Path,
) -> Vec<std::ffi::OsString> {
    let mut args = args.into_iter().peekable();
    while args.peek().is_some_and(|arg| arg == FILE_ARG) {
        args.next();
        args.next();
    }
    let mut out: Vec<std::ffi::OsString> = vec![FILE_ARG.into(), record.as_os_str().to_owned()];
    out.extend(args);
    out
}

/// Start the new pmuxd for a Windows live update and return once it runs.
/// The holders already wait for it ([`HANDOFF_GRACE_MS`]); the caller then
/// exits, releasing the instance lock and the socket for the new server.
#[cfg(windows)]
pub fn start_successor(
    prepared: PreparedHandoff,
    socket: &std::path::Path,
    args: impl IntoIterator<Item = std::ffi::OsString>,
) -> std::io::Result<()> {
    // The fallback if the new server cannot start.
    if let Err(error) = prepared.workspace.write(socket) {
        eprintln!("pmuxd: workspace not saved before the live update: {error:#}");
    }
    let record = WireRecord {
        format: prepared.format,
        from_version: env!("CARGO_PKG_VERSION"),
        workspace: &prepared.workspace,
        panes: &prepared.encoded,
    };
    let dir = socket
        .parent()
        .ok_or_else(|| std::io::Error::other("socket has no directory"))?;
    let path = write_record_file(dir, &record)?;
    let mut command = std::process::Command::new(&prepared.binary);
    command.args(successor_args(args, &path));
    match crate::platform::spawn_detached(&mut command) {
        Ok(_) => Ok(()),
        Err(error) => {
            let _ = std::fs::remove_file(&path);
            Err(error)
        }
    }
}

/// What a Windows server started by a live update takes over. It takes the
/// instance lock and binds the socket itself once the old server exits.
#[cfg(windows)]
pub struct Adopted {
    pub plane: crate::control::ControlPlane,
    /// Resume commands for panes that had to start again.
    pub resumes: Vec<(u64, String)>,
    /// The version of the server that handed over.
    pub from_version: String,
}

/// Read the record at `path` and reconnect to its panes' holders.
#[cfg(windows)]
pub fn adopt_file(path: &std::path::Path, socket: &std::path::Path) -> anyhow::Result<Adopted> {
    use anyhow::Context;

    let record = read_record_file(path).context("read the live-update record")?;
    let workspace = record.workspace;
    let domain = crate::domain::Domain::from_workspace(&workspace)?;
    let bounds = workspace
        .sessions
        .iter()
        .flat_map(|session| session.windows.iter())
        .map(|window| window.bounds);
    let spawns = workspace
        .sessions
        .iter()
        .flat_map(|session| session.windows.iter())
        .flat_map(|window| window.panes.iter())
        .map(|pane| (pane.id, pane.spawn.clone()));
    let (mut plane, respawned) = crate::control::ControlPlane::new_adopted(
        domain,
        bounds,
        spawns,
        socket.to_owned(),
        record.panes,
    )
    .map_err(|error| anyhow::anyhow!("{}", error.message))?;
    let policy = crate::load_mux_section(&crate::prism_config_path())
        .ok()
        .and_then(|file| file.space_open_runs_commands)
        .unwrap_or_default();
    let resumes = workspace.resume_commands(&mut plane, policy, |id| respawned.contains(&id));
    Ok(Adopted {
        plane,
        resumes,
        from_version: record.from_version,
    })
}

#[cfg(all(test, any(unix, windows)))]
mod record_tests {
    use super::*;
    use crate::pane_log::PaneEvent;

    fn output(seq: u64, bytes: Vec<u8>) -> PaneLogFrame {
        PaneLogFrame {
            seq,
            event: PaneEvent::Output { bytes },
        }
    }

    fn pane(tail: Vec<PaneLogFrame>, snapshot_seq: Option<u64>) -> PaneHandoff {
        PaneHandoff {
            pane_id: 7,
            #[cfg(unix)]
            fd: -1,
            #[cfg(windows)]
            holder: crate::pty_holder::HolderEndpoint::default(),
            pid: None,
            exited: true,
            last_exit: None,
            cols: 80,
            rows: 24,
            outer_rows: 24,
            cell_px: (8, 16),
            revision: 1,
            hive_cell: None,
            snapshot: snapshot_seq.map(|_| {
                prismattyc_emulator::Emulator::new(80, 24, 100)
                    .export_state()
                    .unwrap()
            }),
            snapshot_seq: snapshot_seq.unwrap_or(0),
            tail,
            compact_tail: None,
            logged_cwd: None,
            size_owner: None,
            resume_token: None,
            resume_record: None,
            resume_distrust: None,
            resume_distrust_noted: false,
            resume_times: BTreeMap::new(),
        }
    }

    #[cfg(unix)]
    fn kept(pane: PaneHandoff) -> KeptPane {
        let file = std::fs::File::open("/dev/null").unwrap();
        (pane, file.into())
    }
    #[cfg(windows)]
    fn kept(pane: PaneHandoff) -> KeptPane {
        pane
    }

    fn workspace() -> crate::workspace::Workspace {
        serde_json::from_value(serde_json::json!({
            "version": 1,
            "next_ids": {"session": 1, "window": 1, "pane": 1},
            "sessions": [],
            "view": null,
        }))
        .unwrap()
    }

    /// The record `panes` make in `format`, as the next server reads it.
    fn through_a_record(panes: Vec<PaneHandoff>, format: u32) -> (Vec<u8>, HandoffRecord) {
        let mut kept: Vec<KeptPane> = panes.into_iter().map(kept).collect();
        let encoded = encode_panes(&mut kept, format, ENCODE_LIMIT).unwrap();
        let workspace = workspace();
        let record = WireRecord {
            format,
            from_version: "9.9.9",
            #[cfg(unix)]
            listener_fd: 3,
            #[cfg(unix)]
            lock_fd: 4,
            workspace: &workspace,
            panes: &encoded,
        };
        let bytes = write_buffered(Vec::new(), &record).unwrap();
        let read = checked(serde_json::from_slice(&bytes).unwrap()).unwrap();
        (bytes, read)
    }

    fn every_byte_and_an_event() -> Vec<PaneLogFrame> {
        vec![
            output(10, (0..=255).collect()),
            PaneLogFrame {
                seq: 11,
                event: PaneEvent::Title {
                    text: "build".into(),
                },
            },
            output(12, b"\x1b[31mred\x1b[0m\r\n".to_vec()),
            output(13, Vec::new()),
        ]
    }

    #[test]
    fn the_compact_record_carries_every_byte_and_event_through() {
        let frames = every_byte_and_an_event();
        let (bytes, read) = through_a_record(vec![pane(frames.clone(), None)], HANDOFF_FORMAT);
        assert_eq!(read.format, HANDOFF_FORMAT);
        assert_eq!(read.panes[0].tail, frames);
        assert_eq!(read.panes[0].compact_tail, None);
        let text = String::from_utf8(bytes).unwrap();
        assert!(
            text.contains("\"output\":\""),
            "output travels as text: {text}"
        );
    }

    #[test]
    fn an_older_binary_gets_the_legacy_record_it_reads() {
        let frames = every_byte_and_an_event();
        let (bytes, read) =
            through_a_record(vec![pane(frames.clone(), None)], LEGACY_HANDOFF_FORMAT);
        assert_eq!(read.panes[0].tail, frames);
        // The shape the previous release reads: output as numbers in `tail`,
        // and no field it does not know.
        let value: serde_json::Value = serde_json::from_slice(&bytes).unwrap();
        let pane = &value["panes"][0];
        assert!(pane.get("compact_tail").is_none(), "{pane}");
        assert_eq!(pane["tail"][0]["event"]["bytes"][255], 255, "{pane}");
    }

    #[test]
    fn a_full_log_takes_about_its_own_size_in_the_record() {
        // A pane with no snapshot hands over its whole log: 4 MiB of output.
        let chunk: Vec<u8> = (0..64 * 1024).map(|i| (i % 251) as u8).collect();
        let frames: Vec<PaneLogFrame> = (1..=64).map(|seq| output(seq, chunk.clone())).collect();
        let logged = 64 * chunk.len();
        let (bytes, read) = through_a_record(vec![pane(frames, None)], HANDOFF_FORMAT);
        assert_eq!(read.panes[0].tail.len(), 64);
        // base64 is 4/3; numbers took up to four characters a byte.
        assert!(
            bytes.len() < logged * 3 / 2,
            "{} bytes of record for {logged} bytes of output",
            bytes.len()
        );
    }

    #[test]
    fn writing_a_record_takes_a_handful_of_writes() {
        struct Counting(usize);
        impl std::io::Write for Counting {
            fn write(&mut self, buf: &[u8]) -> std::io::Result<usize> {
                self.0 += 1;
                Ok(buf.len())
            }
            fn flush(&mut self) -> std::io::Result<()> {
                Ok(())
            }
        }
        let chunk: Vec<u8> = (0..64 * 1024).map(|i| (i % 251) as u8).collect();
        let frames: Vec<PaneLogFrame> = (1..=16).map(|seq| output(seq, chunk.clone())).collect();
        let mut kept = vec![kept(pane(frames, None))];
        let encoded = encode_panes(&mut kept, LEGACY_HANDOFF_FORMAT, ENCODE_LIMIT).unwrap();
        let workspace = workspace();
        let record = WireRecord {
            format: LEGACY_HANDOFF_FORMAT,
            from_version: "9.9.9",
            #[cfg(unix)]
            listener_fd: 3,
            #[cfg(unix)]
            lock_fd: 4,
            workspace: &workspace,
            panes: &encoded,
        };
        let sink = write_buffered(Counting(0), &record).unwrap();
        // About 3.5 MB of JSON numbers in 1 MiB writes.
        assert!(sink.0 <= 8, "{} writes", sink.0);
    }

    #[test]
    fn a_pane_with_a_snapshot_hands_over_only_recent_output() {
        let chunk = vec![b'x'; 16 * 1024];
        let frames: Vec<PaneLogFrame> = (1..=256).map(|seq| output(seq, chunk.clone())).collect();
        let mut kept_pane = pane(frames, Some(256));
        kept_pane.trim_log(HANDOFF_LOG_WINDOW);
        let kept_bytes: usize = kept_pane.tail.iter().map(|f| f.event.byte_len()).sum();
        assert!(kept_bytes <= HANDOFF_LOG_WINDOW, "{kept_bytes}");
        assert!(
            kept_bytes + chunk.len() > HANDOFF_LOG_WINDOW,
            "{kept_bytes}"
        );
        // The newest frames, ending with the last, so numbering carries on.
        let seqs: Vec<u64> = kept_pane.tail.iter().map(|f| f.seq).collect();
        assert_eq!(seqs.last(), Some(&256));
        assert!(
            seqs.windows(2).all(|pair| pair[1] == pair[0] + 1),
            "{seqs:?}"
        );
    }

    #[test]
    fn frames_the_snapshot_does_not_hold_are_all_handed_over() {
        let chunk = vec![b'x'; 64 * 1024];
        let frames: Vec<PaneLogFrame> = (1..=16).map(|seq| output(seq, chunk.clone())).collect();
        // The snapshot is at 4: frames 5 to 16 replay onto it.
        let mut after = pane(frames.clone(), Some(4));
        after.trim_log(HANDOFF_LOG_WINDOW);
        assert_eq!(after.tail.first().map(|f| f.seq), Some(5));
        // No snapshot: the whole log rebuilds the screen.
        let mut whole = pane(frames.clone(), None);
        whole.trim_log(HANDOFF_LOG_WINDOW);
        assert_eq!(whole.tail, frames);
    }

    #[test]
    fn the_newest_frame_stays_even_when_it_alone_is_over_the_window() {
        let mut big = pane(
            vec![
                output(1, vec![b'a'; 8]),
                output(2, vec![b'b'; HANDOFF_LOG_WINDOW * 2]),
            ],
            Some(2),
        );
        big.trim_log(HANDOFF_LOG_WINDOW);
        let seqs: Vec<u64> = big.tail.iter().map(|f| f.seq).collect();
        assert_eq!(seqs, [2]);
    }

    #[test]
    fn encoding_past_its_limit_is_refused() {
        let mut kept = vec![kept(pane(every_byte_and_an_event(), None))];
        let error = encode_panes(&mut kept, HANDOFF_FORMAT, std::time::Duration::ZERO).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::TimedOut);
    }

    #[test]
    fn the_newest_format_both_sides_read_is_written() {
        assert_eq!(
            record_format(&[LEGACY_HANDOFF_FORMAT, HANDOFF_FORMAT]),
            Some(HANDOFF_FORMAT)
        );
        assert_eq!(
            record_format(&[LEGACY_HANDOFF_FORMAT]),
            Some(LEGACY_HANDOFF_FORMAT)
        );
        assert_eq!(record_format(&[HANDOFF_FORMAT + 2]), None);
        assert_eq!(record_format(&[]), None);
    }
}

#[cfg(test)]
mod successor_tests {
    use super::*;
    use std::ffi::OsString;

    fn os(args: &[&str]) -> Vec<OsString> {
        args.iter().map(OsString::from).collect()
    }

    #[test]
    fn the_record_file_comes_first_and_an_earlier_one_is_dropped() {
        let record = std::path::Path::new("C:/run/pmuxd-handoff-7.json");
        assert_eq!(
            successor_args(os(&["--socket", "S", "pwsh"]), record),
            os(&[
                FILE_ARG,
                "C:/run/pmuxd-handoff-7.json",
                "--socket",
                "S",
                "pwsh"
            ])
        );
        assert_eq!(
            successor_args(
                os(&[
                    FILE_ARG,
                    "C:/run/old.json",
                    "--socket",
                    "S",
                    "--",
                    "pwsh",
                    FILE_ARG
                ]),
                record
            ),
            os(&[
                FILE_ARG,
                "C:/run/pmuxd-handoff-7.json",
                "--socket",
                "S",
                "--",
                "pwsh",
                FILE_ARG
            ]),
            "only the leading record argument is ours; the program's own stays"
        );
    }
}

#[cfg(all(test, windows))]
mod record_file_tests {
    use super::*;

    fn record(format: u32) -> HandoffRecord {
        HandoffRecord {
            format,
            from_version: "9.9.9".into(),
            workspace: serde_json::from_value(serde_json::json!({
                "version": 1,
                "next_ids": {"session": 1, "window": 1, "pane": 1},
                "sessions": [],
                "view": null,
            }))
            .unwrap(),
            panes: Vec::new(),
        }
    }

    fn scratch_dir(name: &str) -> std::path::PathBuf {
        let dir = std::env::temp_dir().join(format!("{name}-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        dir
    }

    #[test]
    fn a_record_file_is_read_once_and_then_gone() {
        let dir = scratch_dir("handoff-record-once");
        let path = write_record_file(&dir, &record(HANDOFF_FORMAT)).unwrap();
        let read = read_record_file(&path).unwrap();
        assert_eq!(read.from_version, "9.9.9");
        assert!(
            !path.exists(),
            "the record holds holder tokens and must not stay"
        );
        assert!(read_record_file(&path).is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn a_record_of_another_format_is_refused() {
        let dir = scratch_dir("handoff-record-format");
        let path = write_record_file(&dir, &record(HANDOFF_FORMAT + 1)).unwrap();
        let error = read_record_file(&path).unwrap_err();
        assert_eq!(error.kind(), std::io::ErrorKind::InvalidData);
        assert!(!path.exists());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    fn strings(args: &[&str]) -> Vec<std::ffi::OsString> {
        args.iter().map(Into::into).collect()
    }

    /// An older pmuxd takes the probe flag for a program and starts a server
    /// on the socket it is given. The probe's socket cannot be created, so
    /// such a binary fails without starting anything.
    #[test]
    fn probing_an_older_pmuxd_starts_no_server() {
        use std::os::unix::fs::PermissionsExt;

        let dir = std::env::temp_dir().join(format!("handoff-probe-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let marker = dir.join("started");
        let old = dir.join("pmuxd-old");
        std::fs::write(
            &old,
            format!(
                "#!/bin/sh\nsocket=\nwhile [ $# -gt 0 ]; do [ \"$1\" = --socket ] && socket=$2; shift; done\n\
                 mkdir -p \"$(dirname \"${{socket:-/tmp/x}}\")\" 2>/dev/null || exit 1\n\
                 touch '{}'\nsleep 30\n",
                marker.display()
            ),
        )
        .unwrap();
        std::fs::set_permissions(&old, std::fs::Permissions::from_mode(0o755)).unwrap();
        let error = probe(&old).expect_err("an older pmuxd must not pass the probe");
        assert!(
            error.to_string().contains("does not support live updates"),
            "{error}"
        );
        assert!(!marker.exists(), "the probe started an older server");
        std::fs::remove_dir_all(&dir).unwrap();
    }

    #[test]
    fn the_record_flag_goes_before_the_first_pane_command() {
        // With --, and with a positional program and its own arguments.
        assert_eq!(
            handoff_args(strings(&["--socket", "/s", "--", "/bin/sh", "-c", "x"]), 9),
            strings(&[
                "--handoff-fd",
                "9",
                "--socket",
                "/s",
                "--",
                "/bin/sh",
                "-c",
                "x"
            ])
        );
        assert_eq!(
            handoff_args(strings(&["--socket", "/s", "/bin/sh", "-l"]), 9),
            strings(&["--handoff-fd", "9", "--socket", "/s", "/bin/sh", "-l"])
        );
        assert_eq!(
            handoff_args(strings(&["--socket", "/s"]), 9),
            strings(&["--handoff-fd", "9", "--socket", "/s"])
        );
    }

    #[test]
    fn an_earlier_record_flag_is_replaced_but_a_command_argument_is_kept() {
        assert_eq!(
            handoff_args(
                strings(&[
                    "--handoff-fd",
                    "4",
                    "--socket",
                    "/s",
                    "prog",
                    "--handoff-fd",
                    "x"
                ]),
                9
            ),
            strings(&[
                "--handoff-fd",
                "9",
                "--socket",
                "/s",
                "prog",
                "--handoff-fd",
                "x"
            ])
        );
    }
}
