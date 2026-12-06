//! The standby of a live update: a process that keeps every pane while the
//! new release is on trial, and takes them back on the previous release if
//! the trial fails.
//!
//! Just before the old server execs the new release, it starts the standby
//! from the previous release's `pmuxd` with `--update-standby`. The standby
//! inherits the hand-over record, the listening socket, the instance lock and
//! every PTY master at the same descriptor numbers, and leaves the service's
//! session with `setsid`. While it lives, no program gets a hangup and no
//! other server can take the lock.
//!
//! The new server commits when it is healthy: it has adopted every pane,
//! answers on its socket and has saved the workspace once. It writes
//! `committed` to the update record and wakes the standby, which rereads the
//! record, checks the socket answers and exits. If the new server ends
//! first, or the trial's deadline passes, the standby kills what is left of
//! it, checks the previous release again, puts it back as the installed
//! release, writes `rolled_back` with the reason, and execs the previous
//! `pmuxd` to adopt the panes from its own descriptors. If the previous
//! release no longer passes its check, the standby does not start it: it is
//! already that release's verified image, so it adopts the panes itself.
//!
//! The standby does nothing on the input or render path. It checks the
//! server and the record ten times a second, and the commit wakes it at once.

use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

use anyhow::{bail, Context, Result};

use crate::update_record::{self, Loaded, Phase};

/// The argument that makes `pmuxd` a standby.
pub const ARG: &str = "--update-standby";

/// How often the standby looks at the server and the record.
const TICK: Duration = Duration::from_millis(100);

/// How long the standby waits for a hung server it killed to end.
const KILL_WAIT: Duration = Duration::from_secs(5);

/// Set by the commit's wake-up signal.
static WOKEN: AtomicBool = AtomicBool::new(false);

/// The version of the server answering on `socket`, if one answers.
#[must_use]
pub fn answering_version(socket: &Path) -> Option<String> {
    use std::io::{BufRead, BufReader, Write};
    let stream = crate::local_socket::connect_timeout(socket, Duration::from_secs(1)).ok()?;
    stream.set_read_timeout(Some(Duration::from_secs(2))).ok()?;
    stream
        .set_write_timeout(Some(Duration::from_secs(2)))
        .ok()?;
    let mut writer = stream.try_clone().ok()?;
    let request = crate::ControlRequest::ServerInfo {
        version: crate::PROTOCOL_VERSION,
        request_id: 1,
    };
    let mut bytes = serde_json::to_vec(&request).ok()?;
    bytes.push(b'\n');
    writer.write_all(&bytes).ok()?;
    let mut reader = BufReader::new(stream);
    // Skip anything that is not the answer, such as an event line.
    for _ in 0..8 {
        let mut line = String::new();
        if reader.read_line(&mut line).ok()? == 0 {
            return None;
        }
        if let Ok(crate::ControlResponse {
            body:
                crate::ControlResponseBody::Ok {
                    response:
                        crate::ControlResponseData::ServerInfo {
                            package_version, ..
                        },
                },
            ..
        }) = serde_json::from_str(&line)
        {
            return Some(package_version);
        }
    }
    None
}

/// The `pmuxd` of the release the update goes back to: the checked
/// installation in the record, or for a pmux not installed by the updater,
/// the file this server runs from.
fn standby_binary(record: &update_record::Record) -> Result<PathBuf> {
    let binary = match &record.rollback {
        Some(target) => target_pmuxd(&target.location),
        None => std::env::current_exe().context("find this server's own executable")?,
    };
    if !binary.is_file() {
        bail!("{} is not there", binary.display());
    }
    Ok(binary)
}

/// The `pmuxd` inside an installation: a version directory, or on macOS an
/// app bundle.
#[must_use]
pub fn target_pmuxd(location: &Path) -> PathBuf {
    if cfg!(target_os = "macos") {
        location.join("Contents/MacOS/pmuxd")
    } else {
        location.join("pmuxd")
    }
}

/// Start the standby for the live update the server on `socket` is about to
/// make, when the update is recorded in trial. Every descriptor it keeps is
/// already marked to survive an exec, so it inherits them at the same
/// numbers. `server_args` are this server's own arguments: the previous
/// release is started with them if the update is rolled back.
///
/// Returns whether a standby is keeping the panes. Without one, the update
/// runs as it did before there was a standby, and the log says why.
pub fn start(socket: &Path, record_fd: i32, server_args: &[OsString]) -> bool {
    let mut record = match update_record::load(socket) {
        Loaded::Record(record) if record.phase == Phase::Trial => record,
        _ => {
            eprintln!("pmuxd: this live update was not recorded; it runs without a standby");
            return false;
        }
    };
    // Whatever happens below, the restart waiting on the record learns that
    // the hand-over is going ahead.
    record.handed_over = true;
    let without_standby = |record: &update_record::Record, why: String| {
        eprintln!("pmuxd: no standby for this live update: {why}");
        if let Err(error) = update_record::write(socket, record) {
            eprintln!("pmuxd: could not record the hand-over: {error:#}");
        }
        false
    };
    if crate::update_fault::in_trial(socket).contains(&crate::update_fault::Fault::NoStandby) {
        return without_standby(&record, "the no-standby test fault".into());
    }
    let binary = match standby_binary(&record) {
        Ok(binary) => binary,
        Err(error) => {
            return without_standby(
                &record,
                format!("the previous release is not available: {error:#}"),
            )
        }
    };
    let mut command = std::process::Command::new(&binary);
    command
        .arg(ARG)
        .arg("--socket")
        .arg(socket)
        .arg("--server-pid")
        .arg(std::process::id().to_string())
        .arg("--record-fd")
        .arg(record_fd.to_string())
        .arg("--")
        .args(server_args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null());
    let child = match prismattyc_process::spawn(&mut command) {
        Ok(child) => child,
        Err(error) => return without_standby(&record, error.to_string()),
    };
    record.standby_pid = Some(child.id());
    if let Err(error) = update_record::write(socket, &record) {
        // A standby nobody knows about would race the restart's fallback.
        // SAFETY: the standby was just started by this process.
        unsafe {
            libc::kill(child.id() as libc::pid_t, libc::SIGKILL);
        }
        record.standby_pid = None;
        return without_standby(&record, format!("it could not be recorded: {error:#}"));
    }
    eprintln!(
        "pmuxd: started the update standby (pid {}) from {}",
        child.id(),
        binary.display()
    );
    true
}

/// What a standby process ends with.
pub enum Standby {
    /// The new release committed; the standby has nothing more to do.
    StoodDown,
    /// The previous release could not be started, so this process becomes
    /// the server: it adopts the panes from `record_fd`, started with
    /// `server_args`.
    Adopt {
        record_fd: i32,
        server_args: Vec<String>,
    },
}

struct Args {
    socket: PathBuf,
    server_pid: libc::pid_t,
    record_fd: i32,
    server_args: Vec<String>,
}

impl Args {
    fn parse(mut args: impl Iterator<Item = String>) -> Result<Self> {
        let (mut socket, mut server_pid, mut record_fd) = (None, None, None);
        while let Some(arg) = args.next() {
            match arg.as_str() {
                "--socket" => socket = args.next().map(PathBuf::from),
                "--server-pid" => server_pid = args.next().and_then(|pid| pid.parse().ok()),
                "--record-fd" => record_fd = args.next().and_then(|fd| fd.parse().ok()),
                "--" => break,
                other => bail!("unexpected standby argument {other}"),
            }
        }
        Ok(Self {
            socket: socket.context("the standby needs --socket")?,
            server_pid: server_pid.context("the standby needs --server-pid")?,
            record_fd: record_fd.context("the standby needs --record-fd")?,
            server_args: args.collect(),
        })
    }
}

/// Run as the standby: `args` are the arguments after [`ARG`].
pub fn run(args: impl Iterator<Item = String>) -> Result<Standby> {
    let args = Args::parse(args)?;
    // Leave the service's session and process group, so stopping or
    // restarting the service job does not end the standby.
    // SAFETY: setsid only changes this process's session.
    unsafe {
        libc::setsid();
    }
    let mut watch = ServerWatch::new(args.server_pid);
    wake_on_commit()?;
    match watch_trial(&args, &mut watch) {
        None => {
            eprintln!("pmuxd standby: the new server committed; standing down");
            Ok(Standby::StoodDown)
        }
        Some(reason) => roll_back(args, &mut watch, &reason),
    }
}

/// Make the commit's signal interrupt the standby's sleep.
fn wake_on_commit() -> Result<()> {
    extern "C" fn woken(_: libc::c_int) {
        WOKEN.store(true, Ordering::SeqCst);
    }
    // SAFETY: the handler only stores to an atomic; no SA_RESTART, so a
    // sleep it interrupts returns early.
    unsafe {
        let mut action: libc::sigaction = std::mem::zeroed();
        action.sa_sigaction = woken as extern "C" fn(libc::c_int) as libc::sighandler_t;
        libc::sigemptyset(&mut action.sa_mask);
        if libc::sigaction(libc::SIGUSR1, &action, std::ptr::null_mut()) == -1 {
            return Err(std::io::Error::last_os_error()).context("install the commit signal");
        }
    }
    Ok(())
}

/// Sleep for `duration`, or until the commit's signal arrives.
fn nap(duration: Duration) {
    let request = libc::timespec {
        tv_sec: duration.as_secs() as libc::time_t,
        tv_nsec: libc::c_long::from(duration.subsec_nanos() as i32),
    };
    // SAFETY: nanosleep only reads `request`; an interrupted sleep returns.
    unsafe {
        libc::nanosleep(&request, std::ptr::null_mut());
    }
}

/// Watch the trial until it is decided: `None` when the new release
/// committed and answers, otherwise why it is to be rolled back.
fn watch_trial(args: &Args, watch: &mut ServerWatch) -> Option<String> {
    let started = update_record::now_ms();
    let deadline_ms = match update_record::load(&args.socket) {
        Loaded::Record(record) => record.trial_deadline_ms,
        _ => None,
    }
    .unwrap_or_else(|| {
        started.saturating_add(
            u64::try_from(update_record::trial_deadline().as_millis()).unwrap_or(u64::MAX),
        )
    });
    loop {
        let ended = watch.gone();
        let woken = WOKEN.swap(false, Ordering::SeqCst);
        let record = match update_record::load(&args.socket) {
            Loaded::Record(record) => Some(record),
            // Records are replaced whole, so a missing one was removed: the
            // restart deletes it only once it reported the outcome, which
            // only the new server's commit can be at this point.
            Loaded::Missing => {
                eprintln!("pmuxd standby: the update's outcome was reported; standing down");
                return None;
            }
            Loaded::Unreadable(_) => None,
        };
        let to = record
            .as_ref()
            .map_or_else(|| "release".to_owned(), |record| record.to_version.clone());
        // Only the new server writes `committed`, and only once it was
        // healthy. If it has stopped since, that is the next start's to
        // handle; the update itself is done.
        if record
            .as_ref()
            .is_some_and(|record| record.phase == Phase::Committed)
        {
            if answering_version(&args.socket).as_deref() != Some(to.as_str()) {
                eprintln!("pmuxd standby: the update was committed, but the new server does not answer now");
            }
            return None;
        }
        if ended {
            return Some(format!(
                "the new pmux server {to} ended before it was found healthy"
            ));
        }
        if update_record::now_ms() >= deadline_ms {
            return Some(format!(
                "the new pmux server {to} was not found healthy by the trial's deadline"
            ));
        }
        if !woken {
            nap(TICK);
        }
    }
}

/// Watches the server process for its end. A process that ended and was
/// not yet reaped by its parent counts as ended.
struct ServerWatch {
    pid: libc::pid_t,
    ended: bool,
    /// The exit watch, registered while the server still runs, so its end
    /// is seen even before it is reaped (macOS).
    #[cfg(target_os = "macos")]
    queue: Option<std::os::fd::OwnedFd>,
}

impl ServerWatch {
    fn new(pid: libc::pid_t) -> Self {
        #[allow(unused_mut)]
        let mut watch = Self {
            pid,
            ended: false,
            #[cfg(target_os = "macos")]
            queue: None,
        };
        #[cfg(target_os = "macos")]
        {
            use std::os::fd::FromRawFd;
            // SAFETY: kqueue returns a new descriptor this watch owns, and
            // kevent only reads the one change below.
            unsafe {
                let queue = libc::kqueue();
                if queue >= 0 {
                    let queue = std::os::fd::OwnedFd::from_raw_fd(queue);
                    let change = libc::kevent {
                        ident: pid as libc::uintptr_t,
                        filter: libc::EVFILT_PROC,
                        flags: libc::EV_ADD,
                        fflags: libc::NOTE_EXIT,
                        data: 0,
                        udata: std::ptr::null_mut(),
                    };
                    use std::os::fd::AsRawFd;
                    if libc::kevent(
                        queue.as_raw_fd(),
                        &change,
                        1,
                        std::ptr::null_mut(),
                        0,
                        std::ptr::null(),
                    ) == -1
                    {
                        watch.ended =
                            std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH);
                    } else {
                        watch.queue = Some(queue);
                    }
                }
            }
        }
        watch
    }

    /// Whether the server has ended.
    fn gone(&mut self) -> bool {
        if self.ended {
            return true;
        }
        // SAFETY: signal 0 only checks that the process exists.
        if unsafe { libc::kill(self.pid, 0) } == -1
            && std::io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
        {
            self.ended = true;
        }
        #[cfg(target_os = "macos")]
        if let Some(queue) = &self.queue {
            use std::os::fd::AsRawFd;
            let none = libc::timespec {
                tv_sec: 0,
                tv_nsec: 0,
            };
            // SAFETY: kevent writes at most one event into `event`.
            unsafe {
                let mut event: libc::kevent = std::mem::zeroed();
                if libc::kevent(queue.as_raw_fd(), std::ptr::null(), 0, &mut event, 1, &none) > 0 {
                    self.ended = true;
                }
            }
        }
        #[cfg(target_os = "linux")]
        if !self.ended {
            self.ended =
                std::fs::read_to_string(format!("/proc/{}/stat", self.pid)).is_ok_and(|stat| {
                    stat.rsplit_once(')')
                        .is_some_and(|(_, rest)| rest.trim_start().starts_with('Z'))
                });
        }
        self.ended
    }
}

/// Kill the server if it is still there, and wait for it to end.
fn end_server(watch: &mut ServerWatch) {
    let pid = watch.pid;
    if watch.gone() {
        return;
    }
    eprintln!("pmuxd standby: stopping the new server (pid {pid})");
    // SAFETY: SIGKILL to the server this standby was started to watch.
    unsafe {
        libc::kill(pid, libc::SIGKILL);
    }
    let until = Instant::now() + KILL_WAIT;
    while !watch.gone() && Instant::now() < until {
        nap(Duration::from_millis(20));
    }
}

/// Record that the update was rolled back, and why.
fn record_rolled_back(socket: &Path, reason: &str) {
    match update_record::load(socket) {
        Loaded::Record(mut record) => {
            record.phase = Phase::RolledBack;
            record.reason = Some(reason.to_owned());
            if let Err(error) = update_record::write(socket, &record) {
                eprintln!("pmuxd standby: could not record the rollback: {error:#}");
            }
        }
        other => eprintln!("pmuxd standby: no update record to mark rolled back ({other:?})"),
    }
}

/// The previous release's `pmuxd`, checked again and put back as the
/// installed release, or why it cannot be started.
fn previous_release(socket: &Path) -> std::result::Result<PathBuf, String> {
    let record = match update_record::load(socket) {
        Loaded::Record(record) => record,
        other => return Err(format!("the update record cannot be read ({other:?})")),
    };
    match &record.rollback {
        Some(target) => {
            if crate::update_fault::in_trial(socket)
                .contains(&crate::update_fault::Fault::TamperTarget)
            {
                tamper(&target.location);
            }
            crate::release_update::recheck(target).map_err(|why| {
                format!(
                    "the installed {} failed its check at rollback: {why}",
                    target.version
                )
            })?;
            crate::release_update::reinstate(target).map_err(|error| {
                format!(
                    "the installed {} could not be put back: {error:#}",
                    target.version
                )
            })
        }
        None => std::env::current_exe()
            .map_err(|error| format!("this standby's own executable cannot be found: {error}")),
    }
}

/// The tamper-target test fault: change one binary of the installation at
/// `location`, as if something rewrote it during the trial.
fn tamper(location: &Path) {
    use std::io::Write;
    let file = location.join(crate::platform::executable_name("pmux-attach"));
    if let Err(error) = std::fs::OpenOptions::new()
        .append(true)
        .open(&file)
        .and_then(|mut file| file.write_all(b"\n# changed during the trial\n"))
    {
        eprintln!("pmuxd standby: the tamper-target fault failed: {error}");
    }
}

/// Roll the update back: end the new server, then start the previous
/// release on the panes, or adopt them here when it cannot be started.
fn roll_back(args: Args, watch: &mut ServerWatch, reason: &str) -> Result<Standby> {
    eprintln!("pmuxd standby: rolling back the update: {reason}");
    end_server(watch);
    let adopt_here = |why: &str| {
        record_rolled_back(
            &args.socket,
            &format!("{reason}; {why}, so the standby took the panes back itself"),
        );
        rewind(args.record_fd);
        eprintln!("pmuxd standby: {why}; taking the panes back in this process");
        Ok(Standby::Adopt {
            record_fd: args.record_fd,
            server_args: args.server_args.clone(),
        })
    };
    let binary = match previous_release(&args.socket) {
        Ok(binary) => binary,
        Err(why) => return adopt_here(&why),
    };
    record_rolled_back(&args.socket, reason);
    rewind(args.record_fd);
    let mut command = std::process::Command::new(&binary);
    command.args(crate::handoff::handoff_args(
        args.server_args.iter().map(OsString::from),
        args.record_fd,
    ));
    eprintln!(
        "pmuxd standby: starting {} on the kept panes",
        binary.display()
    );
    let error = prismattyc_process::exec(&mut command);
    adopt_here(&format!(
        "{} could not be started: {error}",
        binary.display()
    ))
}

/// Put the record descriptor back at its start: the new server read it
/// through the same open file.
fn rewind(fd: i32) {
    // SAFETY: lseek only moves this descriptor's offset.
    unsafe {
        libc::lseek(fd, 0, libc::SEEK_SET);
    }
}

/// The new server's side of the trial: once this server is healthy, commit
/// the update and wake the standby. Healthy means it adopted every pane the
/// record named (`all_panes`), answers on `socket` with its version, and
/// `save` wrote the workspace once; a failed save is tried again until the
/// trial's deadline. Runs on its own thread; a trial that never becomes
/// healthy is left to the standby's deadline.
pub fn commit_when_healthy(
    socket: PathBuf,
    all_panes: bool,
    mut save: impl FnMut() -> Result<usize> + Send + 'static,
) {
    let version = env!("CARGO_PKG_VERSION");
    let record = match update_record::load(&socket) {
        Loaded::Record(record) if record.phase == Phase::Trial && record.to_version == version => {
            record
        }
        _ => return,
    };
    let faults = crate::update_fault::in_trial(&socket);
    let spawned = std::thread::Builder::new()
        .name("update-commit".into())
        .spawn(move || {
            if !all_panes {
                eprintln!("pmuxd: not committing the update: some panes were not taken over");
                return;
            }
            let deadline = record.trial_deadline_ms.unwrap_or(u64::MAX);
            while answering_version(&socket).as_deref() != Some(version) {
                if update_record::now_ms() >= deadline {
                    eprintln!(
                        "pmuxd: not committing the update: this server did not answer in time"
                    );
                    return;
                }
                std::thread::sleep(Duration::from_millis(50));
            }
            let mut tries = 0;
            while let Err(error) = save() {
                tries += 1;
                if update_record::now_ms() >= deadline {
                    eprintln!(
                        "pmuxd: not committing the update: the workspace could not be saved: {error:#}"
                    );
                    return;
                }
                if tries == 1 {
                    eprintln!("pmuxd: saving the workspace for the update failed, trying again: {error:#}");
                }
                std::thread::sleep(Duration::from_millis(250));
            }
            let mut record = match update_record::load(&socket) {
                Loaded::Record(record) if record.phase == Phase::Trial => record,
                _ => {
                    eprintln!("pmuxd: not committing the update: its trial is over");
                    return;
                }
            };
            record.phase = Phase::Committed;
            if let Err(error) = update_record::write(&socket, &record) {
                eprintln!("pmuxd: could not commit the update: {error:#}");
                return;
            }
            eprintln!("pmuxd: the update to {version} is committed");
            let Some(pid) = record.standby_pid else {
                return;
            };
            let pid = pid as libc::pid_t;
            if !faults.contains(&crate::update_fault::Fault::DropCommitSignal) {
                // SAFETY: SIGUSR1 to this update's standby only wakes it.
                unsafe {
                    libc::kill(pid, libc::SIGUSR1);
                }
            }
            // The standby was started by this process before its exec, so
            // it is this server's child: collect it once it stands down.
            let mut status = 0;
            // SAFETY: waits for that one child.
            unsafe {
                libc::waitpid(pid, &mut status, 0);
            }
        });
    if let Err(error) = spawned {
        eprintln!("pmuxd: could not start the update commit: {error}");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_standby_reads_its_own_arguments_then_the_servers() {
        let args = Args::parse(
            [
                "--socket",
                "/run/work.sock",
                "--server-pid",
                "41",
                "--record-fd",
                "9",
                "--",
                "--socket",
                "/run/work.sock",
                "--restore-workspace",
            ]
            .map(String::from)
            .into_iter(),
        )
        .unwrap();
        assert_eq!(args.socket, PathBuf::from("/run/work.sock"));
        assert_eq!(args.server_pid, 41);
        assert_eq!(args.record_fd, 9);
        assert_eq!(
            args.server_args,
            ["--socket", "/run/work.sock", "--restore-workspace"]
        );
        assert!(Args::parse(["--socket", "/s"].map(String::from).into_iter()).is_err());
        assert!(Args::parse(["--other"].map(String::from).into_iter()).is_err());
    }

    #[test]
    fn a_process_that_ended_counts_as_gone_even_before_it_is_reaped() {
        // The watch starts while the process runs, as the standby's does.
        let mut child = prismattyc_process::spawn(
            std::process::Command::new("sh")
                .args(["-c", "read line"])
                .stdin(std::process::Stdio::piped()),
        )
        .unwrap();
        let pid = child.id() as libc::pid_t;
        let mut watch = ServerWatch::new(pid);
        assert!(!watch.gone(), "a running process counted as gone");
        drop(child.stdin.take());
        // Wait for it to end without reaping it: it stays a zombie, which
        // is gone for the standby.
        // SAFETY: waitid writes only `info`; WNOWAIT leaves the child.
        unsafe {
            let mut info: libc::siginfo_t = std::mem::zeroed();
            assert_eq!(
                libc::waitid(
                    libc::P_PID,
                    pid as libc::id_t,
                    &mut info,
                    libc::WEXITED | libc::WNOWAIT
                ),
                0
            );
        }
        assert!(watch.gone(), "an ended, unreaped child is not gone");
        child.wait().unwrap();
        assert!(watch.gone());
        assert!(!ServerWatch::new(std::process::id() as libc::pid_t).gone());
    }

    #[test]
    fn installations_keep_pmuxd_where_the_updater_puts_it() {
        let location = Path::new("/opt/pmux/v0.3.90");
        let expected = if cfg!(target_os = "macos") {
            "/opt/pmux/v0.3.90/Contents/MacOS/pmuxd"
        } else {
            "/opt/pmux/v0.3.90/pmuxd"
        };
        assert_eq!(target_pmuxd(location), PathBuf::from(expected));
    }
}
